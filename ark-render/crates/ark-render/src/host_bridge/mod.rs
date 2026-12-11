//! Opt-in ASE (UE 4.5) bridge to `ark_renderer_host.dll` (`'ARKH'` ABI 3, `EngineFlavor::AseUe45 = 2`)
//! and `ark_swapchain_interop.dll` (`'ARKI'` ABI 1, D3D11 <-> Vulkan Slate interop).
//!
//! Default OFF (`0` overhead when neither `-arkrustrenderer` nor `ARK_RUST_RENDERER=1` is set).
//! Every UE 4.5 class size, field offset, bitfield mask, virtual slot, and hook RVA comes
//! directly from `ShooterGame.pdb` via `crate::renderer_bridge` — zero hand-coded hex offsets.
//!
//! ## Module layout
//! - [`abi`]: `'ARKH'` ABI-3 + `'ARKI'` ABI-1 wire structs, constants, and dynamic DLL loaders.
//! - [`extract`]: Guarded `MemoryReader`, PDB-driven UE 4.5 scene & lighting extractor, and incremental cache.
//! - [`d3d11_interop`]: D3D11 shared-handle Slate export (`IDXGIResource1` + `IDXGIKeyedMutex`),
//!   lock-free `Present`/`ResizeBuffers` state machine, and fail-closed `AseSwapChainCoordinator`.
//! - [`real_shader`]: Opt-in ASE real-shader bridge to the shared `'ARKV'` ABI v2 Vulkan pass
//!   runner (`ARK_REAL_SHADER_CUTOVER=1` / `-arkrealshader`; DXBC -> SPIR-V via the `dxbc` crate,
//!   Zero-TDR fail-closed resource gate, `pass_receipts.json`). Independent of and alongside the
//!   `DirectD3d11BeforeSlate` handoff above, which remains untouched.
//! - [`snapshot`]: Offline binary world snapshot capture (`ARK_RENDERER_SNAPSHOT_OUT`) & replay.

pub mod abi;
pub mod d3d11_interop;
pub mod extract;
pub mod real_shader;
pub mod snapshot;

pub use abi::*;
pub use d3d11_interop::*;
pub use extract::*;
pub use snapshot::*;

use core::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::renderer_bridge::{field as rf, rva as rr, sym as rsym};

// ---------------------------------------------------------------------------
// 1. Opt-in switch gating (default OFF = 0 overhead)
// ---------------------------------------------------------------------------

pub const RUST_RENDERER_SWITCH: &str = "-arkrustrenderer";
pub const RUST_RENDERER_ENV: &str = "ARK_RUST_RENDERER";
pub const RUST_RENDERER_CUTOVER_SWITCH: &str = "-arkrustrenderercutover";
pub const RUST_RENDERER_CUTOVER_ENV: &str = "ARK_RUST_RENDERER_CUTOVER";
pub const RUST_RENDERER_DLL_ENV: &str = "ARK_RENDERER_HOST_DLL";
pub const SWAPCHAIN_INTEROP_DLL_ENV: &str = "ARK_SWAPCHAIN_INTEROP_DLL";
pub const DEFAULT_HOST_DLL_NAME: &str = "ark_renderer_host.dll";
pub const DEFAULT_INTEROP_DLL_NAME: &str = "ark_swapchain_interop.dll";

fn env_flag_enabled(env_val: Option<&str>) -> bool {
    match env_val.map(str::trim) {
        Some(v) => {
            v == "1"
                || v.eq_ignore_ascii_case("true")
                || v.eq_ignore_ascii_case("yes")
                || v.eq_ignore_ascii_case("on")
        }
        None => false,
    }
}

/// Pure switch + environment check so default-off gating is unit-testable without mutating
/// process environment or command line.
pub fn requested_in(cmdline: &str, env_val: Option<&str>) -> bool {
    if ark_loader_abi::shared::has_switch_in(cmdline, RUST_RENDERER_SWITCH) {
        return true;
    }
    env_flag_enabled(env_val)
}

/// Pure opt-in cutover check (`ARK_RUST_RENDERER_CUTOVER=1` or `-arkrustrenderercutover`, default OFF).
pub fn cutover_requested_in(cmdline: &str, env_val: Option<&str>) -> bool {
    if ark_loader_abi::shared::has_switch_in(cmdline, RUST_RENDERER_CUTOVER_SWITCH) {
        return true;
    }
    env_flag_enabled(env_val)
}

/// Cutover is armed ONLY when BOTH the host bridge (`-arkrustrenderer` / `ARK_RUST_RENDERER=1`)
/// AND explicit cutover (`ARK_RUST_RENDERER_CUTOVER=1` / `-arkrustrenderercutover`) are requested.
pub fn cutover_armed_in(cmdline: &str, bridge_env: Option<&str>, cutover_env: Option<&str>) -> bool {
    requested_in(cmdline, bridge_env) && cutover_requested_in(cmdline, cutover_env)
}

/// Returns `true` ONLY when `-arkrustrenderer` or `ARK_RUST_RENDERER=1` was explicitly requested.
/// When `false`, zero hooks are installed, zero DLLs are loaded, and zero memory is allocated.
pub fn requested() -> bool {
    let env_val = std::env::var(RUST_RENDERER_ENV).ok();
    requested_in(&crate::command_line(), env_val.as_deref())
}

/// Returns `true` ONLY when `ARK_RUST_RENDERER_CUTOVER=1` or `-arkrustrenderercutover` was set.
pub fn cutover_requested() -> bool {
    let env_val = std::env::var(RUST_RENDERER_CUTOVER_ENV).ok();
    cutover_requested_in(&crate::command_line(), env_val.as_deref())
}

/// Fast atomic check used by `d3d11.dll` / `ark-loader` proxy callbacks (`0` overhead when unset).
#[inline]
pub fn is_installed() -> bool {
    INSTALLED.load(Ordering::Acquire)
}

/// Returns the active [`AsePresentMode`] (`ObserverOnly` when default-off or not cutting over).
pub fn current_present_mode() -> AsePresentMode {
    if !INSTALLED.load(Ordering::Acquire) {
        return AsePresentMode::ObserverOnly;
    }
    RUNTIME
        .try_lock()
        .ok()
        .and_then(|g| g.as_ref().map(|rt| rt.swapchain.present_mode()))
        .unwrap_or(AsePresentMode::ObserverOnly)
}

/// Returns the most recent per-frame [`AseFrameReceipt`] recorded at `IDXGISwapChain::Present`.
pub fn last_frame_receipt() -> Option<AseFrameReceipt> {
    if !INSTALLED.load(Ordering::Acquire) {
        return None;
    }
    RUNTIME
        .try_lock()
        .ok()
        .and_then(|g| g.as_ref().and_then(|rt| rt.swapchain.last_receipt()))
}

/// Resolves `ark_renderer_host.dll` (`ARK_RENDERER_HOST_DLL` override or `<exe_dir>/ark_renderer_host.dll`).
pub fn resolve_host_dll_path(exe_dir: &Path, env_override: Option<&str>) -> PathBuf {
    if let Some(p) = env_override.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(p);
    }
    exe_dir.join(DEFAULT_HOST_DLL_NAME)
}

/// Resolves optional `ark_swapchain_interop.dll` (`ARK_SWAPCHAIN_INTEROP_DLL` override or
/// `<exe_dir>/ark_swapchain_interop.dll`).
pub fn resolve_interop_dll_path(exe_dir: &Path, env_override: Option<&str>) -> PathBuf {
    if let Some(p) = env_override.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(p);
    }
    exe_dir.join(DEFAULT_INTEROP_DLL_NAME)
}

// ---------------------------------------------------------------------------
// 2. PDB-generated ASE hook registry (zero hand-coded RVAs)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AseBridgeHookSpec {
    pub name: &'static str,
    pub subsystem: SubsystemId,
    pub rva: u32,
    pub mangled: &'static str,
}

/// Complete table of PDB-generated ASE render, Slate, and D3D11 handoff hook points.
pub const ASE_BRIDGE_HOOKS: &[AseBridgeHookSpec] = &[
    AseBridgeHookSpec {
        name: "FRendererModule::BeginRenderingViewFamily",
        subsystem: SubsystemId::SceneExtraction,
        rva: rr::FRendererModule_BeginRenderingViewFamily,
        mangled: rsym::FRendererModule_BeginRenderingViewFamily,
    },
    AseBridgeHookSpec {
        name: "FDeferredShadingSceneRenderer::Render",
        subsystem: SubsystemId::Renderer3D,
        rva: rr::FDeferredShadingSceneRenderer_Render,
        mangled: rsym::FDeferredShadingSceneRenderer_Render,
    },
    AseBridgeHookSpec {
        name: "FSlateRHIRenderer::DrawWindows_Private",
        subsystem: SubsystemId::SlateUi,
        rva: rr::FSlateRHIRenderer_DrawWindows_Private,
        mangled: rsym::FSlateRHIRenderer_DrawWindows_Private,
    },
    AseBridgeHookSpec {
        name: "FSlateRHIRenderer::DrawWindows",
        subsystem: SubsystemId::SlateUi,
        rva: rr::FSlateRHIRenderer_DrawWindows,
        mangled: rsym::FSlateRHIRenderer_DrawWindows,
    },
    AseBridgeHookSpec {
        name: "FD3D11Viewport::Present",
        subsystem: SubsystemId::SlateUi,
        rva: rr::FD3D11Viewport_Present,
        mangled: rsym::FD3D11Viewport_Present,
    },
    AseBridgeHookSpec {
        name: "FD3D11DynamicRHI::RHIEndDrawingViewport",
        subsystem: SubsystemId::SlateUi,
        rva: rr::FD3D11DynamicRHI_RHIEndDrawingViewport,
        mangled: rsym::FD3D11DynamicRHI_RHIEndDrawingViewport,
    },
];

// ---------------------------------------------------------------------------
// 3. Live runtime state, `BeginRenderingViewFamily` & `IDXGISwapChain` hooks
// ---------------------------------------------------------------------------

struct LiveBridgeRuntime {
    session: HostSession,
    cache: AseLiveSceneCache,
    classes: Option<AseComponentClasses>,
    swapchain: AseSwapChainCoordinator,
    snapshot_latch: SnapshotCaptureLatch,
    exe_base: u64,
    cutover_armed: bool,
    d3d11_device_ptr: u64,
    d3d11_im_context_ptr: u64,
    swap_chain_ptr: u64,
    frames_submitted: u64,
    submit_errors: u64,
    render_errors: u64,
    capability_errors: u64,
    submit_ms_sum: f64,
    submit_ms_min: f64,
    submit_ms_max: f64,
    render_ms_sum: f64,
    last_telemetry: HostTelemetry,
    last_logged_entities: usize,
    last_vulkan_status: VulkanCompletionStatus,
    last_capability_error: Option<ArkpCapabilityError>,
    last_frame_skipped_ue4_3d: bool,
    pending_vulkan_3d_for_slate: bool,
    shared_handle_probed: bool,
    shared_handle_status: String,
}

static RUNTIME: Mutex<Option<LiveBridgeRuntime>> = Mutex::new(None);
static INSTALLED: AtomicBool = AtomicBool::new(false);
static SWAPCHAIN_HOOKED: AtomicBool = AtomicBool::new(false);
static SLATE_HOOKED: AtomicBool = AtomicBool::new(false);
static ORIG_BEGIN_RENDERING: AtomicUsize = AtomicUsize::new(0);
static ORIG_SLATE_DRAW_WINDOWS: AtomicUsize = AtomicUsize::new(0);
static ORIG_DXGI_PRESENT: AtomicUsize = AtomicUsize::new(0);
static ORIG_DXGI_RESIZE_BUFFERS: AtomicUsize = AtomicUsize::new(0);

/// Ensures a live shared D3D11<->Vulkan keyed-mutex scene surface exists matching the real
/// acquired swapchain backbuffer's dimensions, DXGI format, and resize epoch.
/// Fails closed with `0` handle leaks on any allocation/export mismatch.
fn ensure_shared_scene_surface_for_backbuffer(
    rt: &mut LiveBridgeRuntime,
    bb: AcquiredBackbufferIdentity,
) -> InteropResult<()> {
    if !rt.cutover_armed || rt.swapchain.present_mode() == AsePresentMode::FailedClosed {
        return Ok(());
    }
    if rt
        .swapchain
        .shared_scene_surface
        .as_ref()
        .is_some_and(|s| s.matches_backbuffer(&bb))
    {
        return Ok(());
    }
    let Some(fmt) = bb.format() else {
        rt.swapchain.fail_closed(FallbackReason::ImportFailed);
        return Err(InteropError::UnsupportedFormat(bb.dxgi_format));
    };
    let surf = unsafe {
        SharedVulkanSceneSurface::create_live(
            rt.d3d11_device_ptr,
            bb.width,
            bb.height,
            fmt,
            rt.swapchain.d3d_adapter_luid,
            bb.resize_epoch,
        )
    };
    match surf {
        Ok(s) => {
            let handle_raw = s.raw_handle_u64();
            if let Err(e) = rt.swapchain.install_shared_scene_surface(s) {
                rt.swapchain.fail_closed(FallbackReason::ImportFailed);
                rt.shared_handle_status = format!("install_failed({e})");
                return Err(e);
            }
            if let Err(e) = rt.swapchain.set_mode(CutoverMode::FullCutoverWithSlate) {
                rt.swapchain.fail_closed(FallbackReason::LuidMismatch);
                rt.shared_handle_status = format!("cutover_mode_failed({e})");
                return Err(e);
            }
            rt.shared_handle_status = format!(
                "shared_vulkan_surface(handle={handle_raw:#x}, {}x{}, fmt={}, epoch={})",
                bb.width, bb.height, bb.dxgi_format, bb.resize_epoch
            );
            crate::log(&format!(
                "host_bridge: armed synchronized D3D11<->Vulkan scene surface ({})",
                rt.shared_handle_status
            ));
            Ok(())
        }
        Err(e) => {
            let reason = if matches!(e, InteropError::DeviceRemoved) {
                FallbackReason::DeviceRemoved
            } else {
                FallbackReason::ImportFailed
            };
            rt.swapchain.fail_closed(reason);
            rt.shared_handle_status = format!("failed_closed({e})");
            crate::log(&format!(
                "host_bridge: shared Vulkan scene surface creation failed ({e}); latched FailedClosed"
            ));
            Err(e)
        }
    }
}

/// Hooked `FSlateRHIRenderer::DrawWindows(this, FSlateDrawBuffer&)` — ASE's 3D-before-Slate
/// boundary (mirroring ASA Track 25 for D3D11).
///
/// When `ARK_RUST_RENDERER_CUTOVER=1` is armed and a Vulkan 3D scene completed for this frame,
/// acquires the real D3D11 backbuffer (`IDXGISwapChain::GetBuffer(0, IID_ID3D11Texture2D)`),
/// executes `IDXGIKeyedMutex::AcquireSync` -> `ID3D11DeviceContext::CopyResource` ->
/// `IDXGIKeyedMutex::ReleaseSync`, and releases the backbuffer COM reference BEFORE unmodified
/// native UE4 Slate draws HUD/hotbar/menus on top.
unsafe extern "system" fn hook_slate_draw_windows(this: *mut c_void, draw_buffer: *mut c_void) {
    if INSTALLED.load(Ordering::Acquire) && !crate::host::is_deactivated() {
        if let Ok(mut guard) = RUNTIME.try_lock() {
            if let Some(rt) = guard.as_mut() {
                if rt.cutover_armed
                    && rt.pending_vulkan_3d_for_slate
                    && rt.swap_chain_ptr != 0
                    && rt.d3d11_im_context_ptr != 0
                {
                    rt.pending_vulkan_3d_for_slate = false;
                    let epoch = rt.swapchain.controller.resize_epoch();
                    match unsafe {
                        query_real_swapchain_backbuffer(
                            rt.swap_chain_ptr,
                            epoch,
                            &mut rt.swapchain.backbuffers,
                        )
                    } {
                        Ok(bb) => {
                            let bb_id = bb.identity();
                            if ensure_shared_scene_surface_for_backbuffer(rt, bb_id).is_ok() {
                                let mut ops = LiveD3d11CopyOps {
                                    device_context_ptr: rt.d3d11_im_context_ptr,
                                    device_ptr: rt.d3d11_device_ptr,
                                };
                                if let Err(e) = rt.swapchain.on_before_slate_copy(
                                    bb_id,
                                    rt.last_vulkan_status,
                                    rt.last_frame_skipped_ue4_3d,
                                    &mut ops,
                                ) {
                                    rt.last_vulkan_status = VulkanCompletionStatus::SyncFailed;
                                    crate::log(&format!(
                                        "host_bridge: DirectD3d11BeforeSlate copy failed ({e}); latched FailedClosed (live_handles={})",
                                        live_win32_handle_count()
                                    ));
                                }
                            }
                            // Drop RAII backbuffer ref BEFORE UE4 Slate binds its RTV.
                            drop(bb);
                        }
                        Err(e) => {
                            let reason = if matches!(e, InteropError::DeviceRemoved) {
                                FallbackReason::DeviceRemoved
                            } else {
                                FallbackReason::ImportFailed
                            };
                            rt.swapchain.fail_closed(reason);
                            rt.last_vulkan_status = VulkanCompletionStatus::SyncFailed;
                            crate::log(&format!(
                                "host_bridge: GetBuffer(0, ID3D11Texture2D) before Slate failed ({e}); latched FailedClosed"
                            ));
                        }
                    }
                }
            }
        }
    }

    let orig = ORIG_SLATE_DRAW_WINDOWS.load(Ordering::Acquire);
    if orig != 0 {
        let f: unsafe extern "system" fn(*mut c_void, *mut c_void) = unsafe { core::mem::transmute(orig) };
        unsafe { f(this, draw_buffer) };
    }
}

/// Hooked `IDXGISwapChain::Present(this, SyncInterval, Flags)` registered via `ark-loader`'s
/// atomic `LoaderHostV1::hook_vtable_slot_fn` ONLY when `-arkrustrenderer` / `ARK_RUST_RENDERER=1`
/// is active. Queries the real acquired D3D11 swapchain backbuffer (`GetBuffer(0)`), consumes the
/// coordinator decision, and records an immutable per-frame [`AseFrameReceipt`].
unsafe extern "system" fn hook_dxgi_present(
    swapchain: *mut c_void,
    sync_interval: u32,
    flags: u32,
) -> i32 {
    let mut tracked = false;
    if INSTALLED.load(Ordering::Acquire) && !crate::host::is_deactivated() {
        if let Ok(mut guard) = RUNTIME.try_lock() {
            if let Some(rt) = guard.as_mut() {
                if rt.swap_chain_ptr == 0 && !swapchain.is_null() {
                    rt.swap_chain_ptr = swapchain as u64;
                }
                let epoch = rt.swapchain.controller.resize_epoch();
                let bb_res = unsafe {
                    query_real_swapchain_backbuffer(
                        swapchain as u64,
                        epoch,
                        &mut rt.swapchain.backbuffers,
                    )
                }
                .map(|guard_bb| {
                    let id = guard_bb.identity();
                    // Release COM ref immediately before DXGI Present executes.
                    drop(guard_bb);
                    id
                });
                let prev_mode = rt.swapchain.present_mode();
                let decision = rt.swapchain.begin_present_observed(
                    bb_res,
                    rt.last_vulkan_status,
                    rt.last_frame_skipped_ue4_3d,
                );
                if decision.mode == AsePresentMode::FailedClosed && prev_mode != AsePresentMode::FailedClosed {
                    crate::log(&format!(
                        "host_bridge: Present transition {prev_mode} -> FailedClosed (reason={:?}, live_handles={})",
                        decision.fallback_reason,
                        live_win32_handle_count()
                    ));
                }
                // Warm up shared Vulkan scene surface for next frame once backbuffer identity is known.
                if rt.cutover_armed && rt.swapchain.present_mode() != AsePresentMode::FailedClosed {
                    if let Some(bb_id) = decision.backbuffer {
                        let _ = ensure_shared_scene_surface_for_backbuffer(rt, bb_id);
                    }
                }
                tracked = true;
            }
        }
    }

    let orig = ORIG_DXGI_PRESENT.load(Ordering::Acquire);
    let hr = if orig != 0 {
        let f: unsafe extern "system" fn(*mut c_void, u32, u32) -> i32 = unsafe { core::mem::transmute(orig) };
        unsafe { f(swapchain, sync_interval, flags) }
    } else {
        0
    };

    if tracked {
        if let Ok(mut guard) = RUNTIME.try_lock() {
            if let Some(rt) = guard.as_mut() {
                let receipt = rt.swapchain.complete_present_with_receipt(hr, rt.last_vulkan_status);
                rt.last_frame_skipped_ue4_3d = false;
                rt.pending_vulkan_3d_for_slate = false;
                if receipt.is_verified_cutover() {
                    let _ = rt.swapchain.mark_vulkan_frame_produced();
                }
                if is_device_removed_hresult(hr) {
                    crate::log(&format!(
                        "host_bridge: IDXGISwapChain::Present returned {hr:#010x}; latched FailedClosed ({})",
                        receipt.summary_line()
                    ));
                }
            }
        }
    }
    hr
}

/// Hooked `IDXGISwapChain::ResizeBuffers(this, BufferCount, Width, Height, NewFormat, Flags)`.
/// Invalidates shared Vulkan scene handles and backbuffer identity BEFORE calling DXGI's real
/// `ResizeBuffers`, and fails closed to stock UE4 immediately on any error with `0` handle leaks.
unsafe extern "system" fn hook_dxgi_resize_buffers(
    swapchain: *mut c_void,
    buffer_count: u32,
    width: u32,
    height: u32,
    new_format: u32,
    swapchain_flags: u32,
) -> i32 {
    let mut began_resize = false;
    if INSTALLED.load(Ordering::Acquire) && !crate::host::is_deactivated() {
        if let Ok(mut guard) = RUNTIME.lock() {
            if let Some(rt) = guard.as_mut() {
                rt.pending_vulkan_3d_for_slate = false;
                rt.last_frame_skipped_ue4_3d = false;
                match rt.swapchain.on_resize_begin(width, height, buffer_count, new_format) {
                    Ok(tok) => {
                        began_resize = true;
                        crate::log(&format!(
                            "host_bridge: ResizeBuffers begin (epoch={}, {}x{}, bufs={}, fmt={}, live_handles={})",
                            tok.epoch,
                            tok.new_width,
                            tok.new_height,
                            tok.new_buffer_count,
                            tok.new_format.as_dxgi(),
                            live_win32_handle_count()
                        ));
                    }
                    Err(e) => {
                        crate::log(&format!(
                            "host_bridge: ResizeBuffers invalid args ({e}); latched FailedClosed (live_handles={})",
                            live_win32_handle_count()
                        ));
                    }
                }
            }
        }
    }

    let orig = ORIG_DXGI_RESIZE_BUFFERS.load(Ordering::Acquire);
    let hr = if orig != 0 {
        let f: unsafe extern "system" fn(*mut c_void, u32, u32, u32, u32, u32) -> i32 =
            unsafe { core::mem::transmute(orig) };
        unsafe { f(swapchain, buffer_count, width, height, new_format, swapchain_flags) }
    } else {
        0
    };

    if began_resize {
        if let Ok(mut guard) = RUNTIME.lock() {
            if let Some(rt) = guard.as_mut() {
                let luid_ok = !rt.swapchain.d3d_adapter_luid.is_zero();
                match rt.swapchain.on_resize_end(hr, luid_ok) {
                    Ok(geom) => crate::log(&format!(
                        "host_bridge: ResizeBuffers complete (epoch={}, {}x{}, bufs={}, mode={})",
                        geom.epoch,
                        geom.width,
                        geom.height,
                        geom.buffer_count,
                        rt.swapchain.present_mode()
                    )),
                    Err(e) => crate::log(&format!(
                        "host_bridge: ResizeBuffers failed (hr={hr:#010x}, {e}); FailedClosed active (live_handles={})",
                        live_win32_handle_count()
                    )),
                }
            }
        }
    }
    hr
}

/// Discovers the live `FD3D11Viewport::SwapChain` + `ID3D11Device` from `GDynamicRHI` via
/// PDB-generated offsets and hooks `IDXGISwapChain::Present` (slot 8) & `ResizeBuffers` (slot 13)
/// through `ark-loader`'s atomic `LoaderHostV1::hook_vtable_slot_fn`.
fn try_attach_swapchain_from_rhi(rt: &mut LiveBridgeRuntime, mem: &ProcessMemory) {
    if SWAPCHAIN_HOOKED.load(Ordering::Acquire) {
        return;
    }
    let Some(rhi_ptr) = mem.read_u64(rt.exe_base.wrapping_add(rr::GDynamicRHI as u64)) else {
        return;
    };
    if rhi_ptr == 0 {
        return;
    }
    let Some(rhi_snap) = read_d3d11_rhi_snapshot(mem, rhi_ptr) else {
        return;
    };
    if rhi_snap.d3d11_device_ptr != 0 {
        rt.d3d11_device_ptr = rhi_snap.d3d11_device_ptr;
    }
    if rhi_snap.d3d11_im_context_ptr != 0 {
        rt.d3d11_im_context_ptr = rhi_snap.d3d11_im_context_ptr;
    }
    if rt.swapchain.d3d_adapter_luid.is_zero() && rhi_snap.d3d11_device_ptr != 0 {
        match unsafe { query_d3d11_adapter_luid(rhi_snap.d3d11_device_ptr) } {
            Ok(luid) => {
                rt.swapchain.d3d_adapter_luid = luid;
                let verify_res = rt.swapchain.verify_luid(luid, luid);
                crate::log(&format!(
                    "host_bridge: queried D3D11 adapter {luid} (arki_luid_verify={verify_res:?}, arki_dll={}, im_ctx={:#x})",
                    rt.swapchain.interop_session.is_some(),
                    rt.d3d11_im_context_ptr,
                ));
            }
            Err(e) => {
                if rt.cutover_armed {
                    rt.swapchain.fail_closed(FallbackReason::LuidMismatch);
                }
                crate::log(&format!("host_bridge: D3D11 adapter LUID query failed: {e}"));
            }
        }
    }

    let vp_ptr = if rhi_snap.drawing_viewport_ptr != 0 {
        rhi_snap.drawing_viewport_ptr
    } else {
        rhi_snap.first_viewport_ptr
    };
    let Some(vp_snap) = read_d3d11_viewport_snapshot(mem, vp_ptr) else {
        return;
    };
    if vp_snap.swap_chain_ptr == 0 {
        return;
    }
    rt.swap_chain_ptr = vp_snap.swap_chain_ptr;
    let Some(sc_vt) = mem.read_u64(vp_snap.swap_chain_ptr) else {
        return;
    };
    if sc_vt == 0 {
        return;
    }

    if let Ok(desc) = unsafe { query_swapchain_desc(vp_snap.swap_chain_ptr) } {
        if let Some(fmt) = InteropFormat::from_dxgi(desc.format) {
            if let Ok(tok) = rt.swapchain.controller.begin_resize_buffers(
                desc.width.max(1),
                desc.height.max(1),
                desc.buffer_count.clamp(2, 4),
                fmt,
            ) {
                let _ = rt
                    .swapchain
                    .controller
                    .complete_resize_buffers(tok, true, !rt.swapchain.d3d_adapter_luid.is_zero());
            }
        }
    }

    // Probe the real acquired D3D11 backbuffer identity via IDXGISwapChain::GetBuffer(0, IID_ID3D11Texture2D).
    if !rt.shared_handle_probed {
        rt.shared_handle_probed = true;
        let epoch = rt.swapchain.controller.resize_epoch();
        match unsafe {
            query_real_swapchain_backbuffer(
                vp_snap.swap_chain_ptr,
                epoch,
                &mut rt.swapchain.backbuffers,
            )
        } {
            Ok(bb) => {
                let bb_id = bb.identity();
                drop(bb);
                if rt.cutover_armed {
                    let _ = ensure_shared_scene_surface_for_backbuffer(rt, bb_id);
                } else {
                    rt.shared_handle_status = format!(
                        "observer_only(bb={:#x}, gen={}, {}x{}, fmt={})",
                        bb_id.resource_ptr, bb_id.generation, bb_id.width, bb_id.height, bb_id.dxgi_format
                    );
                }
                crate::log(&format!(
                    "host_bridge: real backbuffer acquired via GetBuffer(0, ID3D11Texture2D) -> {} (mode={})",
                    rt.shared_handle_status,
                    rt.swapchain.present_mode()
                ));
            }
            Err(e) => {
                rt.shared_handle_status = format!("backbuffer_query_failed({e})");
                if rt.cutover_armed {
                    rt.swapchain.fail_closed(FallbackReason::ImportFailed);
                }
                crate::log(&format!(
                    "host_bridge: GetBuffer(0, ID3D11Texture2D) probe failed: {e} (mode={})",
                    rt.swapchain.present_mode()
                ));
            }
        }
    }

    let ok_present = unsafe {
        crate::host::hook_vtable_slot(
            sc_vt as usize,
            IDXGISWAPCHAIN_SLOT_PRESENT,
            hook_dxgi_present as *const () as usize,
            &ORIG_DXGI_PRESENT,
        )
    };
    let ok_resize = unsafe {
        crate::host::hook_vtable_slot(
            sc_vt as usize,
            IDXGISWAPCHAIN_SLOT_RESIZE_BUFFERS,
            hook_dxgi_resize_buffers as *const () as usize,
            &ORIG_DXGI_RESIZE_BUFFERS,
        )
    };
    match (ok_present, ok_resize) {
        (Ok(()), Ok(())) => {
            SWAPCHAIN_HOOKED.store(true, Ordering::Release);
            crate::log(&format!(
                "host_bridge: hooked IDXGISwapChain::Present[{}] & ResizeBuffers[{}] (vp={}x{}, luid={}, mode={}, cutover_armed={})",
                IDXGISWAPCHAIN_SLOT_PRESENT,
                IDXGISWAPCHAIN_SLOT_RESIZE_BUFFERS,
                vp_snap.width,
                vp_snap.height,
                rt.swapchain.d3d_adapter_luid,
                rt.swapchain.present_mode(),
                rt.cutover_armed,
            ));
        }
        (ep, er) => {
            rt.swapchain.fail_closed(FallbackReason::AbiMismatch);
            crate::log(&format!(
                "host_bridge: IDXGISwapChain vtable hook incomplete (present={ep:?}, resize={er:?}); latched FailedClosed"
            ));
        }
    }
}

/// Invoked from `d3d11.dll` (`ark-loader`) `on_device` proxy callback when `host_bridge::is_installed()`.
/// Zero-cost no-op when `-arkrustrenderer` / `ARK_RUST_RENDERER=1` was not requested.
pub fn on_d3d11_device_created() {
    if !INSTALLED.load(Ordering::Acquire) || SWAPCHAIN_HOOKED.load(Ordering::Acquire) {
        return;
    }
    if let Ok(mut guard) = RUNTIME.try_lock() {
        if let Some(rt) = guard.as_mut() {
            let mem = ProcessMemory;
            try_attach_swapchain_from_rhi(rt, &mem);
        }
    }
}

unsafe extern "system" fn hook_begin_rendering_view_family(
    this: *mut c_void,
    canvas: *mut c_void,
    view_family: *const c_void,
) {
    let mut skip_native_ue4_3d = false;
    if !crate::host::is_deactivated() && !view_family.is_null() {
        if let Ok(mut guard) = RUNTIME.try_lock() {
            if let Some(rt) = guard.as_mut() {
                let mem = ProcessMemory;
                if !SWAPCHAIN_HOOKED.load(Ordering::Acquire) {
                    try_attach_swapchain_from_rhi(rt, &mem);
                }
                let gworld_proxy = rt.exe_base.wrapping_add(rr::GWorld as u64);
                if let Some(world_ptr) = mem.read_u64(gworld_proxy.wrapping_add(rf::UWorldProxy_World as u64)) {
                    if world_ptr != 0 {
                        if rt.classes.is_none() {
                            rt.classes = unsafe { AseComponentClasses::resolve_live(rt.exe_base as usize) };
                            if rt.cache.globals.gnames_ptr == 0 && rt.cache.globals.guobject_array_ptr == 0 {
                                rt.cache.globals = unsafe { AseRuntimeGlobals::resolve_live(rt.exe_base as usize) };
                            }
                        }
                        if let Some(classes) = rt.classes {
                            let ex = AseSceneExtractor::new(&mem);
                            if let Some(world_hdr) = rt.cache.extract_incremental(&mem, &classes, world_ptr) {
                                if let Some(camera) =
                                    ex.read_camera_from_view_family(view_family as u64, world_hdr.scene_ptr)
                                {
                                    if rt.snapshot_latch.is_armed_for_live() {
                                        let snap_mode = rt.swapchain.present_mode();
                                        let snap_receipt = rt.swapchain.last_receipt();
                                        if let Some(res) = rt.snapshot_latch.maybe_capture_live_with_mode(
                                            &rt.cache,
                                            world_hdr,
                                            camera,
                                            rt.exe_base,
                                            None,
                                            snap_mode,
                                            snap_receipt,
                                        ) {
                                            match res {
                                                Ok((p, bytes)) => crate::log(&format!(
                                                    "host_bridge: captured ASE world snapshot -> {} ({bytes} B; present_mode={snap_mode}, statics={}, ism={}, skel={}, lights={}, land={}, mats={}, tex={} [{} B], land_layers={}, bones={}, skel_lods={})",
                                                    p.display(),
                                                    rt.cache.statics.len(),
                                                    rt.cache.ism.len(),
                                                    rt.cache.skeletal.len(),
                                                    rt.cache.lights.len(),
                                                    rt.cache.landscapes.len(),
                                                    rt.cache.materials.len(),
                                                    rt.cache.textures.len(),
                                                    rt.cache.texture_bytes.len(),
                                                    rt.cache.landscape_layers.len(),
                                                    rt.cache.skeletal_bones.len(),
                                                    rt.cache.skeletal_lods.len(),
                                                )),
                                                Err(e) => crate::log(&format!(
                                                    "host_bridge: snapshot capture failed: {e}"
                                                )),
                                            }
                                        }
                                    }

                                    let parity_sub = rt.cache.build_parity_submission(world_hdr, camera, rt.exe_base, None);
                                    let t_sub = std::time::Instant::now();
                                    // Strict 'ARKP' capability check: NEVER silently downgrade to legacy submit_ase_world.
                                    let sub_res = rt.session.submit_ase_parity(&parity_sub);
                                    let submit_ms = t_sub.elapsed().as_secs_f64() * 1000.0;
                                    match sub_res {
                                        Ok(()) => {
                                            rt.frames_submitted += 1;
                                            rt.submit_ms_sum += submit_ms;
                                            if submit_ms < rt.submit_ms_min {
                                                rt.submit_ms_min = submit_ms;
                                            }
                                            if submit_ms > rt.submit_ms_max {
                                                rt.submit_ms_max = submit_ms;
                                            }
                                            let t_ren = std::time::Instant::now();
                                            let (rrc, tel) = rt.session.render_frame();
                                            let render_ms = t_ren.elapsed().as_secs_f64() * 1000.0;
                                            rt.render_ms_sum += render_ms;
                                            if rrc == ARK_HOST_OK {
                                                rt.last_telemetry = tel;
                                                rt.last_vulkan_status = VulkanCompletionStatus::Completed;
                                            } else {
                                                rt.render_errors += 1;
                                                rt.last_vulkan_status = VulkanCompletionStatus::HostError;
                                                if rt.cutover_armed {
                                                    rt.swapchain.fail_closed(FallbackReason::HostRenderError);
                                                }
                                                if rt.render_errors <= 3 {
                                                    crate::log(&format!(
                                                        "host_bridge: ark_host_render_frame returned {rrc} (present_mode={})",
                                                        rt.swapchain.present_mode()
                                                    ));
                                                }
                                            }

                                            // Only skip native UE4 3D when opt-in cutover is armed, Slate hook is live,
                                            // shared D3D11<->Vulkan keyed-mutex surface is valid, and Vulkan completed.
                                            skip_native_ue4_3d = rt.cutover_armed
                                                && SLATE_HOOKED.load(Ordering::Acquire)
                                                && rt.swap_chain_ptr != 0
                                                && rt.d3d11_im_context_ptr != 0
                                                && rt.swapchain.can_cutover_direct_before_slate()
                                                && rt.last_vulkan_status == VulkanCompletionStatus::Completed;
                                            rt.last_frame_skipped_ue4_3d = skip_native_ue4_3d;
                                            rt.pending_vulkan_3d_for_slate = skip_native_ue4_3d;

                                            let total_entities = rt.cache.statics.len()
                                                + rt.cache.ism.len()
                                                + rt.cache.skeletal.len()
                                                + rt.cache.lights.len()
                                                + rt.cache.landscapes.len();
                                            let entity_jump = rt.cache.is_discovery_complete()
                                                && total_entities > rt.last_logged_entities;
                                            if rt.frames_submitted == 1 || entity_jump || rt.frames_submitted % 240 == 0 {
                                                if entity_jump {
                                                    rt.last_logged_entities = total_entities;
                                                }
                                                let ism_inst: u64 =
                                                    rt.cache.ism.iter().map(|b| b.instance_count as u64).sum();
                                                let sc_stats = rt.swapchain.controller.stats();
                                                let sl = rt.cache.scene_lighting;
                                                let bb = rt.swapchain.backbuffers.current().unwrap_or_default();
                                                let (obs_n, cut_n, fail_n) = rt.swapchain.receipt_counts();
                                                crate::log(&format!(
                                                    "host_bridge: frame=#{} present_mode={} cutover_armed={} ue4_3d_skipped={} vk={} bb_ptr={:#x} bb_gen={} bb={}x{} bb_fmt={} receipts(obs={},cut={},fail={}) submit_ms={submit_ms:.3} render_ms={render_ms:.3} host_gpu_ms={:.3} statics={} ism={} (inst={ism_inst}) skel={} lights={} land={} mats={} tex={} land_layers={} bones={} vis_static={} vis_skel={} draws={} light_flags={:#x} sun_int={:.2} sky_int={:.2} fog={:.4} luid={} arki_dll={} presents={} arkp_err={} shared={}",
                                                    rt.frames_submitted,
                                                    rt.swapchain.present_mode(),
                                                    rt.cutover_armed,
                                                    skip_native_ue4_3d,
                                                    rt.last_vulkan_status,
                                                    bb.resource_ptr,
                                                    bb.generation,
                                                    bb.width,
                                                    bb.height,
                                                    bb.dxgi_format,
                                                    obs_n,
                                                    cut_n,
                                                    fail_n,
                                                    rt.last_telemetry.gpu_render_ms,
                                                    rt.cache.statics.len(),
                                                    rt.cache.ism.len(),
                                                    rt.cache.skeletal.len(),
                                                    rt.cache.lights.len(),
                                                    rt.cache.landscapes.len(),
                                                    rt.cache.materials.len(),
                                                    rt.cache.textures.len(),
                                                    rt.cache.landscape_layers.len(),
                                                    rt.cache.skeletal_bones.len(),
                                                    rt.last_telemetry.visible_static_instances,
                                                    rt.last_telemetry.visible_skeletal_instances,
                                                    rt.last_telemetry.indirect_draws,
                                                    sl.present_flags,
                                                    sl.sun_intensity,
                                                    sl.sky_intensity,
                                                    sl.fog_density,
                                                    rt.swapchain.d3d_adapter_luid,
                                                    rt.swapchain.interop_session.is_some(),
                                                    sc_stats.total_presents,
                                                    rt.capability_errors,
                                                    rt.shared_handle_status,
                                                ));
                                            }
                                        }
                                        Err(cap_err) => {
                                            rt.submit_errors += 1;
                                            rt.capability_errors += 1;
                                            rt.last_vulkan_status = VulkanCompletionStatus::CapabilityMismatch;
                                            rt.last_frame_skipped_ue4_3d = false;
                                            rt.pending_vulkan_3d_for_slate = false;
                                            if rt.cutover_armed {
                                                rt.swapchain.fail_closed(FallbackReason::AbiMismatch);
                                            }
                                            if rt.capability_errors <= 3 {
                                                crate::log(&format!(
                                                    "host_bridge: CAPABILITY ERROR ({cap_err}); present_mode={} (no silent downgrade)",
                                                    rt.swapchain.present_mode()
                                                ));
                                            }
                                            rt.last_capability_error = Some(cap_err);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    if !skip_native_ue4_3d {
        let orig = ORIG_BEGIN_RENDERING.load(Ordering::Acquire);
        if orig != 0 {
            let f: unsafe extern "system" fn(*mut c_void, *mut c_void, *const c_void) =
                unsafe { core::mem::transmute(orig) };
            unsafe { f(this, canvas, view_family) };
        }
    }
}

/// Installs the opt-in ASE -> `ark_renderer_host.dll` bridge (`EngineFlavor::AseUe45 = 2`)
/// plus optional `ark_swapchain_interop.dll` (`'ARKI'`), `FSlateRHIRenderer::DrawWindows`,
/// and `IDXGISwapChain` hook coordinator.
///
/// Defaults to explicit [`AsePresentMode::ObserverOnly`] unless `ARK_RUST_RENDERER_CUTOVER=1`
/// (or `-arkrustrenderercutover`) is also set. Surfaces `'ARKP'` capability mismatches loudly
/// without silent downgrade, and fails closed to stock D3D11 on any error.
pub fn install() {
    if !requested() || INSTALLED.load(Ordering::Acquire) {
        return;
    }
    let cutover_armed = cutover_requested();
    let dir = crate::exe_dir();
    let env_override = std::env::var(RUST_RENDERER_DLL_ENV).ok();
    let dll_path = resolve_host_dll_path(&dir, env_override.as_deref());
    let subsystem_mask = SubsystemId::SceneExtraction.bit() | SubsystemId::Renderer3D.bit();
    let (session, used_standalone_fallback) = match HostSession::load_and_create_ase_negotiated(
        &dll_path,
        1920,
        1080,
        true,
        subsystem_mask,
    ) {
        Ok(res) => res,
        Err(e) => {
            crate::log(&format!("host_bridge: fail-closed (stock D3D11 preserved): {e}"));
            return;
        }
    };
    if used_standalone_fallback {
        crate::log(
            "host_bridge: ark_renderer_host.dll returned HOST_ERR_PRESENT_UNAVAILABLE (-6) for ASE live_ingress; negotiated EngineFlavor::AseUe45 standalone_gpu (mode=0)",
        );
    }

    let caps = session.capabilities();
    let initial_cap_err = session.require_ase_parity_capability().err();
    if let Some(ref e) = initial_cap_err {
        crate::log(&format!(
            "host_bridge: CAPABILITY MISMATCH at install: {e} (cutover_armed={cutover_armed})"
        ));
    }

    // Optional external `ark_swapchain_interop.dll` ('ARKI'); if absent, built-in
    // `PresentHookController` handles lock-free swapchain coordination seamlessly.
    let interop_env = std::env::var(SWAPCHAIN_INTEROP_DLL_ENV).ok();
    let interop_path = resolve_interop_dll_path(&dir, interop_env.as_deref());
    let interop_cfg = ArkInteropConfigC::new_ase_d3d11(1920, 1080, 2, dxgi_format::B8G8R8A8_UNORM);
    let interop_session = match InteropSession::load_and_create(&interop_path, interop_cfg) {
        Ok(s) => {
            crate::log(&format!(
                "host_bridge: loaded 'ARKI' swapchain interop DLL ({})",
                interop_path.display()
            ));
            Some(s)
        }
        Err(InteropLoadError::DllNotFound(_)) => None,
        Err(e) => {
            crate::log(&format!(
                "host_bridge: optional 'ARKI' DLL failed closed ({e}); using built-in PresentHookController"
            ));
            None
        }
    };

    let mut swapchain = match AseSwapChainCoordinator::new(
        1920,
        1080,
        2,
        InteropFormat::B8G8R8A8Unorm,
        interop_session,
    ) {
        Ok(c) => c,
        Err(e) => {
            crate::log(&format!("host_bridge: swapchain coordinator init failed ({e}); tearing down host"));
            drop(session);
            return;
        }
    };
    swapchain.set_cutover_armed(cutover_armed);
    if initial_cap_err.is_some() && cutover_armed {
        swapchain.fail_closed(FallbackReason::AbiMismatch);
    }

    let base = crate::exe_base();
    let vt_addr = base + rr::FRendererModule_VTable as usize;
    let orig_fn = base + rr::FRendererModule_BeginRenderingViewFamily as usize;
    if let Err(e) = unsafe {
        crate::host::hook_vtable(
            vt_addr,
            64,
            orig_fn,
            hook_begin_rendering_view_family as *const () as usize,
            &ORIG_BEGIN_RENDERING,
        )
    } {
        crate::log(&format!(
            "host_bridge: failed to hook FRendererModule::BeginRenderingViewFamily ({e}); tearing down host"
        ));
        drop(swapchain);
        drop(session);
        return;
    }

    // Hook `FSlateRHIRenderer::DrawWindows` as ASE's D3D11 3D-before-Slate boundary.
    let slate_vt = base + rr::FSlateRHIRenderer_VTable as usize;
    let slate_orig = base + rr::FSlateRHIRenderer_DrawWindows as usize;
    match unsafe {
        crate::host::hook_vtable(
            slate_vt,
            64,
            slate_orig,
            hook_slate_draw_windows as *const () as usize,
            &ORIG_SLATE_DRAW_WINDOWS,
        )
    } {
        Ok(()) => {
            SLATE_HOOKED.store(true, Ordering::Release);
        }
        Err(e) => {
            SLATE_HOOKED.store(false, Ordering::Release);
            if cutover_armed {
                swapchain.fail_closed(FallbackReason::SlateNotReady);
            }
            crate::log(&format!(
                "host_bridge: FSlateRHIRenderer::DrawWindows hook unavailable ({e}); present_mode={}",
                swapchain.present_mode()
            ));
        }
    }

    let host_mode = session.mode().label();
    let has_parity_audit = caps.has_parity_audit_export;
    let has_ase_parity = caps.has_ase_parity_export;
    let initial_present_mode = swapchain.present_mode();
    let snapshot_latch = SnapshotCaptureLatch::from_env();
    let snap_armed = snapshot_latch.is_pending();
    if let Ok(mut guard) = RUNTIME.lock() {
        *guard = Some(LiveBridgeRuntime {
            session,
            cache: AseLiveSceneCache::default(),
            classes: None,
            swapchain,
            snapshot_latch,
            exe_base: base as u64,
            cutover_armed,
            d3d11_device_ptr: 0,
            d3d11_im_context_ptr: 0,
            swap_chain_ptr: 0,
            frames_submitted: 0,
            submit_errors: 0,
            render_errors: 0,
            capability_errors: u64::from(initial_cap_err.is_some()),
            submit_ms_sum: 0.0,
            submit_ms_min: f64::INFINITY,
            submit_ms_max: 0.0,
            render_ms_sum: 0.0,
            last_telemetry: HostTelemetry::default(),
            last_logged_entities: 0,
            last_vulkan_status: if initial_cap_err.is_some() {
                VulkanCompletionStatus::CapabilityMismatch
            } else {
                VulkanCompletionStatus::NotSubmitted
            },
            last_capability_error: initial_cap_err,
            last_frame_skipped_ue4_3d: false,
            pending_vulkan_3d_for_slate: false,
            shared_handle_probed: false,
            shared_handle_status: String::from("pending"),
        });
    }
    INSTALLED.store(true, Ordering::Release);

    // Opt-in ASE real-shader bridge to the shared 'ARKV' v2 Vulkan pass runner.
    // Independent of DirectD3d11BeforeSlate above (untouched); zero-overhead
    // no-op unless ARK_REAL_SHADER_CUTOVER=1 / -arkrealshader is set, and
    // fail-closed to stock D3D11 on any DLL/ABI error.
    let real_shader_armed = real_shader::attach_from_env(&dir);

    crate::log(&format!(
        "host_bridge: active (EngineFlavor::AseUe45={}, ABI={}, host_mode={host_mode}, present_mode={initial_present_mode}, cutover_armed={cutover_armed}, real_shader_armed={real_shader_armed}, slate_hooked={}, arkp_export={has_ase_parity}, parity_audit={has_parity_audit}, dll={}, hooks={}, snapshot_armed={})",
        ASE_ENGINE_FLAVOR,
        HOST_ABI_VERSION,
        SLATE_HOOKED.load(Ordering::Acquire),
        dll_path.display(),
        ASE_BRIDGE_HOOKS.len(),
        snap_armed
    ));
}

/// Drains GPU work, closes exported Slate & Vulkan shared handles, and tears down
/// `ark_renderer_host.dll` + `ark_swapchain_interop.dll` cleanly on payload hot-swap or shutdown (`0` leaks).
pub fn on_deactivate() {
    if !INSTALLED.swap(false, Ordering::AcqRel) {
        return;
    }
    // Flush ASE real-shader receipts, evict imported resources, and destroy
    // the 'ARKV' pipeline before the swapchain/host teardown below.
    real_shader::detach_global();
    SWAPCHAIN_HOOKED.store(false, Ordering::Release);
    SLATE_HOOKED.store(false, Ordering::Release);
    if let Ok(mut guard) = RUNTIME.lock() {
        if let Some(mut rt) = guard.take() {
            let sc_stats = rt.swapchain.controller.stats();
            let submitted = rt.frames_submitted;
            let avg_submit = if submitted > 0 { rt.submit_ms_sum / submitted as f64 } else { 0.0 };
            let min_submit = if submitted > 0 { rt.submit_ms_min } else { 0.0 };
            let avg_render = if submitted > 0 { rt.render_ms_sum / submitted as f64 } else { 0.0 };
            let ism_inst: u64 = rt.cache.ism.iter().map(|b| b.instance_count as u64).sum();
            let (obs_n, cut_n, fail_n) = rt.swapchain.receipt_counts();
            let summary = format!(
                "host_bridge: cleanly destroyed after {submitted} submitted frame(s) (present_mode={}, cutover_armed={}, receipts=obs:{obs_n}/cut:{cut_n}/fail:{fail_n}, submit_ms avg={avg_submit:.3} min={min_submit:.3} max={:.3}, render_ms avg={avg_render:.3}, err=sub:{}/ren:{}/arkp:{}, statics={}, ism={} [inst={ism_inst}], skel={}, lights={}, land={}, luid={}, arki_dll={}, presents={}, shared={}",
                rt.swapchain.present_mode(),
                rt.cutover_armed,
                rt.submit_ms_max,
                rt.submit_errors,
                rt.render_errors,
                rt.capability_errors,
                rt.cache.statics.len(),
                rt.cache.ism.len(),
                rt.cache.skeletal.len(),
                rt.cache.lights.len(),
                rt.cache.landscapes.len(),
                rt.swapchain.d3d_adapter_luid,
                rt.swapchain.interop_session.is_some(),
                sc_stats.total_presents,
                rt.shared_handle_status,
            );
            rt.swapchain.shutdown();
            drop(rt);
            crate::log(&format!("{summary}, live_handles={})", live_win32_handle_count()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::renderer_bridge::size as rs;

    #[test]
    fn default_off_zero_overhead_and_opt_in_gating() {
        assert!(!is_installed());
        assert_eq!(current_present_mode(), AsePresentMode::ObserverOnly);
        assert!(last_frame_receipt().is_none());
        // Must be a pure no-op when default-off (no hooks, no allocations, no panics).
        on_d3d11_device_created();
        assert!(!SWAPCHAIN_HOOKED.load(Ordering::Acquire));

        assert!(!requested_in("ShooterGame.exe -NoBattlEye", None));
        assert!(!requested_in("ShooterGame.exe -NoBattlEye", Some("0")));
        assert!(!requested_in("ShooterGame.exe -NoBattlEye", Some("false")));
        assert!(!requested_in("ShooterGame.exe -arkrustrendererx", None));

        assert!(requested_in("ShooterGame.exe -arkrustrenderer", None));
        assert!(requested_in("ShooterGame.exe -ArkRustRenderer -nosplash", None));
        assert!(requested_in("ShooterGame.exe", Some("1")));
        assert!(requested_in("ShooterGame.exe", Some("true")));
        assert!(requested_in("ShooterGame.exe", Some("YES")));
        assert!(requested_in("ShooterGame.exe", Some(" on ")));

        // Cutover defaults strictly OFF and requires BOTH bridge opt-in AND cutover opt-in.
        assert!(!cutover_requested_in("ShooterGame.exe -arkrustrenderer", None));
        assert!(!cutover_requested_in("ShooterGame.exe", Some("0")));
        assert!(cutover_requested_in("ShooterGame.exe", Some("1")));
        assert!(cutover_requested_in("ShooterGame.exe -arkrustrenderercutover", None));

        assert!(!cutover_armed_in("ShooterGame.exe -arkrustrenderer", None, None));
        assert!(!cutover_armed_in("ShooterGame.exe", None, Some("1")));
        assert!(cutover_armed_in("ShooterGame.exe -arkrustrenderer", None, Some("1")));
        assert!(cutover_armed_in("ShooterGame.exe", Some("1"), Some("1")));

        let exe_dir = PathBuf::from(r"C:\ARK\Win64");
        assert_eq!(
            resolve_host_dll_path(&exe_dir, None),
            PathBuf::from(r"C:\ARK\Win64\ark_renderer_host.dll")
        );
        assert_eq!(
            resolve_host_dll_path(&exe_dir, Some(r"D:\custom\host.dll")),
            PathBuf::from(r"D:\custom\host.dll")
        );
        assert_eq!(
            resolve_interop_dll_path(&exe_dir, None),
            PathBuf::from(r"C:\ARK\Win64\ark_swapchain_interop.dll")
        );
        assert_eq!(
            resolve_interop_dll_path(&exe_dir, Some(r"D:\custom\interop.dll")),
            PathBuf::from(r"D:\custom\interop.dll")
        );
    }

    #[test]
    fn pdb_generated_hooks_and_sizes_are_nonzero() {
        assert_eq!(crate::renderer_bridge::GENERATED_CLASS_COUNT, arkpdb::bindings::RENDERER_SIZES.len());
        assert_eq!(crate::renderer_bridge::GENERATED_FIELD_COUNT, arkpdb::bindings::RENDERER_FIELDS.len());
        assert_eq!(crate::renderer_bridge::GENERATED_VIRTUAL_COUNT, arkpdb::bindings::RENDERER_VIRTUALS.len());
        assert_eq!(
            crate::renderer_bridge::GENERATED_SYMBOL_RVA_COUNT,
            arkpdb::bindings::RENDERER_SYMBOLS.len()
        );
        assert_eq!(rs::FTransform, 48);
        assert_eq!(rs::FInstancedStaticMeshInstanceData, 80);
        assert!(rs::UWorld > 0x400);
        assert!(rs::FSceneView > 0x200);
        assert!(rs::FD3D11Viewport >= 0xC0);
        assert!(rs::USkyLightComponent > 0x300);
        assert!(rs::UExponentialHeightFogComponent > 0x200);
        assert!(rs::ALandscapeProxy > 0x600);
        assert!(rs::USkeletalMesh > 0x200);
        assert!(rs::FSkeletalMeshResource >= 64);
        assert!(rs::FStaticLODModel >= 500);
        assert_eq!(rs::FScalarParameterValue, 28);
        assert_eq!(rs::FVectorParameterValue, 40);
        assert_eq!(rs::FTextureParameterValue, 32);
        assert_eq!(rs::FWeightmapLayerAllocationInfo, 24);
        assert_eq!(rs::FName, 8);
        assert_eq!(rs::FWeakObjectPtr, 8);
        assert_eq!(rs::FUObjectItem, 16);
        assert_ne!(rr::FName_GetNames, 0);
        assert_ne!(rr::GUObjectArray, 0);
        assert_ne!(rr::ALandscapeProxy_ZConstructClass, 0);
        for hook in ASE_BRIDGE_HOOKS {
            assert_ne!(hook.rva, 0, "PDB-generated RVA for {} must be non-zero", hook.name);
            assert!(hook.mangled.starts_with('?'));
        }
    }
}
