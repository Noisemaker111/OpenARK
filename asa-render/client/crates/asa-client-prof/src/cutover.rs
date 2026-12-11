//! Phase 2E direct D3D12 <-> Vulkan swapchain presentation, native UE5 Slate HUD compositing,
//! and `PerFrameCleanupIfSkipRenderer` 3D skip controller (`ASA_RUST_RENDERER_CUTOVER=1`, opt-in).
//!
//! Safety invariants:
//! - Default OFF: zero DXGI/D3D12/Slate hooks are installed unless BOTH `ASA_RUST_RENDERER=1`
//!   and `ASA_RUST_RENDERER_CUTOVER=1` are set in the process environment.
//! - Live `HotToggle` via `ASA_OPT_OVERRIDE_FILE` (`ASA_RUST_RENDERER=0/1`,
//!   `ASA_RUST_RENDERER_CUTOVER=0/1`) switches cleanly between `StockUe` and `FullCutoverWithSlate`
//!   in the same session with zero crashes.
//! - On ANY error (resize failure, LUID mismatch, device removed, import error, host error),
//!   `ark-swapchain-interop` latches fail-closed fallback to `StockUe` immediately.
//! - Lock hierarchy: `INTEROP_STATE` and `renderer::STATE` are completely disjoint; `RendererHost`
//!   is always the leaf lock, so GameThread (`BeginRenderingViewFamily`) and RHIThread (`Present`)
//!   can never deadlock.

use std::cell::Cell;
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use ark_swapchain_interop::cabi::{
    ARK_INTEROP_OK, ARK_PRESENT_OUTCOME_DEVICE_REMOVED, ARK_PRESENT_OUTCOME_HOST_RENDER_ERROR,
    ARK_PRESENT_OUTCOME_IMPORT_FAILED, ARK_PRESENT_OUTCOME_OK, ArkInteropConfigC,
    ArkInteropHandle, ArkInteropStatsC, ArkPresentDecisionC, ark_interop_ack_skip_cleanup,
    ark_interop_begin_present, ark_interop_begin_resize, ark_interop_complete_present,
    ark_interop_complete_resize, ark_interop_create, ark_interop_destroy, ark_interop_get_mode,
    ark_interop_get_stats, ark_interop_report_device_removed, ark_interop_set_mode,
    ark_interop_set_slate_handoff, ark_interop_try_arm_skip_cleanup, ark_interop_verify_luid,
};
use ark_swapchain_interop::d3d12_export::D3d12SlateSurfaceDesc;
use ark_swapchain_interop::d3d12_export::win32::{
    D3d12PresentCopier, LiveD3d12SharedFence, LiveD3d12SharedTexture, create_shared_slate_overlay,
    create_shared_timeline_fence, export_swapchain_backbuffers, query_d3d12_adapter_luid,
};
use ark_swapchain_interop::present_hook::CutoverMode;
use ark_swapchain_interop::{
    AdapterLuid, ENGINE_FLAVOR_ASA_UE58, INTEROP_ABI_MAGIC, INTEROP_ABI_VERSION, InteropFormat,
};
use ark_ue_bridge::hooks::{
    RENDERER_PER_FRAME_CLEANUP_IF_SKIP, SLATE_RHI_RENDERER_DRAW_WINDOWS_PRIVATE,
};
use ark_ue_bridge::host_abi::HostTelemetry;
use ark_ue_bridge::{MemoryReader, RawProcessMemory};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_CPU_DESCRIPTOR_HANDLE, D3D12_DESCRIPTOR_HEAP_DESC,
    D3D12_DESCRIPTOR_HEAP_FLAG_NONE, D3D12_DESCRIPTOR_HEAP_TYPE_RTV, D3D12_FENCE_FLAG_NONE,
    D3D12_RENDER_TARGET_VIEW_DESC, D3D12_RENDER_TARGET_VIEW_DESC_0, D3D12_RESOURCE_BARRIER,
    D3D12_RESOURCE_BARRIER_0, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
    D3D12_RESOURCE_BARRIER_FLAG_NONE, D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
    D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATES,
    D3D12_RESOURCE_TRANSITION_BARRIER, D3D12_RTV_DIMENSION_TEXTURE2D, D3D12_TEX2D_RTV,
    ID3D12CommandAllocator, ID3D12CommandList, ID3D12CommandQueue, ID3D12DescriptorHeap,
    ID3D12Device, ID3D12Fence, ID3D12GraphicsCommandList, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM;
use windows::Win32::Graphics::Dxgi::IDXGISwapChain3;
use windows_core::{IUnknown, Interface};

use crate::host_abi::{
    CUTOVER_SLATE_MODE_BACKBUFFER_FALLBACK, CUTOVER_SLATE_MODE_DEDICATED_RGBA8,
    CUTOVER_SLATE_MODE_MISSING, ClientHostApi, LiveCutoverAuditPod, build_cutover_audit_pod,
};
use crate::opt_registry;
use crate::renderer::RendererHost;

pub use crate::host_abi::ArkHostInteropDescC;

pub const CUTOVER_FLAG: &str = "ASA_RUST_RENDERER_CUTOVER";
/// Primary Phase 2E Slate compositing flag: render Vulkan 3D directly into the DXGI swapchain
/// backbuffer BEFORE UE5's unmodified `DrawWindows_Private` / Slate pass draws on top (`1`/unset = ON,
/// `0` = opt out to legacy offscreen `DedicatedRgba8Redirect` / `BackbufferCopyFallback`).
pub const SLATE_DIRECT_BACKBUFFER_FLAG: &str = "ASA_SLATE_DIRECT_BACKBUFFER";
/// Opt-out flag for legacy dedicated `R8G8B8A8_UNORM` Slate offscreen RT redirect (`1`/unset = ON, `0` = backbuffer copy).
pub const SLATE_RGBA8_REDIRECT_FLAG: &str = "ASA_SLATE_RGBA8_REDIRECT";

/// Verified `FD3D12Viewport::PresentChecked(FD3D12Viewport* this, int32 SyncInterval) -> int32`
/// in `ArkAscended.exe` (`98.15`, BuildID `26821536`, TS `0x8B49AECB`): 14 RIP-free prologue bytes.
const FD3D12_VIEWPORT_PRESENT_CHECKED_RVA: u32 = 0x0499_A9A0;
const FD3D12_VIEWPORT_PRESENT_CHECKED_PROLOGUE: &[u8] = &[
    0x40, 0x53, 0x57, 0x48, 0x83, 0xEC, 0x58, 0x48, 0x8B, 0x59, 0x10, 0x48, 0x8B, 0xF9,
];

/// Binary-verified Slate & D3D12RHI reference RVAs in `ArkAscended.exe` (`98.15`, TS `0x8B49AECB`):
/// - `FSlateRHIRenderer::DrawWindow_RenderThread` (`0x039D_8B30`, 4442 B): registers `SlateOutputTexture`
///   and dispatches `FSlateRHIRenderingPolicy::DrawElements` (`0x039E_1560`).
/// - `FD3D12Viewport::GetSwapChainSurface` (`0x0499_8B20`, 2413 B): wraps DXGI backbuffers into `FD3D12Texture`
///   and allocates `FD3D12RenderTargetView` via `0x0496_1B20`.
/// - `FD3D12RenderTargetView::UpdateDescriptor` (`0x0499_8AA0`, 55 B): invokes `ID3D12Device::CreateRenderTargetView`
///   (vtable slot 20 / `+0xA0` at `0x0499_8AC8`) into `OfflineCpuHandle` (`+0x38`).
/// - `FD3D12StateCache::ApplyState` (`0x0497_C36F`, 3019 B): invokes `ID3D12GraphicsCommandList::OMSetRenderTargets`
///   (vtable slot 46 / `+0x170` at `0x0497_C9DA` with DSV and `0x0497_CA2B` without DSV).
const SLATE_DRAW_WINDOW_RENDER_THREAD_RVA: u32 = 0x039D_8B30;
const SLATE_DRAW_WINDOW_RENDER_THREAD_PROLOGUE: &[u8] = &[
    0x48, 0x8B, 0xC4, 0x55, 0x53, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57, 0x48,
];
const FD3D12_RTV_UPDATE_DESCRIPTOR_RVA: u32 = 0x0499_8AA0;
const FD3D12_RTV_UPDATE_DESCRIPTOR_PROLOGUE: &[u8] = &[
    0x40, 0x53, 0x48, 0x83, 0xEC, 0x20, 0x48, 0x8B, 0x41, 0x08, 0x48, 0x8B, 0xD9,
];
const FD3D12_STATE_CACHE_OM_SET_RT_CALL1_RVA: u32 = 0x0497_C9DA;
const FD3D12_STATE_CACHE_OM_SET_RT_CALL2_RVA: u32 = 0x0497_CA2B;
const CALL_RAX_PLUS_170_BYTES: &[u8] = &[0xFF, 0x90, 0x70, 0x01, 0x00, 0x00];

/// Binary-verified D3D12 Submission Thread & ClearRenderTargetView callsites in `ArkAscended.exe`
/// (`98.15`, TS `0x8B49AECB`):
/// - `D3D12Submission::SubmitCommandLists` (`0x0497_FB03`): calls `ID3D12CommandQueue::ExecuteCommandLists`
///   (vtable slot 10 / `+0x50`) directly at `0x0498_01CE`, or via `FD3D12ResidencyManager::ExecuteCommandLists`
///   (`0x0498_EB49`) at `0x0498_ED12`.
/// - D3D12RHI render target clear callsites (`0x0494_5BEF` and `0x0496_81CA`): call
///   `ID3D12GraphicsCommandList::ClearRenderTargetView` (vtable slot 48 / `+0x180`).
const D3D12_SUBMISSION_EXEC_CMDLISTS_RVA: u32 = 0x0498_01CE;
const D3D12_RESIDENCY_EXEC_CMDLISTS_RVA: u32 = 0x0498_ED12;
const CALL_RAX_PLUS_50_BYTES: &[u8] = &[0xFF, 0x50, 0x50];
const D3D12_CLEAR_RTV_CALL1_RVA: u32 = 0x0494_5BEF;
const D3D12_CLEAR_RTV_CALL2_RVA: u32 = 0x0496_81CA;
const CALL_RAX_PLUS_180_BYTES: &[u8] = &[0xFF, 0x90, 0x80, 0x01, 0x00, 0x00];

/// Binary-verified `FD3D12Viewport` / `FD3D12Adapter` / `FD3D12Device` / `FD3D12Texture` / `FD3D12RenderTargetView`
/// field offsets (disassembled from `FD3D12Viewport::Init` `0x0499B413`, `Resize` `0x04999A0A`,
/// `GetSwapChainSurface` `0x04998B20`, `SetRenderTargetViewIndex` `0x04961B20`, and `ApplyState` `0x0497C930`).
const VIEWPORT_ADAPTER_OFF: u64 = 0x70;
const VIEWPORT_SWAPCHAIN1_OFF: u64 = 0xA0;
const VIEWPORT_NUM_BACKBUFFERS_OFF: u64 = 0xC4;
const VIEWPORT_BACKBUFFERS_INLINE_OFF: u64 = 0xC8;
const VIEWPORT_BACKBUFFERS_SECONDARY_OFF: u64 = 0xF8;
const VIEWPORT_BACKBUFFER_ENTRY_STRIDE: u64 = 0x10;
const TEXTURE_RTVS_INLINE_OFF: u64 = 0x198;
const TEXTURE_RTVS_SECONDARY_OFF: u64 = 0x1A8;
const RTV_OFFLINE_CPU_HANDLE_OFF: u64 = 0x38;
const ADAPTER_DEVICE0_OFF: u64 = 0x7E8;
const DEVICE_DIRECT_QUEUE_OFF: u64 = 0xB50;

/// DXGI swapchain & D3D12 COM vtable slot indices (verified against `ArkAscended.exe` callsites).
const DXGI_VTABLE_PRESENT_SLOT: usize = 8;
const DXGI_VTABLE_RESIZE_BUFFERS_SLOT: usize = 13;
const D3D12_QUEUE_VTABLE_EXECUTE_CMDLISTS_SLOT: usize = 10; // +0x50 (`0x0498_01CE`, `0x0498_ED12`)
const D3D12_DEVICE_VTABLE_CREATE_RTV_SLOT: usize = 20; // +0xA0 (`0x0499_8AC8`)
const D3D12_CMDLIST_VTABLE_OM_SET_RENDER_TARGETS_SLOT: usize = 46; // +0x170 (`0x0497_C9DA`, `0x0497_CA2B`)
const D3D12_CMDLIST_VTABLE_CLEAR_RTV_SLOT: usize = 48; // +0x180 (`0x0494_5BEF`, `0x0496_81CA`)
const DXGI_PRESENT_TEST: u32 = 0x0000_0001;
const DXGI_ERROR_DEVICE_REMOVED_HR: i32 = -2005270523; // 0x887A0005
const DXGI_ERROR_DEVICE_RESET_HR: i32 = -2005270521; // 0x887A0007
const PAGE_READWRITE: u32 = 0x04;
const MAX_TRACKED_BACKBUFFERS: usize = 8;
const SLATE_REDIRECT_MISS_FALLBACK_THRESHOLD: u32 = 4;

/// Maps `cutover.rs`'s live [`SlateCapturePath`] into the ABI-3 `LiveCutoverAuditPod` enum tag.
#[inline]
pub const fn slate_capture_path_to_abi_mode(path: Option<SlateCapturePath>) -> u32 {
    match path {
        Some(
            SlateCapturePath::DirectBackbufferBeforeSlate
            | SlateCapturePath::DedicatedRgba8Redirect,
        ) => CUTOVER_SLATE_MODE_DEDICATED_RGBA8,
        Some(SlateCapturePath::BackbufferCopyFallback) => CUTOVER_SLATE_MODE_BACKBUFFER_FALLBACK,
        None => CUTOVER_SLATE_MODE_MISSING,
    }
}

#[inline]
fn active_slate_audit_hits() -> u64 {
    DIRECT_3D_BEFORE_SLATE_HITS.load(Ordering::Relaxed)
        + SLATE_REDIRECT_HITS.load(Ordering::Relaxed)
}

/// Builds a live ABI-3 [`LiveCutoverAuditPod`] from `cutover.rs` runtime state so
/// `ark_renderer_host` emits exact `SlateRtMode`, `redirect_hits`, and `fallback_reason`.
pub fn build_live_cutover_audit_pod(
    path: Option<SlateCapturePath>,
    slate_dxgi_format: u32,
    redirect_hits: u64,
    interop_errors: u32,
    fallback_reason: Option<&str>,
) -> LiveCutoverAuditPod {
    build_cutover_audit_pod(
        slate_capture_path_to_abi_mode(path),
        slate_dxgi_format,
        redirect_hits,
        interop_errors,
        fallback_reason,
    )
}

fn push_cutover_audit_from_bound(
    host: &RendererHost,
    bound: &BoundD3d12,
    last_error: Option<&str>,
    fallback_override: Option<&str>,
) {
    let (path, slate_dxgi_format) = match bound.exports.as_ref() {
        Some(ex) => (Some(ex.slate_policy.path), ex.slate_policy.slate_format.as_dxgi()),
        None => (
            if bound.slate_lifecycle.failed_closed {
                Some(SlateCapturePath::BackbufferCopyFallback)
            } else {
                None
            },
            0,
        ),
    };
    let mut interop_errors = u32::from(last_error.is_some());
    let mut stats = ArkInteropStatsC::default();
    if unsafe { ark_interop_get_stats(bound.interop.0, &mut stats) } == ARK_INTEROP_OK {
        interop_errors = interop_errors.max(stats.fallback_events.min(u64::from(u32::MAX)) as u32);
    }
    let effective_fallback = fallback_override.or(last_error).or_else(|| {
        if bound.slate_lifecycle.failed_closed {
            Some("dedicated RGBA8 Slate redirect failed closed -> BackbufferCopyFallback")
        } else if path == Some(SlateCapturePath::BackbufferCopyFallback) {
            Some("BackbufferCopyFallback active")
        } else {
            None
        }
    });
    let pod = build_live_cutover_audit_pod(
        path,
        slate_dxgi_format,
        active_slate_audit_hits(),
        interop_errors,
        effective_fallback,
    );
    let _ = host.set_cutover_audit(&pod);
}

type PresentCheckedFn = unsafe extern "system" fn(*mut c_void, i32) -> i32;
type DrawWindowsPrivateFn = unsafe extern "system" fn(*mut c_void, *mut c_void);
type DxgiPresentFn = unsafe extern "system" fn(*mut c_void, u32, u32) -> i32;
type DxgiResizeBuffersFn = unsafe extern "system" fn(*mut c_void, u32, u32, u32, u32, u32) -> i32;
type D3d12CreateRtvFn = unsafe extern "system" fn(*mut c_void, *mut c_void, *const c_void, usize);
type D3d12OmSetRenderTargetsFn = unsafe extern "system" fn(
    *mut c_void,
    u32,
    *const D3D12_CPU_DESCRIPTOR_HANDLE,
    i32,
    *const D3D12_CPU_DESCRIPTOR_HANDLE,
);
type D3d12ClearRtvFn = unsafe extern "system" fn(*mut c_void, usize, *const f32, u32, *const c_void);
type D3d12ExecuteCommandListsFn = unsafe extern "system" fn(*mut c_void, u32, *const *mut c_void);

thread_local! {
    /// Re-entrancy depth guard preventing our own internal `D3d12PresentCopier` / `DedicatedSlateRt`
    /// command-queue submissions and clears from re-entering `detour_queue_execute_command_lists`
    /// or `detour_cmdlist_clear_rtv`.
    static IN_INTERNAL_QUEUE_SUBMIT: Cell<u32> = const { Cell::new(0) };
}

struct InternalQueueSubmitGuard;

impl InternalQueueSubmitGuard {
    #[inline]
    fn enter() -> Self {
        IN_INTERNAL_QUEUE_SUBMIT.with(|depth| depth.set(depth.get().saturating_add(1)));
        Self
    }

    #[inline]
    fn is_active() -> bool {
        IN_INTERNAL_QUEUE_SUBMIT.with(|depth| depth.get() > 0)
    }
}

impl Drop for InternalQueueSubmitGuard {
    fn drop(&mut self) {
        IN_INTERNAL_QUEUE_SUBMIT.with(|depth| depth.set(depth.get().saturating_sub(1)));
    }
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn VirtualProtect(
        lp_address: *const c_void,
        dw_size: usize,
        fl_new_protect: u32,
        lpfl_old_protect: *mut u32,
    ) -> i32;
    fn CreateEventW(
        lp_event_attributes: *const c_void,
        b_manual_reset: i32,
        b_initial_state: i32,
        lp_name: *const u16,
    ) -> *mut c_void;
    fn WaitForSingleObject(h_handle: *mut c_void, dw_milliseconds: u32) -> u32;
    fn CloseHandle(h_object: *mut c_void) -> i32;
}

static ORIG_PRESENT_CHECKED: AtomicUsize = AtomicUsize::new(0);
static ORIG_DRAW_WINDOWS_PRIVATE: AtomicUsize = AtomicUsize::new(0);
static ORIG_DXGI_PRESENT: AtomicUsize = AtomicUsize::new(0);
static ORIG_DXGI_RESIZE_BUFFERS: AtomicUsize = AtomicUsize::new(0);
static HOOKED_SWAPCHAIN_VTABLE: AtomicUsize = AtomicUsize::new(0);
static HOOKED_SWAPCHAIN_PTR: AtomicUsize = AtomicUsize::new(0);

// D3D12 command-queue & device/command-list COM vtable hooks.
static ORIG_D3D12_EXECUTE_COMMAND_LISTS: AtomicUsize = AtomicUsize::new(0);
static HOOKED_D3D12_QUEUE_VTABLE: AtomicUsize = AtomicUsize::new(0);
static HOOKED_D3D12_DIRECT_QUEUE_PTR: AtomicUsize = AtomicUsize::new(0);
static ORIG_D3D12_CREATE_RTV: AtomicUsize = AtomicUsize::new(0);
static HOOKED_D3D12_DEVICE_VTABLE: AtomicUsize = AtomicUsize::new(0);
static ORIG_D3D12_OM_SET_RTS: AtomicUsize = AtomicUsize::new(0);
static ORIG_D3D12_CLEAR_RTV: AtomicUsize = AtomicUsize::new(0);
static HOOKED_D3D12_CMDLIST_VTABLE: AtomicUsize = AtomicUsize::new(0);
static INTERNAL_SLATE_CMDLIST_PTR: AtomicUsize = AtomicUsize::new(0);

// Lock-free hot-path state read by `OMSetRenderTargets` / `ClearRenderTargetView` / `CreateRenderTargetView`.
static TRACKED_BB_RESOURCES: [AtomicUsize; MAX_TRACKED_BACKBUFFERS] = [
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
];
static TRACKED_BB_RTVS: [AtomicUsize; MAX_TRACKED_BACKBUFFERS] = [
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
];
static SLATE_REDIRECT_RTV_HANDLE: AtomicUsize = AtomicUsize::new(0);
static SLATE_REDIRECT_ARMED: AtomicBool = AtomicBool::new(false);
static SLATE_REDIRECT_USED_THIS_FRAME: AtomicBool = AtomicBool::new(false);
static SLATE_REDIRECT_HITS: AtomicU64 = AtomicU64::new(0);
static SLATE_CLEAR_REDIRECT_HITS: AtomicU64 = AtomicU64::new(0);

// Lock-free hot-path state for 3D-before-Slate direct backbuffer rendering.
static DIRECT_3D_BEFORE_SLATE_NEEDED: AtomicBool = AtomicBool::new(false);
static SUPPRESS_BACKBUFFER_CLEAR: AtomicBool = AtomicBool::new(false);
static DIRECT_3D_BEFORE_SLATE_HITS: AtomicU64 = AtomicU64::new(0);
static DIRECT_3D_FALLBACK_PRESENT_HITS: AtomicU64 = AtomicU64::new(0);
static BACKBUFFER_CLEAR_SUPPRESSED_HITS: AtomicU64 = AtomicU64::new(0);

static CUTOVER_OPTED_IN: AtomicBool = AtomicBool::new(false);
static CUTOVER_DESIRED: AtomicBool = AtomicBool::new(false);
static SNAPSHOT_AVAILABLE: AtomicBool = AtomicBool::new(false);
static BACKBUFFER_CLEARED_FOR_SLATE: AtomicBool = AtomicBool::new(false);
static SLATE_DRAW_COUNT: AtomicU64 = AtomicU64::new(0);

/// Active Slate capture strategy for the current resize epoch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlateCapturePath {
    /// Primary 1:1 path: Vulkan renders pure 3D (`blend_mode = 1` over a once-cleared `[0,0,0,0]`
    /// dummy Slate texture) directly into the DXGI swapchain backbuffer BEFORE UE5's first
    /// direct-queue `ExecuteCommandLists` of the frame; UE5 backbuffer `ClearRenderTargetView`
    /// calls are suppressed; UE5's unmodified `DrawWindows_Private` / Slate + `FCanvas` draw
    /// directly on top of our 3D scene; `Present` presents the backbuffer untouched!
    DirectBackbufferBeforeSlate,
    /// Legacy opt-out path (`ASA_SLATE_DIRECT_BACKBUFFER=0`): dedicated `DXGI_FORMAT_R8G8B8A8_UNORM`
    /// shared offscreen RT bound by redirecting UE5 Slate's `OMSetRenderTargets`.
    DedicatedRgba8Redirect,
    /// Clean fail-closed fallback copying UE5's swapchain backbuffer into the shared Slate overlay.
    BackbufferCopyFallback,
}

/// Resolved format, clear color, and composite blend mode for one epoch's Slate overlay.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SlateRedirectPolicy {
    pub path: SlateCapturePath,
    pub slate_format: InteropFormat,
    pub clear_rgba: [f32; 4],
    pub blend_mode: u32,
    pub alpha_bits: u8,
}

/// Returns the number of alpha bits preserved by `format` (`R10G10B10A2_UNORM` has only 2 bits!).
#[inline]
pub const fn format_alpha_bits(format: InteropFormat) -> u8 {
    match format {
        InteropFormat::R10G10B10A2Unorm => 2,
        InteropFormat::R16G16B16A16Float => 16,
        InteropFormat::R8G8B8A8Unorm
        | InteropFormat::R8G8B8A8UnormSrgb
        | InteropFormat::B8G8R8A8Unorm
        | InteropFormat::B8G8R8A8UnormSrgb => 8,
    }
}

/// Resolves the active Slate compositing strategy for one resize epoch.
///
/// Priority:
/// 1. [`SlateCapturePath::DirectBackbufferBeforeSlate`] when `direct_backbuffer_enabled && direct_backbuffer_hooks_ready && !failed_closed`:
///    renders Vulkan 3D directly into the current DXGI swapchain backbuffer before UE5's Slate pass
///    (`slate_blend_mode = 1` with a once-cleared `[0,0,0,0]` `R8G8B8A8_UNORM` dummy Slate texture so
///    `fs_post_composite` outputs pure `scene_col`), then lets UE5's unmodified Slate + `FCanvas` draw
///    1:1 directly on top!
/// 2. [`SlateCapturePath::DedicatedRgba8Redirect`] (opt-out legacy path) when `redirect_enabled && redirect_hooks_ready && !failed_closed`.
/// 3. [`SlateCapturePath::BackbufferCopyFallback`] fail-closed fallback.
pub fn select_slate_capture_policy(
    swapchain_format: InteropFormat,
    direct_backbuffer_enabled: bool,
    direct_backbuffer_hooks_ready: bool,
    redirect_enabled: bool,
    redirect_hooks_ready: bool,
    env_blend_mode: Option<u32>,
    failed_closed: bool,
) -> SlateRedirectPolicy {
    if direct_backbuffer_enabled && direct_backbuffer_hooks_ready && !failed_closed {
        return SlateRedirectPolicy {
            path: SlateCapturePath::DirectBackbufferBeforeSlate,
            slate_format: InteropFormat::R8G8B8A8Unorm,
            clear_rgba: [0.0, 0.0, 0.0, 0.0],
            blend_mode: 1,
            alpha_bits: 8,
        };
    }
    select_slate_redirect_policy(
        swapchain_format,
        redirect_enabled,
        redirect_hooks_ready,
        env_blend_mode,
        failed_closed,
    )
}

/// Resolves whether to use the legacy dedicated `R8G8B8A8_UNORM` Slate RT redirect or fail-closed fallback.
///
/// - When `redirect_enabled && hooks_ready && !failed_closed`, ALWAYS allocates `DXGI_FORMAT_R8G8B8A8_UNORM`
///   (8-bit alpha, `256` levels vs `R10G10B10A2_UNORM`'s 2-bit `4` levels!) cleared to `(0, 0, 0, 0)`
///   by default (`blend_mode = 2`, premultiplied + `CW_RGB` fallback) unless overridden via `ASA_SLATE_BLEND_MODE`.
/// - Otherwise falls back cleanly to `BackbufferCopyFallback` matching `swapchain_format`.
pub fn select_slate_redirect_policy(
    swapchain_format: InteropFormat,
    redirect_enabled: bool,
    hooks_ready: bool,
    env_blend_mode: Option<u32>,
    failed_closed: bool,
) -> SlateRedirectPolicy {
    if redirect_enabled && hooks_ready && !failed_closed {
        // UE5 Slate writes to the target RT with D3D12 transmittance alpha blend (BF_Zero, BF_InverseSourceAlpha),
        // so clearing to [0, 0, 0, 1] (`blend_mode = 3`) records exact 8-bit transmittance for dark translucent
        // hotbar boxes (256 levels on R8G8B8A8_UNORM vs 4 levels on R10G10B10A2_UNORM!).
        let blend_mode = env_blend_mode.filter(|&m| m <= 3).unwrap_or(3);
        let clear_alpha = if blend_mode == 3 { 1.0 } else { 0.0 };
        SlateRedirectPolicy {
            path: SlateCapturePath::DedicatedRgba8Redirect,
            slate_format: InteropFormat::R8G8B8A8Unorm,
            clear_rgba: [0.0, 0.0, 0.0, clear_alpha],
            blend_mode,
            alpha_bits: 8,
        }
    } else {
        let blend_mode = env_blend_mode.filter(|&m| m <= 3).unwrap_or(3);
        let clear_alpha = if blend_mode == 3 { 1.0 } else { 0.0 };
        SlateRedirectPolicy {
            path: SlateCapturePath::BackbufferCopyFallback,
            slate_format: swapchain_format,
            clear_rgba: [0.0, 0.0, 0.0, clear_alpha],
            blend_mode,
            alpha_bits: format_alpha_bits(swapchain_format),
        }
    }
}

/// Pure, offline-testable `OMSetRenderTargets` rewrite logic.
///
/// Rewrites RTV slot 0 to `slate_rtv` ONLY when `armed`, `slate_rtv != 0`, `num_rtvs > 0`,
/// and `rtvs[0]` matches a tracked swapchain backbuffer RTV handle. Refuses to rewrite
/// multi-RT contiguous descriptor ranges (`single_handle_range && num_rtvs > 1`) fail-closed.
pub fn rewrite_om_set_render_targets(
    armed: bool,
    slate_rtv: usize,
    num_rtvs: u32,
    rtvs: &[usize],
    single_handle_range: bool,
    is_tracked_backbuffer_rtv: impl Fn(usize) -> bool,
) -> Option<([usize; MAX_TRACKED_BACKBUFFERS], u32, bool)> {
    if !armed || slate_rtv == 0 || num_rtvs == 0 || rtvs.is_empty() {
        return None;
    }
    let count = (num_rtvs as usize).min(rtvs.len()).min(MAX_TRACKED_BACKBUFFERS);
    if count == 0 || !is_tracked_backbuffer_rtv(rtvs[0]) {
        return None;
    }
    // Never break a contiguous multi-RTV descriptor table range (Slate only binds 1 RT when drawing to backbuffer).
    if single_handle_range && count > 1 {
        return None;
    }
    let mut rewritten = [0usize; MAX_TRACKED_BACKBUFFERS];
    rewritten[..count].copy_from_slice(&rtvs[..count]);
    rewritten[0] = slate_rtv;
    Some((rewritten, count as u32, false))
}

/// Pure, offline-testable `ClearRenderTargetView` backbuffer-clear suppression predicate for
/// [`SlateCapturePath::DirectBackbufferBeforeSlate`].
///
/// Suppresses ONLY clears targeting a tracked swapchain backbuffer RTV while `suppress_armed` is
/// true and the call is NOT from our own internal command list / internal queue submit.
#[inline]
pub fn should_suppress_backbuffer_clear(
    suppress_armed: bool,
    is_internal_submit: bool,
    is_internal_cmd_list: bool,
    rtv_handle: usize,
    is_tracked_backbuffer_rtv: impl Fn(usize) -> bool,
) -> bool {
    suppress_armed
        && !is_internal_submit
        && !is_internal_cmd_list
        && rtv_handle != 0
        && is_tracked_backbuffer_rtv(rtv_handle)
}

/// Lifecycle phase for the 3D-before-Slate direct backbuffer frame synchronization state machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DirectBackbufferPhase {
    /// Disarmed (`StockUe`, warmup frame, resize in progress, or fail-closed).
    Inactive,
    /// Armed after previous `Present`: waiting for UE5's first direct-queue `ExecuteCommandLists`
    /// to inject our Vulkan 3D scene into the current swapchain backbuffer before Slate draws.
    WaitingForFirstSubmit,
    /// Vulkan 3D scene is already in the current backbuffer; UE5 Slate + `FCanvas` draw on top;
    /// `Present` must NOT overwrite the backbuffer.
    Rendered3dBeforeSlate,
}

/// Decision returned on UE5's direct `ID3D12CommandQueue::ExecuteCommandLists`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DirectQueueSubmitAction {
    /// Render Vulkan 3D scene into the current backbuffer now, then pass UE5's command lists through.
    Render3dBeforeSlate,
    /// Pass UE5's command lists straight through untouched.
    PassThrough,
}

/// Decision returned on `IDXGISwapChain3::Present` before calling original `Present`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DirectPrePresentAction {
    /// 3D was already rendered before Slate; present UE5's Slate-composited backbuffer untouched!
    PresentSlateCompositedBackbuffer,
    /// Zero UE5 direct-queue submits occurred this frame; render Vulkan 3D now as a fail-safe before `Present`.
    Render3dFallbackBeforePresent,
    /// Inactive / warmup / resizing / rollback; pass through stock `Present`.
    PassThroughStock,
}

/// Deterministic, offline-testable state machine synchronizing Vulkan 3D rendering before UE5 Slate
/// on the D3D12 Submission Thread across frames, 0-submit frames, resizes, errors, and `HotToggle`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirectBackbufferFrameState {
    pub epoch: u64,
    pub phase: DirectBackbufferPhase,
    pub suppress_bb_clear: bool,
    pub rendered_before_slate_frames: u64,
    pub fallback_present_frames: u64,
}

impl Default for DirectBackbufferFrameState {
    fn default() -> Self {
        Self {
            epoch: 0,
            phase: DirectBackbufferPhase::Inactive,
            suppress_bb_clear: false,
            rendered_before_slate_frames: 0,
            fallback_present_frames: 0,
        }
    }
}

impl DirectBackbufferFrameState {
    pub fn on_configured(&mut self, epoch: u64) {
        self.epoch = epoch;
        self.phase = DirectBackbufferPhase::Inactive;
        self.suppress_bb_clear = false;
    }

    /// Arms the next frame right after `Present` returns: the next UE5 direct-queue
    /// `ExecuteCommandLists` will render Vulkan 3D into the new backbuffer before Slate runs.
    pub fn on_arm_next_frame(&mut self) {
        self.phase = DirectBackbufferPhase::WaitingForFirstSubmit;
        self.suppress_bb_clear = true;
    }

    /// Evaluates an incoming UE5 direct-queue `ExecuteCommandLists` call.
    pub fn on_direct_queue_submit(&mut self) -> DirectQueueSubmitAction {
        if self.phase == DirectBackbufferPhase::WaitingForFirstSubmit {
            self.phase = DirectBackbufferPhase::Rendered3dBeforeSlate;
            self.rendered_before_slate_frames += 1;
            DirectQueueSubmitAction::Render3dBeforeSlate
        } else {
            DirectQueueSubmitAction::PassThrough
        }
    }

    /// Evaluates pre-`Present` on `IDXGISwapChain3::Present`.
    pub fn on_pre_present(&mut self) -> DirectPrePresentAction {
        match self.phase {
            DirectBackbufferPhase::Rendered3dBeforeSlate => {
                self.phase = DirectBackbufferPhase::Inactive;
                DirectPrePresentAction::PresentSlateCompositedBackbuffer
            }
            DirectBackbufferPhase::WaitingForFirstSubmit => {
                self.phase = DirectBackbufferPhase::Inactive;
                self.fallback_present_frames += 1;
                DirectPrePresentAction::Render3dFallbackBeforePresent
            }
            DirectBackbufferPhase::Inactive => DirectPrePresentAction::PassThroughStock,
        }
    }

    /// Fail-closed disarm on render error, `HotToggle -> StockUe`, `ResizeBuffers`, or `detach`.
    pub fn disarm(&mut self) {
        self.phase = DirectBackbufferPhase::Inactive;
        self.suppress_bb_clear = false;
    }
}

/// Lifecycle state of the dedicated `R8G8B8A8_UNORM` offscreen Slate RT across frames and resizes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlateRtState {
    Uninitialized,
    Common,
    RenderTarget,
    Resizing,
    FailedClosed,
}

/// Decision returned by [`SlateRtLifecycle::on_pre_present`] before Vulkan composites the frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlatePrePresentAction {
    /// Dedicated `R8G8B8A8_UNORM` RT captured Slate directly; transition `RENDER_TARGET -> COMMON` & signal fence (0 CopyResource!).
    FinalizeDedicatedRgba8,
    /// Dedicated redirect missed `>= threshold` active Slate frames -> latch fail-closed fallback and re-export on next frame.
    TriggerFailClosedFallback,
    /// Legacy backbuffer copy path (`copy_backbuffer_to_slate_and_signal`).
    CopySwapchainBackbuffer,
    /// Surface not yet cleared/ready for compositing.
    NotReady,
}

/// Deterministic, offline-testable state machine governing `R8G8B8A8_UNORM` Slate RT barriers,
/// resize teardown/recreation, and fail-closed fallback.
#[derive(Clone, Debug)]
pub struct SlateRtLifecycle {
    pub epoch: u64,
    pub path: SlateCapturePath,
    pub state: SlateRtState,
    pub consecutive_miss_frames: u32,
    pub last_seen_slate_draws: u64,
    pub failed_closed: bool,
}

impl Default for SlateRtLifecycle {
    fn default() -> Self {
        Self {
            epoch: 0,
            path: SlateCapturePath::BackbufferCopyFallback,
            state: SlateRtState::Uninitialized,
            consecutive_miss_frames: 0,
            last_seen_slate_draws: 0,
            failed_closed: false,
        }
    }
}

impl SlateRtLifecycle {
    pub fn on_configured(&mut self, epoch: u64, path: SlateCapturePath) {
        self.epoch = epoch;
        self.path = path;
        self.state = SlateRtState::Common;
        self.consecutive_miss_frames = 0;
    }

    /// Marks the RT cleared and armed for Slate draws (`Common -> RenderTarget`).
    pub fn on_clear_and_arm(&mut self) -> bool {
        if matches!(self.state, SlateRtState::Uninitialized | SlateRtState::Resizing) {
            return false;
        }
        self.state = SlateRtState::RenderTarget;
        true
    }

    /// Evaluates pre-present handoff action right before Vulkan composites and signals `Present`.
    pub fn on_pre_present(
        &mut self,
        redirect_used_this_frame: bool,
        current_slate_draws: u64,
    ) -> SlatePrePresentAction {
        if self.state != SlateRtState::RenderTarget {
            return SlatePrePresentAction::NotReady;
        }
        let slate_draws_advanced = current_slate_draws > self.last_seen_slate_draws;
        self.last_seen_slate_draws = current_slate_draws;

        match self.path {
            SlateCapturePath::DirectBackbufferBeforeSlate => {
                self.state = SlateRtState::Common;
                SlatePrePresentAction::NotReady
            }
            SlateCapturePath::BackbufferCopyFallback => {
                self.state = SlateRtState::Common;
                SlatePrePresentAction::CopySwapchainBackbuffer
            }
            SlateCapturePath::DedicatedRgba8Redirect => {
                if redirect_used_this_frame {
                    self.consecutive_miss_frames = 0;
                    self.state = SlateRtState::Common;
                    SlatePrePresentAction::FinalizeDedicatedRgba8
                } else if slate_draws_advanced {
                    self.consecutive_miss_frames += 1;
                    if self.consecutive_miss_frames >= SLATE_REDIRECT_MISS_FALLBACK_THRESHOLD {
                        self.failed_closed = true;
                        self.path = SlateCapturePath::BackbufferCopyFallback;
                        self.state = SlateRtState::FailedClosed;
                        SlatePrePresentAction::TriggerFailClosedFallback
                    } else {
                        self.state = SlateRtState::Common;
                        SlatePrePresentAction::FinalizeDedicatedRgba8
                    }
                } else {
                    self.state = SlateRtState::Common;
                    SlatePrePresentAction::FinalizeDedicatedRgba8
                }
            }
        }
    }

    pub fn on_begin_resize(&mut self) {
        self.state = SlateRtState::Resizing;
        self.consecutive_miss_frames = 0;
    }

    pub fn on_detach(&mut self) {
        self.state = SlateRtState::Uninitialized;
        self.consecutive_miss_frames = 0;
        self.failed_closed = false;
    }
}

fn clear_tracked_backbuffer_tables() {
    SLATE_REDIRECT_ARMED.store(false, Ordering::Release);
    SLATE_REDIRECT_USED_THIS_FRAME.store(false, Ordering::Release);
    SLATE_REDIRECT_RTV_HANDLE.store(0, Ordering::Release);
    for slot in &TRACKED_BB_RESOURCES {
        slot.store(0, Ordering::Release);
    }
    for slot in &TRACKED_BB_RTVS {
        slot.store(0, Ordering::Release);
    }
}

fn register_tracked_slot(table: &[AtomicUsize; MAX_TRACKED_BACKBUFFERS], value: usize) -> bool {
    if value == 0 {
        return false;
    }
    for slot in table {
        if slot.load(Ordering::Acquire) == value {
            return true;
        }
    }
    for slot in table {
        if slot
            .compare_exchange(0, value, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            return true;
        }
    }
    false
}

#[inline]
fn contains_tracked_slot(table: &[AtomicUsize; MAX_TRACKED_BACKBUFFERS], value: usize) -> bool {
    if value == 0 {
        return false;
    }
    for slot in table {
        let v = slot.load(Ordering::Acquire);
        if v == value {
            return true;
        }
        if v == 0 {
            break;
        }
    }
    false
}

fn tracked_rtv_count() -> usize {
    TRACKED_BB_RTVS
        .iter()
        .filter(|s| s.load(Ordering::Acquire) != 0)
        .count()
}

/// RAII D3D12 RTV descriptor heap + lightweight ring-buffered command recorder dedicated to
/// clearing and barrier-transitioning the `DXGI_FORMAT_R8G8B8A8_UNORM` offscreen Slate RT
/// (`COMMON <-> RENDER_TARGET`) with zero CPU stalls and 100% COM cleanup on resize/detach.
struct DedicatedSlateRt {
    _rtv_heap: ID3D12DescriptorHeap,
    rtv_handle: D3D12_CPU_DESCRIPTOR_HANDLE,
    allocators: Vec<ID3D12CommandAllocator>,
    allocator_fence_vals: [u64; 4],
    cmd_list: ID3D12GraphicsCommandList,
    fence: ID3D12Fence,
    fence_seq: u64,
    ring_cursor: usize,
    in_render_target_state: bool,
}

impl Drop for DedicatedSlateRt {
    fn drop(&mut self) {
        let raw_ptr = self.cmd_list.as_raw() as usize;
        let _ = INTERNAL_SLATE_CMDLIST_PTR.compare_exchange(
            raw_ptr,
            0,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
    }
}

impl DedicatedSlateRt {
    const RING_SIZE: usize = 4;

    fn new(device: &ID3D12Device, slate_resource: &ID3D12Resource) -> Result<Self, String> {
        let heap_desc = D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
            NumDescriptors: 1,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
            NodeMask: 0,
        };
        let rtv_heap: ID3D12DescriptorHeap = unsafe { device.CreateDescriptorHeap(&heap_desc) }
            .map_err(|e| format!("CreateDescriptorHeap(SlateRGBA8 RTV): {e}"))?;
        let rtv_handle = unsafe { rtv_heap.GetCPUDescriptorHandleForHeapStart() };

        let rtv_desc = D3D12_RENDER_TARGET_VIEW_DESC {
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            ViewDimension: D3D12_RTV_DIMENSION_TEXTURE2D,
            Anonymous: D3D12_RENDER_TARGET_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_RTV {
                    MipSlice: 0,
                    PlaneSlice: 0,
                },
            },
        };
        unsafe {
            device.CreateRenderTargetView(slate_resource, Some(&rtv_desc), rtv_handle);
        }

        let mut allocators = Vec::with_capacity(Self::RING_SIZE);
        for _ in 0..Self::RING_SIZE {
            let alloc: ID3D12CommandAllocator =
                unsafe { device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT) }
                    .map_err(|e| format!("CreateCommandAllocator(SlateRGBA8): {e}"))?;
            allocators.push(alloc);
        }
        let cmd_list: ID3D12GraphicsCommandList = unsafe {
            device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocators[0], None)
        }
        .map_err(|e| format!("CreateCommandList(SlateRGBA8): {e}"))?;
        unsafe { cmd_list.Close() }
            .map_err(|e| format!("CommandList::Close(SlateRGBA8): {e}"))?;

        let fence: ID3D12Fence = unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }
            .map_err(|e| format!("CreateFence(SlateRGBA8): {e}"))?;

        INTERNAL_SLATE_CMDLIST_PTR.store(cmd_list.as_raw() as usize, Ordering::Release);

        Ok(Self {
            _rtv_heap: rtv_heap,
            rtv_handle,
            allocators,
            allocator_fence_vals: [0; Self::RING_SIZE],
            cmd_list,
            fence,
            fence_seq: 0,
            ring_cursor: 0,
            in_render_target_state: false,
        })
    }

    fn wait_fence(&self, target: u64, timeout_ms: u32) -> Result<(), String> {
        if unsafe { self.fence.GetCompletedValue() } >= target {
            return Ok(());
        }
        let ev = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        if ev.is_null() {
            return Err("CreateEventW(SlateRGBA8) returned null".into());
        }
        let res = unsafe { self.fence.SetEventOnCompletion(target, HANDLE(ev)) };
        if res.is_ok() {
            unsafe {
                WaitForSingleObject(ev, timeout_ms);
            }
        }
        unsafe {
            CloseHandle(ev);
        }
        res.map_err(|e| format!("ID3D12Fence::SetEventOnCompletion(SlateRGBA8): {e}"))
    }

    fn begin_cmd(&mut self) -> Result<usize, String> {
        let slot = self.ring_cursor;
        self.ring_cursor = (self.ring_cursor + 1) % Self::RING_SIZE;
        let needed = self.allocator_fence_vals[slot];
        if needed > 0 && unsafe { self.fence.GetCompletedValue() } < needed {
            self.wait_fence(needed, 2_000)?;
        }
        unsafe {
            self.allocators[slot]
                .Reset()
                .map_err(|e| format!("CommandAllocator::Reset(SlateRGBA8): {e}"))?;
            self.cmd_list
                .Reset(&self.allocators[slot], None)
                .map_err(|e| format!("CommandList::Reset(SlateRGBA8): {e}"))?;
        }
        Ok(slot)
    }

    fn submit_cmd(&mut self, queue: &ID3D12CommandQueue, slot: usize) -> Result<(), String> {
        unsafe {
            self.cmd_list
                .Close()
                .map_err(|e| format!("CommandList::Close(SlateRGBA8): {e}"))?;
            let list: ID3D12CommandList = self
                .cmd_list
                .cast()
                .map_err(|e| format!("CommandList::cast(SlateRGBA8): {e}"))?;
            let lists = [Some(list)];
            queue.ExecuteCommandLists(&lists);
            self.fence_seq += 1;
            queue
                .Signal(&self.fence, self.fence_seq)
                .map_err(|e| format!("CommandQueue::Signal(SlateRGBA8): {e}"))?;
            self.allocator_fence_vals[slot] = self.fence_seq;
        }
        Ok(())
    }

    fn emit_transition(
        cmd_list: &ID3D12GraphicsCommandList,
        resource: &ID3D12Resource,
        before: D3D12_RESOURCE_STATES,
        after: D3D12_RESOURCE_STATES,
    ) {
        let mut barrier = [D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: core::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    pResource: core::mem::ManuallyDrop::new(Some(resource.clone())),
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: before,
                    StateAfter: after,
                }),
            },
        }];
        unsafe {
            cmd_list.ResourceBarrier(&barrier);
            let trans = &mut *barrier[0].Anonymous.Transition;
            core::mem::ManuallyDrop::drop(&mut trans.pResource);
        }
    }

    /// Transitions the dedicated `R8G8B8A8_UNORM` Slate RT `COMMON -> RENDER_TARGET`, clears it
    /// to `clear_rgba` (default `[0, 0, 0, 0]`), and leaves it in `RENDER_TARGET` state for UE5 Slate.
    fn clear_and_transition_to_rt(
        &mut self,
        queue: &ID3D12CommandQueue,
        resource: &ID3D12Resource,
        clear_rgba: [f32; 4],
    ) -> Result<(), String> {
        let slot = self.begin_cmd()?;
        if !self.in_render_target_state {
            Self::emit_transition(
                &self.cmd_list,
                resource,
                D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
            );
        }
        unsafe {
            self.cmd_list
                .ClearRenderTargetView(self.rtv_handle, &clear_rgba, None);
        }
        self.submit_cmd(queue, slot)?;
        self.in_render_target_state = true;
        Ok(())
    }

    /// Transitions the dedicated `R8G8B8A8_UNORM` Slate RT `RENDER_TARGET -> COMMON` for Vulkan
    /// sampling and signals `shared_fence` to `signal_value` on `queue` (ZERO `CopyResource`!).
    fn finalize_for_vulkan_and_signal(
        &mut self,
        queue: &ID3D12CommandQueue,
        resource: &ID3D12Resource,
        shared_fence: &LiveD3d12SharedFence,
        signal_value: u64,
    ) -> Result<(), String> {
        if self.in_render_target_state {
            let slot = self.begin_cmd()?;
            Self::emit_transition(
                &self.cmd_list,
                resource,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
                D3D12_RESOURCE_STATE_COMMON,
            );
            self.submit_cmd(queue, slot)?;
            self.in_render_target_state = false;
        }
        shared_fence
            .signal_on_queue(queue, signal_value)
            .map_err(|e| format!("shared_fence.signal_on_queue(SlateRGBA8): {e}"))
    }

    fn drain(&mut self, queue: &ID3D12CommandQueue) -> Result<(), String> {
        self.fence_seq += 1;
        let target = self.fence_seq;
        unsafe { queue.Signal(&self.fence, target) }
            .map_err(|e| format!("CommandQueue::Signal(SlateRGBA8 Drain): {e}"))?;
        self.wait_fence(target, 5_000)
    }
}

/// Wrapper around `*mut ArkInteropHandle` (`ArkInteropHandle` is internally atomic/mutex-guarded).
struct OwnedInteropHandle(*mut ArkInteropHandle);
unsafe impl Send for OwnedInteropHandle {}

impl Drop for OwnedInteropHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = ark_interop_destroy(self.0);
            }
            self.0 = null_mut();
        }
    }
}

struct LiveD3d12Exports {
    epoch: u64,
    width: u32,
    height: u32,
    format: InteropFormat,
    slate_policy: SlateRedirectPolicy,
    direct_swapchain_share: bool,
    slate: LiveD3d12SharedTexture,
    dedicated_slate_rt: Option<DedicatedSlateRt>,
    backbuffers: Vec<LiveD3d12SharedTexture>,
    shared_fence: LiveD3d12SharedFence,
}

struct BoundD3d12 {
    viewport_addr: u64,
    swapchain: IDXGISwapChain3,
    device: ID3D12Device,
    queue: ID3D12CommandQueue,
    d3d_luid: AdapterLuid,
    vk_luid: AdapterLuid,
    copier: D3d12PresentCopier,
    interop: OwnedInteropHandle,
    exports: Option<LiveD3d12Exports>,
    direct_state: DirectBackbufferFrameState,
    slate_lifecycle: SlateRtLifecycle,
    d3d12_queue_hook_ready: bool,
    d3d12_redirect_hooks_ready: bool,
    fence_seq: u64,
    logged_once: bool,
}

// D3D12 COM objects and `OwnedInteropHandle` are serialized by `INTEROP_STATE`'s Mutex.
unsafe impl Send for BoundD3d12 {}

struct CutoverRuntime {
    host: Arc<RendererHost>,
    env_slate_blend_mode: Option<u32>,
    direct_backbuffer_enabled: bool,
    slate_rgba8_redirect_enabled: bool,
    bound: Option<BoundD3d12>,
    last_telemetry: HostTelemetry,
    last_pass_gpu_ms: [f32; crate::host_abi::PASS_GPU_MS_COUNT],
    win_frames: u64,
    win_gpu_ms_sum: f64,
    win_pass_gpu_ms_sum: [f32; crate::host_abi::PASS_GPU_MS_COUNT],
    win_cull_ms_sum: f64,
    win_submit_ms_sum: f64,
    win_max_cull_ms: f64,
    last_error: Option<String>,
}

/// Harvests `[shadow, opaque, sky_clouds, water, lighting, post_slate]` GPU ms from the host
/// after a successful interop render and accumulates the window sum (mean aligns with the
/// window-averaged `gpu_ms`). Free fn over disjoint fields: callers hold `rt.bound` mutably.
fn note_pass_gpu_ms(
    host: &RendererHost,
    last_pass_gpu_ms: &mut [f32; crate::host_abi::PASS_GPU_MS_COUNT],
    win_pass_gpu_ms_sum: &mut [f32; crate::host_abi::PASS_GPU_MS_COUNT],
) {
    let passes = host.last_pass_gpu_ms();
    *last_pass_gpu_ms = passes;
    for (sum, v) in win_pass_gpu_ms_sum.iter_mut().zip(passes.iter()) {
        *sum += *v;
    }
}

static INTEROP_STATE: Mutex<Option<CutoverRuntime>> = Mutex::new(None);
/// Lock-free mirror of the active `ArkInteropHandle` pointer (valid while `INTEROP_STATE` holds `BoundD3d12`).
/// Used ONLY while `INTEROP_STATE` is not being torn down; `detach` clears it before dropping.
static ACTIVE_INTEROP_PTR: AtomicUsize = AtomicUsize::new(0);

/// Snapshot of Phase 2E cutover telemetry emitted every 5 s window into `asa_client_prof.jsonl`.
#[derive(Clone, Debug, Default)]
pub struct CutoverWindowTelemetry {
    pub opted_in: bool,
    pub desired: bool,
    pub bound: bool,
    pub active_mode: u32,
    pub cutover_frames: u64,
    pub skip_cleanup_acks: u64,
    pub fallback_events: u64,
    pub last_fallback_reason: u32,
    pub resize_epoch: u64,
    pub slate_draws: u64,
    pub slate_rgba8_redirect: bool,
    pub slate_redirect_hits: u64,
    pub slate_dxgi_format: u32,
    pub direct_swapchain_share: bool,
    pub gpu_ms: f64,
    /// Window-mean per-pass GPU ms (`PASS_GPU_MS_LABELS` order) when frames were counted,
    /// otherwise the last frame's values.
    pub pass_gpu_ms: [f32; crate::host_abi::PASS_GPU_MS_COUNT],
    pub cull_ms: f64,
    pub max_cull_ms: f64,
    pub submit_ms: f64,
    pub total_presents: u64,
    pub stock_bypasses: u64,
    pub last_telemetry: HostTelemetry,
    pub last_error: Option<String>,
}

pub fn is_process_opted_in() -> bool {
    std::env::var(CUTOVER_FLAG).ok().as_deref() == Some("1")
}

pub fn configure_cutover_desired() -> bool {
    if !CUTOVER_OPTED_IN.load(Ordering::Acquire) {
        return false;
    }
    let renderer_on = opt_registry::override_var("ASA_RUST_RENDERER").as_deref() == Some("1");
    if !renderer_on {
        return false;
    }
    match opt_registry::override_var(CUTOVER_FLAG).as_deref() {
        Some("0") => false,
        Some("1") => true,
        _ => true, // process env opted in and sidecar did not explicitly disable cutover
    }
}

pub fn set_cutover_desired(desired: bool) {
    let prev = CUTOVER_DESIRED.swap(desired, Ordering::AcqRel);
    if !desired {
        DIRECT_3D_BEFORE_SLATE_NEEDED.store(false, Ordering::Release);
        SUPPRESS_BACKBUFFER_CLEAR.store(false, Ordering::Release);
        SLATE_REDIRECT_ARMED.store(false, Ordering::Release);
        BACKBUFFER_CLEARED_FOR_SLATE.store(false, Ordering::Release);
        let ptr = ACTIVE_INTEROP_PTR.load(Ordering::Acquire) as *mut ArkInteropHandle;
        if !ptr.is_null() {
            unsafe {
                let _ = ark_interop_set_mode(ptr, CutoverMode::StockUe as u32);
            }
        }
        if prev {
            eprintln!("asa-client-prof 2E: HotToggle -> StockUe (live rollback)");
        }
    } else if !prev {
        eprintln!("asa-client-prof 2E: HotToggle -> FullCutoverWithSlate requested");
    }
}

pub fn is_cutover_desired() -> bool {
    CUTOVER_OPTED_IN.load(Ordering::Acquire) && CUTOVER_DESIRED.load(Ordering::Acquire)
}

pub fn mark_snapshot_available(available: bool) {
    SNAPSHOT_AVAILABLE.store(available, Ordering::Release);
}

pub fn has_snapshot() -> bool {
    SNAPSHOT_AVAILABLE.load(Ordering::Acquire)
}

/// Called from `BeginRenderingViewFamily` (GameThread) AFTER a valid live world snapshot was
/// submitted to `ark_renderer_host`: arms `PerFrameCleanupIfSkipRenderer` and returns `true`
/// ONLY when `FullCutoverWithSlate` is active, LUID-verified, Slate-ready, and the current
/// backbuffer was alpha-cleared for native Slate HUD compositing!
pub fn try_arm_skip_ue_3d() -> bool {
    if !is_cutover_desired() || !BACKBUFFER_CLEARED_FOR_SLATE.load(Ordering::Acquire) {
        return false;
    }
    let ptr = ACTIVE_INTEROP_PTR.load(Ordering::Acquire) as *mut ArkInteropHandle;
    if ptr.is_null() {
        return false;
    }
    unsafe { ark_interop_try_arm_skip_cleanup(ptr) == 1 }
}

/// Called right after `PerFrameCleanupIfSkipRenderer` finishes on the GameThread.
pub fn ack_skip_ue_3d() {
    let ptr = ACTIVE_INTEROP_PTR.load(Ordering::Acquire) as *mut ArkInteropHandle;
    if !ptr.is_null() {
        unsafe {
            let _ = ark_interop_ack_skip_cleanup(ptr);
        }
    }
}

/// Installs the opt-in Phase 2E `PresentChecked` + `DrawWindows_Private` hooks.
/// Returns `Ok(true)` if installed, `Ok(false)` if `ASA_RUST_RENDERER_CUTOVER` is not enabled.
pub fn attach(
    host_api: &ClientHostApi,
    base: u64,
    renderer_host: Arc<RendererHost>,
) -> Result<bool, String> {
    if !is_process_opted_in() {
        return Ok(false);
    }
    if !renderer_host.has_interop_exports() {
        return Err("ark_renderer_host.dll lacks Phase 2E interop exports".into());
    }

    let reader = RawProcessMemory;
    // Verify exact in-memory prologues before touching any code bytes (fail-closed!).
    let checks: &[(&str, u32, &[u8])] = &[
        (
            "FD3D12Viewport::PresentChecked",
            FD3D12_VIEWPORT_PRESENT_CHECKED_RVA,
            FD3D12_VIEWPORT_PRESENT_CHECKED_PROLOGUE,
        ),
        (
            SLATE_RHI_RENDERER_DRAW_WINDOWS_PRIVATE.symbol,
            SLATE_RHI_RENDERER_DRAW_WINDOWS_PRIVATE.rva,
            SLATE_RHI_RENDERER_DRAW_WINDOWS_PRIVATE.expected_prologue,
        ),
        (
            RENDERER_PER_FRAME_CLEANUP_IF_SKIP.symbol,
            RENDERER_PER_FRAME_CLEANUP_IF_SKIP.rva,
            RENDERER_PER_FRAME_CLEANUP_IF_SKIP.expected_prologue,
        ),
    ];
    for &(name, rva, expected) in checks {
        let mut buf = [0u8; 24];
        let len = expected.len();
        if !reader.read_bytes(base + u64::from(rva), &mut buf[..len]) || &buf[..len] != expected {
            return Err(format!("Phase 2E prologue mismatch at {name} ({rva:#x})"));
        }
    }

    let env_blend_mode = std::env::var("ASA_SLATE_BLEND_MODE")
        .ok()
        .and_then(|s| s.parse::<u32>().ok())
        .filter(|&m| m <= 3);
    let env_direct_bb_on = std::env::var(SLATE_DIRECT_BACKBUFFER_FLAG).ok().as_deref() != Some("0");
    let env_redirect_on = std::env::var(SLATE_RGBA8_REDIRECT_FLAG).ok().as_deref() != Some("0");
    // Binary-gate 3D-before-Slate direct backbuffer & legacy RGBA8 Slate redirect on verified
    // D3D12RHI/Slate code anchors: if a future game patch shifts layouts, fail closed cleanly!
    let direct_bb_binary_checks: &[(&str, u32, &[u8])] = &[
        (
            "FSlateRHIRenderer::DrawWindow_RenderThread",
            SLATE_DRAW_WINDOW_RENDER_THREAD_RVA,
            SLATE_DRAW_WINDOW_RENDER_THREAD_PROLOGUE,
        ),
        (
            "FD3D12RenderTargetView::UpdateDescriptor",
            FD3D12_RTV_UPDATE_DESCRIPTOR_RVA,
            FD3D12_RTV_UPDATE_DESCRIPTOR_PROLOGUE,
        ),
        (
            "D3D12Submission::SubmitCommandLists ExecuteCommandLists",
            D3D12_SUBMISSION_EXEC_CMDLISTS_RVA,
            CALL_RAX_PLUS_50_BYTES,
        ),
        (
            "FD3D12ResidencyManager::ExecuteCommandLists",
            D3D12_RESIDENCY_EXEC_CMDLISTS_RVA,
            CALL_RAX_PLUS_50_BYTES,
        ),
        (
            "D3D12RHI ClearRenderTargetView #1",
            D3D12_CLEAR_RTV_CALL1_RVA,
            CALL_RAX_PLUS_180_BYTES,
        ),
        (
            "D3D12RHI ClearRenderTargetView #2",
            D3D12_CLEAR_RTV_CALL2_RVA,
            CALL_RAX_PLUS_180_BYTES,
        ),
    ];
    let direct_bb_anchors_ok = direct_bb_binary_checks.iter().all(|&(_, rva, expected)| {
        let mut buf = [0u8; 24];
        let len = expected.len();
        reader.read_bytes(base + u64::from(rva), &mut buf[..len]) && &buf[..len] == expected
    });
    let direct_backbuffer_enabled = env_direct_bb_on && direct_bb_anchors_ok;
    if env_direct_bb_on && !direct_bb_anchors_ok {
        eprintln!(
            "asa-client-prof 2E: DirectBackbufferBeforeSlate binary anchor mismatch -> fallback"
        );
    }

    let slate_redirect_binary_checks: &[(&str, u32, &[u8])] = &[
        (
            "FSlateRHIRenderer::DrawWindow_RenderThread",
            SLATE_DRAW_WINDOW_RENDER_THREAD_RVA,
            SLATE_DRAW_WINDOW_RENDER_THREAD_PROLOGUE,
        ),
        (
            "FD3D12RenderTargetView::UpdateDescriptor",
            FD3D12_RTV_UPDATE_DESCRIPTOR_RVA,
            FD3D12_RTV_UPDATE_DESCRIPTOR_PROLOGUE,
        ),
        (
            "FD3D12StateCache::ApplyState OMSetRenderTargets #1",
            FD3D12_STATE_CACHE_OM_SET_RT_CALL1_RVA,
            CALL_RAX_PLUS_170_BYTES,
        ),
        (
            "FD3D12StateCache::ApplyState OMSetRenderTargets #2",
            FD3D12_STATE_CACHE_OM_SET_RT_CALL2_RVA,
            CALL_RAX_PLUS_170_BYTES,
        ),
    ];
    let binary_anchors_ok = slate_redirect_binary_checks.iter().all(|&(_, rva, expected)| {
        let mut buf = [0u8; 24];
        let len = expected.len();
        reader.read_bytes(base + u64::from(rva), &mut buf[..len]) && &buf[..len] == expected
    });
    let slate_rgba8_redirect_enabled = env_redirect_on && binary_anchors_ok;
    if env_redirect_on && !binary_anchors_ok {
        eprintln!(
            "asa-client-prof 2E: Slate/D3D12RHI binary anchor mismatch -> fail-closed BackbufferCopyFallback"
        );
    }

    *INTEROP_STATE.lock().unwrap() = Some(CutoverRuntime {
        host: renderer_host,
        env_slate_blend_mode: env_blend_mode,
        direct_backbuffer_enabled,
        slate_rgba8_redirect_enabled,
        bound: None,
        last_telemetry: HostTelemetry::default(),
        last_pass_gpu_ms: [0.0; crate::host_abi::PASS_GPU_MS_COUNT],
        win_frames: 0,
        win_gpu_ms_sum: 0.0,
        win_pass_gpu_ms_sum: [0.0; crate::host_abi::PASS_GPU_MS_COUNT],
        win_cull_ms_sum: 0.0,
        win_submit_ms_sum: 0.0,
        win_max_cull_ms: 0.0,
        last_error: None,
    });
    CUTOVER_OPTED_IN.store(true, Ordering::Release);
    CUTOVER_DESIRED.store(configure_cutover_desired(), Ordering::Release);
    SNAPSHOT_AVAILABLE.store(false, Ordering::Release);
    BACKBUFFER_CLEARED_FOR_SLATE.store(false, Ordering::Release);
    DIRECT_3D_BEFORE_SLATE_NEEDED.store(false, Ordering::Release);
    SUPPRESS_BACKBUFFER_CLEAR.store(false, Ordering::Release);
    DIRECT_3D_BEFORE_SLATE_HITS.store(0, Ordering::Release);
    DIRECT_3D_FALLBACK_PRESENT_HITS.store(0, Ordering::Release);
    BACKBUFFER_CLEAR_SUPPRESSED_HITS.store(0, Ordering::Release);
    SLATE_DRAW_COUNT.store(0, Ordering::Release);
    SLATE_REDIRECT_HITS.store(0, Ordering::Release);
    SLATE_CLEAR_REDIRECT_HITS.store(0, Ordering::Release);
    clear_tracked_backbuffer_tables();

    let rc1 = unsafe {
        (host_api.hook_detour)(
            (base + u64::from(FD3D12_VIEWPORT_PRESENT_CHECKED_RVA)) as usize,
            FD3D12_VIEWPORT_PRESENT_CHECKED_PROLOGUE.as_ptr(),
            FD3D12_VIEWPORT_PRESENT_CHECKED_PROLOGUE.len(),
            detour_present_checked as *const () as usize,
            &ORIG_PRESENT_CHECKED,
        )
    };
    if rc1 != 0 {
        detach();
        return Err(format!(
            "hook_detour(FD3D12Viewport::PresentChecked) failed: {rc1}"
        ));
    }

    let rc2 = unsafe {
        (host_api.hook_detour)(
            (base + u64::from(SLATE_RHI_RENDERER_DRAW_WINDOWS_PRIVATE.rva)) as usize,
            SLATE_RHI_RENDERER_DRAW_WINDOWS_PRIVATE
                .expected_prologue
                .as_ptr(),
            SLATE_RHI_RENDERER_DRAW_WINDOWS_PRIVATE
                .expected_prologue
                .len(),
            detour_draw_windows_private as *const () as usize,
            &ORIG_DRAW_WINDOWS_PRIVATE,
        )
    };
    if rc2 != 0 {
        detach();
        return Err(format!(
            "hook_detour(FSlateRHIRenderer::DrawWindows_Private) failed: {rc2}"
        ));
    }

    eprintln!(
        "asa-client-prof 2E: installed PresentChecked + DrawWindows_Private hooks (direct_bb={direct_backbuffer_enabled}, rgba8_redirect={slate_rgba8_redirect_enabled}, env_blend_mode={env_blend_mode:?})"
    );
    Ok(true)
}

/// Restores swapchain & D3D12 COM vtable slots and releases all D3D12/Vulkan interop objects cleanly.
pub fn detach() {
    CUTOVER_OPTED_IN.store(false, Ordering::Release);
    CUTOVER_DESIRED.store(false, Ordering::Release);
    SNAPSHOT_AVAILABLE.store(false, Ordering::Release);
    BACKBUFFER_CLEARED_FOR_SLATE.store(false, Ordering::Release);
    DIRECT_3D_BEFORE_SLATE_NEEDED.store(false, Ordering::Release);
    SUPPRESS_BACKBUFFER_CLEAR.store(false, Ordering::Release);
    ACTIVE_INTEROP_PTR.store(0, Ordering::Release);
    clear_tracked_backbuffer_tables();

    restore_d3d12_queue_vtable();
    restore_d3d12_redirect_vtables();
    restore_swapchain_vtable();

    if let Ok(mut guard) = INTEROP_STATE.lock() {
        if let Some(mut rt) = guard.take() {
            if let Some(mut bound) = rt.bound.take() {
                push_cutover_audit_from_bound(&rt.host, &bound, rt.last_error.as_deref(), None);
                let _ = rt.host.dump_parity_audit_if_configured();
                bound.direct_state.disarm();
                bound.slate_lifecycle.on_detach();
                {
                    let _submit_guard = InternalQueueSubmitGuard::enter();
                    if let Some(ex) = bound.exports.as_mut() {
                        if let Some(slate_rt) = ex.dedicated_slate_rt.as_mut() {
                            let _ = slate_rt.drain(&bound.queue);
                        }
                    }
                    let _ = bound.copier.drain(&bound.queue);
                }
                bound.exports = None;
                rt.host.teardown_interop();
            } else {
                let _ = rt.host.dump_parity_audit_if_configured();
            }
        }
    }
}

pub fn window_telemetry() -> CutoverWindowTelemetry {
    let opted_in = CUTOVER_OPTED_IN.load(Ordering::Acquire);
    let desired = CUTOVER_DESIRED.load(Ordering::Acquire);
    let slate_draws = SLATE_DRAW_COUNT.load(Ordering::Relaxed);
    let slate_redirect_hits = active_slate_audit_hits();
    let mut out = CutoverWindowTelemetry {
        opted_in,
        desired,
        slate_draws,
        slate_redirect_hits,
        ..Default::default()
    };
    if !opted_in {
        return out;
    }
    if let Ok(mut guard) = INTEROP_STATE.lock() {
        if let Some(rt) = guard.as_mut() {
            out.last_error = rt.last_error.clone();
            out.last_telemetry = rt.last_telemetry;
            if rt.win_frames > 0 {
                let n = rt.win_frames as f64;
                out.gpu_ms = rt.win_gpu_ms_sum / n;
                for (dst, sum) in out.pass_gpu_ms.iter_mut().zip(rt.win_pass_gpu_ms_sum.iter()) {
                    *dst = (*sum as f64 / n) as f32;
                }
                out.cull_ms = rt.win_cull_ms_sum / n;
                out.max_cull_ms = rt.win_max_cull_ms;
                out.submit_ms = rt.win_submit_ms_sum / n;
                rt.win_frames = 0;
                rt.win_gpu_ms_sum = 0.0;
                rt.win_pass_gpu_ms_sum = [0.0; crate::host_abi::PASS_GPU_MS_COUNT];
                rt.win_cull_ms_sum = 0.0;
                rt.win_submit_ms_sum = 0.0;
                rt.win_max_cull_ms = 0.0;
            } else {
                out.gpu_ms = rt.last_telemetry.gpu_render_ms;
                out.pass_gpu_ms = rt.last_pass_gpu_ms;
                out.cull_ms = rt.last_telemetry.avx2_cull_and_bvh_us / 1000.0;
                out.submit_ms = rt.last_telemetry.total_frame_ms;
            }
            if let Some(bound) = rt.bound.as_ref() {
                out.bound = true;
                out.direct_swapchain_share = bound
                    .exports
                    .as_ref()
                    .is_some_and(|e| e.direct_swapchain_share);
                out.slate_rgba8_redirect = bound.exports.as_ref().is_some_and(|e| {
                    matches!(
                        e.slate_policy.path,
                        SlateCapturePath::DirectBackbufferBeforeSlate
                            | SlateCapturePath::DedicatedRgba8Redirect
                    )
                });
                out.slate_dxgi_format = bound
                    .exports
                    .as_ref()
                    .map(|e| e.slate_policy.slate_format.as_dxgi())
                    .unwrap_or(0);
                let mut stats = ArkInteropStatsC::default();
                if unsafe { ark_interop_get_stats(bound.interop.0, &mut stats) } == ARK_INTEROP_OK {
                    out.active_mode = stats.active_mode;
                    out.cutover_frames = stats.cutover_frames;
                    out.skip_cleanup_acks = stats.skip_cleanup_acks;
                    out.fallback_events = stats.fallback_events;
                    out.last_fallback_reason = stats.last_fallback_reason;
                    out.resize_epoch = stats.resize_epoch;
                    out.total_presents = stats.total_presents;
                    out.stock_bypasses = stats.stock_bypasses;
                }
            }
        }
    }
    out
}

unsafe fn patch_vtable_slot(vtable: *mut usize, slot: usize, new_fn: usize) -> Option<usize> {
    if vtable.is_null() || new_fn == 0 {
        return None;
    }
    let entry = unsafe { vtable.add(slot) };
    let mut old_prot = 0u32;
    if unsafe {
        VirtualProtect(
            entry.cast(),
            size_of::<usize>(),
            PAGE_READWRITE,
            &mut old_prot,
        )
    } == 0
    {
        return None;
    }
    let slot_atomic = unsafe { &*(entry as *const AtomicUsize) };
    let prev = slot_atomic.swap(new_fn, Ordering::AcqRel);
    let mut ignored = 0u32;
    unsafe { VirtualProtect(entry.cast(), size_of::<usize>(), old_prot, &mut ignored) };
    Some(prev)
}

fn restore_swapchain_vtable() {
    let vtable = HOOKED_SWAPCHAIN_VTABLE.swap(0, Ordering::AcqRel) as *mut usize;
    HOOKED_SWAPCHAIN_PTR.store(0, Ordering::Release);
    if vtable.is_null() {
        return;
    }
    let orig_present = ORIG_DXGI_PRESENT.swap(0, Ordering::AcqRel);
    if orig_present != 0 {
        let _ = unsafe { patch_vtable_slot(vtable, DXGI_VTABLE_PRESENT_SLOT, orig_present) };
    }
    let orig_resize = ORIG_DXGI_RESIZE_BUFFERS.swap(0, Ordering::AcqRel);
    if orig_resize != 0 {
        let _ = unsafe { patch_vtable_slot(vtable, DXGI_VTABLE_RESIZE_BUFFERS_SLOT, orig_resize) };
    }
}

/// Hooks `ID3D12Device::CreateRenderTargetView` (slot 20 / `+0xA0`) and
/// `ID3D12GraphicsCommandList::{OMSetRenderTargets, ClearRenderTargetView}` (slots 46 / `+0x170`
/// and 48 / `+0x180`) using a temporary probe command list on the exact live `ID3D12Device`.
/// Returns `true` ONLY if both `CreateRenderTargetView` and `OMSetRenderTargets` are cleanly hooked.
fn install_d3d12_redirect_vtables(device: &ID3D12Device) -> bool {
    let dev_raw = device.as_raw() as *const *mut usize;
    if dev_raw.is_null() {
        return false;
    }
    let dev_vtable = unsafe { *dev_raw };
    if dev_vtable.is_null() {
        return false;
    }

    // Create a transient DIRECT command list to inspect the runtime's shared CGraphicsCommandList vtable.
    let Ok(probe_alloc) =
        (unsafe { device.CreateCommandAllocator::<ID3D12CommandAllocator>(D3D12_COMMAND_LIST_TYPE_DIRECT) })
    else {
        return false;
    };
    let Ok(probe_cl): Result<ID3D12GraphicsCommandList, _> =
        (unsafe { device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &probe_alloc, None) })
    else {
        return false;
    };
    let _ = unsafe { probe_cl.Close() };
    let cl_raw = probe_cl.as_raw() as *const *mut usize;
    if cl_raw.is_null() {
        return false;
    }
    let cl_vtable = unsafe { *cl_raw };
    if cl_vtable.is_null() {
        return false;
    }

    let cur_create_rtv = unsafe { *dev_vtable.add(D3D12_DEVICE_VTABLE_CREATE_RTV_SLOT) };
    if cur_create_rtv != detour_device_create_rtv as *const () as usize {
        if let Some(prev) = unsafe {
            patch_vtable_slot(
                dev_vtable,
                D3D12_DEVICE_VTABLE_CREATE_RTV_SLOT,
                detour_device_create_rtv as *const () as usize,
            )
        } {
            ORIG_D3D12_CREATE_RTV.store(prev, Ordering::Release);
            HOOKED_D3D12_DEVICE_VTABLE.store(dev_vtable as usize, Ordering::Release);
        } else {
            return false;
        }
    }

    let cur_om_set = unsafe { *cl_vtable.add(D3D12_CMDLIST_VTABLE_OM_SET_RENDER_TARGETS_SLOT) };
    if cur_om_set != detour_cmdlist_om_set_render_targets as *const () as usize {
        if let Some(prev) = unsafe {
            patch_vtable_slot(
                cl_vtable,
                D3D12_CMDLIST_VTABLE_OM_SET_RENDER_TARGETS_SLOT,
                detour_cmdlist_om_set_render_targets as *const () as usize,
            )
        } {
            ORIG_D3D12_OM_SET_RTS.store(prev, Ordering::Release);
            HOOKED_D3D12_CMDLIST_VTABLE.store(cl_vtable as usize, Ordering::Release);
        } else {
            restore_d3d12_redirect_vtables();
            return false;
        }
    }

    let cur_clear = unsafe { *cl_vtable.add(D3D12_CMDLIST_VTABLE_CLEAR_RTV_SLOT) };
    if cur_clear != detour_cmdlist_clear_rtv as *const () as usize {
        if let Some(prev) = unsafe {
            patch_vtable_slot(
                cl_vtable,
                D3D12_CMDLIST_VTABLE_CLEAR_RTV_SLOT,
                detour_cmdlist_clear_rtv as *const () as usize,
            )
        } {
            ORIG_D3D12_CLEAR_RTV.store(prev, Ordering::Release);
        }
    }

    ORIG_D3D12_CREATE_RTV.load(Ordering::Acquire) != 0
        && ORIG_D3D12_OM_SET_RTS.load(Ordering::Acquire) != 0
}

fn restore_d3d12_redirect_vtables() {
    let cl_vtable = HOOKED_D3D12_CMDLIST_VTABLE.swap(0, Ordering::AcqRel) as *mut usize;
    if !cl_vtable.is_null() {
        let orig_om = ORIG_D3D12_OM_SET_RTS.swap(0, Ordering::AcqRel);
        if orig_om != 0 {
            let _ = unsafe {
                patch_vtable_slot(
                    cl_vtable,
                    D3D12_CMDLIST_VTABLE_OM_SET_RENDER_TARGETS_SLOT,
                    orig_om,
                )
            };
        }
        let orig_clr = ORIG_D3D12_CLEAR_RTV.swap(0, Ordering::AcqRel);
        if orig_clr != 0 {
            let _ = unsafe {
                patch_vtable_slot(cl_vtable, D3D12_CMDLIST_VTABLE_CLEAR_RTV_SLOT, orig_clr)
            };
        }
    }
    let dev_vtable = HOOKED_D3D12_DEVICE_VTABLE.swap(0, Ordering::AcqRel) as *mut usize;
    if !dev_vtable.is_null() {
        let orig_rtv = ORIG_D3D12_CREATE_RTV.swap(0, Ordering::AcqRel);
        if orig_rtv != 0 {
            let _ = unsafe {
                patch_vtable_slot(dev_vtable, D3D12_DEVICE_VTABLE_CREATE_RTV_SLOT, orig_rtv)
            };
        }
    }
}

/// Tracks every newly created RTV descriptor handle targeting any live swapchain backbuffer
/// (e.g. right after `IDXGISwapChain::ResizeBuffers` when UE5 recreates `BackBuffer0..N` RTVs).
unsafe extern "system" fn detour_device_create_rtv(
    device: *mut c_void,
    p_resource: *mut c_void,
    p_desc: *const c_void,
    dest_descriptor: usize,
) {
    if !p_resource.is_null() && dest_descriptor != 0 {
        if contains_tracked_slot(&TRACKED_BB_RESOURCES, p_resource as usize) {
            let _ = register_tracked_slot(&TRACKED_BB_RTVS, dest_descriptor);
        }
    }
    let orig_addr = ORIG_D3D12_CREATE_RTV.load(Ordering::Acquire);
    if orig_addr != 0 {
        let orig: D3d12CreateRtvFn = unsafe { std::mem::transmute(orig_addr) };
        unsafe { orig(device, p_resource, p_desc, dest_descriptor) };
    }
}

/// Lock-free hot-path `ID3D12GraphicsCommandList::OMSetRenderTargets` detour:
/// while `SLATE_REDIRECT_ARMED` is true (between 3D skip and `Present`), redirects any UE5 Slate
/// draw binding a swapchain backbuffer RTV onto our dedicated `DXGI_FORMAT_R8G8B8A8_UNORM` RT
/// so translucent hotbar/menu boxes preserve full 8-bit alpha (`0..255`) instead of 2-bit `R10G10B10A2`!
unsafe extern "system" fn detour_cmdlist_om_set_render_targets(
    cmd_list: *mut c_void,
    num_rtvs: u32,
    p_rtv_descs: *const D3D12_CPU_DESCRIPTOR_HANDLE,
    rts_single_handle: i32,
    p_dsv: *const D3D12_CPU_DESCRIPTOR_HANDLE,
) {
    let orig_addr = ORIG_D3D12_OM_SET_RTS.load(Ordering::Acquire);
    let orig: D3d12OmSetRenderTargetsFn = unsafe { std::mem::transmute(orig_addr) };

    if !SLATE_REDIRECT_ARMED.load(Ordering::Acquire)
        || num_rtvs == 0
        || p_rtv_descs.is_null()
        || cmd_list as usize == INTERNAL_SLATE_CMDLIST_PTR.load(Ordering::Acquire)
    {
        unsafe { orig(cmd_list, num_rtvs, p_rtv_descs, rts_single_handle, p_dsv) };
        return;
    }

    let slate_rtv = SLATE_REDIRECT_RTV_HANDLE.load(Ordering::Acquire);
    let count = (num_rtvs as usize).min(MAX_TRACKED_BACKBUFFERS);
    let mut raw_handles = [0usize; MAX_TRACKED_BACKBUFFERS];
    for (i, slot) in raw_handles.iter_mut().enumerate().take(count) {
        *slot = unsafe { (*p_rtv_descs.add(i)).ptr };
    }

    if let Some((rewritten, out_count, out_single)) = rewrite_om_set_render_targets(
        true,
        slate_rtv,
        num_rtvs,
        &raw_handles[..count],
        rts_single_handle != 0,
        |h| contains_tracked_slot(&TRACKED_BB_RTVS, h),
    ) {
        let mut d3d_handles = [D3D12_CPU_DESCRIPTOR_HANDLE { ptr: 0 }; MAX_TRACKED_BACKBUFFERS];
        for i in 0..(out_count as usize) {
            d3d_handles[i].ptr = rewritten[i];
        }
        SLATE_REDIRECT_USED_THIS_FRAME.store(true, Ordering::Release);
        SLATE_REDIRECT_HITS.fetch_add(1, Ordering::Relaxed);
        unsafe {
            orig(
                cmd_list,
                out_count,
                d3d_handles.as_ptr(),
                i32::from(out_single),
                p_dsv,
            );
        }
        return;
    }

    unsafe { orig(cmd_list, num_rtvs, p_rtv_descs, rts_single_handle, p_dsv) };
}

/// Hooks `ID3D12CommandQueue::ExecuteCommandLists` (vtable slot 10 / `+0x50`) on UE5's live
/// main Direct queue so `DirectBackbufferBeforeSlate` can inject our Vulkan 3D scene directly
/// into the swapchain backbuffer on the D3D12 Submission Thread BEFORE UE5's Slate draws on top.
fn install_d3d12_queue_vtable(queue: &ID3D12CommandQueue) -> bool {
    let queue_raw = queue.as_raw() as *const *mut usize;
    if queue_raw.is_null() {
        return false;
    }
    let queue_vtable = unsafe { *queue_raw };
    if queue_vtable.is_null() {
        return false;
    }
    let cur_exec = unsafe { *queue_vtable.add(D3D12_QUEUE_VTABLE_EXECUTE_CMDLISTS_SLOT) };
    if cur_exec != detour_queue_execute_command_lists as *const () as usize {
        if let Some(prev) = unsafe {
            patch_vtable_slot(
                queue_vtable,
                D3D12_QUEUE_VTABLE_EXECUTE_CMDLISTS_SLOT,
                detour_queue_execute_command_lists as *const () as usize,
            )
        } {
            ORIG_D3D12_EXECUTE_COMMAND_LISTS.store(prev, Ordering::Release);
            HOOKED_D3D12_QUEUE_VTABLE.store(queue_vtable as usize, Ordering::Release);
        } else {
            return false;
        }
    }
    HOOKED_D3D12_DIRECT_QUEUE_PTR.store(queue.as_raw() as usize, Ordering::Release);
    ORIG_D3D12_EXECUTE_COMMAND_LISTS.load(Ordering::Acquire) != 0
}

fn restore_d3d12_queue_vtable() {
    HOOKED_D3D12_DIRECT_QUEUE_PTR.store(0, Ordering::Release);
    let queue_vtable = HOOKED_D3D12_QUEUE_VTABLE.swap(0, Ordering::AcqRel) as *mut usize;
    if !queue_vtable.is_null() {
        let orig_exec = ORIG_D3D12_EXECUTE_COMMAND_LISTS.swap(0, Ordering::AcqRel);
        if orig_exec != 0 {
            let _ = unsafe {
                patch_vtable_slot(
                    queue_vtable,
                    D3D12_QUEUE_VTABLE_EXECUTE_CMDLISTS_SLOT,
                    orig_exec,
                )
            };
        }
    }
}

/// D3D12 Submission-Thread `ID3D12CommandQueue::ExecuteCommandLists` detour:
/// on the first UE5 direct-queue submission of each cutover frame (`DIRECT_3D_BEFORE_SLATE_NEEDED`),
/// renders our Rust Vulkan 3D scene directly into the current DXGI swapchain backbuffer (leaving it
/// in `D3D12_RESOURCE_STATE_PRESENT` / `COMMON`) BEFORE forwarding UE5's unmodified Slate + `FCanvas`
/// command lists on the exact same queue in strict GPU FIFO order.
unsafe extern "system" fn detour_queue_execute_command_lists(
    queue: *mut c_void,
    num_command_lists: u32,
    pp_command_lists: *const *mut c_void,
) {
    let orig_addr = ORIG_D3D12_EXECUTE_COMMAND_LISTS.load(Ordering::Acquire);
    let orig: D3d12ExecuteCommandListsFn = unsafe { std::mem::transmute(orig_addr) };

    if queue as usize != HOOKED_D3D12_DIRECT_QUEUE_PTR.load(Ordering::Acquire)
        || !DIRECT_3D_BEFORE_SLATE_NEEDED.load(Ordering::Acquire)
        || InternalQueueSubmitGuard::is_active()
        || !CUTOVER_OPTED_IN.load(Ordering::Acquire)
    {
        unsafe { orig(queue, num_command_lists, pp_command_lists) };
        return;
    }

    // Claim the single 3D-before-Slate render slot for this frame atomically; every subsequent
    // UE5 `ExecuteCommandLists` in the same frame passes straight through untouched.
    if DIRECT_3D_BEFORE_SLATE_NEEDED
        .compare_exchange(true, false, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
    {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if let Ok(mut guard) = INTEROP_STATE.lock() {
                if let Some(rt) = guard.as_mut() {
                    let desired = CUTOVER_DESIRED.load(Ordering::Acquire)
                        && SNAPSHOT_AVAILABLE.load(Ordering::Acquire);
                    if !desired {
                        if let Some(bound) = rt.bound.as_mut() {
                            bound.direct_state.disarm();
                        }
                        SUPPRESS_BACKBUFFER_CLEAR.store(false, Ordering::Release);
                        BACKBUFFER_CLEARED_FOR_SLATE.store(false, Ordering::Release);
                        return;
                    }
                    let should_render = rt.bound.as_mut().is_some_and(|bound| {
                        bound.exports.as_ref().is_some_and(|ex| {
                            ex.slate_policy.path == SlateCapturePath::DirectBackbufferBeforeSlate
                        }) && bound.direct_state.on_direct_queue_submit()
                            == DirectQueueSubmitAction::Render3dBeforeSlate
                    });
                    if should_render {
                        let bb_idx = rt
                            .bound
                            .as_ref()
                            .map(|b| unsafe { b.swapchain.GetCurrentBackBufferIndex() })
                            .unwrap_or(0);
                        match render_vulkan_3d_into_current_backbuffer(rt, bb_idx) {
                            Ok(()) => {
                                DIRECT_3D_BEFORE_SLATE_HITS.fetch_add(1, Ordering::Relaxed);
                            }
                            Err(err) => {
                                eprintln!(
                                    "asa-client-prof 2E: 3D-before-Slate direct render failed -> StockUe: {err}"
                                );
                                rt.last_error = Some(err);
                                if let Some(bound) = rt.bound.as_mut() {
                                    bound.direct_state.disarm();
                                    unsafe {
                                        let _ = ark_interop_set_mode(
                                            bound.interop.0,
                                            CutoverMode::StockUe as u32,
                                        );
                                    }
                                }
                                SUPPRESS_BACKBUFFER_CLEAR.store(false, Ordering::Release);
                                BACKBUFFER_CLEARED_FOR_SLATE.store(false, Ordering::Release);
                            }
                        }
                    }
                }
            }
        }));
    }

    unsafe { orig(queue, num_command_lists, pp_command_lists) };
}

/// Renders one pure-3D Vulkan frame (`slate_blend_mode = 1` over our once-cleared `[0,0,0,0]`
/// shared Slate texture) directly into `SwapChain->GetBuffer(bb_idx)` and leaves the backbuffer
/// in `D3D12_RESOURCE_STATE_PRESENT` (`COMMON`) ready for UE5's unmodified Slate + `FCanvas` pass.
fn render_vulkan_3d_into_current_backbuffer(
    rt: &mut CutoverRuntime,
    bb_idx: u32,
) -> Result<(), String> {
    let Some(bound) = rt.bound.as_mut() else {
        return Err("bound D3D12 missing".into());
    };
    let Some(exports) = bound.exports.as_mut() else {
        return Err("live D3D12 exports missing".into());
    };
    let Some(bb_export) = exports.backbuffers.get(bb_idx as usize) else {
        return Err(format!("backbuffer export slot {bb_idx} out of range"));
    };
    let bb_res: ID3D12Resource = unsafe { bound.swapchain.GetBuffer(bb_idx) }
        .map_err(|e| format!("SwapChain::GetBuffer({bb_idx}) failed: {e}"))?;

    bound.fence_seq += 1;
    let d3d_to_vk = bound.fence_seq;
    bound.fence_seq += 1;
    let vk_to_d3d = bound.fence_seq;

    let _submit_guard = InternalQueueSubmitGuard::enter();

    // 1. Signal shared timeline fence on UE5's Direct queue so Vulkan starts strictly after
    //    prior D3D12 work targeting this backbuffer slot.
    exports
        .shared_fence
        .signal_on_queue(&bound.queue, d3d_to_vk)
        .map_err(|e| format!("shared_fence.signal_on_queue(Direct3D): {e}"))?;

    // 2. Sync live ABI-3 cutover audit pod periodically before Vulkan render.
    if !bound.logged_once || rt.win_frames % 30 == 0 {
        let sync_pod = build_live_cutover_audit_pod(
            Some(exports.slate_policy.path),
            exports.slate_policy.slate_format.as_dxgi(),
            active_slate_audit_hits(),
            u32::from(rt.last_error.is_some()),
            None,
        );
        let _ = rt.host.set_cutover_audit(&sync_pod);
    }

    // 3. Render 5-pass HDR Vulkan 3D scene + volumetric clouds + Pass 6 ACES (`blend_mode = 1` over
    //    blank `[0,0,0,0]` Slate texture -> 100% pure 3D `scene_col`) into SharedTarget[bb_idx].
    let render_rc =
        rt.host
            .render_interop_frame(bb_idx, d3d_to_vk, vk_to_d3d, &mut rt.last_telemetry);
    if render_rc != 0 {
        return Err(format!("ark_host_render_interop_frame rc={render_rc}"));
    }

    let cull_ms = rt.last_telemetry.avx2_cull_and_bvh_us / 1000.0;
    rt.win_frames += 1;
    rt.win_gpu_ms_sum += rt.last_telemetry.gpu_render_ms;
    note_pass_gpu_ms(&rt.host, &mut rt.last_pass_gpu_ms, &mut rt.win_pass_gpu_ms_sum);
    rt.win_cull_ms_sum += cull_ms;
    rt.win_submit_ms_sum += rt.last_telemetry.total_frame_ms;
    if cull_ms > rt.win_max_cull_ms {
        rt.win_max_cull_ms = cull_ms;
    }

    // 4. D3D12 GPU-wait on `vk_to_d3d` and (if `!direct_swapchain_share`) copy SharedTarget[bb_idx]
    //    into the real swapchain backbuffer, leaving `bb_res` in `PRESENT` (`COMMON`) state so
    //    UE5's subsequent Slate command lists transition `PRESENT -> RENDER_TARGET -> PRESENT` cleanly!
    bound
        .copier
        .wait_and_copy_composite_to_backbuffer(
            &bound.queue,
            &bb_export.resource,
            &bb_res,
            &exports.shared_fence,
            vk_to_d3d,
            bb_export.export.direct_swapchain_share,
        )
        .map_err(|e| format!("wait_and_copy_composite_to_backbuffer(Direct3D): {e}"))?;

    Ok(())
}

/// Suppresses ONLY UE5 `ClearRenderTargetView` calls targeting a tracked swapchain backbuffer RTV
/// while `SUPPRESS_BACKBUFFER_CLEAR` is armed (`DirectBackbufferBeforeSlate`) so UE5 cannot wipe
/// our Vulkan 3D scene before drawing Slate on top, or redirects backbuffer clears onto our
/// dedicated `R8G8B8A8_UNORM` Slate RT when the legacy `SLATE_REDIRECT_ARMED` path is active.
unsafe extern "system" fn detour_cmdlist_clear_rtv(
    cmd_list: *mut c_void,
    rtv_handle: usize,
    color_rgba: *const f32,
    num_rects: u32,
    p_rects: *const c_void,
) {
    let orig_addr = ORIG_D3D12_CLEAR_RTV.load(Ordering::Acquire);
    let orig: D3d12ClearRtvFn = unsafe { std::mem::transmute(orig_addr) };

    let is_internal_cmd = cmd_list as usize == INTERNAL_SLATE_CMDLIST_PTR.load(Ordering::Acquire);
    if should_suppress_backbuffer_clear(
        SUPPRESS_BACKBUFFER_CLEAR.load(Ordering::Acquire),
        InternalQueueSubmitGuard::is_active(),
        is_internal_cmd,
        rtv_handle,
        |h| contains_tracked_slot(&TRACKED_BB_RTVS, h),
    ) {
        BACKBUFFER_CLEAR_SUPPRESSED_HITS.fetch_add(1, Ordering::Relaxed);
        return;
    }

    if SLATE_REDIRECT_ARMED.load(Ordering::Acquire)
        && !InternalQueueSubmitGuard::is_active()
        && !is_internal_cmd
        && contains_tracked_slot(&TRACKED_BB_RTVS, rtv_handle)
    {
        let slate_rtv = SLATE_REDIRECT_RTV_HANDLE.load(Ordering::Acquire);
        if slate_rtv != 0 {
            SLATE_CLEAR_REDIRECT_HITS.fetch_add(1, Ordering::Relaxed);
            unsafe { orig(cmd_list, slate_rtv, color_rgba, num_rects, p_rects) };
            return;
        }
    }
    unsafe { orig(cmd_list, rtv_handle, color_rgba, num_rects, p_rects) };
}

/// Populates `TRACKED_BB_RESOURCES` from `IDXGISwapChain3::GetBuffer(0..N)` and seeds
/// `TRACKED_BB_RTVS` from UE5's live `FD3D12Viewport::BackBuffers[0..N]` -> `FD3D12Texture` ->
/// `FD3D12RenderTargetView::OfflineCpuHandle` (`+0x38`) so redirect works immediately even when
/// UE5 created its initial backbuffer RTVs before `PresentChecked` bound!
fn seed_backbuffer_rtv_registry(
    viewport_addr: u64,
    swapchain: &IDXGISwapChain3,
    buffer_count: u32,
) -> usize {
    for slot in &TRACKED_BB_RESOURCES {
        slot.store(0, Ordering::Release);
    }
    for slot in &TRACKED_BB_RTVS {
        slot.store(0, Ordering::Release);
    }

    let count = (buffer_count as usize).min(MAX_TRACKED_BACKBUFFERS);
    for idx in 0..count {
        if let Ok(bb) = unsafe { swapchain.GetBuffer::<ID3D12Resource>(idx as u32) } {
            let _ = register_tracked_slot(&TRACKED_BB_RESOURCES, bb.as_raw() as usize);
        }
    }

    if viewport_addr >= 0x1_0000 {
        let reader = RawProcessMemory;
        let mut num_bb_bytes = [0u8; 4];
        let num_bb = if reader.read_bytes(
            viewport_addr + VIEWPORT_NUM_BACKBUFFERS_OFF,
            &mut num_bb_bytes,
        ) {
            u32::from_le_bytes(num_bb_bytes)
        } else {
            buffer_count
        }
        .min(MAX_TRACKED_BACKBUFFERS as u32) as usize;
        let secondary = reader
            .read_u64(viewport_addr + VIEWPORT_BACKBUFFERS_SECONDARY_OFF)
            .unwrap_or(0);
        let bb_array_base = if secondary >= 0x1_0000 {
            secondary
        } else {
            viewport_addr + VIEWPORT_BACKBUFFERS_INLINE_OFF
        };
        for i in 0..num_bb {
            let entry_addr = bb_array_base + (i as u64) * VIEWPORT_BACKBUFFER_ENTRY_STRIDE;
            let Some(tex_ptr) = reader.read_u64(entry_addr).filter(|&p| p >= 0x1_0000) else {
                continue;
            };
            let rtv_secondary = reader
                .read_u64(tex_ptr + TEXTURE_RTVS_SECONDARY_OFF)
                .unwrap_or(0);
            let rtv_array_base = if rtv_secondary >= 0x1_0000 {
                rtv_secondary
            } else {
                tex_ptr + TEXTURE_RTVS_INLINE_OFF
            };
            let Some(rtv_ptr) = reader.read_u64(rtv_array_base).filter(|&p| p >= 0x1_0000) else {
                continue;
            };
            if let Some(cpu_handle) = reader
                .read_u64(rtv_ptr + RTV_OFFLINE_CPU_HANDLE_OFF)
                .filter(|&h| h >= 0x1_0000)
            {
                let _ = register_tracked_slot(&TRACKED_BB_RTVS, cpu_handle as usize);
            }
        }
    }
    tracked_rtv_count()
}

unsafe extern "system" fn detour_draw_windows_private(this: *mut c_void, draw_buf: *mut c_void) {
    SLATE_DRAW_COUNT.fetch_add(1, Ordering::Relaxed);
    let orig = ORIG_DRAW_WINDOWS_PRIVATE.load(Ordering::Acquire);
    if orig != 0 {
        let f: DrawWindowsPrivateFn = unsafe { std::mem::transmute(orig) };
        unsafe { f(this, draw_buf) };
    }
}

unsafe extern "system" fn detour_present_checked(viewport: *mut c_void, sync_interval: i32) -> i32 {
    if CUTOVER_OPTED_IN.load(Ordering::Acquire) && !viewport.is_null() {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            try_bind_viewport(viewport as u64);
        }));
    }
    let orig = ORIG_PRESENT_CHECKED.load(Ordering::Acquire);
    if orig != 0 {
        let f: PresentCheckedFn = unsafe { std::mem::transmute(orig) };
        unsafe { f(viewport, sync_interval) }
    } else {
        0
    }
}

fn try_bind_viewport(viewport_addr: u64) {
    let reader = RawProcessMemory;
    let Some(sc_ptr) = reader
        .read_u64(viewport_addr + VIEWPORT_SWAPCHAIN1_OFF)
        .filter(|&p| p >= 0x1_0000)
    else {
        return;
    };
    if HOOKED_SWAPCHAIN_PTR.load(Ordering::Acquire) == sc_ptr as usize {
        return;
    }
    let Some(adapter_ptr) = reader
        .read_u64(viewport_addr + VIEWPORT_ADAPTER_OFF)
        .filter(|&p| p >= 0x1_0000)
    else {
        return;
    };
    let Some(dev0_ptr) = reader
        .read_u64(adapter_ptr + ADAPTER_DEVICE0_OFF)
        .filter(|&p| p >= 0x1_0000)
    else {
        return;
    };
    let Some(queue_ptr) = reader
        .read_u64(dev0_ptr + DEVICE_DIRECT_QUEUE_OFF)
        .filter(|&p| p >= 0x1_0000)
    else {
        return;
    };

    let Ok(mut guard) = INTEROP_STATE.try_lock() else {
        return;
    };
    let Some(rt) = guard.as_mut() else {
        return;
    };
    if rt.bound.is_some() && HOOKED_SWAPCHAIN_PTR.load(Ordering::Acquire) == sc_ptr as usize {
        return;
    }

    match bind_d3d12_from_raw(
        viewport_addr,
        sc_ptr as *mut c_void,
        queue_ptr as *mut c_void,
        &rt.host,
        rt.direct_backbuffer_enabled,
        rt.slate_rgba8_redirect_enabled,
    ) {
        Ok(bound) => {
            // Hook IDXGISwapChain3 vtable slot 8 (Present) & slot 13 (ResizeBuffers).
            let vtable = unsafe { *(sc_ptr as *const *mut usize) };
            let cur_present = unsafe { *vtable.add(DXGI_VTABLE_PRESENT_SLOT) };
            let cur_resize = unsafe { *vtable.add(DXGI_VTABLE_RESIZE_BUFFERS_SLOT) };
            if cur_present != detour_dxgi_present as *const () as usize {
                if let Some(prev_p) = unsafe {
                    patch_vtable_slot(
                        vtable,
                        DXGI_VTABLE_PRESENT_SLOT,
                        detour_dxgi_present as *const () as usize,
                    )
                } {
                    ORIG_DXGI_PRESENT.store(prev_p, Ordering::Release);
                }
            }
            if cur_resize != detour_dxgi_resize_buffers as *const () as usize {
                if let Some(prev_r) = unsafe {
                    patch_vtable_slot(
                        vtable,
                        DXGI_VTABLE_RESIZE_BUFFERS_SLOT,
                        detour_dxgi_resize_buffers as *const () as usize,
                    )
                } {
                    ORIG_DXGI_RESIZE_BUFFERS.store(prev_r, Ordering::Release);
                }
            }
            HOOKED_SWAPCHAIN_VTABLE.store(vtable as usize, Ordering::Release);
            HOOKED_SWAPCHAIN_PTR.store(sc_ptr as usize, Ordering::Release);
            ACTIVE_INTEROP_PTR.store(bound.interop.0 as usize, Ordering::Release);
            eprintln!(
                "asa-client-prof 2E: bound live D3D12 SwapChain={sc_ptr:#x} Queue={queue_ptr:#x} D3D={} VK={} queue_hook={} rgba8_hooks={}",
                bound.d3d_luid, bound.vk_luid, bound.d3d12_queue_hook_ready, bound.d3d12_redirect_hooks_ready
            );
            rt.bound = Some(bound);
            rt.last_error = None;
        }
        Err(err) => {
            eprintln!("asa-client-prof 2E: bind_d3d12_from_raw failed (fail-closed StockUe): {err}");
            rt.last_error = Some(err);
            // Prevent spamming bind retries every frame on a broken device.
            HOOKED_SWAPCHAIN_PTR.store(sc_ptr as usize, Ordering::Release);
        }
    }
}

fn bind_d3d12_from_raw(
    viewport_addr: u64,
    sc_raw: *mut c_void,
    queue_raw: *mut c_void,
    host: &Arc<RendererHost>,
    direct_backbuffer_enabled: bool,
    slate_rgba8_redirect_enabled: bool,
) -> Result<BoundD3d12, String> {
    // Borrow COM interfaces without stealing UE5's reference (`ManuallyDrop` + `cast` does AddRef).
    let swapchain: IDXGISwapChain3 = unsafe {
        let borrowed = core::mem::ManuallyDrop::new(IUnknown::from_raw(sc_raw));
        borrowed
            .cast::<IDXGISwapChain3>()
            .map_err(|e| format!("QI IDXGISwapChain3 failed: {e}"))?
    };
    let queue: ID3D12CommandQueue = unsafe {
        let borrowed = core::mem::ManuallyDrop::new(IUnknown::from_raw(queue_raw));
        borrowed
            .cast::<ID3D12CommandQueue>()
            .map_err(|e| format!("QI ID3D12CommandQueue failed: {e}"))?
    };
    let mut device_opt: Option<ID3D12Device> = None;
    unsafe { queue.GetDevice(&mut device_opt) }
        .map_err(|e| format!("ID3D12CommandQueue::GetDevice failed: {e}"))?;
    let device = device_opt.ok_or_else(|| "GetDevice returned null ID3D12Device".to_owned())?;

    let d3d_luid =
        query_d3d12_adapter_luid(&device).map_err(|e| format!("query D3D12 LUID failed: {e}"))?;
    let vk_luid = {
        let raw_vk_luid = host.query_vk_luid()?;
        AdapterLuid::from_u64(raw_vk_luid)
    };

    let sc_desc = unsafe { swapchain.GetDesc1() }
        .map_err(|e| format!("IDXGISwapChain3::GetDesc1 failed: {e}"))?;
    let mut cfg = ArkInteropConfigC::new(
        ENGINE_FLAVOR_ASA_UE58,
        sc_desc.Width,
        sc_desc.Height,
        sc_desc.BufferCount,
        sc_desc.Format.0 as u32,
    );
    cfg.d3d_adapter_luid = d3d_luid.to_u64();
    cfg.vk_adapter_luid = vk_luid.to_u64();

    let mut raw_interop: *mut ArkInteropHandle = null_mut();
    let rc = unsafe { ark_interop_create(&cfg, &mut raw_interop) };
    if rc != ARK_INTEROP_OK || raw_interop.is_null() {
        return Err(format!(
            "ark_interop_create failed rc={rc} (D3D={d3d_luid}, VK={vk_luid})"
        ));
    }
    let interop = OwnedInteropHandle(raw_interop);

    let luid_rc = unsafe { ark_interop_verify_luid(interop.0, d3d_luid.to_u64(), vk_luid.to_u64()) };
    if luid_rc != ARK_INTEROP_OK {
        return Err(format!(
            "strict adapter LUID mismatch: D3D={d3d_luid} vs VK={vk_luid}"
        ));
    }

    let copier =
        D3d12PresentCopier::new(&device).map_err(|e| format!("D3d12PresentCopier::new: {e}"))?;
    let d3d12_redirect_hooks_ready = (direct_backbuffer_enabled || slate_rgba8_redirect_enabled)
        && install_d3d12_redirect_vtables(&device);
    let d3d12_queue_hook_ready =
        direct_backbuffer_enabled && install_d3d12_queue_vtable(&queue);

    Ok(BoundD3d12 {
        viewport_addr,
        swapchain,
        device,
        queue,
        d3d_luid,
        vk_luid,
        copier,
        interop,
        exports: None,
        direct_state: DirectBackbufferFrameState::default(),
        slate_lifecycle: SlateRtLifecycle::default(),
        d3d12_queue_hook_ready,
        d3d12_redirect_hooks_ready,
        fence_seq: 0,
        logged_once: false,
    })
}

fn build_and_configure_exports(
    bound: &mut BoundD3d12,
    host: &Arc<RendererHost>,
    env_slate_blend_mode: Option<u32>,
    direct_backbuffer_enabled: bool,
    slate_rgba8_redirect_enabled: bool,
    epoch: u64,
) -> Result<(), String> {
    // Disarm direct 3D-before-Slate & Slate redirect and drain/release any previous epoch cleanly.
    DIRECT_3D_BEFORE_SLATE_NEEDED.store(false, Ordering::Release);
    SUPPRESS_BACKBUFFER_CLEAR.store(false, Ordering::Release);
    SLATE_REDIRECT_ARMED.store(false, Ordering::Release);
    SLATE_REDIRECT_RTV_HANDLE.store(0, Ordering::Release);
    bound.direct_state.disarm();
    {
        let _submit_guard = InternalQueueSubmitGuard::enter();
        if let Some(ex) = bound.exports.as_mut() {
            if let Some(slate_rt) = ex.dedicated_slate_rt.as_mut() {
                let _ = slate_rt.drain(&bound.queue);
            }
        }
        let _ = bound.copier.drain(&bound.queue);
    }
    bound.exports = None;
    host.teardown_interop();

    let sc_desc = unsafe { bound.swapchain.GetDesc1() }
        .map_err(|e| format!("GetDesc1 failed during export: {e}"))?;
    let format = InteropFormat::from_dxgi(sc_desc.Format.0 as u32)
        .ok_or_else(|| format!("unsupported swapchain DXGI_FORMAT {}", sc_desc.Format.0))?;

    let seeded_rtvs = if (direct_backbuffer_enabled || slate_rgba8_redirect_enabled)
        && bound.d3d12_redirect_hooks_ready
    {
        seed_backbuffer_rtv_registry(bound.viewport_addr, &bound.swapchain, sc_desc.BufferCount)
    } else {
        clear_tracked_backbuffer_tables();
        0
    };

    let direct_hooks_ready = bound.d3d12_queue_hook_ready
        && bound.d3d12_redirect_hooks_ready
        && ORIG_D3D12_CLEAR_RTV.load(Ordering::Acquire) != 0;
    let redirect_hooks_ready = bound.d3d12_redirect_hooks_ready && seeded_rtvs > 0;
    let mut slate_policy = select_slate_capture_policy(
        format,
        direct_backbuffer_enabled,
        direct_hooks_ready,
        slate_rgba8_redirect_enabled,
        redirect_hooks_ready,
        env_slate_blend_mode,
        bound.slate_lifecycle.failed_closed,
    );

    let make_slate_desc = |pol: &SlateRedirectPolicy| D3d12SlateSurfaceDesc {
        width: sc_desc.Width,
        height: sc_desc.Height,
        format: pol.slate_format,
        clear_rgba_bits: [
            pol.clear_rgba[0].to_bits(),
            pol.clear_rgba[1].to_bits(),
            pol.clear_rgba[2].to_bits(),
            pol.clear_rgba[3].to_bits(),
        ],
    };

    let (slate, dedicated_slate_rt) =
        if slate_policy.path == SlateCapturePath::DirectBackbufferBeforeSlate {
            // Allocate a matching R8G8B8A8_UNORM shared Slate texture and clear it ONCE to
            // [0, 0, 0, 0] in COMMON state so Vulkan's `fs_post_composite` (`blend_mode = 1`)
            // writes 100% pure 3D `scene_col` with zero per-frame Slate copy/clear overhead!
            let slate_desc = make_slate_desc(&slate_policy);
            let slate_tex = create_shared_slate_overlay(
                &bound.device,
                &slate_desc,
                epoch,
                0,
                Some(bound.d3d_luid),
            )
            .map_err(|e| format!("create_shared_slate_overlay(Direct3D blank): {e}"))?;
            {
                let _submit_guard = InternalQueueSubmitGuard::enter();
                bound
                    .copier
                    .clear_backbuffer_transparent(&bound.queue, &slate_tex.resource, 0, 0.0)
                    .map_err(|e| format!("one-time blank Slate clear failed: {e}"))?;
            }
            (slate_tex, None)
        } else if slate_policy.path == SlateCapturePath::DedicatedRgba8Redirect {
            let slate_desc = make_slate_desc(&slate_policy);
            let slate_tex = create_shared_slate_overlay(
                &bound.device,
                &slate_desc,
                epoch,
                0,
                Some(bound.d3d_luid),
            )
            .map_err(|e| format!("create_shared_slate_overlay(RGBA8): {e}"))?;
            match DedicatedSlateRt::new(&bound.device, &slate_tex.resource) {
                Ok(rt_rec) => (slate_tex, Some(rt_rec)),
                Err(err) => {
                    eprintln!(
                        "asa-client-prof 2E: DedicatedSlateRt::new failed -> BackbufferCopyFallback: {err}"
                    );
                    slate_policy = select_slate_redirect_policy(
                        format,
                        false,
                        false,
                        env_slate_blend_mode,
                        true,
                    );
                    let fb_desc = make_slate_desc(&slate_policy);
                    let fb_tex = create_shared_slate_overlay(
                        &bound.device,
                        &fb_desc,
                        epoch,
                        0,
                        Some(bound.d3d_luid),
                    )
                    .map_err(|e| format!("create_shared_slate_overlay(fallback): {e}"))?;
                    (fb_tex, None)
                }
            }
        } else {
            let slate_desc = make_slate_desc(&slate_policy);
            let slate_tex = create_shared_slate_overlay(
                &bound.device,
                &slate_desc,
                epoch,
                0,
                Some(bound.d3d_luid),
            )
            .map_err(|e| format!("create_shared_slate_overlay: {e}"))?;
            (slate_tex, None)
        };

    let backbuffers = export_swapchain_backbuffers(
        &bound.device,
        &bound.swapchain,
        epoch,
        bound.d3d_luid,
    )
    .map_err(|e| format!("export_swapchain_backbuffers: {e}"))?;

    let shared_fence =
        create_shared_timeline_fence(&bound.device, 0, Some(bound.d3d_luid))
            .map_err(|e| format!("create_shared_timeline_fence: {e}"))?;
    bound.fence_seq = 0;

    let mut bb_handles = [0u64; 4];
    for (i, bb) in backbuffers.iter().enumerate().take(4) {
        bb_handles[i] = bb.export.handle.as_raw_u64();
    }
    let direct_share = backbuffers
        .first()
        .is_some_and(|b| b.export.direct_swapchain_share);

    let host_desc = ArkHostInteropDescC {
        magic: INTEROP_ABI_MAGIC,
        abi_version: INTEROP_ABI_VERSION,
        d3d_adapter_luid: bound.d3d_luid.to_u64(),
        resize_epoch: epoch,
        width: sc_desc.Width,
        height: sc_desc.Height,
        backbuffer_count: backbuffers.len() as u32,
        backbuffer_dxgi_format: format.as_dxgi(),
        slate_handle: slate.export.handle.as_raw_u64(),
        slate_dxgi_format: slate_policy.slate_format.as_dxgi(),
        slate_blend_mode: slate_policy.blend_mode,
        timeline_fence_handle: shared_fence.export.handle.as_raw_u64(),
        timeline_initial_value: 0,
        backbuffer_handles: bb_handles,
    };

    let rc = host.configure_interop(&host_desc);
    if rc != 0 {
        return Err(format!("ark_host_configure_interop returned {rc}"));
    }

    let handoff = slate.export.as_slate_handoff();
    let hrc = unsafe { ark_interop_set_slate_handoff(bound.interop.0, &handoff) };
    if hrc != ARK_INTEROP_OK {
        return Err(format!("ark_interop_set_slate_handoff returned {hrc}"));
    }

    if let Some(ref rt_rec) = dedicated_slate_rt {
        SLATE_REDIRECT_RTV_HANDLE.store(rt_rec.rtv_handle.ptr, Ordering::Release);
    } else {
        SLATE_REDIRECT_RTV_HANDLE.store(0, Ordering::Release);
    }
    bound.direct_state.on_configured(epoch);
    bound.slate_lifecycle.on_configured(epoch, slate_policy.path);

    bound.exports = Some(LiveD3d12Exports {
        epoch,
        width: sc_desc.Width,
        height: sc_desc.Height,
        format,
        slate_policy,
        direct_swapchain_share: direct_share,
        slate,
        dedicated_slate_rt,
        backbuffers,
        shared_fence,
    });
    push_cutover_audit_from_bound(host, bound, None, None);
    eprintln!(
        "asa-client-prof 2E: configured epoch={epoch} {}x{} bufs={} bb_fmt={} slate_fmt={} ({}b alpha) path={:?} seeded_rtvs={seeded_rtvs} direct_share={} blend_mode={}",
        sc_desc.Width,
        sc_desc.Height,
        sc_desc.BufferCount,
        format.as_dxgi(),
        slate_policy.slate_format.as_dxgi(),
        slate_policy.alpha_bits,
        slate_policy.path,
        direct_share,
        slate_policy.blend_mode
    );
    Ok(())
}

unsafe extern "system" fn detour_dxgi_present(
    swapchain_raw: *mut c_void,
    sync_interval: u32,
    flags: u32,
) -> i32 {
    let orig_addr = ORIG_DXGI_PRESENT.load(Ordering::Acquire);
    let orig: DxgiPresentFn = unsafe { std::mem::transmute(orig_addr) };

    if (flags & DXGI_PRESENT_TEST) != 0 || !CUTOVER_OPTED_IN.load(Ordering::Acquire) {
        return unsafe { orig(swapchain_raw, sync_interval, flags) };
    }

    let mut clear_next_bb = false;
    let mut interop_handle: *mut ArkInteropHandle = null_mut();

    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let Ok(mut guard) = INTEROP_STATE.lock() else {
            return;
        };
        let Some(rt) = guard.as_mut() else {
            return;
        };
        let Some(bound) = rt.bound.as_mut() else {
            return;
        };
        interop_handle = bound.interop.0;

        let desired = CUTOVER_DESIRED.load(Ordering::Acquire)
            && SNAPSHOT_AVAILABLE.load(Ordering::Acquire);

        if !desired {
            DIRECT_3D_BEFORE_SLATE_NEEDED.store(false, Ordering::Release);
            SUPPRESS_BACKBUFFER_CLEAR.store(false, Ordering::Release);
            SLATE_REDIRECT_ARMED.store(false, Ordering::Release);
            bound.direct_state.disarm();
            if unsafe { ark_interop_get_mode(bound.interop.0) } != CutoverMode::StockUe as u32 {
                unsafe {
                    let _ = ark_interop_set_mode(bound.interop.0, CutoverMode::StockUe as u32);
                }
            }
            BACKBUFFER_CLEARED_FOR_SLATE.store(false, Ordering::Release);
            let mut dec = ArkPresentDecisionC::default();
            let bb_idx = unsafe { bound.swapchain.GetCurrentBackBufferIndex() };
            unsafe {
                let _ = ark_interop_begin_present(bound.interop.0, bb_idx, &mut dec);
            }
            return;
        }

        // Desired = FullCutoverWithSlate + live snapshot is ready!
        let mut stats = ArkInteropStatsC::default();
        if unsafe { ark_interop_get_stats(bound.interop.0, &mut stats) } != ARK_INTEROP_OK {
            return;
        }

        // One-time (or post-resize / post-fail-closed-fallback) export + Vulkan import setup.
        let need_export = match bound.exports.as_ref() {
            None => true,
            Some(ex) => {
                ex.epoch != stats.resize_epoch
                    || (bound.slate_lifecycle.failed_closed
                        && ex.slate_policy.path == SlateCapturePath::DedicatedRgba8Redirect)
            }
        };
        if need_export {
            match build_and_configure_exports(
                bound,
                &rt.host,
                rt.env_slate_blend_mode,
                rt.direct_backbuffer_enabled,
                rt.slate_rgba8_redirect_enabled,
                stats.resize_epoch,
            ) {
                Ok(()) => {
                    let rc = unsafe {
                        ark_interop_set_mode(
                            bound.interop.0,
                            CutoverMode::FullCutoverWithSlate as u32,
                        )
                    };
                    if rc != ARK_INTEROP_OK {
                        rt.last_error = Some(format!("ark_interop_set_mode failed: {rc}"));
                        return;
                    }
                    // Warmup frame: let this frame present as StockUe, then arm the NEXT frame
                    // right after Present (DirectBackbufferBeforeSlate arms ExecuteCommandLists +
                    // backbuffer-clear suppression; legacy paths clear their Slate target).
                    DIRECT_3D_BEFORE_SLATE_NEEDED.store(false, Ordering::Release);
                    SUPPRESS_BACKBUFFER_CLEAR.store(false, Ordering::Release);
                    SLATE_REDIRECT_ARMED.store(false, Ordering::Release);
                    BACKBUFFER_CLEARED_FOR_SLATE.store(false, Ordering::Release);
                    clear_next_bb = true;
                    return;
                }
                Err(err) => {
                    eprintln!("asa-client-prof 2E: export/import failed -> StockUe: {err}");
                    rt.last_error = Some(err);
                    unsafe {
                        let _ = ark_interop_complete_present(
                            bound.interop.0,
                            ARK_PRESENT_OUTCOME_IMPORT_FAILED,
                        );
                    }
                    DIRECT_3D_BEFORE_SLATE_NEEDED.store(false, Ordering::Release);
                    SUPPRESS_BACKBUFFER_CLEAR.store(false, Ordering::Release);
                    SLATE_REDIRECT_ARMED.store(false, Ordering::Release);
                    BACKBUFFER_CLEARED_FOR_SLATE.store(false, Ordering::Release);
                    return;
                }
            }
        }

        if unsafe { ark_interop_get_mode(bound.interop.0) }
            != CutoverMode::FullCutoverWithSlate as u32
        {
            // Mode was toggled back ON after a previous HotToggle rollback (exports still valid!).
            let rc = unsafe {
                ark_interop_set_mode(bound.interop.0, CutoverMode::FullCutoverWithSlate as u32)
            };
            if rc != ARK_INTEROP_OK {
                return;
            }
            DIRECT_3D_BEFORE_SLATE_NEEDED.store(false, Ordering::Release);
            SUPPRESS_BACKBUFFER_CLEAR.store(false, Ordering::Release);
            SLATE_REDIRECT_ARMED.store(false, Ordering::Release);
            BACKBUFFER_CLEARED_FOR_SLATE.store(false, Ordering::Release);
            bound.direct_state.disarm();
            clear_next_bb = true;
            return;
        }

        // Wait until at least one post-Present arm/clear has occurred before skipping/compositing.
        if !BACKBUFFER_CLEARED_FOR_SLATE.load(Ordering::Acquire) {
            clear_next_bb = true;
            return;
        }

        // Primary 1:1 path: 3D-before-Slate direct backbuffer compositing!
        // Vulkan 3D was already written to `bb_res` before UE5's first `ExecuteCommandLists`
        // and UE5's unmodified Slate + `FCanvas` drew directly on top -> do NOT overwrite!
        let is_direct_bb = bound
            .exports
            .as_ref()
            .is_some_and(|ex| ex.slate_policy.path == SlateCapturePath::DirectBackbufferBeforeSlate);
        if is_direct_bb {
            DIRECT_3D_BEFORE_SLATE_NEEDED.store(false, Ordering::Release);
            let pre_action = bound.direct_state.on_pre_present();
            if pre_action == DirectPrePresentAction::PassThroughStock {
                BACKBUFFER_CLEARED_FOR_SLATE.store(false, Ordering::Release);
                clear_next_bb = true;
                return;
            }

            let bb_idx = unsafe { bound.swapchain.GetCurrentBackBufferIndex() };
            let mut decision = ArkPresentDecisionC::default();
            if unsafe { ark_interop_begin_present(bound.interop.0, bb_idx, &mut decision) }
                != ARK_INTEROP_OK
            {
                return;
            }
            if decision.action != CutoverMode::FullCutoverWithSlate as u32 {
                bound.direct_state.disarm();
                SUPPRESS_BACKBUFFER_CLEAR.store(false, Ordering::Release);
                BACKBUFFER_CLEARED_FOR_SLATE.store(false, Ordering::Release);
                return;
            }

            if pre_action == DirectPrePresentAction::Render3dFallbackBeforePresent {
                // Zero UE5 direct-queue ExecuteCommandLists happened this frame -> render 3D now.
                if let Err(err) = render_vulkan_3d_into_current_backbuffer(rt, bb_idx) {
                    eprintln!(
                        "asa-client-prof 2E: 3D-before-Slate 0-submit fallback render failed -> StockUe: {err}"
                    );
                    rt.last_error = Some(err);
                    if let Some(b) = rt.bound.as_mut() {
                        b.direct_state.disarm();
                        unsafe {
                            let _ = ark_interop_complete_present(
                                b.interop.0,
                                ARK_PRESENT_OUTCOME_HOST_RENDER_ERROR,
                            );
                        }
                    }
                    SUPPRESS_BACKBUFFER_CLEAR.store(false, Ordering::Release);
                    BACKBUFFER_CLEARED_FOR_SLATE.store(false, Ordering::Release);
                    return;
                }
                DIRECT_3D_FALLBACK_PRESENT_HITS.fetch_add(1, Ordering::Relaxed);
            }

            if let Some(b) = rt.bound.as_mut() {
                unsafe {
                    let _ = ark_interop_complete_present(b.interop.0, ARK_PRESENT_OUTCOME_OK);
                }
                if !b.logged_once {
                    b.logged_once = true;
                    if let Some(ex) = b.exports.as_ref() {
                        eprintln!(
                            "asa-client-prof 2E: first DirectBackbufferBeforeSlate frame presented! {}x{} bb_fmt={} direct_3d_hits={} clear_suppressed={} fallback_present={} direct_share={} sync={} flags={:#x} gpu_ms={:.3} cull_ms={:.3}",
                            ex.width,
                            ex.height,
                            ex.format.as_dxgi(),
                            DIRECT_3D_BEFORE_SLATE_HITS.load(Ordering::Relaxed),
                            BACKBUFFER_CLEAR_SUPPRESSED_HITS.load(Ordering::Relaxed),
                            DIRECT_3D_FALLBACK_PRESENT_HITS.load(Ordering::Relaxed),
                            ex.direct_swapchain_share,
                            sync_interval,
                            flags,
                            rt.last_telemetry.gpu_render_ms,
                            rt.last_telemetry.avx2_cull_and_bvh_us / 1000.0
                        );
                    }
                    let _ = rt.host.dump_parity_audit_if_configured();
                }
            }
            clear_next_bb = true;
            return;
        }

        // Legacy opt-out path (`DedicatedRgba8Redirect` / `BackbufferCopyFallback`):
        // Disarm OMSetRenderTargets redirect while finalizing Slate & running Vulkan composite.
        SLATE_REDIRECT_ARMED.store(false, Ordering::Release);
        let redirect_used = SLATE_REDIRECT_USED_THIS_FRAME.swap(false, Ordering::AcqRel);
        let pre_action = bound
            .slate_lifecycle
            .on_pre_present(redirect_used, SLATE_DRAW_COUNT.load(Ordering::Relaxed));

        if pre_action == SlatePrePresentAction::TriggerFailClosedFallback {
            let reason = format!(
                "dedicated RGBA8 Slate redirect saw 0 hits across {} active Slate frames",
                SLATE_REDIRECT_MISS_FALLBACK_THRESHOLD
            );
            eprintln!("asa-client-prof 2E: {reason} -> fail-closed BackbufferCopyFallback");
            push_cutover_audit_from_bound(&rt.host, bound, rt.last_error.as_deref(), Some(&reason));
            let _ = rt.host.dump_parity_audit_if_configured();
            BACKBUFFER_CLEARED_FOR_SLATE.store(false, Ordering::Release);
            return;
        }
        if pre_action == SlatePrePresentAction::NotReady {
            BACKBUFFER_CLEARED_FOR_SLATE.store(false, Ordering::Release);
            clear_next_bb = true;
            return;
        }

        let bb_idx = unsafe { bound.swapchain.GetCurrentBackBufferIndex() };
        let mut decision = ArkPresentDecisionC::default();
        if unsafe { ark_interop_begin_present(bound.interop.0, bb_idx, &mut decision) }
            != ARK_INTEROP_OK
        {
            return;
        }
        if decision.action != CutoverMode::FullCutoverWithSlate as u32 {
            BACKBUFFER_CLEARED_FOR_SLATE.store(false, Ordering::Release);
            return;
        }

        let Some(exports) = bound.exports.as_mut() else {
            return;
        };
        let Some(bb_export) = exports.backbuffers.get(bb_idx as usize) else {
            unsafe {
                let _ = ark_interop_complete_present(
                    bound.interop.0,
                    ARK_PRESENT_OUTCOME_IMPORT_FAILED,
                );
            }
            return;
        };

        let bb_res: Result<ID3D12Resource, _> = unsafe { bound.swapchain.GetBuffer(bb_idx) };
        let Ok(bb_res) = bb_res else {
            unsafe {
                let _ = ark_interop_complete_present(
                    bound.interop.0,
                    ARK_PRESENT_OUTCOME_DEVICE_REMOVED,
                );
            }
            return;
        };

        bound.fence_seq += 1;
        let d3d_to_vk = bound.fence_seq;
        bound.fence_seq += 1;
        let vk_to_d3d = bound.fence_seq;

        // 1. Hand off Slate surface to Vulkan and signal timeline fence `d3d_to_vk`:
        //    - DedicatedRgba8Redirect: UE5 Slate drew directly into our shared R8G8B8A8_UNORM RT ->
        //      transition RENDER_TARGET -> COMMON & signal (ZERO CopyResource, full 8-bit alpha!).
        //    - BackbufferCopyFallback: copy UE5's Slate-drawn backbuffer into SharedSlateOverlay & signal.
        let slate_handoff_res: Result<(), String> = {
            let _submit_guard = InternalQueueSubmitGuard::enter();
            if pre_action == SlatePrePresentAction::FinalizeDedicatedRgba8 {
                if let Some(slate_rt) = exports.dedicated_slate_rt.as_mut() {
                    slate_rt.finalize_for_vulkan_and_signal(
                        &bound.queue,
                        &exports.slate.resource,
                        &exports.shared_fence,
                        d3d_to_vk,
                    )
                } else {
                    Err("dedicated_slate_rt missing during FinalizeDedicatedRgba8".into())
                }
            } else {
                bound
                    .copier
                    .copy_backbuffer_to_slate_and_signal(
                        &bound.queue,
                        &bb_res,
                        &exports.slate.resource,
                        &exports.shared_fence,
                        d3d_to_vk,
                    )
                    .map_err(|e| e.to_string())
            }
        };

        if let Err(err) = slate_handoff_res {
            eprintln!("asa-client-prof 2E: Slate handoff failed -> StockUe: {err}");
            rt.last_error = Some(err);
            unsafe {
                let _ = ark_interop_complete_present(
                    bound.interop.0,
                    ARK_PRESENT_OUTCOME_HOST_RENDER_ERROR,
                );
            }
            BACKBUFFER_CLEARED_FOR_SLATE.store(false, Ordering::Release);
            return;
        }

        // 2. Sync live Slate cutover telemetry before Vulkan render (so automatic parity-audit
        //    flushes inside `render_interop` observe real `SlateRtMode` & `redirect_hits`!), then
        //    render 5-pass HDR Vulkan scene + Pass 6 ACES + Slate alpha composite directly into
        //    SharedTarget[bb_idx] (ZERO CPU staging readback, GPU timeline semaphore wait/signal!).
        if !bound.logged_once || rt.win_frames % 30 == 0 {
            let sync_pod = build_live_cutover_audit_pod(
                Some(exports.slate_policy.path),
                exports.slate_policy.slate_format.as_dxgi(),
                SLATE_REDIRECT_HITS.load(Ordering::Relaxed),
                u32::from(rt.last_error.is_some()),
                if exports.slate_policy.path == SlateCapturePath::BackbufferCopyFallback {
                    rt.last_error.as_deref().or(Some("BackbufferCopyFallback active"))
                } else {
                    None
                },
            );
            let _ = rt.host.set_cutover_audit(&sync_pod);
        }
        let render_rc = rt.host.render_interop_frame(
            bb_idx,
            d3d_to_vk,
            vk_to_d3d,
            &mut rt.last_telemetry,
        );
        if render_rc != 0 {
            eprintln!("asa-client-prof 2E: ark_host_render_interop_frame rc={render_rc} -> StockUe");
            rt.last_error = Some(format!("host interop render returned {render_rc}"));
            unsafe {
                let _ = ark_interop_complete_present(
                    bound.interop.0,
                    ARK_PRESENT_OUTCOME_HOST_RENDER_ERROR,
                );
            }
            BACKBUFFER_CLEARED_FOR_SLATE.store(false, Ordering::Release);
            return;
        }
        let cull_ms = rt.last_telemetry.avx2_cull_and_bvh_us / 1000.0;
        rt.win_frames += 1;
        rt.win_gpu_ms_sum += rt.last_telemetry.gpu_render_ms;
        note_pass_gpu_ms(&rt.host, &mut rt.last_pass_gpu_ms, &mut rt.win_pass_gpu_ms_sum);
        rt.win_cull_ms_sum += cull_ms;
        rt.win_submit_ms_sum += rt.last_telemetry.total_frame_ms;
        if cull_ms > rt.win_max_cull_ms {
            rt.win_max_cull_ms = cull_ms;
        }

        // 3. D3D12 GPU-wait on shared timeline fence >= vk_to_d3d and copy composite -> backbuffer.
        let copyback_res = {
            let _submit_guard = InternalQueueSubmitGuard::enter();
            bound.copier.wait_and_copy_composite_to_backbuffer(
                &bound.queue,
                &bb_export.resource,
                &bb_res,
                &exports.shared_fence,
                vk_to_d3d,
                bb_export.export.direct_swapchain_share,
            )
        };
        if let Err(err) = copyback_res {
            eprintln!("asa-client-prof 2E: composite copyback failed -> StockUe: {err}");
            rt.last_error = Some(err.to_string());
            unsafe {
                let _ = ark_interop_complete_present(
                    bound.interop.0,
                    ARK_PRESENT_OUTCOME_HOST_RENDER_ERROR,
                );
            }
            BACKBUFFER_CLEARED_FOR_SLATE.store(false, Ordering::Release);
            return;
        }

        unsafe {
            let _ = ark_interop_complete_present(bound.interop.0, ARK_PRESENT_OUTCOME_OK);
        }
        if !bound.logged_once {
            bound.logged_once = true;
            eprintln!(
                "asa-client-prof 2E: first FullCutoverWithSlate frame presented! {}x{} bb_fmt={} slate_fmt={} path={:?} redirect_hits={} direct_share={} sync={} flags={:#x} blend_mode={} gpu_ms={:.3} cull_ms={:.3}",
                exports.width,
                exports.height,
                exports.format.as_dxgi(),
                exports.slate_policy.slate_format.as_dxgi(),
                exports.slate_policy.path,
                SLATE_REDIRECT_HITS.load(Ordering::Relaxed),
                exports.direct_swapchain_share,
                sync_interval,
                flags,
                exports.slate_policy.blend_mode,
                rt.last_telemetry.gpu_render_ms,
                rt.last_telemetry.avx2_cull_and_bvh_us / 1000.0
            );
            let _ = rt.host.dump_parity_audit_if_configured();
        }
        clear_next_bb = true;
    }));

    let hr = unsafe { orig(swapchain_raw, sync_interval, flags) };

    if hr == DXGI_ERROR_DEVICE_REMOVED_HR || hr == DXGI_ERROR_DEVICE_RESET_HR {
        DIRECT_3D_BEFORE_SLATE_NEEDED.store(false, Ordering::Release);
        SUPPRESS_BACKBUFFER_CLEAR.store(false, Ordering::Release);
        SLATE_REDIRECT_ARMED.store(false, Ordering::Release);
        BACKBUFFER_CLEARED_FOR_SLATE.store(false, Ordering::Release);
        if !interop_handle.is_null() {
            unsafe {
                let _ = ark_interop_report_device_removed(interop_handle);
            }
        }
        return hr;
    }

    // Immediately after Present, prepare the upcoming frame:
    // - DirectBackbufferBeforeSlate: arm `ExecuteCommandLists` 3D-before-Slate injection +
    //   backbuffer-clear suppression (ZERO per-frame Slate clears or copies!).
    // - DedicatedRgba8Redirect: clear our R8G8B8A8_UNORM RT & arm OMSetRenderTargets redirect.
    // - BackbufferCopyFallback: clear the next swapchain backbuffer cleanly.
    if clear_next_bb && hr >= 0 && CUTOVER_DESIRED.load(Ordering::Acquire) {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if let Ok(mut guard) = INTEROP_STATE.lock() {
                if let Some(rt) = guard.as_mut() {
                    if let Some(bound) = rt.bound.as_mut() {
                        if let Some(exports) = bound.exports.as_mut() {
                            if exports.slate_policy.path
                                == SlateCapturePath::DirectBackbufferBeforeSlate
                            {
                                bound.direct_state.on_arm_next_frame();
                                SLATE_REDIRECT_ARMED.store(false, Ordering::Release);
                                SUPPRESS_BACKBUFFER_CLEAR.store(true, Ordering::Release);
                                DIRECT_3D_BEFORE_SLATE_NEEDED.store(true, Ordering::Release);
                                BACKBUFFER_CLEARED_FOR_SLATE.store(true, Ordering::Release);
                            } else if exports.slate_policy.path
                                == SlateCapturePath::DedicatedRgba8Redirect
                            {
                                let _submit_guard = InternalQueueSubmitGuard::enter();
                                let clear_rgba = exports.slate_policy.clear_rgba;
                                if let Some(slate_rt) = exports.dedicated_slate_rt.as_mut() {
                                    match slate_rt.clear_and_transition_to_rt(
                                        &bound.queue,
                                        &exports.slate.resource,
                                        clear_rgba,
                                    ) {
                                        Ok(()) => {
                                            bound.slate_lifecycle.on_clear_and_arm();
                                            SLATE_REDIRECT_USED_THIS_FRAME
                                                .store(false, Ordering::Release);
                                            SLATE_REDIRECT_ARMED.store(true, Ordering::Release);
                                            BACKBUFFER_CLEARED_FOR_SLATE
                                                .store(true, Ordering::Release);
                                        }
                                        Err(err) => {
                                            eprintln!(
                                                "asa-client-prof 2E: dedicated RGBA8 Slate clear failed: {err}"
                                            );
                                            SLATE_REDIRECT_ARMED.store(false, Ordering::Release);
                                            BACKBUFFER_CLEARED_FOR_SLATE
                                                .store(false, Ordering::Release);
                                        }
                                    }
                                }
                            } else {
                                let _submit_guard = InternalQueueSubmitGuard::enter();
                                let next_idx =
                                    unsafe { bound.swapchain.GetCurrentBackBufferIndex() };
                                if let Ok(next_bb) =
                                    unsafe { bound.swapchain.GetBuffer::<ID3D12Resource>(next_idx) }
                                {
                                    let clear_alpha = exports.slate_policy.clear_rgba[3];
                                    match bound.copier.clear_backbuffer_transparent(
                                        &bound.queue,
                                        &next_bb,
                                        next_idx,
                                        clear_alpha,
                                    ) {
                                        Ok(()) => {
                                            bound.slate_lifecycle.on_clear_and_arm();
                                            BACKBUFFER_CLEARED_FOR_SLATE
                                                .store(true, Ordering::Release);
                                        }
                                        Err(err) => {
                                            eprintln!(
                                                "asa-client-prof 2E: transparent clear failed: {err}"
                                            );
                                            BACKBUFFER_CLEARED_FOR_SLATE
                                                .store(false, Ordering::Release);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }));
    }

    hr
}

unsafe extern "system" fn detour_dxgi_resize_buffers(
    swapchain_raw: *mut c_void,
    buffer_count: u32,
    width: u32,
    height: u32,
    new_format: u32,
    flags: u32,
) -> i32 {
    let orig_addr = ORIG_DXGI_RESIZE_BUFFERS.load(Ordering::Acquire);
    let orig: DxgiResizeBuffersFn = unsafe { std::mem::transmute(orig_addr) };

    let mut resize_epoch = 0u64;
    let mut tracked_resize = false;

    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if let Ok(mut guard) = INTEROP_STATE.lock() {
            if let Some(rt) = guard.as_mut() {
                if let Some(bound) = rt.bound.as_mut() {
                    BACKBUFFER_CLEARED_FOR_SLATE.store(false, Ordering::Release);
                    let cur = unsafe { bound.swapchain.GetDesc1() }.ok();
                    let eff_w = if width > 0 {
                        width
                    } else {
                        cur.map(|d| d.Width).unwrap_or(1920)
                    };
                    let eff_h = if height > 0 {
                        height
                    } else {
                        cur.map(|d| d.Height).unwrap_or(1080)
                    };
                    let eff_cnt = if buffer_count > 0 {
                        buffer_count
                    } else {
                        cur.map(|d| d.BufferCount).unwrap_or(3)
                    };
                    let eff_fmt = if new_format > 0 {
                        new_format
                    } else {
                        cur.map(|d| d.Format.0 as u32)
                            .unwrap_or(InteropFormat::R8G8B8A8Unorm.as_dxgi())
                    };

                    if unsafe {
                        ark_interop_begin_resize(
                            bound.interop.0,
                            eff_w,
                            eff_h,
                            eff_cnt,
                            eff_fmt,
                            &mut resize_epoch,
                        )
                    } == ARK_INTEROP_OK
                    {
                        tracked_resize = true;
                    }
                    // Disarm direct 3D-before-Slate + Slate redirect, clear stale backbuffer RTV handles,
                    // drain GPU, and drop ALL D3D12/Vulkan backbuffer & Slate RT refs BEFORE DXGI resizes!
                    DIRECT_3D_BEFORE_SLATE_NEEDED.store(false, Ordering::Release);
                    SUPPRESS_BACKBUFFER_CLEAR.store(false, Ordering::Release);
                    clear_tracked_backbuffer_tables();
                    bound.direct_state.disarm();
                    bound.slate_lifecycle.on_begin_resize();
                    {
                        let _submit_guard = InternalQueueSubmitGuard::enter();
                        if let Some(ex) = bound.exports.as_mut() {
                            if let Some(slate_rt) = ex.dedicated_slate_rt.as_mut() {
                                let _ = slate_rt.drain(&bound.queue);
                            }
                        }
                        let _ = bound.copier.drain(&bound.queue);
                    }
                    bound.exports = None;
                    rt.host.teardown_interop();
                }
            }
        }
    }));

    let hr = unsafe { orig(swapchain_raw, buffer_count, width, height, new_format, flags) };

    if tracked_resize {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if let Ok(mut guard) = INTEROP_STATE.lock() {
                if let Some(rt) = guard.as_mut() {
                    if let Some(bound) = rt.bound.as_mut() {
                        let succeeded = u32::from(hr >= 0);
                        let luid_ok = u32::from(
                            query_d3d12_adapter_luid(&bound.device)
                                .map(|l| l.matches_strict(bound.vk_luid))
                                .unwrap_or(false),
                        );
                        unsafe {
                            let _ = ark_interop_complete_resize(
                                bound.interop.0,
                                resize_epoch,
                                succeeded,
                                luid_ok,
                            );
                        }
                        if hr >= 0 && luid_ok != 0 && CUTOVER_DESIRED.load(Ordering::Acquire) {
                            if let Err(err) = build_and_configure_exports(
                                bound,
                                &rt.host,
                                rt.env_slate_blend_mode,
                                rt.direct_backbuffer_enabled,
                                rt.slate_rgba8_redirect_enabled,
                                resize_epoch,
                            ) {
                                eprintln!("asa-client-prof 2E: post-resize re-export failed: {err}");
                                rt.last_error = Some(err);
                            }
                        }
                    }
                }
            }
        }));
    }

    hr
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cutover_defaults_off_and_prologues_are_rip_free() {
        assert_eq!(FD3D12_VIEWPORT_PRESENT_CHECKED_PROLOGUE.len(), 14);
        assert_eq!(
            SLATE_RHI_RENDERER_DRAW_WINDOWS_PRIVATE
                .expected_prologue
                .len(),
            16
        );
        assert_eq!(
            std::mem::size_of::<ArkHostInteropDescC>(),
            104,
            "ArkHostInteropDescC C-ABI layout must match ark_renderer_host::cabi"
        );
        assert!(!is_cutover_desired());
        assert!(!try_arm_skip_ue_3d());
    }

    #[test]
    fn present_checked_and_slate_d3d12_rvas_match_installed_arkascended_exe() {
        let exe = std::path::Path::new(
            r"C:\Program Files (x86)\Steam\steamapps\common\ARK Survival Ascended\ShooterGame\Binaries\Win64\ArkAscended.exe",
        );
        if !exe.exists() {
            return;
        }
        let data = std::fs::read(exe).expect("read ArkAscended.exe");
        // Map RVA -> file offset via PE64 section headers.
        let pe = u32::from_le_bytes(data[0x3c..0x40].try_into().unwrap()) as usize;
        let num_sec = u16::from_le_bytes(data[pe + 6..pe + 8].try_into().unwrap()) as usize;
        let opt_size = u16::from_le_bytes(data[pe + 20..pe + 22].try_into().unwrap()) as usize;
        let sec_off = pe + 24 + opt_size;
        let rva_to_off = |rva: u32| -> usize {
            for i in 0..num_sec {
                let s = sec_off + i * 40;
                let vsize = u32::from_le_bytes(data[s + 8..s + 12].try_into().unwrap());
                let vaddr = u32::from_le_bytes(data[s + 12..s + 16].try_into().unwrap());
                let rptr = u32::from_le_bytes(data[s + 20..s + 24].try_into().unwrap());
                if rva >= vaddr && rva < vaddr + vsize {
                    return (rptr + (rva - vaddr)) as usize;
                }
            }
            panic!("RVA {rva:#x} not inside any PE section");
        };

        let checks: &[(&str, u32, &[u8])] = &[
            (
                "FD3D12Viewport::PresentChecked",
                FD3D12_VIEWPORT_PRESENT_CHECKED_RVA,
                FD3D12_VIEWPORT_PRESENT_CHECKED_PROLOGUE,
            ),
            (
                "FSlateRHIRenderer::DrawWindow_RenderThread",
                SLATE_DRAW_WINDOW_RENDER_THREAD_RVA,
                SLATE_DRAW_WINDOW_RENDER_THREAD_PROLOGUE,
            ),
            (
                "FD3D12RenderTargetView::UpdateDescriptor",
                FD3D12_RTV_UPDATE_DESCRIPTOR_RVA,
                FD3D12_RTV_UPDATE_DESCRIPTOR_PROLOGUE,
            ),
            (
                "FD3D12StateCache::ApplyState OMSetRenderTargets #1",
                FD3D12_STATE_CACHE_OM_SET_RT_CALL1_RVA,
                CALL_RAX_PLUS_170_BYTES,
            ),
            (
                "FD3D12StateCache::ApplyState OMSetRenderTargets #2",
                FD3D12_STATE_CACHE_OM_SET_RT_CALL2_RVA,
                CALL_RAX_PLUS_170_BYTES,
            ),
            (
                "D3D12Submission::SubmitCommandLists ExecuteCommandLists",
                D3D12_SUBMISSION_EXEC_CMDLISTS_RVA,
                CALL_RAX_PLUS_50_BYTES,
            ),
            (
                "FD3D12ResidencyManager::ExecuteCommandLists",
                D3D12_RESIDENCY_EXEC_CMDLISTS_RVA,
                CALL_RAX_PLUS_50_BYTES,
            ),
            (
                "D3D12RHI ClearRenderTargetView #1",
                D3D12_CLEAR_RTV_CALL1_RVA,
                CALL_RAX_PLUS_180_BYTES,
            ),
            (
                "D3D12RHI ClearRenderTargetView #2",
                D3D12_CLEAR_RTV_CALL2_RVA,
                CALL_RAX_PLUS_180_BYTES,
            ),
        ];
        for &(name, rva, expected) in checks {
            let off = rva_to_off(rva);
            assert_eq!(
                &data[off..off + expected.len()],
                expected,
                "{name} ({rva:#x}) must match ArkAscended.exe byte-for-byte"
            );
        }
    }

    #[test]
    fn slate_redirect_policy_upgrades_2bit_r10g10b10a2_to_8bit_rgba8_and_falls_back_cleanly() {
        // Primary defect fix: R10G10B10A2_UNORM swapchain (2-bit alpha) gets dedicated R8G8B8A8_UNORM (8-bit alpha)
        // cleared to (0,0,0,1) (`blend_mode = 3`, matching UE5 Slate's BF_Zero/BF_InverseSourceAlpha transmittance)!
        let pol = select_slate_redirect_policy(
            InteropFormat::R10G10B10A2Unorm,
            true,
            true,
            None,
            false,
        );
        assert_eq!(pol.path, SlateCapturePath::DedicatedRgba8Redirect);
        assert_eq!(pol.slate_format, InteropFormat::R8G8B8A8Unorm);
        assert_eq!(pol.slate_format.as_dxgi(), 28);
        assert_eq!(pol.alpha_bits, 8);
        assert_eq!(pol.clear_rgba, [0.0, 0.0, 0.0, 1.0]);
        assert_eq!(pol.blend_mode, 3);

        // Explicit blend mode override (e.g. mode 2 premultiplied) clears alpha to 0.0 while keeping R8G8B8A8_UNORM.
        let pol_m2 = select_slate_redirect_policy(
            InteropFormat::R10G10B10A2Unorm,
            true,
            true,
            Some(2),
            false,
        );
        assert_eq!(pol_m2.path, SlateCapturePath::DedicatedRgba8Redirect);
        assert_eq!(pol_m2.slate_format, InteropFormat::R8G8B8A8Unorm);
        assert_eq!(pol_m2.clear_rgba, [0.0, 0.0, 0.0, 0.0]);
        assert_eq!(pol_m2.blend_mode, 2);

        // Disabled via ASA_SLATE_RGBA8_REDIRECT=0 -> BackbufferCopyFallback.
        let pol_off = select_slate_redirect_policy(
            InteropFormat::R10G10B10A2Unorm,
            false,
            true,
            None,
            false,
        );
        assert_eq!(pol_off.path, SlateCapturePath::BackbufferCopyFallback);
        assert_eq!(pol_off.slate_format, InteropFormat::R10G10B10A2Unorm);
        assert_eq!(pol_off.alpha_bits, 2);
        assert_eq!(pol_off.blend_mode, 3);

        // Fail-closed when hooks unavailable or latched failed_closed -> BackbufferCopyFallback.
        let pol_no_hooks = select_slate_redirect_policy(
            InteropFormat::R10G10B10A2Unorm,
            true,
            false,
            None,
            false,
        );
        assert_eq!(pol_no_hooks.path, SlateCapturePath::BackbufferCopyFallback);
        let pol_failed = select_slate_redirect_policy(
            InteropFormat::R10G10B10A2Unorm,
            true,
            true,
            None,
            true,
        );
        assert_eq!(pol_failed.path, SlateCapturePath::BackbufferCopyFallback);
    }

    #[test]
    fn om_set_render_targets_rewrite_only_redirects_tracked_backbuffer_when_armed() {
        let bb0 = 0x1000_0020usize;
        let bb1 = 0x1000_0040usize;
        let gbuf = 0x2000_0080usize;
        let slate_rtv = 0x9000_0000usize;
        let is_bb = |h: usize| h == bb0 || h == bb1;

        // Disarmed -> never rewrites.
        assert!(rewrite_om_set_render_targets(false, slate_rtv, 1, &[bb0], false, is_bb).is_none());
        // Zero Slate RTV -> never rewrites.
        assert!(rewrite_om_set_render_targets(true, 0, 1, &[bb0], false, is_bb).is_none());
        // Non-backbuffer RTV (e.g. GBuffer / intermediate Slate texture) -> untouched.
        assert!(rewrite_om_set_render_targets(true, slate_rtv, 1, &[gbuf], false, is_bb).is_none());
        // Contiguous multi-RT range -> fail-closed untouched.
        assert!(
            rewrite_om_set_render_targets(true, slate_rtv, 2, &[bb0, gbuf], true, is_bb).is_none()
        );

        // Armed + tracked backbuffer -> redirects slot 0 cleanly onto dedicated R8G8B8A8_UNORM RTV!
        let (out, count, single) =
            rewrite_om_set_render_targets(true, slate_rtv, 1, &[bb1], false, is_bb)
                .expect("must redirect tracked backbuffer RTV");
        assert_eq!(count, 1);
        assert!(!single);
        assert_eq!(out[0], slate_rtv);

        // Multi-RT discrete descriptor list where slot 0 is backbuffer preserves slot 1.
        let (out2, count2, _) =
            rewrite_om_set_render_targets(true, slate_rtv, 2, &[bb0, gbuf], false, is_bb)
                .expect("must redirect slot 0 while preserving slot 1");
        assert_eq!(count2, 2);
        assert_eq!(out2[0], slate_rtv);
        assert_eq!(out2[1], gbuf);
    }

    #[test]
    fn slate_rt_lifecycle_handles_resize_and_fail_closed_miss_threshold() {
        let mut lc = SlateRtLifecycle::default();
        assert_eq!(lc.state, SlateRtState::Uninitialized);
        assert!(!lc.on_clear_and_arm());

        // Epoch 1 configured with DedicatedRgba8Redirect.
        lc.on_configured(1, SlateCapturePath::DedicatedRgba8Redirect);
        assert_eq!(lc.state, SlateRtState::Common);
        assert!(lc.on_clear_and_arm());
        assert_eq!(lc.state, SlateRtState::RenderTarget);

        // Normal frame with OMSetRenderTargets redirect hit -> FinalizeDedicatedRgba8 (0 CopyResource!).
        assert_eq!(
            lc.on_pre_present(true, 1),
            SlatePrePresentAction::FinalizeDedicatedRgba8
        );
        assert_eq!(lc.state, SlateRtState::Common);
        assert_eq!(lc.consecutive_miss_frames, 0);

        // Resize tears down cleanly -> NotReady until post-resize epoch 2 is configured & cleared.
        lc.on_begin_resize();
        assert_eq!(lc.state, SlateRtState::Resizing);
        assert!(!lc.on_clear_and_arm());
        assert_eq!(lc.on_pre_present(false, 2), SlatePrePresentAction::NotReady);

        // Epoch 2 re-configured after resize.
        lc.on_configured(2, SlateCapturePath::DedicatedRgba8Redirect);
        assert_eq!(lc.epoch, 2);

        // Consecutive misses while Slate draws advance -> fail-closed fallback at threshold!
        for miss in 1..SLATE_REDIRECT_MISS_FALLBACK_THRESHOLD {
            assert!(lc.on_clear_and_arm());
            assert_eq!(
                lc.on_pre_present(false, 2 + u64::from(miss)),
                SlatePrePresentAction::FinalizeDedicatedRgba8
            );
            assert!(!lc.failed_closed);
        }
        assert!(lc.on_clear_and_arm());
        assert_eq!(
            lc.on_pre_present(false, 2 + u64::from(SLATE_REDIRECT_MISS_FALLBACK_THRESHOLD)),
            SlatePrePresentAction::TriggerFailClosedFallback
        );
        assert!(lc.failed_closed);
        assert_eq!(lc.path, SlateCapturePath::BackbufferCopyFallback);
        assert_eq!(lc.state, SlateRtState::FailedClosed);

        // After re-configuring in BackbufferCopyFallback, subsequent frames use CopySwapchainBackbuffer.
        lc.on_configured(2, SlateCapturePath::BackbufferCopyFallback);
        assert!(lc.on_clear_and_arm());
        assert_eq!(
            lc.on_pre_present(false, 99),
            SlatePrePresentAction::CopySwapchainBackbuffer
        );

        // Detach resets cleanly.
        lc.on_detach();
        assert_eq!(lc.state, SlateRtState::Uninitialized);
        assert!(!lc.failed_closed);
    }

    #[test]
    fn direct_backbuffer_policy_is_primary_and_falls_back_cleanly() {
        // Default: DirectBackbufferBeforeSlate uses blend_mode=1 over once-cleared [0,0,0,0]
        // blank Slate texture so Vulkan writes 100% pure 3D scene_col before UE5 Slate draws.
        let pol = select_slate_capture_policy(
            InteropFormat::R10G10B10A2Unorm,
            true,
            true,
            true,
            true,
            None,
            false,
        );
        assert_eq!(pol.path, SlateCapturePath::DirectBackbufferBeforeSlate);
        assert_eq!(pol.slate_format, InteropFormat::R8G8B8A8Unorm);
        assert_eq!(pol.clear_rgba, [0.0, 0.0, 0.0, 0.0]);
        assert_eq!(pol.blend_mode, 1);
        assert_eq!(pol.alpha_bits, 8);
        assert_eq!(
            slate_capture_path_to_abi_mode(Some(pol.path)),
            CUTOVER_SLATE_MODE_DEDICATED_RGBA8
        );

        // Opt-out via ASA_SLATE_DIRECT_BACKBUFFER=0 -> legacy DedicatedRgba8Redirect.
        let pol_opt_out = select_slate_capture_policy(
            InteropFormat::R10G10B10A2Unorm,
            false,
            true,
            true,
            true,
            None,
            false,
        );
        assert_eq!(pol_opt_out.path, SlateCapturePath::DedicatedRgba8Redirect);

        // Fail-closed if queue/clear hooks unavailable -> falls back to DedicatedRgba8Redirect or BackbufferCopyFallback.
        let pol_no_queue_hook = select_slate_capture_policy(
            InteropFormat::R10G10B10A2Unorm,
            true,
            false,
            true,
            true,
            None,
            false,
        );
        assert_eq!(
            pol_no_queue_hook.path,
            SlateCapturePath::DedicatedRgba8Redirect
        );
        let pol_no_hooks = select_slate_capture_policy(
            InteropFormat::R10G10B10A2Unorm,
            true,
            false,
            true,
            false,
            None,
            false,
        );
        assert_eq!(pol_no_hooks.path, SlateCapturePath::BackbufferCopyFallback);
    }

    #[test]
    fn backbuffer_clear_suppression_only_blocks_ue_clears_of_tracked_backbuffers() {
        let bb0 = 0x1000_0020usize;
        let bb1 = 0x1000_0040usize;
        let slate_blur_rt = 0x2000_0080usize;
        let is_bb = |h: usize| h == bb0 || h == bb1;

        // Disarmed (StockUe / HotToggle off / warmup / resize) -> NEVER suppresses.
        assert!(!should_suppress_backbuffer_clear(
            false, false, false, bb0, is_bb
        ));
        // Internal copier/Slate submission -> NEVER suppresses.
        assert!(!should_suppress_backbuffer_clear(
            true, true, false, bb0, is_bb
        ));
        assert!(!should_suppress_backbuffer_clear(
            true, false, true, bb0, is_bb
        ));
        // Null RTV handle -> NEVER suppresses.
        assert!(!should_suppress_backbuffer_clear(
            true, false, false, 0, is_bb
        ));
        // Non-backbuffer RTV (e.g. Slate blur RT / inventory preview RT) -> untouched.
        assert!(!should_suppress_backbuffer_clear(
            true,
            false,
            false,
            slate_blur_rt,
            is_bb
        ));

        // Armed + UE5 ClearRenderTargetView targeting tracked swapchain backbuffer -> SUPPRESSED!
        assert!(should_suppress_backbuffer_clear(
            true, false, false, bb0, is_bb
        ));
        assert!(should_suppress_backbuffer_clear(
            true, false, false, bb1, is_bb
        ));
    }

    #[test]
    fn direct_backbuffer_frame_state_synchronizes_3d_before_slate_and_rolls_back_cleanly() {
        let mut st = DirectBackbufferFrameState::default();
        assert_eq!(st.phase, DirectBackbufferPhase::Inactive);
        assert!(!st.suppress_bb_clear);
        assert_eq!(st.on_direct_queue_submit(), DirectQueueSubmitAction::PassThrough);
        assert_eq!(st.on_pre_present(), DirectPrePresentAction::PassThroughStock);

        // Configure epoch 1 -> warmup frame stays Inactive until post-Present arm.
        st.on_configured(1);
        assert_eq!(st.epoch, 1);
        assert_eq!(st.phase, DirectBackbufferPhase::Inactive);

        // Post-Present arms Frame 1: WaitingForFirstSubmit + backbuffer clear suppression active.
        st.on_arm_next_frame();
        assert_eq!(st.phase, DirectBackbufferPhase::WaitingForFirstSubmit);
        assert!(st.suppress_bb_clear);

        // First UE5 ExecuteCommandLists on direct queue triggers Vulkan 3D render BEFORE Slate!
        assert_eq!(
            st.on_direct_queue_submit(),
            DirectQueueSubmitAction::Render3dBeforeSlate
        );
        assert_eq!(st.phase, DirectBackbufferPhase::Rendered3dBeforeSlate);
        assert_eq!(st.rendered_before_slate_frames, 1);

        // Second & third ExecuteCommandLists in the same frame (e.g. Slate + Canvas + ImGui)
        // pass straight through without overwriting the backbuffer!
        assert_eq!(st.on_direct_queue_submit(), DirectQueueSubmitAction::PassThrough);
        assert_eq!(st.on_direct_queue_submit(), DirectQueueSubmitAction::PassThrough);
        assert_eq!(st.rendered_before_slate_frames, 1);

        // Pre-Present sees 3D already rendered before Slate -> presents backbuffer untouched!
        assert_eq!(
            st.on_pre_present(),
            DirectPrePresentAction::PresentSlateCompositedBackbuffer
        );
        assert_eq!(st.phase, DirectBackbufferPhase::Inactive);
        // Backbuffer clear suppression stays active across Present so RenderThread recording
        // Frame 2's command list cannot race with Frame 1's Present!
        assert!(st.suppress_bb_clear);

        // Frame 2 with ZERO UE5 ExecuteCommandLists -> pre-Present renders 3D as fail-safe!
        st.on_arm_next_frame();
        assert_eq!(
            st.on_pre_present(),
            DirectPrePresentAction::Render3dFallbackBeforePresent
        );
        assert_eq!(st.fallback_present_frames, 1);

        // HotToggle -> StockUe / Resize / Detach disarms both 3D injection and clear suppression immediately!
        st.on_arm_next_frame();
        st.disarm();
        assert_eq!(st.phase, DirectBackbufferPhase::Inactive);
        assert!(!st.suppress_bb_clear);
        assert_eq!(st.on_direct_queue_submit(), DirectQueueSubmitAction::PassThrough);
        assert_eq!(st.on_pre_present(), DirectPrePresentAction::PassThroughStock);
    }

    #[test]
    fn internal_queue_submit_guard_tracks_nested_reentrancy() {
        assert!(!InternalQueueSubmitGuard::is_active());
        {
            let _outer = InternalQueueSubmitGuard::enter();
            assert!(InternalQueueSubmitGuard::is_active());
            {
                let _inner = InternalQueueSubmitGuard::enter();
                assert!(InternalQueueSubmitGuard::is_active());
            }
            assert!(InternalQueueSubmitGuard::is_active());
        }
        assert!(!InternalQueueSubmitGuard::is_active());
    }
}
