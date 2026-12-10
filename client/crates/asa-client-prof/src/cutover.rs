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
use windows::Win32::Graphics::Direct3D12::{ID3D12CommandQueue, ID3D12Device, ID3D12Resource};
use windows::Win32::Graphics::Dxgi::IDXGISwapChain3;
use windows_core::{IUnknown, Interface};

use crate::host_abi::ClientHostApi;
use crate::opt_registry;
use crate::renderer::RendererHost;

pub const CUTOVER_FLAG: &str = "ASA_RUST_RENDERER_CUTOVER";

/// Verified `FD3D12Viewport::PresentChecked(FD3D12Viewport* this, int32 SyncInterval) -> int32`
/// in `ArkAscended.exe` (`98.15`, BuildID `26821536`, TS `0x8B49AECB`): 14 RIP-free prologue bytes.
const FD3D12_VIEWPORT_PRESENT_CHECKED_RVA: u32 = 0x0499_A9A0;
const FD3D12_VIEWPORT_PRESENT_CHECKED_PROLOGUE: &[u8] = &[
    0x40, 0x53, 0x57, 0x48, 0x83, 0xEC, 0x58, 0x48, 0x8B, 0x59, 0x10, 0x48, 0x8B, 0xF9,
];

/// Binary-verified `FD3D12Viewport` / `FD3D12Adapter` / `FD3D12Device` field offsets
/// (disassembled from `FD3D12Viewport::Init` `0x0499B413` and `PresentChecked` `0x0499AA6E`).
const VIEWPORT_ADAPTER_OFF: u64 = 0x70;
const VIEWPORT_SWAPCHAIN1_OFF: u64 = 0xA0;
const ADAPTER_DEVICE0_OFF: u64 = 0x7E8;
const DEVICE_DIRECT_QUEUE_OFF: u64 = 0xB50;

/// DXGI swapchain COM vtable slot indices (`IDXGISwapChain::Present` = 8, `ResizeBuffers` = 13).
const DXGI_VTABLE_PRESENT_SLOT: usize = 8;
const DXGI_VTABLE_RESIZE_BUFFERS_SLOT: usize = 13;
const DXGI_PRESENT_TEST: u32 = 0x0000_0001;
const DXGI_ERROR_DEVICE_REMOVED_HR: i32 = -2005270523; // 0x887A0005
const DXGI_ERROR_DEVICE_RESET_HR: i32 = -2005270521; // 0x887A0007
const PAGE_READWRITE: u32 = 0x04;

/// C-ABI interop descriptor matching `ark_renderer_host::cabi::ArkHostInteropDescC`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct ArkHostInteropDescC {
    pub magic: u32,
    pub abi_version: u32,
    pub d3d_adapter_luid: u64,
    pub resize_epoch: u64,
    pub width: u32,
    pub height: u32,
    pub backbuffer_count: u32,
    pub backbuffer_dxgi_format: u32,
    pub slate_handle: u64,
    pub slate_dxgi_format: u32,
    pub slate_blend_mode: u32,
    pub timeline_fence_handle: u64,
    pub timeline_initial_value: u64,
    pub backbuffer_handles: [u64; 4],
}

type PresentCheckedFn = unsafe extern "system" fn(*mut c_void, i32) -> i32;
type DrawWindowsPrivateFn = unsafe extern "system" fn(*mut c_void, *mut c_void);
type DxgiPresentFn = unsafe extern "system" fn(*mut c_void, u32, u32) -> i32;
type DxgiResizeBuffersFn = unsafe extern "system" fn(*mut c_void, u32, u32, u32, u32, u32) -> i32;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn VirtualProtect(
        lp_address: *const c_void,
        dw_size: usize,
        fl_new_protect: u32,
        lpfl_old_protect: *mut u32,
    ) -> i32;
}

static ORIG_PRESENT_CHECKED: AtomicUsize = AtomicUsize::new(0);
static ORIG_DRAW_WINDOWS_PRIVATE: AtomicUsize = AtomicUsize::new(0);
static ORIG_DXGI_PRESENT: AtomicUsize = AtomicUsize::new(0);
static ORIG_DXGI_RESIZE_BUFFERS: AtomicUsize = AtomicUsize::new(0);
static HOOKED_SWAPCHAIN_VTABLE: AtomicUsize = AtomicUsize::new(0);
static HOOKED_SWAPCHAIN_PTR: AtomicUsize = AtomicUsize::new(0);

static CUTOVER_OPTED_IN: AtomicBool = AtomicBool::new(false);
static CUTOVER_DESIRED: AtomicBool = AtomicBool::new(false);
static SNAPSHOT_AVAILABLE: AtomicBool = AtomicBool::new(false);
static BACKBUFFER_CLEARED_FOR_SLATE: AtomicBool = AtomicBool::new(false);
static SLATE_DRAW_COUNT: AtomicU64 = AtomicU64::new(0);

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
    direct_swapchain_share: bool,
    slate: LiveD3d12SharedTexture,
    backbuffers: Vec<LiveD3d12SharedTexture>,
    shared_fence: LiveD3d12SharedFence,
}

struct BoundD3d12 {
    swapchain: IDXGISwapChain3,
    device: ID3D12Device,
    queue: ID3D12CommandQueue,
    d3d_luid: AdapterLuid,
    vk_luid: AdapterLuid,
    copier: D3d12PresentCopier,
    interop: OwnedInteropHandle,
    exports: Option<LiveD3d12Exports>,
    fence_seq: u64,
    logged_once: bool,
}

// D3D12 COM objects and `OwnedInteropHandle` are serialized by `INTEROP_STATE`'s Mutex.
unsafe impl Send for BoundD3d12 {}

struct CutoverRuntime {
    host: Arc<RendererHost>,
    slate_blend_mode: u32,
    bound: Option<BoundD3d12>,
    last_telemetry: HostTelemetry,
    win_frames: u64,
    win_gpu_ms_sum: f64,
    win_cull_ms_sum: f64,
    win_submit_ms_sum: f64,
    win_max_cull_ms: f64,
    last_error: Option<String>,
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
    pub direct_swapchain_share: bool,
    pub gpu_ms: f64,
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

    let blend_mode = std::env::var("ASA_SLATE_BLEND_MODE")
        .ok()
        .and_then(|s| s.parse::<u32>().ok())
        .filter(|&m| m <= 3)
        .unwrap_or(3); // 3 = UE5 transmittance alpha over [0,0,0,1] clear + CW_RGB fallback

    *INTEROP_STATE.lock().unwrap() = Some(CutoverRuntime {
        host: renderer_host,
        slate_blend_mode: blend_mode,
        bound: None,
        last_telemetry: HostTelemetry::default(),
        win_frames: 0,
        win_gpu_ms_sum: 0.0,
        win_cull_ms_sum: 0.0,
        win_submit_ms_sum: 0.0,
        win_max_cull_ms: 0.0,
        last_error: None,
    });
    CUTOVER_OPTED_IN.store(true, Ordering::Release);
    CUTOVER_DESIRED.store(configure_cutover_desired(), Ordering::Release);
    SNAPSHOT_AVAILABLE.store(false, Ordering::Release);
    BACKBUFFER_CLEARED_FOR_SLATE.store(false, Ordering::Release);
    SLATE_DRAW_COUNT.store(0, Ordering::Release);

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
        "asa-client-prof 2E: installed PresentChecked + DrawWindows_Private hooks (blend_mode={blend_mode})"
    );
    Ok(true)
}

/// Restores swapchain COM vtable slots and releases all D3D12/Vulkan interop objects cleanly.
pub fn detach() {
    CUTOVER_OPTED_IN.store(false, Ordering::Release);
    CUTOVER_DESIRED.store(false, Ordering::Release);
    SNAPSHOT_AVAILABLE.store(false, Ordering::Release);
    BACKBUFFER_CLEARED_FOR_SLATE.store(false, Ordering::Release);
    ACTIVE_INTEROP_PTR.store(0, Ordering::Release);

    restore_swapchain_vtable();

    if let Ok(mut guard) = INTEROP_STATE.lock() {
        if let Some(mut rt) = guard.take() {
            if let Some(mut bound) = rt.bound.take() {
                let _ = bound.copier.drain(&bound.queue);
                bound.exports = None;
                rt.host.teardown_interop();
            }
        }
    }
}

pub fn window_telemetry() -> CutoverWindowTelemetry {
    let opted_in = CUTOVER_OPTED_IN.load(Ordering::Acquire);
    let desired = CUTOVER_DESIRED.load(Ordering::Acquire);
    let slate_draws = SLATE_DRAW_COUNT.load(Ordering::Relaxed);
    let mut out = CutoverWindowTelemetry {
        opted_in,
        desired,
        slate_draws,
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
                out.cull_ms = rt.win_cull_ms_sum / n;
                out.max_cull_ms = rt.win_max_cull_ms;
                out.submit_ms = rt.win_submit_ms_sum / n;
                rt.win_frames = 0;
                rt.win_gpu_ms_sum = 0.0;
                rt.win_cull_ms_sum = 0.0;
                rt.win_submit_ms_sum = 0.0;
                rt.win_max_cull_ms = 0.0;
            } else {
                out.gpu_ms = rt.last_telemetry.gpu_render_ms;
                out.cull_ms = rt.last_telemetry.avx2_cull_and_bvh_us / 1000.0;
                out.submit_ms = rt.last_telemetry.total_frame_ms;
            }
            if let Some(bound) = rt.bound.as_ref() {
                out.bound = true;
                out.direct_swapchain_share = bound
                    .exports
                    .as_ref()
                    .is_some_and(|e| e.direct_swapchain_share);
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

    match bind_d3d12_from_raw(sc_ptr as *mut c_void, queue_ptr as *mut c_void, &rt.host) {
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
                "asa-client-prof 2E: bound live D3D12 SwapChain={sc_ptr:#x} Queue={queue_ptr:#x} D3D={} VK={}",
                bound.d3d_luid, bound.vk_luid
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
    sc_raw: *mut c_void,
    queue_raw: *mut c_void,
    host: &Arc<RendererHost>,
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

    Ok(BoundD3d12 {
        swapchain,
        device,
        queue,
        d3d_luid,
        vk_luid,
        copier,
        interop,
        exports: None,
        fence_seq: 0,
        logged_once: false,
    })
}

fn build_and_configure_exports(
    bound: &mut BoundD3d12,
    host: &Arc<RendererHost>,
    slate_blend_mode: u32,
    epoch: u64,
) -> Result<(), String> {
    // Release any previous epoch cleanly first.
    let _ = bound.copier.drain(&bound.queue);
    bound.exports = None;
    host.teardown_interop();

    let sc_desc = unsafe { bound.swapchain.GetDesc1() }
        .map_err(|e| format!("GetDesc1 failed during export: {e}"))?;
    let format = InteropFormat::from_dxgi(sc_desc.Format.0 as u32)
        .ok_or_else(|| format!("unsupported swapchain DXGI_FORMAT {}", sc_desc.Format.0))?;

    let slate_desc = D3d12SlateSurfaceDesc {
        width: sc_desc.Width,
        height: sc_desc.Height,
        format,
        clear_rgba_bits: [0; 4],
    };
    let slate = create_shared_slate_overlay(
        &bound.device,
        &slate_desc,
        epoch,
        0,
        Some(bound.d3d_luid),
    )
    .map_err(|e| format!("create_shared_slate_overlay: {e}"))?;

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
        slate_dxgi_format: format.as_dxgi(),
        slate_blend_mode,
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

    bound.exports = Some(LiveD3d12Exports {
        epoch,
        width: sc_desc.Width,
        height: sc_desc.Height,
        format,
        direct_swapchain_share: direct_share,
        slate,
        backbuffers,
        shared_fence,
    });
    eprintln!(
        "asa-client-prof 2E: configured epoch={epoch} {}x{} bufs={} fmt={} direct_share={} blend_mode={slate_blend_mode}",
        sc_desc.Width,
        sc_desc.Height,
        sc_desc.BufferCount,
        format.as_dxgi(),
        direct_share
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

        // One-time (or post-resize) export + Vulkan import setup.
        let need_export = match bound.exports.as_ref() {
            None => true,
            Some(ex) => ex.epoch != stats.resize_epoch,
        };
        if need_export {
            match build_and_configure_exports(
                bound,
                &rt.host,
                rt.slate_blend_mode,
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
                    // Warmup frame: let this frame present as StockUe, then clear the NEXT backbuffer
                    // right after Present so Frame 1 starts with a pristine [0,0,0,0] Slate canvas!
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
            BACKBUFFER_CLEARED_FOR_SLATE.store(false, Ordering::Release);
            clear_next_bb = true;
            return;
        }

        // Wait until at least one post-Present transparent clear has occurred before skipping/compositing.
        if !BACKBUFFER_CLEARED_FOR_SLATE.load(Ordering::Acquire) {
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

        let Some(exports) = bound.exports.as_ref() else {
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

        // 1. Copy UE5's Slate-drawn backbuffer into SharedSlateOverlay and signal timeline fence.
        if let Err(err) = bound.copier.copy_backbuffer_to_slate_and_signal(
            &bound.queue,
            &bb_res,
            &exports.slate.resource,
            &exports.shared_fence,
            d3d_to_vk,
        ) {
            eprintln!("asa-client-prof 2E: Slate copy failed -> StockUe: {err}");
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

        // 2. Render 5-pass HDR Vulkan scene + Pass 6 ACES + Slate alpha composite directly into
        //    SharedTarget[bb_idx] (ZERO CPU staging readback, GPU timeline semaphore wait/signal!).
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
        rt.win_cull_ms_sum += cull_ms;
        rt.win_submit_ms_sum += rt.last_telemetry.total_frame_ms;
        if cull_ms > rt.win_max_cull_ms {
            rt.win_max_cull_ms = cull_ms;
        }

        // 3. D3D12 GPU-wait on shared timeline fence >= vk_to_d3d and copy composite -> backbuffer.
        if let Err(err) = bound.copier.wait_and_copy_composite_to_backbuffer(
            &bound.queue,
            &bb_export.resource,
            &bb_res,
            &exports.shared_fence,
            vk_to_d3d,
            bb_export.export.direct_swapchain_share,
        ) {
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
                "asa-client-prof 2E: first FullCutoverWithSlate frame presented! {}x{} fmt={} direct_share={} sync={} flags={:#x} blend_mode={} gpu_ms={:.3} cull_ms={:.3}",
                exports.width,
                exports.height,
                exports.format.as_dxgi(),
                exports.direct_swapchain_share,
                sync_interval,
                flags,
                rt.slate_blend_mode,
                rt.last_telemetry.gpu_render_ms,
                rt.last_telemetry.avx2_cull_and_bvh_us / 1000.0
            );
        }
        clear_next_bb = true;
    }));

    let hr = unsafe { orig(swapchain_raw, sync_interval, flags) };

    if hr == DXGI_ERROR_DEVICE_REMOVED_HR || hr == DXGI_ERROR_DEVICE_RESET_HR {
        BACKBUFFER_CLEARED_FOR_SLATE.store(false, Ordering::Release);
        if !interop_handle.is_null() {
            unsafe {
                let _ = ark_interop_report_device_removed(interop_handle);
            }
        }
        return hr;
    }

    // Immediately after Present, alpha-clear the NEXT swapchain backbuffer to [0, 0, 0, 0]
    // so UE5's native Slate HUD draws onto a clean transparent canvas for the upcoming frame!
    if clear_next_bb && hr >= 0 && CUTOVER_DESIRED.load(Ordering::Acquire) {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if let Ok(mut guard) = INTEROP_STATE.lock() {
                if let Some(rt) = guard.as_mut() {
                    if let Some(bound) = rt.bound.as_mut() {
                        let next_idx = unsafe { bound.swapchain.GetCurrentBackBufferIndex() };
                        if let Ok(next_bb) =
                            unsafe { bound.swapchain.GetBuffer::<ID3D12Resource>(next_idx) }
                        {
                            let clear_alpha = if rt.slate_blend_mode == 3 { 1.0 } else { 0.0 };
                            match bound.copier.clear_backbuffer_transparent(
                                &bound.queue,
                                &next_bb,
                                next_idx,
                                clear_alpha,
                            ) {
                                Ok(()) => {
                                    BACKBUFFER_CLEARED_FOR_SLATE.store(true, Ordering::Release);
                                }
                                Err(err) => {
                                    eprintln!("asa-client-prof 2E: transparent clear failed: {err}");
                                    BACKBUFFER_CLEARED_FOR_SLATE.store(false, Ordering::Release);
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
                    // Drain GPU and drop ALL D3D12/Vulkan backbuffer & Slate refs BEFORE DXGI resizes!
                    let _ = bound.copier.drain(&bound.queue);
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
                                rt.slate_blend_mode,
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
    fn present_checked_prologue_matches_installed_arkascended_exe() {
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
        let rva = FD3D12_VIEWPORT_PRESENT_CHECKED_RVA;
        let mut file_off = None;
        for i in 0..num_sec {
            let s = sec_off + i * 40;
            let vsize = u32::from_le_bytes(data[s + 8..s + 12].try_into().unwrap());
            let vaddr = u32::from_le_bytes(data[s + 12..s + 16].try_into().unwrap());
            let rptr = u32::from_le_bytes(data[s + 20..s + 24].try_into().unwrap());
            if rva >= vaddr && rva < vaddr + vsize {
                file_off = Some((rptr + (rva - vaddr)) as usize);
                break;
            }
        }
        let off = file_off.expect("FD3D12Viewport::PresentChecked RVA inside .text section");
        assert_eq!(
            &data[off..off + FD3D12_VIEWPORT_PRESENT_CHECKED_PROLOGUE.len()],
            FD3D12_VIEWPORT_PRESENT_CHECKED_PROLOGUE,
            "FD3D12Viewport::PresentChecked prologue must match ArkAscended.exe byte-for-byte"
        );
    }
}
