//! Clean `#[repr(C)]` C-ABI surface (`ark_interop_*`) for `ark_swapchain_interop.dll`.
//!
//! Ready for `ark-renderer-host`, `asa-client-prof` (ASA DX12), and `ark-render` (ASE D3D11)
//! to link or `GetProcAddress` directly without modifying monolithic host files.
//!
//! Every exported function enforces:
//! - FourCC magic (`'ARKI'`) + `INTEROP_ABI_VERSION` handshake
//! - Strict null-pointer & range checks before dereference
//! - `std::panic::catch_unwind` boundary so Rust panics never unwind across FFI

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Mutex;

use crate::present_hook::{
    CutoverMode, FallbackReason, PresentDecision, PresentHookController, PresentOutcome,
    ResizeToken,
};
use crate::{
    AdapterLuid, InteropFormat, SlateCompositeHandoff, ENGINE_FLAVOR_ASA_UE58,
    ENGINE_FLAVOR_ASE_UE45, INTEROP_ABI_MAGIC, INTEROP_ABI_VERSION,
};

/// C-ABI status codes (`0` = OK, `< 0` = error).
pub const ARK_INTEROP_OK: i32 = 0;
pub const ARK_INTEROP_ERR_NULL_PTR: i32 = -1;
pub const ARK_INTEROP_ERR_ABI_MISMATCH: i32 = -2;
pub const ARK_INTEROP_ERR_INVALID_ARG: i32 = -3;
pub const ARK_INTEROP_ERR_LUID_MISMATCH: i32 = -4;
pub const ARK_INTEROP_ERR_STALE_EPOCH: i32 = -5;
pub const ARK_INTEROP_ERR_DEVICE_REMOVED: i32 = -6;
pub const ARK_INTEROP_ERR_PANIC: i32 = -99;

/// `PresentOutcome` codes passed into `ark_interop_complete_present`.
pub const ARK_PRESENT_OUTCOME_OK: i32 = 0;
pub const ARK_PRESENT_OUTCOME_IMPORT_FAILED: i32 = -1;
pub const ARK_PRESENT_OUTCOME_HOST_RENDER_ERROR: i32 = -2;
pub const ARK_PRESENT_OUTCOME_DEVICE_REMOVED: i32 = -3;

/// Configuration passed into [`ark_interop_create`].
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArkInteropConfigC {
    pub magic: u32,
    pub abi_version: u32,
    pub engine_flavor: u32,
    pub width: u32,
    pub height: u32,
    pub buffer_count: u32,
    pub dxgi_format: u32,
    pub initial_mode: u32,
    pub d3d_adapter_luid: u64,
    pub vk_adapter_luid: u64,
}

impl ArkInteropConfigC {
    pub const fn new(
        engine_flavor: u32,
        width: u32,
        height: u32,
        buffer_count: u32,
        dxgi_format: u32,
    ) -> Self {
        Self {
            magic: INTEROP_ABI_MAGIC,
            abi_version: INTEROP_ABI_VERSION,
            engine_flavor,
            width,
            height,
            buffer_count,
            dxgi_format,
            initial_mode: CutoverMode::StockUe as u32,
            d3d_adapter_luid: 0,
            vk_adapter_luid: 0,
        }
    }
}

/// Decision written by [`ark_interop_begin_present`].
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ArkPresentDecisionC {
    /// `0` = PassThroughStockUe, `1` = RunShadowPreview, `2` = RunFullCutoverWithSlate.
    pub action: u32,
    pub fallback_reason: u32,
    pub backbuffer_index: u32,
    pub skip_renderer_cleanup_armed: u32,
    pub resize_epoch: u64,
}

/// Telemetry struct written by [`ark_interop_get_stats`].
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ArkInteropStatsC {
    pub abi_version: u32,
    pub engine_flavor: u32,
    pub active_mode: u32,
    pub desired_mode: u32,
    pub last_fallback_reason: u32,
    pub width: u32,
    pub height: u32,
    pub buffer_count: u32,
    pub dxgi_format: u32,
    pub flags: u32,
    pub resize_epoch: u64,
    pub total_presents: u64,
    pub stock_bypasses: u64,
    pub shadow_frames: u64,
    pub cutover_frames: u64,
    pub fallback_events: u64,
    pub skip_cleanup_acks: u64,
}

impl ArkInteropStatsC {
    pub const FLAG_LUID_VERIFIED: u32 = 1 << 0;
    pub const FLAG_DEVICE_REMOVED: u32 = 1 << 1;
    pub const FLAG_RESIZE_IN_PROGRESS: u32 = 1 << 2;
    pub const FLAG_SKIP_CLEANUP_PENDING: u32 = 1 << 3;
}

/// Opaque FFI handle owning the controller, active resize token, and latest Slate handoff.
pub struct ArkInteropHandle {
    engine_flavor: u32,
    controller: PresentHookController,
    pending_resize: Mutex<Option<ResizeToken>>,
    slate_handoff: Mutex<Option<SlateCompositeHandoff>>,
}

#[inline]
fn ffi_guard(f: impl FnOnce() -> i32) -> i32 {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(ARK_INTEROP_ERR_PANIC)
}

/// Returns [`INTEROP_ABI_VERSION`] for fail-closed loader compatibility checks.
#[no_mangle]
pub extern "C" fn ark_interop_abi_version() -> u32 {
    INTEROP_ABI_VERSION
}

/// Creates a new opaque [`ArkInteropHandle`].
///
/// # Safety
/// `config` and `out_handle` must be valid, properly aligned non-null pointers.
#[no_mangle]
pub unsafe extern "C" fn ark_interop_create(
    config: *const ArkInteropConfigC,
    out_handle: *mut *mut ArkInteropHandle,
) -> i32 {
    ffi_guard(|| {
        if config.is_null() || out_handle.is_null() {
            return ARK_INTEROP_ERR_NULL_PTR;
        }
        let cfg = unsafe { &*config };
        if cfg.magic != INTEROP_ABI_MAGIC || cfg.abi_version != INTEROP_ABI_VERSION {
            return ARK_INTEROP_ERR_ABI_MISMATCH;
        }
        if cfg.engine_flavor != ENGINE_FLAVOR_ASA_UE58
            && cfg.engine_flavor != ENGINE_FLAVOR_ASE_UE45
        {
            return ARK_INTEROP_ERR_INVALID_ARG;
        }
        let Some(format) = InteropFormat::from_dxgi(cfg.dxgi_format) else {
            return ARK_INTEROP_ERR_INVALID_ARG;
        };
        let Some(initial_mode) = CutoverMode::from_u32(cfg.initial_mode) else {
            return ARK_INTEROP_ERR_INVALID_ARG;
        };
        let Ok(controller) =
            PresentHookController::new(cfg.width, cfg.height, cfg.buffer_count, format)
        else {
            return ARK_INTEROP_ERR_INVALID_ARG;
        };

        // Optional immediate LUID handshake if caller supplied both LUIDs.
        if cfg.d3d_adapter_luid != 0 || cfg.vk_adapter_luid != 0 {
            if controller
                .verify_adapter_luid(
                    AdapterLuid::from_u64(cfg.d3d_adapter_luid),
                    AdapterLuid::from_u64(cfg.vk_adapter_luid),
                )
                .is_err()
            {
                return ARK_INTEROP_ERR_LUID_MISMATCH;
            }
        }

        if initial_mode != CutoverMode::StockUe && controller.set_hot_toggle(initial_mode).is_err()
        {
            return ARK_INTEROP_ERR_LUID_MISMATCH;
        }

        let boxed = Box::new(ArkInteropHandle {
            engine_flavor: cfg.engine_flavor,
            controller,
            pending_resize: Mutex::new(None),
            slate_handoff: Mutex::new(None),
        });
        unsafe { *out_handle = Box::into_raw(boxed) };
        ARK_INTEROP_OK
    })
}

/// Destroys a handle created by [`ark_interop_create`] (null-safe).
///
/// # Safety
/// `handle` must be null or a live pointer returned by [`ark_interop_create`].
#[no_mangle]
pub unsafe extern "C" fn ark_interop_destroy(handle: *mut ArkInteropHandle) -> i32 {
    ffi_guard(|| {
        if handle.is_null() {
            return ARK_INTEROP_OK;
        }
        let _ = unsafe { Box::from_raw(handle) };
        ARK_INTEROP_OK
    })
}

/// Verifies D3D and Vulkan adapter LUIDs; fails closed to `StockUe` on mismatch.
///
/// # Safety
/// `handle` must be a valid non-null handle from [`ark_interop_create`].
#[no_mangle]
pub unsafe extern "C" fn ark_interop_verify_luid(
    handle: *mut ArkInteropHandle,
    d3d_luid: u64,
    vk_luid: u64,
) -> i32 {
    ffi_guard(|| {
        if handle.is_null() {
            return ARK_INTEROP_ERR_NULL_PTR;
        }
        let h = unsafe { &*handle };
        match h
            .controller
            .verify_adapter_luid(AdapterLuid::from_u64(d3d_luid), AdapterLuid::from_u64(vk_luid))
        {
            Ok(()) => ARK_INTEROP_OK,
            Err(_) => ARK_INTEROP_ERR_LUID_MISMATCH,
        }
    })
}

/// Requests a Layer-4 `HotToggle` mode (`0 = StockUe`, `1 = ShadowPreview`, `2 = FullCutoverWithSlate`).
///
/// # Safety
/// `handle` must be a valid non-null handle.
#[no_mangle]
pub unsafe extern "C" fn ark_interop_set_mode(handle: *mut ArkInteropHandle, mode: u32) -> i32 {
    ffi_guard(|| {
        if handle.is_null() {
            return ARK_INTEROP_ERR_NULL_PTR;
        }
        let Some(parsed) = CutoverMode::from_u32(mode) else {
            return ARK_INTEROP_ERR_INVALID_ARG;
        };
        let h = unsafe { &*handle };
        match h.controller.set_hot_toggle(parsed) {
            Ok(_) => ARK_INTEROP_OK,
            Err(crate::InteropError::DeviceRemoved) => ARK_INTEROP_ERR_DEVICE_REMOVED,
            Err(_) => ARK_INTEROP_ERR_LUID_MISMATCH,
        }
    })
}

/// Returns the currently active `CutoverMode` (`0` if `handle` is null).
///
/// # Safety
/// `handle` must be null or a valid handle pointer.
#[no_mangle]
pub unsafe extern "C" fn ark_interop_get_mode(handle: *const ArkInteropHandle) -> u32 {
    if handle.is_null() {
        return CutoverMode::StockUe as u32;
    }
    let h = unsafe { &*handle };
    h.controller.active_mode() as u32
}

/// Lock-free `Present` entry decision.
///
/// # Safety
/// `handle` and `out_decision` must be valid non-null pointers.
#[no_mangle]
pub unsafe extern "C" fn ark_interop_begin_present(
    handle: *mut ArkInteropHandle,
    backbuffer_index: u32,
    out_decision: *mut ArkPresentDecisionC,
) -> i32 {
    ffi_guard(|| {
        if handle.is_null() || out_decision.is_null() {
            return ARK_INTEROP_ERR_NULL_PTR;
        }
        let h = unsafe { &*handle };
        let dec = match h.controller.begin_present(backbuffer_index) {
            PresentDecision::PassThroughStockUe { reason, epoch } => ArkPresentDecisionC {
                action: CutoverMode::StockUe as u32,
                fallback_reason: reason as u32,
                backbuffer_index,
                skip_renderer_cleanup_armed: 0,
                resize_epoch: epoch,
            },
            PresentDecision::RunShadowPreview {
                epoch,
                backbuffer_index,
            } => ArkPresentDecisionC {
                action: CutoverMode::ShadowPreview as u32,
                fallback_reason: FallbackReason::None as u32,
                backbuffer_index,
                skip_renderer_cleanup_armed: 0,
                resize_epoch: epoch,
            },
            PresentDecision::RunFullCutoverWithSlate {
                epoch,
                backbuffer_index,
                skip_renderer_cleanup_armed,
            } => ArkPresentDecisionC {
                action: CutoverMode::FullCutoverWithSlate as u32,
                fallback_reason: FallbackReason::None as u32,
                backbuffer_index,
                skip_renderer_cleanup_armed: u32::from(skip_renderer_cleanup_armed),
                resize_epoch: epoch,
            },
        };
        unsafe { *out_decision = dec };
        ARK_INTEROP_OK
    })
}

/// Reports completion status of a `Present` frame (`0` = OK; any negative code triggers fail-closed fallback).
///
/// # Safety
/// `handle` must be a valid non-null handle.
#[no_mangle]
pub unsafe extern "C" fn ark_interop_complete_present(
    handle: *mut ArkInteropHandle,
    outcome_code: i32,
) -> i32 {
    ffi_guard(|| {
        if handle.is_null() {
            return ARK_INTEROP_ERR_NULL_PTR;
        }
        let h = unsafe { &*handle };
        let outcome = match outcome_code {
            ARK_PRESENT_OUTCOME_OK => PresentOutcome::Ok,
            ARK_PRESENT_OUTCOME_IMPORT_FAILED => PresentOutcome::ImportFailed,
            ARK_PRESENT_OUTCOME_DEVICE_REMOVED => PresentOutcome::DeviceRemoved,
            _ => PresentOutcome::HostRenderError,
        };
        h.controller.complete_present(outcome);
        ARK_INTEROP_OK
    })
}

/// Begins `IDXGISwapChain::ResizeBuffers`, invalidating stale handles and writing the new epoch.
///
/// # Safety
/// `handle` and `out_epoch` must be valid non-null pointers.
#[no_mangle]
pub unsafe extern "C" fn ark_interop_begin_resize(
    handle: *mut ArkInteropHandle,
    width: u32,
    height: u32,
    buffer_count: u32,
    dxgi_format: u32,
    out_epoch: *mut u64,
) -> i32 {
    ffi_guard(|| {
        if handle.is_null() || out_epoch.is_null() {
            return ARK_INTEROP_ERR_NULL_PTR;
        }
        let Some(format) = InteropFormat::from_dxgi(dxgi_format) else {
            return ARK_INTEROP_ERR_INVALID_ARG;
        };
        let h = unsafe { &*handle };
        let Ok(token) = h
            .controller
            .begin_resize_buffers(width, height, buffer_count, format)
        else {
            return ARK_INTEROP_ERR_INVALID_ARG;
        };
        if let Ok(mut guard) = h.slate_handoff.lock() {
            *guard = None;
        }
        if let Ok(mut guard) = h.pending_resize.lock() {
            *guard = Some(token);
        }
        unsafe { *out_epoch = token.epoch };
        ARK_INTEROP_OK
    })
}

/// Completes `IDXGISwapChain::ResizeBuffers` for `epoch`.
///
/// # Safety
/// `handle` must be a valid non-null handle.
#[no_mangle]
pub unsafe extern "C" fn ark_interop_complete_resize(
    handle: *mut ArkInteropHandle,
    epoch: u64,
    succeeded: u32,
    luid_ok: u32,
) -> i32 {
    ffi_guard(|| {
        if handle.is_null() {
            return ARK_INTEROP_ERR_NULL_PTR;
        }
        let h = unsafe { &*handle };
        let token = match h.pending_resize.lock() {
            Ok(mut guard) => match *guard {
                Some(tok) if tok.epoch == epoch => {
                    *guard = None;
                    tok
                }
                _ => return ARK_INTEROP_ERR_STALE_EPOCH,
            },
            Err(_) => return ARK_INTEROP_ERR_PANIC,
        };

        match h
            .controller
            .complete_resize_buffers(token, succeeded != 0, luid_ok != 0)
        {
            Ok(_) => ARK_INTEROP_OK,
            Err(crate::InteropError::ResizeEpochStale { .. }) => ARK_INTEROP_ERR_STALE_EPOCH,
            Err(crate::InteropError::LuidMismatch { .. }) => ARK_INTEROP_ERR_LUID_MISMATCH,
            Err(_) => ARK_INTEROP_ERR_DEVICE_REMOVED,
        }
    })
}

/// Registers the active epoch's shared Slate texture handoff (`SlateCompositeHandoff`) and marks
/// Slate ready for `FullCutoverWithSlate`.
///
/// # Safety
/// `handle` and `desc` must be valid non-null pointers.
#[no_mangle]
pub unsafe extern "C" fn ark_interop_set_slate_handoff(
    handle: *mut ArkInteropHandle,
    desc: *const SlateCompositeHandoff,
) -> i32 {
    ffi_guard(|| {
        if handle.is_null() || desc.is_null() {
            return ARK_INTEROP_ERR_NULL_PTR;
        }
        let handoff = unsafe { *desc };
        if handoff.validate().is_err() {
            return ARK_INTEROP_ERR_INVALID_ARG;
        }
        let h = unsafe { &*handle };
        if let Ok(mut guard) = h.slate_handoff.lock() {
            *guard = Some(handoff);
        }
        h.controller.set_slate_ready(true);
        ARK_INTEROP_OK
    })
}

/// Reads the current [`SlateCompositeHandoff`] into `out_desc`.
///
/// # Safety
/// `handle` and `out_desc` must be valid non-null pointers.
#[no_mangle]
pub unsafe extern "C" fn ark_interop_get_slate_handoff(
    handle: *const ArkInteropHandle,
    out_desc: *mut SlateCompositeHandoff,
) -> i32 {
    ffi_guard(|| {
        if handle.is_null() || out_desc.is_null() {
            return ARK_INTEROP_ERR_NULL_PTR;
        }
        let h = unsafe { &*handle };
        match h.slate_handoff.lock() {
            Ok(guard) => match *guard {
                Some(desc) => {
                    unsafe { *out_desc = desc };
                    ARK_INTEROP_OK
                }
                None => ARK_INTEROP_ERR_STALE_EPOCH,
            },
            Err(_) => ARK_INTEROP_ERR_PANIC,
        }
    })
}

/// Arms `PerFrameCleanupIfSkipRenderer` coordination from `BeginRenderingViewFamily`.
/// Returns `1` if UE 3D should be skipped this frame, `0` otherwise (`< 0` on null handle).
///
/// # Safety
/// `handle` must be a valid non-null handle.
#[no_mangle]
pub unsafe extern "C" fn ark_interop_try_arm_skip_cleanup(handle: *mut ArkInteropHandle) -> i32 {
    ffi_guard(|| {
        if handle.is_null() {
            return ARK_INTEROP_ERR_NULL_PTR;
        }
        let h = unsafe { &*handle };
        i32::from(h.controller.arm_skip_renderer_cleanup())
    })
}

/// Acknowledges completion of `PerFrameCleanupIfSkipRenderer`.
///
/// # Safety
/// `handle` must be a valid non-null handle.
#[no_mangle]
pub unsafe extern "C" fn ark_interop_ack_skip_cleanup(handle: *mut ArkInteropHandle) -> i32 {
    ffi_guard(|| {
        if handle.is_null() {
            return ARK_INTEROP_ERR_NULL_PTR;
        }
        let h = unsafe { &*handle };
        h.controller.ack_skip_renderer_cleanup();
        ARK_INTEROP_OK
    })
}

/// Immediately latches fail-closed `DeviceRemoved` fallback to `StockUe`.
///
/// # Safety
/// `handle` must be a valid non-null handle.
#[no_mangle]
pub unsafe extern "C" fn ark_interop_report_device_removed(handle: *mut ArkInteropHandle) -> i32 {
    ffi_guard(|| {
        if handle.is_null() {
            return ARK_INTEROP_ERR_NULL_PTR;
        }
        let h = unsafe { &*handle };
        h.controller.trigger_device_removed();
        ARK_INTEROP_OK
    })
}

/// Copies live telemetry counters into `out_stats`.
///
/// # Safety
/// `handle` and `out_stats` must be valid non-null pointers.
#[no_mangle]
pub unsafe extern "C" fn ark_interop_get_stats(
    handle: *const ArkInteropHandle,
    out_stats: *mut ArkInteropStatsC,
) -> i32 {
    ffi_guard(|| {
        if handle.is_null() || out_stats.is_null() {
            return ARK_INTEROP_ERR_NULL_PTR;
        }
        let h = unsafe { &*handle };
        let s = h.controller.stats();
        let mut flags = 0u32;
        if s.luid_verified {
            flags |= ArkInteropStatsC::FLAG_LUID_VERIFIED;
        }
        if s.device_removed {
            flags |= ArkInteropStatsC::FLAG_DEVICE_REMOVED;
        }
        if s.resize_in_progress {
            flags |= ArkInteropStatsC::FLAG_RESIZE_IN_PROGRESS;
        }
        if s.skip_cleanup_pending {
            flags |= ArkInteropStatsC::FLAG_SKIP_CLEANUP_PENDING;
        }
        unsafe {
            *out_stats = ArkInteropStatsC {
                abi_version: INTEROP_ABI_VERSION,
                engine_flavor: h.engine_flavor,
                active_mode: s.active_mode,
                desired_mode: s.desired_mode,
                last_fallback_reason: s.last_fallback_reason,
                width: s.width,
                height: s.height,
                buffer_count: s.buffer_count,
                dxgi_format: s.dxgi_format,
                flags,
                resize_epoch: s.resize_epoch,
                total_presents: s.total_presents,
                stock_bypasses: s.stock_bypasses,
                shadow_frames: s.shadow_frames,
                cutover_frames: s.cutover_frames,
                fallback_events: s.fallback_events,
                skip_cleanup_acks: s.skip_cleanup_acks,
            };
        }
        ARK_INTEROP_OK
    })
}
