//! Standalone Phase 2E D3D12/D3D11 ↔ Vulkan shared-handle Slate HUD interop
//! and lock-free `IDXGISwapChain3::Present`/`ResizeBuffers` cutover engine.
//!
//! Designed for both **ASA (UE 5.8.3, D3D12)** and **ASE (UE 4.5, D3D11)** with zero
//! workspace overlap against `ark-vk-renderer`, `ark-renderer-host`, or `ark-ue-bridge`.
//!
//! ## Modules
//! - [`d3d12_export`]: D3D12 shared Slate overlay, backbuffer sharing, and shared timeline fence exporter.
//! - [`d3d11_export`]: D3D11 shared Slate texture (`IDXGIResource1::CreateSharedHandle`) and keyed-mutex exporter for ASE.
//! - [`vk_import`]: Raw `ash` `VK_KHR_external_memory_win32` + `VK_KHR_external_semaphore_win32` importer with strict LUID matching.
//! - [`present_hook`]: Lock-free, resize-safe `Present`/`ResizeBuffers` state machine, `HotToggle` bypass, fail-closed fallback, and `PerFrameCleanupIfSkipRenderer` coordination.
//! - [`cabi`]: `#[repr(C)]` `ark_interop_*` FFI surface for direct linking from `ark-renderer-host` and `asa-client-prof`.

pub mod cabi;
pub mod d3d11_export;
pub mod d3d12_export;
pub mod present_hook;
pub mod vk_import;

use std::fmt;
use std::sync::atomic::{AtomicIsize, Ordering};

use ash::vk;

/// FourCC magic `'ARKI'` for `ark-swapchain-interop` C-ABI handshakes.
pub const INTEROP_ABI_MAGIC: u32 = u32::from_le_bytes(*b"ARKI");

/// Monotonic C-ABI version bumped on any layout change.
pub const INTEROP_ABI_VERSION: u32 = 1;

/// Engine flavor identifiers matching `ark-vk-renderer` / `ark-ue-bridge`.
pub const ENGINE_FLAVOR_ASA_UE58: u32 = 1;
pub const ENGINE_FLAVOR_ASE_UE45: u32 = 2;

/// DXGI format constants used across D3D12, D3D11, and `SlateCompositeHandoff`.
pub mod dxgi_format {
    pub const UNKNOWN: u32 = 0;
    pub const R16G16B16A16_FLOAT: u32 = 10;
    pub const R10G10B10A2_UNORM: u32 = 24;
    pub const R8G8B8A8_UNORM: u32 = 28;
    pub const R8G8B8A8_UNORM_SRGB: u32 = 29;
    pub const B8G8R8A8_UNORM: u32 = 87;
    pub const B8G8R8A8_UNORM_SRGB: u32 = 91;
}

/// Global counter tracking currently open RAII [`OwnedWin32Handle`] instances.
/// Used by unit and GPU integration tests to verify `0` handle leaks across resize cycles.
static LIVE_WIN32_HANDLES: AtomicIsize = AtomicIsize::new(0);

/// Returns the number of live [`OwnedWin32Handle`] objects currently owned by this crate.
#[inline]
pub fn live_win32_handle_count() -> isize {
    LIVE_WIN32_HANDLES.load(Ordering::Acquire)
}

/// 64-bit Windows adapter LUID (`LUID { LowPart: u32, HighPart: i32 }`) in canonical
/// little-endian 8-byte form matching Vulkan `VkPhysicalDeviceIDProperties::deviceLUID`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct AdapterLuid(pub [u8; 8]);

impl AdapterLuid {
    pub const ZERO: Self = Self([0; 8]);

    /// Constructs a canonical LUID from Windows `(LowPart, HighPart)`.
    #[inline]
    pub const fn from_parts(low_part: u32, high_part: i32) -> Self {
        let lo = low_part.to_le_bytes();
        let hi = high_part.to_le_bytes();
        Self([lo[0], lo[1], lo[2], lo[3], hi[0], hi[1], hi[2], hi[3]])
    }

    /// Constructs a canonical LUID from a packed little-endian `u64`.
    #[inline]
    pub const fn from_u64(raw: u64) -> Self {
        Self(raw.to_le_bytes())
    }

    /// Returns `(LowPart, HighPart)`.
    #[inline]
    pub const fn to_parts(self) -> (u32, i32) {
        let lo = u32::from_le_bytes([self.0[0], self.0[1], self.0[2], self.0[3]]);
        let hi = i32::from_le_bytes([self.0[4], self.0[5], self.0[6], self.0[7]]);
        (lo, hi)
    }

    /// Returns the packed little-endian `u64` representation.
    #[inline]
    pub const fn to_u64(self) -> u64 {
        u64::from_le_bytes(self.0)
    }

    /// Returns `true` when the LUID is all zeroes (invalid / uninitialized).
    #[inline]
    pub const fn is_zero(self) -> bool {
        self.to_u64() == 0
    }

    /// Strict fail-closed adapter equality: both LUIDs must be non-zero and identical.
    #[inline]
    pub const fn matches_strict(self, other: Self) -> bool {
        !self.is_zero() && !other.is_zero() && self.to_u64() == other.to_u64()
    }
}

impl fmt::Display for AdapterLuid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (lo, hi) = self.to_parts();
        write!(f, "LUID({hi:#010x}:{lo:#010x})")
    }
}

/// Supported pixel formats for shared Slate overlays and swapchain backbuffers.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum InteropFormat {
    R8G8B8A8Unorm = dxgi_format::R8G8B8A8_UNORM,
    R8G8B8A8UnormSrgb = dxgi_format::R8G8B8A8_UNORM_SRGB,
    B8G8R8A8Unorm = dxgi_format::B8G8R8A8_UNORM,
    B8G8R8A8UnormSrgb = dxgi_format::B8G8R8A8_UNORM_SRGB,
    R10G10B10A2Unorm = dxgi_format::R10G10B10A2_UNORM,
    R16G16B16A16Float = dxgi_format::R16G16B16A16_FLOAT,
}

impl InteropFormat {
    /// Parses a raw `DXGI_FORMAT` integer into a supported [`InteropFormat`].
    #[inline]
    pub const fn from_dxgi(raw: u32) -> Option<Self> {
        match raw {
            dxgi_format::R8G8B8A8_UNORM => Some(Self::R8G8B8A8Unorm),
            dxgi_format::R8G8B8A8_UNORM_SRGB => Some(Self::R8G8B8A8UnormSrgb),
            dxgi_format::B8G8R8A8_UNORM => Some(Self::B8G8R8A8Unorm),
            dxgi_format::B8G8R8A8_UNORM_SRGB => Some(Self::B8G8R8A8UnormSrgb),
            dxgi_format::R10G10B10A2_UNORM => Some(Self::R10G10B10A2Unorm),
            dxgi_format::R16G16B16A16_FLOAT => Some(Self::R16G16B16A16Float),
            _ => None,
        }
    }

    /// Returns the raw `DXGI_FORMAT` numeric value.
    #[inline]
    pub const fn as_dxgi(self) -> u32 {
        self as u32
    }

    /// Returns the matching Vulkan `vk::Format`.
    #[inline]
    pub const fn as_vk(self) -> vk::Format {
        match self {
            Self::R8G8B8A8Unorm => vk::Format::R8G8B8A8_UNORM,
            Self::R8G8B8A8UnormSrgb => vk::Format::R8G8B8A8_SRGB,
            Self::B8G8R8A8Unorm => vk::Format::B8G8R8A8_UNORM,
            Self::B8G8R8A8UnormSrgb => vk::Format::B8G8R8A8_SRGB,
            Self::R10G10B10A2Unorm => vk::Format::A2B10G10R10_UNORM_PACK32,
            Self::R16G16B16A16Float => vk::Format::R16G16B16A16_SFLOAT,
        }
    }

    /// Bytes per pixel for tightly packed 2D textures.
    #[inline]
    pub const fn bytes_per_pixel(self) -> u32 {
        match self {
            Self::R16G16B16A16Float => 8,
            Self::R8G8B8A8Unorm
            | Self::R8G8B8A8UnormSrgb
            | Self::B8G8R8A8Unorm
            | Self::B8G8R8A8UnormSrgb
            | Self::R10G10B10A2Unorm => 4,
        }
    }
}

/// Identifies the originating Win32 NT handle type for Vulkan external memory/semaphore import.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SharedHandleKind {
    D3d12Resource = 1,
    D3d11Texture = 2,
    D3d12Fence = 3,
}

impl SharedHandleKind {
    /// Returns the matching `vk::ExternalMemoryHandleTypeFlags` for image handles.
    #[inline]
    pub const fn as_vk_memory_handle_type(self) -> Option<vk::ExternalMemoryHandleTypeFlags> {
        match self {
            Self::D3d12Resource => Some(vk::ExternalMemoryHandleTypeFlags::D3D12_RESOURCE),
            Self::D3d11Texture => Some(vk::ExternalMemoryHandleTypeFlags::D3D11_TEXTURE),
            Self::D3d12Fence => None,
        }
    }

    /// Returns the matching `vk::ExternalSemaphoreHandleTypeFlags` for fence handles.
    #[inline]
    pub const fn as_vk_semaphore_handle_type(self) -> Option<vk::ExternalSemaphoreHandleTypeFlags> {
        match self {
            Self::D3d12Fence => Some(vk::ExternalSemaphoreHandleTypeFlags::D3D12_FENCE),
            Self::D3d12Resource | Self::D3d11Texture => None,
        }
    }
}

/// Errors produced by the swapchain & Slate interop layer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InteropError {
    InvalidDimensions { width: u32, height: u32 },
    InvalidBufferCount(u32),
    UnsupportedFormat(u32),
    NullHandle,
    LuidMismatch { expected: AdapterLuid, actual: AdapterLuid },
    ZeroLuid,
    MissingVulkanExtension(&'static str),
    NoMatchingMemoryType,
    ResizeEpochStale { expected: u64, actual: u64 },
    DeviceRemoved,
    KeyedMutexTimeout { key: u64, timeout_ms: u32 },
    PlatformUnsupported(&'static str),
    Win32Api { api: &'static str, code: i32 },
    VulkanApi { api: &'static str, code: i32 },
}

impl fmt::Display for InteropError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDimensions { width, height } => {
                write!(f, "invalid surface dimensions {width}x{height}")
            }
            Self::InvalidBufferCount(n) => {
                write!(f, "invalid swapchain backbuffer count {n} (expected 2..=4)")
            }
            Self::UnsupportedFormat(fmt_id) => {
                write!(f, "unsupported DXGI_FORMAT {fmt_id}")
            }
            Self::NullHandle => write!(f, "null or invalid Win32 shared handle"),
            Self::LuidMismatch { expected, actual } => {
                write!(f, "adapter LUID mismatch: expected {expected}, got {actual}")
            }
            Self::ZeroLuid => write!(f, "adapter LUID is zero / uninitialized"),
            Self::MissingVulkanExtension(ext) => {
                write!(f, "missing required Vulkan extension {ext}")
            }
            Self::NoMatchingMemoryType => {
                write!(f, "no Vulkan memory type compatible with external Win32 handle")
            }
            Self::ResizeEpochStale { expected, actual } => {
                write!(f, "stale resize epoch: expected {expected}, got {actual}")
            }
            Self::DeviceRemoved => write!(f, "DXGI/D3D device removed or reset"),
            Self::KeyedMutexTimeout { key, timeout_ms } => {
                write!(f, "DXGI keyed mutex acquire timed out (key={key}, timeout={timeout_ms}ms)")
            }
            Self::PlatformUnsupported(msg) => write!(f, "platform unsupported: {msg}"),
            Self::Win32Api { api, code } => write!(f, "Win32 API {api} failed (HRESULT/err={code:#010x})"),
            Self::VulkanApi { api, code } => write!(f, "Vulkan API {api} failed (VkResult={code})"),
        }
    }
}

impl std::error::Error for InteropError {}

pub type InteropResult<T> = Result<T, InteropError>;

/// Closing strategy for [`OwnedWin32Handle`] so offline unit tests can exercise RAII
/// leak detection without passing fake handles to `kernel32!CloseHandle`.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HandleCloseMode {
    /// Real Win32 NT handle closed via `windows::Win32::Foundation::CloseHandle`.
    Win32CloseHandle,
    /// Synthetic handle for offline unit tests (increments/decrements leak counter only).
    MockNoOsClose,
}

/// RAII wrapper around a Win32 NT `HANDLE` returned by `CreateSharedHandle`.
///
/// Guarantees deterministic `CloseHandle` teardown on drop and tracks live handle counts via
/// [`live_win32_handle_count`] so tests prove `0` handle leaks across resize cycles.
#[derive(Debug)]
pub struct OwnedWin32Handle {
    raw: isize,
    kind: SharedHandleKind,
    #[cfg_attr(not(windows), allow(dead_code))]
    mode: HandleCloseMode,
}

// Safety: Win32 NT shared handles are process-global kernel object identifiers safe to
// send/share across threads (synchronization of GPU contents is handled via fences/keyed mutex).
unsafe impl Send for OwnedWin32Handle {}
unsafe impl Sync for OwnedWin32Handle {}

impl OwnedWin32Handle {
    /// Takes ownership of a real Win32 NT handle returned by `CreateSharedHandle`.
    ///
    /// # Safety
    /// `raw` must be a valid, owned Win32 NT handle that has not already been closed.
    pub unsafe fn from_raw_win32(raw: isize, kind: SharedHandleKind) -> InteropResult<Self> {
        if raw == 0 || raw == -1 {
            return Err(InteropError::NullHandle);
        }
        LIVE_WIN32_HANDLES.fetch_add(1, Ordering::AcqRel);
        Ok(Self {
            raw,
            kind,
            mode: HandleCloseMode::Win32CloseHandle,
        })
    }

    /// Creates a synthetic RAII handle for offline CPU-only tests (never calls OS `CloseHandle`).
    pub fn new_mock(raw: isize, kind: SharedHandleKind) -> InteropResult<Self> {
        if raw == 0 || raw == -1 {
            return Err(InteropError::NullHandle);
        }
        LIVE_WIN32_HANDLES.fetch_add(1, Ordering::AcqRel);
        Ok(Self {
            raw,
            kind,
            mode: HandleCloseMode::MockNoOsClose,
        })
    }

    /// Raw handle value as `isize` (`HANDLE`).
    #[inline]
    pub const fn as_raw_isize(&self) -> isize {
        self.raw
    }

    /// Raw handle value as `u64` (matches `SlateCompositeHandoff::shared_handle_raw`).
    #[inline]
    pub const fn as_raw_u64(&self) -> u64 {
        self.raw as u64
    }

    /// Raw handle value as `*mut core::ffi::c_void` for Vulkan Win32 structs.
    #[inline]
    pub const fn as_void_ptr(&self) -> *mut core::ffi::c_void {
        self.raw as *mut core::ffi::c_void
    }

    /// Kind of Win32 shared handle.
    #[inline]
    pub const fn kind(&self) -> SharedHandleKind {
        self.kind
    }

    /// Explicitly closes and consumes the handle.
    pub fn close(self) {
        drop(self);
    }
}

impl Drop for OwnedWin32Handle {
    fn drop(&mut self) {
        if self.raw != 0 && self.raw != -1 {
            #[cfg(windows)]
            if self.mode == HandleCloseMode::Win32CloseHandle {
                use windows::Win32::Foundation::{CloseHandle, HANDLE};
                unsafe {
                    let _ = CloseHandle(HANDLE(self.raw as *mut core::ffi::c_void));
                }
            }
            self.raw = 0;
            LIVE_WIN32_HANDLES.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

/// Exact binary-compatible mirror of `ark_vk_renderer::scene_abi::SlateCompositeDesc`
/// so Phase 2E hands off shared DX12/D3D11 Slate textures into `ark-vk-renderer` with zero translation.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SlateCompositeHandoff {
    /// Win32 NT `HANDLE` from `ID3D12Device::CreateSharedHandle` or `IDXGIResource1::CreateSharedHandle`.
    pub shared_handle_raw: u64,
    pub width: u32,
    pub height: u32,
    /// `DXGI_FORMAT` (default `28` = `R8G8B8A8_UNORM`).
    pub dxgi_format: u32,
    /// `0` = straight alpha, `1` = premultiplied alpha.
    pub blend_mode: u32,
    /// Active UI scissor `(x, y, width, height)`.
    pub scissor_rect: [u32; 4],
    pub ui_opacity: f32,
    pub hdr_paper_white_nits: f32,
    pub flags: u32,
    pub reserved: u32,
}

impl SlateCompositeHandoff {
    pub const FLAG_ACTIVE: u32 = 1 << 0;
    pub const FLAG_D3D12_RESOURCE: u32 = 1 << 1;
    pub const FLAG_D3D11_KEYED_MUTEX: u32 = 1 << 2;

    /// Builds a full-screen Slate overlay handoff descriptor for the given dimensions and handle.
    pub const fn full_screen(
        width: u32,
        height: u32,
        format: InteropFormat,
        shared_handle_raw: u64,
        flags: u32,
    ) -> Self {
        Self {
            shared_handle_raw,
            width,
            height,
            dxgi_format: format.as_dxgi(),
            blend_mode: 0,
            scissor_rect: [0, 0, width, height],
            ui_opacity: 1.0,
            hdr_paper_white_nits: 200.0,
            flags: Self::FLAG_ACTIVE | flags,
            reserved: 0,
        }
    }

    /// Validates dimensions, format, opacity, and handle presence.
    pub fn validate(&self) -> InteropResult<()> {
        if self.width == 0 || self.height == 0 || self.width > 16_384 || self.height > 16_384 {
            return Err(InteropError::InvalidDimensions {
                width: self.width,
                height: self.height,
            });
        }
        if InteropFormat::from_dxgi(self.dxgi_format).is_none() {
            return Err(InteropError::UnsupportedFormat(self.dxgi_format));
        }
        if self.shared_handle_raw == 0 {
            return Err(InteropError::NullHandle);
        }
        if !self.ui_opacity.is_finite() || !(0.0..=1.0).contains(&self.ui_opacity) {
            return Err(InteropError::InvalidDimensions {
                width: self.width,
                height: self.height,
            });
        }
        Ok(())
    }
}

/// Validates surface dimensions and backbuffer count (shared across D3D12, D3D11, and SwapChain state).
#[inline]
pub const fn validate_surface_dims(width: u32, height: u32) -> InteropResult<()> {
    if width == 0 || height == 0 || width > 16_384 || height > 16_384 {
        return Err(InteropError::InvalidDimensions { width, height });
    }
    Ok(())
}

/// Validates DXGI flip-model swapchain backbuffer counts (`2..=4`).
#[inline]
pub const fn validate_buffer_count(buffer_count: u32) -> InteropResult<()> {
    if buffer_count < 2 || buffer_count > 4 {
        return Err(InteropError::InvalidBufferCount(buffer_count));
    }
    Ok(())
}
