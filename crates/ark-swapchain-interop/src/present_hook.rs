//! Lock-free, resize-safe `IDXGISwapChain3::Present` + `ResizeBuffers` state machine,
//! Layer-4 `HotToggle` bypass controller, and `PerFrameCleanupIfSkipRenderer` coordinator.
//!
//! ## Safety invariants
//! - The `Present` hot path performs **zero** heap allocations and acquires **zero** mutexes
//!   (all state transitions use acquire/release atomics).
//! - Any resize failure, `DXGI_ERROR_DEVICE_REMOVED`, adapter LUID mismatch, invalid backbuffer
//!   index, or host render error automatically fails closed to [`CutoverMode::StockUe`].
//! - Every `ResizeBuffers` call monotonically increments `resize_epoch`, invalidating all
//!   previously exported/imported backbuffer and Slate handles before DXGI reallocates buffers.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use crate::{
    validate_buffer_count, validate_surface_dims, AdapterLuid, InteropError, InteropFormat,
    InteropResult,
};

/// Active rendering cutover mode controlled by Layer-4 `HotToggle`.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CutoverMode {
    /// 100% stock Unreal Engine rendering (`0.0 ms` interop overhead, fail-closed safe state).
    StockUe = 0,
    /// Rust renderer runs offscreen / shadow-preview alongside stock UE Present for live A/B diffing.
    ShadowPreview = 1,
    /// Full cutover: UE 3D skipped (`PerFrameCleanupIfSkipRenderer`), Rust 3D + native UE Slate composite presented directly.
    FullCutoverWithSlate = 2,
}

impl CutoverMode {
    #[inline]
    pub const fn from_u32(v: u32) -> Option<Self> {
        match v {
            0 => Some(Self::StockUe),
            1 => Some(Self::ShadowPreview),
            2 => Some(Self::FullCutoverWithSlate),
            _ => None,
        }
    }
}

/// Machine-readable reason explaining why the controller bypassed or fell back to [`CutoverMode::StockUe`].
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FallbackReason {
    None = 0,
    DeviceRemoved = 1,
    LuidMismatch = 2,
    ResizeInProgress = 3,
    ResizeFailed = 4,
    ImportFailed = 5,
    AbiMismatch = 6,
    ManualToggle = 7,
    HostRenderError = 8,
    BackbufferOutOfRange = 9,
    SlateNotReady = 10,
}

impl FallbackReason {
    #[inline]
    pub const fn from_u32(v: u32) -> Self {
        match v {
            0 => Self::None,
            1 => Self::DeviceRemoved,
            2 => Self::LuidMismatch,
            3 => Self::ResizeInProgress,
            4 => Self::ResizeFailed,
            5 => Self::ImportFailed,
            6 => Self::AbiMismatch,
            7 => Self::ManualToggle,
            8 => Self::HostRenderError,
            9 => Self::BackbufferOutOfRange,
            10 => Self::SlateNotReady,
            _ => Self::HostRenderError,
        }
    }
}

/// Immutable snapshot of active swapchain geometry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SwapChainGeometry {
    pub width: u32,
    pub height: u32,
    pub buffer_count: u32,
    pub format: InteropFormat,
    pub epoch: u64,
}

/// Token issued by [`PresentHookController::begin_resize_buffers`] and consumed by
/// [`PresentHookController::complete_resize_buffers`] to prevent stale resize races.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResizeToken {
    pub epoch: u64,
    pub new_width: u32,
    pub new_height: u32,
    pub new_buffer_count: u32,
    pub new_format: InteropFormat,
}

/// Per-frame instruction returned by [`PresentHookController::begin_present`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresentDecision {
    /// Pass straight through to stock UE `IDXGISwapChain3::Present`.
    PassThroughStockUe {
        reason: FallbackReason,
        epoch: u64,
    },
    /// Execute Rust renderer in shadow-preview mode while stock UE presents the real swapchain.
    RunShadowPreview {
        epoch: u64,
        backbuffer_index: u32,
    },
    /// Execute full Rust 3D + native UE Slate composite directly onto the active backbuffer.
    RunFullCutoverWithSlate {
        epoch: u64,
        backbuffer_index: u32,
        /// `true` if `BeginRenderingViewFamily` skipped UE 3D and `PerFrameCleanupIfSkipRenderer`
        /// has been armed for this frame.
        skip_renderer_cleanup_armed: bool,
    },
}

/// Outcome reported back to [`PresentHookController::complete_present`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresentOutcome {
    Ok,
    ImportFailed,
    HostRenderError,
    DeviceRemoved,
}

/// Telemetry counters exposed to diagnostics & C-ABI.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PresentHookStats {
    pub active_mode: u32,
    pub desired_mode: u32,
    pub last_fallback_reason: u32,
    pub resize_epoch: u64,
    pub width: u32,
    pub height: u32,
    pub buffer_count: u32,
    pub dxgi_format: u32,
    pub luid_verified: bool,
    pub device_removed: bool,
    pub resize_in_progress: bool,
    pub skip_cleanup_pending: bool,
    pub total_presents: u64,
    pub stock_bypasses: u64,
    pub shadow_frames: u64,
    pub cutover_frames: u64,
    pub fallback_events: u64,
    pub skip_cleanup_acks: u64,
}

/// Lock-free SwapChain Present / ResizeBuffers controller + `HotToggle` & skip-renderer coordinator.
pub struct PresentHookController {
    active_mode: AtomicU32,
    desired_mode: AtomicU32,
    last_fallback_reason: AtomicU32,
    resize_epoch: AtomicU64,
    width: AtomicU32,
    height: AtomicU32,
    buffer_count: AtomicU32,
    dxgi_format: AtomicU32,
    luid_verified: AtomicBool,
    slate_ready: AtomicBool,
    device_removed: AtomicBool,
    resize_in_progress: AtomicBool,
    skip_cleanup_pending: AtomicBool,
    total_presents: AtomicU64,
    stock_bypasses: AtomicU64,
    shadow_frames: AtomicU64,
    cutover_frames: AtomicU64,
    fallback_events: AtomicU64,
    skip_cleanup_acks: AtomicU64,
}

impl PresentHookController {
    /// Creates a new controller initialized safely in [`CutoverMode::StockUe`] until
    /// adapter LUID matching is verified and `HotToggle` advances the mode.
    pub fn new(
        width: u32,
        height: u32,
        buffer_count: u32,
        format: InteropFormat,
    ) -> InteropResult<Self> {
        validate_surface_dims(width, height)?;
        validate_buffer_count(buffer_count)?;
        Ok(Self {
            active_mode: AtomicU32::new(CutoverMode::StockUe as u32),
            desired_mode: AtomicU32::new(CutoverMode::StockUe as u32),
            last_fallback_reason: AtomicU32::new(FallbackReason::None as u32),
            resize_epoch: AtomicU64::new(1),
            width: AtomicU32::new(width),
            height: AtomicU32::new(height),
            buffer_count: AtomicU32::new(buffer_count),
            dxgi_format: AtomicU32::new(format.as_dxgi()),
            luid_verified: AtomicBool::new(false),
            slate_ready: AtomicBool::new(false),
            device_removed: AtomicBool::new(false),
            resize_in_progress: AtomicBool::new(false),
            skip_cleanup_pending: AtomicBool::new(false),
            total_presents: AtomicU64::new(0),
            stock_bypasses: AtomicU64::new(0),
            shadow_frames: AtomicU64::new(0),
            cutover_frames: AtomicU64::new(0),
            fallback_events: AtomicU64::new(0),
            skip_cleanup_acks: AtomicU64::new(0),
        })
    }

    /// Verifies D3D and Vulkan adapter LUIDs strictly; on mismatch or zero LUID, latches
    /// fail-closed fallback to [`CutoverMode::StockUe`].
    pub fn verify_adapter_luid(
        &self,
        d3d_luid: AdapterLuid,
        vk_luid: AdapterLuid,
    ) -> InteropResult<()> {
        if d3d_luid.is_zero() || vk_luid.is_zero() {
            self.luid_verified.store(false, Ordering::Release);
            self.latch_fallback(FallbackReason::LuidMismatch);
            return Err(InteropError::ZeroLuid);
        }
        if !d3d_luid.matches_strict(vk_luid) {
            self.luid_verified.store(false, Ordering::Release);
            self.latch_fallback(FallbackReason::LuidMismatch);
            return Err(InteropError::LuidMismatch {
                expected: d3d_luid,
                actual: vk_luid,
            });
        }
        self.luid_verified.store(true, Ordering::Release);
        Ok(())
    }

    /// Marks whether the shared Slate overlay surface has been exported & imported for the current epoch.
    pub fn set_slate_ready(&self, ready: bool) {
        self.slate_ready.store(ready, Ordering::Release);
    }

    /// Requests a Layer-4 `HotToggle` mode transition (`StockUe` <-> `ShadowPreview` <-> `FullCutoverWithSlate`).
    ///
    /// Fails closed (returns `Ok(CutoverMode::StockUe)` or error) if `device_removed` is set or
    /// adapter LUID has not yet been verified.
    pub fn set_hot_toggle(&self, requested: CutoverMode) -> InteropResult<CutoverMode> {
        self.desired_mode.store(requested as u32, Ordering::Release);

        if requested == CutoverMode::StockUe {
            self.active_mode
                .store(CutoverMode::StockUe as u32, Ordering::Release);
            self.last_fallback_reason
                .store(FallbackReason::ManualToggle as u32, Ordering::Release);
            self.skip_cleanup_pending.store(false, Ordering::Release);
            return Ok(CutoverMode::StockUe);
        }

        if self.device_removed.load(Ordering::Acquire) {
            self.latch_fallback(FallbackReason::DeviceRemoved);
            return Err(InteropError::DeviceRemoved);
        }

        if !self.luid_verified.load(Ordering::Acquire) {
            self.latch_fallback(FallbackReason::LuidMismatch);
            return Err(InteropError::LuidMismatch {
                expected: AdapterLuid::ZERO,
                actual: AdapterLuid::ZERO,
            });
        }

        if self.resize_in_progress.load(Ordering::Acquire) {
            // Stay safely in StockUe until `complete_resize_buffers` restores `desired_mode`.
            self.active_mode
                .store(CutoverMode::StockUe as u32, Ordering::Release);
            return Ok(CutoverMode::StockUe);
        }

        self.active_mode.store(requested as u32, Ordering::Release);
        self.last_fallback_reason
            .store(FallbackReason::None as u32, Ordering::Release);
        Ok(requested)
    }

    /// Queries whether `FRendererModule::BeginRenderingViewFamily` should skip UE's 3D RDG submission
    /// and schedule `PerFrameCleanupIfSkipRenderer`.
    #[inline]
    pub fn should_skip_ue_3d(&self) -> bool {
        !self.device_removed.load(Ordering::Acquire)
            && !self.resize_in_progress.load(Ordering::Acquire)
            && self.luid_verified.load(Ordering::Acquire)
            && self.slate_ready.load(Ordering::Acquire)
            && self.active_mode.load(Ordering::Acquire) == CutoverMode::FullCutoverWithSlate as u32
    }

    /// Called by `BeginRenderingViewFamily` right before invoking UE's `PerFrameCleanupIfSkipRenderer`
    /// so `Present` knows the UE 3D pass was intentionally skipped for this frame.
    pub fn arm_skip_renderer_cleanup(&self) -> bool {
        if !self.should_skip_ue_3d() {
            return false;
        }
        self.skip_cleanup_pending.store(true, Ordering::Release);
        true
    }

    /// Acknowledges completion of `PerFrameCleanupIfSkipRenderer` on the GameThread.
    pub fn ack_skip_renderer_cleanup(&self) {
        if self.skip_cleanup_pending.swap(false, Ordering::AcqRel) {
            self.skip_cleanup_acks.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Lock-free `IDXGISwapChain3::Present` entry decision.
    pub fn begin_present(&self, backbuffer_index: u32) -> PresentDecision {
        self.total_presents.fetch_add(1, Ordering::Relaxed);
        let epoch = self.resize_epoch.load(Ordering::Acquire);

        if self.device_removed.load(Ordering::Acquire) {
            self.stock_bypasses.fetch_add(1, Ordering::Relaxed);
            return PresentDecision::PassThroughStockUe {
                reason: FallbackReason::DeviceRemoved,
                epoch,
            };
        }

        if self.resize_in_progress.load(Ordering::Acquire) {
            self.stock_bypasses.fetch_add(1, Ordering::Relaxed);
            return PresentDecision::PassThroughStockUe {
                reason: FallbackReason::ResizeInProgress,
                epoch,
            };
        }

        let mode = CutoverMode::from_u32(self.active_mode.load(Ordering::Acquire))
            .unwrap_or(CutoverMode::StockUe);
        if mode == CutoverMode::StockUe {
            self.stock_bypasses.fetch_add(1, Ordering::Relaxed);
            return PresentDecision::PassThroughStockUe {
                reason: FallbackReason::from_u32(self.last_fallback_reason.load(Ordering::Acquire)),
                epoch,
            };
        }

        if !self.luid_verified.load(Ordering::Acquire) {
            self.latch_fallback(FallbackReason::LuidMismatch);
            self.stock_bypasses.fetch_add(1, Ordering::Relaxed);
            return PresentDecision::PassThroughStockUe {
                reason: FallbackReason::LuidMismatch,
                epoch,
            };
        }

        let buf_count = self.buffer_count.load(Ordering::Acquire);
        if backbuffer_index >= buf_count {
            self.latch_fallback(FallbackReason::BackbufferOutOfRange);
            self.stock_bypasses.fetch_add(1, Ordering::Relaxed);
            return PresentDecision::PassThroughStockUe {
                reason: FallbackReason::BackbufferOutOfRange,
                epoch,
            };
        }

        match mode {
            CutoverMode::StockUe => {
                self.stock_bypasses.fetch_add(1, Ordering::Relaxed);
                PresentDecision::PassThroughStockUe {
                    reason: FallbackReason::None,
                    epoch,
                }
            }
            CutoverMode::ShadowPreview => {
                self.shadow_frames.fetch_add(1, Ordering::Relaxed);
                PresentDecision::RunShadowPreview {
                    epoch,
                    backbuffer_index,
                }
            }
            CutoverMode::FullCutoverWithSlate => {
                if !self.slate_ready.load(Ordering::Acquire) {
                    // Fail closed for this frame without permanently killing desired mode if Slate
                    // is still re-importing right after resize.
                    self.stock_bypasses.fetch_add(1, Ordering::Relaxed);
                    return PresentDecision::PassThroughStockUe {
                        reason: FallbackReason::SlateNotReady,
                        epoch,
                    };
                }
                let cleanup_armed = self.skip_cleanup_pending.load(Ordering::Acquire);
                self.cutover_frames.fetch_add(1, Ordering::Relaxed);
                PresentDecision::RunFullCutoverWithSlate {
                    epoch,
                    backbuffer_index,
                    skip_renderer_cleanup_armed: cleanup_armed,
                }
            }
        }
    }

    /// Reports the completion status of the active `Present` hook execution.
    /// Any error immediately latches fail-closed fallback to [`CutoverMode::StockUe`].
    pub fn complete_present(&self, outcome: PresentOutcome) {
        match outcome {
            PresentOutcome::Ok => {}
            PresentOutcome::ImportFailed => self.latch_fallback(FallbackReason::ImportFailed),
            PresentOutcome::HostRenderError => self.latch_fallback(FallbackReason::HostRenderError),
            PresentOutcome::DeviceRemoved => self.trigger_device_removed(),
        }
    }

    /// Called at the start of `IDXGISwapChain::ResizeBuffers` before calling DXGI's real
    /// `ResizeBuffers`.
    ///
    /// Atomically:
    /// 1. Marks `resize_in_progress = true` and drops `active_mode` to `StockUe`
    /// 2. Invalidates `slate_ready = false` and clears `skip_cleanup_pending`
    /// 3. Bumps `resize_epoch` monotonically so all imported handles from the old epoch are stale
    pub fn begin_resize_buffers(
        &self,
        new_width: u32,
        new_height: u32,
        new_buffer_count: u32,
        new_format: InteropFormat,
    ) -> InteropResult<ResizeToken> {
        validate_surface_dims(new_width, new_height)?;
        validate_buffer_count(new_buffer_count)?;

        self.resize_in_progress.store(true, Ordering::Release);
        self.slate_ready.store(false, Ordering::Release);
        self.skip_cleanup_pending.store(false, Ordering::Release);
        self.active_mode
            .store(CutoverMode::StockUe as u32, Ordering::Release);
        let epoch = self.resize_epoch.fetch_add(1, Ordering::AcqRel) + 1;

        Ok(ResizeToken {
            epoch,
            new_width,
            new_height,
            new_buffer_count,
            new_format,
        })
    }

    /// Completes a resize started by [`Self::begin_resize_buffers`].
    ///
    /// Updates dimensions and backbuffer count (supporting 2 <-> 3 <-> 4 buffer transitions).
    /// Restores `desired_mode` only when `succeeded && luid_ok && !device_removed`; otherwise
    /// fails closed to [`CutoverMode::StockUe`].
    pub fn complete_resize_buffers(
        &self,
        token: ResizeToken,
        succeeded: bool,
        luid_ok: bool,
    ) -> InteropResult<SwapChainGeometry> {
        let current_epoch = self.resize_epoch.load(Ordering::Acquire);
        if !self.resize_in_progress.load(Ordering::Acquire) || token.epoch != current_epoch {
            return Err(InteropError::ResizeEpochStale {
                expected: current_epoch,
                actual: token.epoch,
            });
        }

        if !succeeded {
            self.resize_in_progress.store(false, Ordering::Release);
            self.latch_fallback(FallbackReason::ResizeFailed);
            return Err(InteropError::DeviceRemoved);
        }

        self.width.store(token.new_width, Ordering::Release);
        self.height.store(token.new_height, Ordering::Release);
        self.buffer_count
            .store(token.new_buffer_count, Ordering::Release);
        self.dxgi_format
            .store(token.new_format.as_dxgi(), Ordering::Release);

        if !luid_ok {
            self.luid_verified.store(false, Ordering::Release);
            self.resize_in_progress.store(false, Ordering::Release);
            self.latch_fallback(FallbackReason::LuidMismatch);
            return Err(InteropError::LuidMismatch {
                expected: AdapterLuid::ZERO,
                actual: AdapterLuid::ZERO,
            });
        }

        self.luid_verified.store(true, Ordering::Release);
        self.resize_in_progress.store(false, Ordering::Release);

        if self.device_removed.load(Ordering::Acquire) {
            self.latch_fallback(FallbackReason::DeviceRemoved);
        } else {
            let desired = self.desired_mode.load(Ordering::Acquire);
            self.active_mode.store(desired, Ordering::Release);
            if desired != CutoverMode::StockUe as u32 {
                self.last_fallback_reason
                    .store(FallbackReason::None as u32, Ordering::Release);
            }
        }

        Ok(self.geometry())
    }

    /// Latches permanent `DXGI_ERROR_DEVICE_REMOVED` fail-closed state until explicit recovery.
    pub fn trigger_device_removed(&self) {
        self.device_removed.store(true, Ordering::Release);
        self.slate_ready.store(false, Ordering::Release);
        self.latch_fallback(FallbackReason::DeviceRemoved);
    }

    /// Clears `device_removed` after a new device/swapchain has been rebuilt and LUID re-verified.
    pub fn recover_after_device_reset(
        &self,
        d3d_luid: AdapterLuid,
        vk_luid: AdapterLuid,
    ) -> InteropResult<()> {
        self.verify_adapter_luid(d3d_luid, vk_luid)?;
        self.device_removed.store(false, Ordering::Release);
        self.last_fallback_reason
            .store(FallbackReason::None as u32, Ordering::Release);
        Ok(())
    }

    #[inline]
    fn latch_fallback(&self, reason: FallbackReason) {
        self.active_mode
            .store(CutoverMode::StockUe as u32, Ordering::Release);
        self.skip_cleanup_pending.store(false, Ordering::Release);
        self.last_fallback_reason
            .store(reason as u32, Ordering::Release);
        self.fallback_events.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub fn active_mode(&self) -> CutoverMode {
        CutoverMode::from_u32(self.active_mode.load(Ordering::Acquire))
            .unwrap_or(CutoverMode::StockUe)
    }

    #[inline]
    pub fn resize_epoch(&self) -> u64 {
        self.resize_epoch.load(Ordering::Acquire)
    }

    #[inline]
    pub fn geometry(&self) -> SwapChainGeometry {
        let raw_fmt = self.dxgi_format.load(Ordering::Acquire);
        SwapChainGeometry {
            width: self.width.load(Ordering::Acquire),
            height: self.height.load(Ordering::Acquire),
            buffer_count: self.buffer_count.load(Ordering::Acquire),
            format: InteropFormat::from_dxgi(raw_fmt).unwrap_or(InteropFormat::R8G8B8A8Unorm),
            epoch: self.resize_epoch.load(Ordering::Acquire),
        }
    }

    pub fn stats(&self) -> PresentHookStats {
        PresentHookStats {
            active_mode: self.active_mode.load(Ordering::Acquire),
            desired_mode: self.desired_mode.load(Ordering::Acquire),
            last_fallback_reason: self.last_fallback_reason.load(Ordering::Acquire),
            resize_epoch: self.resize_epoch.load(Ordering::Acquire),
            width: self.width.load(Ordering::Acquire),
            height: self.height.load(Ordering::Acquire),
            buffer_count: self.buffer_count.load(Ordering::Acquire),
            dxgi_format: self.dxgi_format.load(Ordering::Acquire),
            luid_verified: self.luid_verified.load(Ordering::Acquire),
            device_removed: self.device_removed.load(Ordering::Acquire),
            resize_in_progress: self.resize_in_progress.load(Ordering::Acquire),
            skip_cleanup_pending: self.skip_cleanup_pending.load(Ordering::Acquire),
            total_presents: self.total_presents.load(Ordering::Relaxed),
            stock_bypasses: self.stock_bypasses.load(Ordering::Relaxed),
            shadow_frames: self.shadow_frames.load(Ordering::Relaxed),
            cutover_frames: self.cutover_frames.load(Ordering::Relaxed),
            fallback_events: self.fallback_events.load(Ordering::Relaxed),
            skip_cleanup_acks: self.skip_cleanup_acks.load(Ordering::Relaxed),
        }
    }
}
