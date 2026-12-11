//! D3D11 <-> Vulkan shared-handle Slate export (`IDXGIResource1` + `IDXGIKeyedMutex`) and
//! lock-free `IDXGISwapChain::Present`/`ResizeBuffers` state machine for ASE (UE 4.5).
//!
//! Mirrors `ark-swapchain-interop`'s `'ARKI'` wire contract (`SlateCompositeHandoff` 56 B,
//! `CutoverMode`, `FallbackReason`, `PresentHookController`, `KeyedMutexProtocol`/`Tracker`)
//! so ASE cuts over cleanly to the Vulkan swapchain with automatic fail-closed fallback to
//! stock UE 4.5 D3D11 on any resize, LUID mismatch, device-removed, or ABI error.

use core::ffi::c_void;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64, Ordering};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};

use crate::renderer_bridge::field as rf;

use super::abi::{
    ARK_HOST_ERR_NULL_PTR, ARK_INTEROP_OK, ARK_PRESENT_OUTCOME_DEVICE_REMOVED,
    ARK_PRESENT_OUTCOME_HOST_RENDER_ERROR, ARK_PRESENT_OUTCOME_IMPORT_FAILED,
    ARK_PRESENT_OUTCOME_OK, AdapterLuid, ArkInteropStatsC, ArkPresentDecisionC,
    ASE_ENGINE_FLAVOR, INTEROP_ABI_VERSION, InteropFormat, InteropSession, SharedHandleKind,
    SlateCompositeHandoff, dxgi_format,
};
use super::extract::MemoryReader;

// ---------------------------------------------------------------------------
// 1. DXGI / D3D11 COM constants, vtable slots & descriptors
// ---------------------------------------------------------------------------

/// `IDXGIResource1` COM IID: `{30961379-4609-4A41-998E-54FE567EE0C1}`.
pub const IID_IDXGI_RESOURCE1: [u8; 16] = [
    0x79, 0x13, 0x96, 0x30, 0x09, 0x46, 0x41, 0x4A, 0x99, 0x8E, 0x54, 0xFE, 0x56, 0x7E, 0xE0, 0xC1,
];

/// `IDXGIKeyedMutex` COM IID: `{9D8E1289-D7B3-465F-8126-250E349AF85D}`.
pub const IID_IDXGI_KEYED_MUTEX: [u8; 16] = [
    0x89, 0x12, 0x8E, 0x9D, 0xB3, 0xD7, 0x5F, 0x46, 0x81, 0x26, 0x25, 0x0E, 0x34, 0x9A, 0xF8, 0x5D,
];

/// `IDXGIDevice` COM IID: `{54EC77FA-1377-44E6-8C32-88FD5F44C84C}`.
pub const IID_IDXGI_DEVICE: [u8; 16] = [
    0xFA, 0x77, 0xEC, 0x54, 0x77, 0x13, 0xE6, 0x44, 0x8C, 0x32, 0x88, 0xFD, 0x5F, 0x44, 0xC8, 0x4C,
];

/// `ID3D11Texture2D` COM IID: `{6F15AAF2-D208-4E89-9AB4-489535D34F9C}`.
pub const IID_ID3D11_TEXTURE2D: [u8; 16] = [
    0xF2, 0xAA, 0x15, 0x6F, 0x08, 0xD2, 0x89, 0x4E, 0x9A, 0xB4, 0x48, 0x95, 0x35, 0xD3, 0x4F, 0x9C,
];

/// DXGI 1.2 shared NT handle access flags.
pub const DXGI_SHARED_RESOURCE_READ: u32 = 0x8000_0000;
pub const DXGI_SHARED_RESOURCE_WRITE: u32 = 1;
/// D3D11 resource creation flags for Vulkan <-> D3D11 shared keyed-mutex textures.
pub const D3D11_USAGE_DEFAULT: u32 = 0;
pub const D3D11_BIND_SHADER_RESOURCE: u32 = 8;
pub const D3D11_BIND_RENDER_TARGET: u32 = 32;
pub const D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX: u32 = 0x0100;
pub const D3D11_RESOURCE_MISC_SHARED_NTHANDLE: u32 = 0x0800;
/// `DXGI_ERROR_DEVICE_REMOVED` (`0x887A0005`).
pub const DXGI_ERROR_DEVICE_REMOVED: i32 = 0x887A_0005u32 as i32;
/// `DXGI_ERROR_DEVICE_RESET` (`0x887A0007`).
pub const DXGI_ERROR_DEVICE_RESET: i32 = 0x887A_0007u32 as i32;
/// `WAIT_TIMEOUT` (`0x00000102`) returned by `IDXGIKeyedMutex::AcquireSync`.
pub const DXGI_WAIT_TIMEOUT: i32 = 0x0000_0102;
/// `WAIT_ABANDONED` (`0x00000080`) returned by `IDXGIKeyedMutex::AcquireSync`.
pub const DXGI_WAIT_ABANDONED: i32 = 0x0000_0080;

/// COM vtable slot indices on `IDXGISwapChain` (`IUnknown(3) + IDXGIObject(4) + IDXGIDeviceSubObject(1)`).
pub const IDXGISWAPCHAIN_SLOT_PRESENT: usize = 8;
pub const IDXGISWAPCHAIN_SLOT_GET_BUFFER: usize = 9;
pub const IDXGISWAPCHAIN_SLOT_GET_DESC: usize = 12;
pub const IDXGISWAPCHAIN_SLOT_RESIZE_BUFFERS: usize = 13;

/// COM vtable slot indices on `ID3D11Device`, `ID3D11Texture2D`, and `ID3D11DeviceContext`.
pub const ID3D11DEVICE_SLOT_CREATE_TEXTURE2D: usize = 5;
pub const ID3D11DEVICE_SLOT_GET_DEVICE_REMOVED_REASON: usize = 39;
pub const ID3D11DEVICE_SLOT_GET_IMMEDIATE_CONTEXT: usize = 40;
pub const ID3D11TEXTURE2D_SLOT_GET_DESC: usize = 10;
pub const ID3D11DEVICECONTEXT_SLOT_COPY_RESOURCE: usize = 47;
pub const ID3D11DEVICECONTEXT_SLOT_FLUSH: usize = 111;

/// Returns `true` when a DXGI HRESULT indicates a lost/removed GPU device.
#[inline]
pub const fn is_device_removed_hresult(hr: i32) -> bool {
    hr == DXGI_ERROR_DEVICE_REMOVED || hr == DXGI_ERROR_DEVICE_RESET
}

/// Raw Win32 `DXGI_ADAPTER_DESC` layout (304 bytes on x64).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct DxgiAdapterDesc {
    pub description: [u16; 128],
    pub vendor_id: u32,
    pub device_id: u32,
    pub sub_sys_id: u32,
    pub revision: u32,
    pub dedicated_video_memory: usize,
    pub dedicated_system_memory: usize,
    pub shared_system_memory: usize,
    pub adapter_luid_low: u32,
    pub adapter_luid_high: i32,
}

impl Default for DxgiAdapterDesc {
    fn default() -> Self {
        Self {
            description: [0; 128],
            vendor_id: 0,
            device_id: 0,
            sub_sys_id: 0,
            revision: 0,
            dedicated_video_memory: 0,
            dedicated_system_memory: 0,
            shared_system_memory: 0,
            adapter_luid_low: 0,
            adapter_luid_high: 0,
        }
    }
}

/// Raw Win32 `DXGI_SWAP_CHAIN_DESC` layout (72 bytes on x64).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct DxgiSwapChainDesc {
    pub width: u32,
    pub height: u32,
    pub refresh_num: u32,
    pub refresh_den: u32,
    pub format: u32,
    pub scanline_ordering: u32,
    pub scaling: u32,
    pub sample_count: u32,
    pub sample_quality: u32,
    pub buffer_usage: u32,
    pub buffer_count: u32,
    pub output_window: isize,
    pub windowed: i32,
    pub swap_effect: u32,
    pub flags: u32,
}

/// Raw Win32 `D3D11_TEXTURE2D_DESC` layout (44 bytes on x64).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct D3d11Texture2dDesc {
    pub width: u32,
    pub height: u32,
    pub mip_levels: u32,
    pub array_size: u32,
    pub format: u32,
    pub sample_count: u32,
    pub sample_quality: u32,
    pub usage: u32,
    pub bind_flags: u32,
    pub cpu_access_flags: u32,
    pub misc_flags: u32,
}

// ---------------------------------------------------------------------------
// 2. Interop errors, validation & RAII Win32 NT handle leak tracker
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InteropError {
    InvalidDimensions { width: u32, height: u32 },
    InvalidBufferCount(u32),
    UnsupportedFormat(u32),
    NullHandle,
    LuidMismatch { expected: AdapterLuid, actual: AdapterLuid },
    ZeroLuid,
    ResizeEpochStale { expected: u64, actual: u64 },
    DeviceRemoved,
    KeyedMutexTimeout { key: u64, timeout_ms: u32 },
    BackbufferMismatch {
        expected_width: u32,
        expected_height: u32,
        expected_format: u32,
        expected_epoch: u64,
        actual_width: u32,
        actual_height: u32,
        actual_format: u32,
        actual_epoch: u64,
    },
    SharedSurfaceNotReady,
    VulkanFrameNotReady,
    Win32Api { api: &'static str, code: i32 },
}

impl fmt::Display for InteropError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDimensions { width, height } => write!(f, "invalid surface dimensions {width}x{height}"),
            Self::InvalidBufferCount(n) => write!(f, "invalid swapchain buffer count {n} (expected 2..=4)"),
            Self::UnsupportedFormat(id) => write!(f, "unsupported DXGI_FORMAT {id}"),
            Self::NullHandle => write!(f, "null or invalid Win32 shared handle"),
            Self::LuidMismatch { expected, actual } => {
                write!(f, "adapter LUID mismatch: expected {expected}, got {actual}")
            }
            Self::ZeroLuid => write!(f, "adapter LUID is zero / uninitialized"),
            Self::ResizeEpochStale { expected, actual } => {
                write!(f, "stale resize epoch: expected {expected}, got {actual}")
            }
            Self::DeviceRemoved => write!(f, "DXGI/D3D11 device removed or reset"),
            Self::KeyedMutexTimeout { key, timeout_ms } => {
                write!(f, "IDXGIKeyedMutex::AcquireSync timed out (key={key}, timeout={timeout_ms}ms)")
            }
            Self::BackbufferMismatch {
                expected_width,
                expected_height,
                expected_format,
                expected_epoch,
                actual_width,
                actual_height,
                actual_format,
                actual_epoch,
            } => write!(
                f,
                "shared interop surface ({expected_width}x{expected_height} fmt={expected_format} epoch={expected_epoch}) does not match real D3D11 backbuffer ({actual_width}x{actual_height} fmt={actual_format} epoch={actual_epoch})"
            ),
            Self::SharedSurfaceNotReady => write!(f, "shared D3D11<->Vulkan interop surface is not ready"),
            Self::VulkanFrameNotReady => write!(f, "Vulkan 3D frame did not complete before Slate handoff"),
            Self::Win32Api { api, code } => write!(f, "Win32 API {api} failed (HRESULT={code:#010x})"),
        }
    }
}

impl std::error::Error for InteropError {}

pub type InteropResult<T> = Result<T, InteropError>;

#[inline]
pub const fn validate_surface_dims(width: u32, height: u32) -> InteropResult<()> {
    if width == 0 || height == 0 || width > 16_384 || height > 16_384 {
        return Err(InteropError::InvalidDimensions { width, height });
    }
    Ok(())
}

#[inline]
pub const fn validate_buffer_count(buffer_count: u32) -> InteropResult<()> {
    if buffer_count < 2 || buffer_count > 4 {
        return Err(InteropError::InvalidBufferCount(buffer_count));
    }
    Ok(())
}

/// Global live counter proving `0` Win32 handle leaks across resize cycles.
static LIVE_WIN32_HANDLES: AtomicIsize = AtomicIsize::new(0);

#[inline]
pub fn live_win32_handle_count() -> isize {
    LIVE_WIN32_HANDLES.load(Ordering::Acquire)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HandleCloseMode {
    Win32CloseHandle,
    MockNoOsClose,
}

/// RAII wrapper around an exported Win32 NT `HANDLE` (`IDXGIResource1::CreateSharedHandle`).
#[derive(Debug)]
pub struct OwnedWin32Handle {
    raw: isize,
    kind: SharedHandleKind,
    mode: HandleCloseMode,
}

unsafe impl Send for OwnedWin32Handle {}
unsafe impl Sync for OwnedWin32Handle {}

impl OwnedWin32Handle {
    /// # Safety
    /// `raw` must be a valid, owned Win32 NT handle not previously closed.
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

    /// Creates a synthetic handle for offline CPU tests (tracks leak counter without OS `CloseHandle`).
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

    #[inline]
    pub const fn as_raw_handle(&self) -> HANDLE {
        self.raw as HANDLE
    }

    #[inline]
    pub const fn as_raw_u64(&self) -> u64 {
        self.raw as u64
    }

    #[inline]
    pub const fn kind(&self) -> SharedHandleKind {
        self.kind
    }
}

impl Drop for OwnedWin32Handle {
    fn drop(&mut self) {
        if self.raw != 0 && self.raw != -1 {
            if self.mode == HandleCloseMode::Win32CloseHandle {
                unsafe {
                    let _ = CloseHandle(self.raw as HANDLE);
                }
            }
            self.raw = 0;
            LIVE_WIN32_HANDLES.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

// ---------------------------------------------------------------------------
// 3. D3D11 Shared Slate Export & `IDXGIKeyedMutex` 0 -> 1 -> 0 Protocol
// ---------------------------------------------------------------------------

/// Access mode requested from `IDXGIResource1::CreateSharedHandle`.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum D3d11ShareAccess {
    ReadOnly = DXGI_SHARED_RESOURCE_READ,
    ReadWrite = DXGI_SHARED_RESOURCE_READ | 1,
}

/// Deterministic keyed-mutex ownership protocol (`D3D11 key 0 -> release 1 -> Vulkan key 1 -> release 0`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyedMutexProtocol {
    pub d3d11_acquire_key: u64,
    pub vulkan_acquire_key: u64,
    pub timeout_ms: u32,
}

impl Default for KeyedMutexProtocol {
    fn default() -> Self {
        Self {
            d3d11_acquire_key: 0,
            vulkan_acquire_key: 1,
            timeout_ms: 100,
        }
    }
}

/// Descriptor for a D3D11 shared Slate texture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct D3d11SlateSurfaceDesc {
    pub width: u32,
    pub height: u32,
    pub format: InteropFormat,
    pub access: D3d11ShareAccess,
    pub use_keyed_mutex: bool,
    pub mutex_protocol: KeyedMutexProtocol,
}

impl D3d11SlateSurfaceDesc {
    pub fn slate_rgba8_read_only(width: u32, height: u32, use_keyed_mutex: bool) -> InteropResult<Self> {
        validate_surface_dims(width, height)?;
        Ok(Self {
            width,
            height,
            format: InteropFormat::R8G8B8A8Unorm,
            access: D3d11ShareAccess::ReadOnly,
            use_keyed_mutex,
            mutex_protocol: KeyedMutexProtocol::default(),
        })
    }

    pub fn validate(&self) -> InteropResult<()> {
        validate_surface_dims(self.width, self.height)?;
        if self.use_keyed_mutex
            && self.mutex_protocol.d3d11_acquire_key == self.mutex_protocol.vulkan_acquire_key
        {
            return Err(InteropError::KeyedMutexTimeout {
                key: self.mutex_protocol.d3d11_acquire_key,
                timeout_ms: 0,
            });
        }
        Ok(())
    }
}

/// Exported D3D11 shared texture metadata + RAII Win32 NT handle.
#[derive(Debug)]
pub struct ExportedD3d11Surface {
    pub width: u32,
    pub height: u32,
    pub format: InteropFormat,
    pub adapter_luid: AdapterLuid,
    pub resize_epoch: u64,
    pub access: D3d11ShareAccess,
    pub keyed_mutex: Option<KeyedMutexProtocol>,
    pub handle: OwnedWin32Handle,
}

impl ExportedD3d11Surface {
    pub fn new_mock(
        desc: &D3d11SlateSurfaceDesc,
        adapter_luid: AdapterLuid,
        resize_epoch: u64,
        raw_handle: isize,
    ) -> InteropResult<Self> {
        desc.validate()?;
        if adapter_luid.is_zero() {
            return Err(InteropError::ZeroLuid);
        }
        let handle = OwnedWin32Handle::new_mock(raw_handle, SharedHandleKind::D3d11Texture)?;
        Ok(Self {
            width: desc.width,
            height: desc.height,
            format: desc.format,
            adapter_luid,
            resize_epoch,
            access: desc.access,
            keyed_mutex: desc.use_keyed_mutex.then_some(desc.mutex_protocol),
            handle,
        })
    }

    pub fn as_slate_handoff(&self) -> SlateCompositeHandoff {
        let extra_flags = if self.keyed_mutex.is_some() {
            SlateCompositeHandoff::FLAG_D3D11_KEYED_MUTEX
        } else {
            0
        };
        SlateCompositeHandoff::full_screen(
            self.width,
            self.height,
            self.format,
            self.handle.as_raw_u64(),
            extra_flags,
        )
    }

    /// Raw exported Win32 NT shared handle (`IDXGIResource1::CreateSharedHandle`).
    #[inline]
    pub const fn shared_handle_u64(&self) -> u64 {
        self.handle.as_raw_u64()
    }

    /// Value snapshot of this exported surface as a real-shader pass resource
    /// reference (see [`D3d11SharedResourceRef`]).
    pub fn shared_resource_ref(&self) -> D3d11SharedResourceRef {
        D3d11SharedResourceRef {
            kind: D3d11SharedKind::Texture2d,
            handle_u64: self.handle.as_raw_u64(),
            adapter_luid: self.adapter_luid,
            resize_epoch: self.resize_epoch,
            width: self.width,
            height: self.height,
            dxgi_format: self.format.as_dxgi(),
            size_bytes: u64::from(self.width) * u64::from(self.height) * 4,
        }
    }
}

/// Kind of D3D11 resource behind a [`D3d11SharedResourceRef`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum D3d11SharedKind {
    Texture2d,
    Buffer,
}

/// Copyable snapshot of a real exported D3D11 shared resource (NT handle +
/// adapter LUID + geometry) consumed by the ASE real-shader coordinator to
/// build `'ARKV'` import descriptors. A reference is usable only when
/// [`D3d11SharedResourceRef::is_valid`] — non-zero handle and non-zero LUID —
/// which is the Zero-TDR precondition for any Vulkan pass submission.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct D3d11SharedResourceRef {
    pub kind: D3d11SharedKind,
    /// Exported Win32 NT shared handle (`HANDLE` as `u64`); `0` = unshared.
    pub handle_u64: u64,
    pub adapter_luid: AdapterLuid,
    pub resize_epoch: u64,
    pub width: u32,
    pub height: u32,
    /// `DXGI_FORMAT` numeric value (`0` for buffers).
    pub dxgi_format: u32,
    /// Buffer byte size, or texture byte estimate for textures.
    pub size_bytes: u64,
}

impl D3d11SharedResourceRef {
    #[inline]
    pub const fn is_valid(&self) -> bool {
        self.handle_u64 != 0 && !self.adapter_luid.is_zero()
    }

    #[inline]
    pub const fn is_texture(&self) -> bool {
        matches!(self.kind, D3d11SharedKind::Texture2d)
    }
}

/// Pure offline state machine enforcing `D3D11 key 0 -> release 1 -> Vulkan key 1 -> release 0`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyedMutexTracker {
    protocol: KeyedMutexProtocol,
    current_key: u64,
    held_by_d3d11: bool,
    held_by_vulkan: bool,
}

impl KeyedMutexTracker {
    pub const fn new(protocol: KeyedMutexProtocol) -> Self {
        Self {
            current_key: protocol.d3d11_acquire_key,
            protocol,
            held_by_d3d11: false,
            held_by_vulkan: false,
        }
    }

    pub fn acquire_d3d11(&mut self) -> InteropResult<()> {
        if self.held_by_d3d11
            || self.held_by_vulkan
            || self.current_key != self.protocol.d3d11_acquire_key
        {
            return Err(InteropError::KeyedMutexTimeout {
                key: self.protocol.d3d11_acquire_key,
                timeout_ms: self.protocol.timeout_ms,
            });
        }
        self.held_by_d3d11 = true;
        Ok(())
    }

    pub fn release_d3d11(&mut self) -> InteropResult<()> {
        if !self.held_by_d3d11 {
            return Err(InteropError::KeyedMutexTimeout {
                key: self.protocol.d3d11_acquire_key,
                timeout_ms: 0,
            });
        }
        self.held_by_d3d11 = false;
        self.current_key = self.protocol.vulkan_acquire_key;
        Ok(())
    }

    pub fn acquire_vulkan(&mut self) -> InteropResult<()> {
        if self.held_by_d3d11
            || self.held_by_vulkan
            || self.current_key != self.protocol.vulkan_acquire_key
        {
            return Err(InteropError::KeyedMutexTimeout {
                key: self.protocol.vulkan_acquire_key,
                timeout_ms: self.protocol.timeout_ms,
            });
        }
        self.held_by_vulkan = true;
        Ok(())
    }

    pub fn release_vulkan(&mut self) -> InteropResult<()> {
        if !self.held_by_vulkan {
            return Err(InteropError::KeyedMutexTimeout {
                key: self.protocol.vulkan_acquire_key,
                timeout_ms: 0,
            });
        }
        self.held_by_vulkan = false;
        self.current_key = self.protocol.d3d11_acquire_key;
        Ok(())
    }

    #[inline]
    pub const fn current_key(&self) -> u64 {
        self.current_key
    }

    #[inline]
    pub const fn protocol(&self) -> KeyedMutexProtocol {
        self.protocol
    }

    pub fn reset(&mut self) {
        self.current_key = self.protocol.d3d11_acquire_key;
        self.held_by_d3d11 = false;
        self.held_by_vulkan = false;
    }
}

// ---------------------------------------------------------------------------
// 4. Lock-free `Present` / `ResizeBuffers` State Machine (`ark-swapchain-interop` parity)
// ---------------------------------------------------------------------------

#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CutoverMode {
    StockUe = 0,
    ShadowPreview = 1,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SwapChainGeometry {
    pub width: u32,
    pub height: u32,
    pub buffer_count: u32,
    pub format: InteropFormat,
    pub epoch: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResizeToken {
    pub epoch: u64,
    pub new_width: u32,
    pub new_height: u32,
    pub new_buffer_count: u32,
    pub new_format: InteropFormat,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresentDecision {
    PassThroughStockUe {
        reason: FallbackReason,
        epoch: u64,
    },
    RunShadowPreview {
        epoch: u64,
        backbuffer_index: u32,
    },
    RunFullCutoverWithSlate {
        epoch: u64,
        backbuffer_index: u32,
        skip_renderer_cleanup_armed: bool,
    },
}

impl PresentDecision {
    pub const fn to_cabi(self, backbuffer_index: u32) -> ArkPresentDecisionC {
        match self {
            Self::PassThroughStockUe { reason, epoch } => ArkPresentDecisionC {
                action: CutoverMode::StockUe as u32,
                fallback_reason: reason as u32,
                backbuffer_index,
                skip_renderer_cleanup_armed: 0,
                resize_epoch: epoch,
            },
            Self::RunShadowPreview { epoch, backbuffer_index } => ArkPresentDecisionC {
                action: CutoverMode::ShadowPreview as u32,
                fallback_reason: FallbackReason::None as u32,
                backbuffer_index,
                skip_renderer_cleanup_armed: 0,
                resize_epoch: epoch,
            },
            Self::RunFullCutoverWithSlate {
                epoch,
                backbuffer_index,
                skip_renderer_cleanup_armed,
            } => ArkPresentDecisionC {
                action: CutoverMode::FullCutoverWithSlate as u32,
                fallback_reason: FallbackReason::None as u32,
                backbuffer_index,
                skip_renderer_cleanup_armed: skip_renderer_cleanup_armed as u32,
                resize_epoch: epoch,
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresentOutcome {
    Ok,
    ImportFailed,
    HostRenderError,
    DeviceRemoved,
}

impl PresentOutcome {
    #[inline]
    pub const fn to_cabi_code(self) -> i32 {
        match self {
            Self::Ok => ARK_PRESENT_OUTCOME_OK,
            Self::ImportFailed => ARK_PRESENT_OUTCOME_IMPORT_FAILED,
            Self::HostRenderError => ARK_PRESENT_OUTCOME_HOST_RENDER_ERROR,
            Self::DeviceRemoved => ARK_PRESENT_OUTCOME_DEVICE_REMOVED,
        }
    }
}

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

impl PresentHookStats {
    pub const fn to_cabi(self) -> ArkInteropStatsC {
        let mut flags = 0u32;
        if self.luid_verified {
            flags |= ArkInteropStatsC::FLAG_LUID_VERIFIED;
        }
        if self.device_removed {
            flags |= ArkInteropStatsC::FLAG_DEVICE_REMOVED;
        }
        if self.resize_in_progress {
            flags |= ArkInteropStatsC::FLAG_RESIZE_IN_PROGRESS;
        }
        if self.skip_cleanup_pending {
            flags |= ArkInteropStatsC::FLAG_SKIP_CLEANUP_PENDING;
        }
        ArkInteropStatsC {
            abi_version: INTEROP_ABI_VERSION,
            engine_flavor: ASE_ENGINE_FLAVOR,
            active_mode: self.active_mode,
            desired_mode: self.desired_mode,
            last_fallback_reason: self.last_fallback_reason,
            width: self.width,
            height: self.height,
            buffer_count: self.buffer_count,
            dxgi_format: self.dxgi_format,
            flags,
            resize_epoch: self.resize_epoch,
            total_presents: self.total_presents,
            stock_bypasses: self.stock_bypasses,
            shadow_frames: self.shadow_frames,
            cutover_frames: self.cutover_frames,
            fallback_events: self.fallback_events,
            skip_cleanup_acks: self.skip_cleanup_acks,
        }
    }
}

/// Lock-free `IDXGISwapChain::Present`/`ResizeBuffers` state machine with automatic
/// fail-closed fallback to `CutoverMode::StockUe`.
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

    pub fn set_slate_ready(&self, ready: bool) {
        self.slate_ready.store(ready, Ordering::Release);
    }

    pub fn set_hot_toggle(&self, requested: CutoverMode) -> InteropResult<CutoverMode> {
        self.desired_mode.store(requested as u32, Ordering::Release);

        if requested == CutoverMode::StockUe {
            self.active_mode.store(CutoverMode::StockUe as u32, Ordering::Release);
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
            self.active_mode.store(CutoverMode::StockUe as u32, Ordering::Release);
            return Ok(CutoverMode::StockUe);
        }

        self.active_mode.store(requested as u32, Ordering::Release);
        self.last_fallback_reason
            .store(FallbackReason::None as u32, Ordering::Release);
        Ok(requested)
    }

    #[inline]
    pub fn should_skip_ue_3d(&self) -> bool {
        !self.device_removed.load(Ordering::Acquire)
            && !self.resize_in_progress.load(Ordering::Acquire)
            && self.luid_verified.load(Ordering::Acquire)
            && self.slate_ready.load(Ordering::Acquire)
            && self.active_mode.load(Ordering::Acquire) == CutoverMode::FullCutoverWithSlate as u32
    }

    pub fn arm_skip_renderer_cleanup(&self) -> bool {
        if !self.should_skip_ue_3d() {
            return false;
        }
        self.skip_cleanup_pending.store(true, Ordering::Release);
        true
    }

    pub fn ack_skip_renderer_cleanup(&self) {
        if self.skip_cleanup_pending.swap(false, Ordering::AcqRel) {
            self.skip_cleanup_acks.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Lock-free `Present` entry decision (zero heap allocations, zero mutexes).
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

    pub fn complete_present(&self, outcome: PresentOutcome) {
        match outcome {
            PresentOutcome::Ok => {}
            PresentOutcome::ImportFailed => self.latch_fallback(FallbackReason::ImportFailed),
            PresentOutcome::HostRenderError => self.latch_fallback(FallbackReason::HostRenderError),
            PresentOutcome::DeviceRemoved => self.trigger_device_removed(),
        }
    }

    /// Resolves DXGI `ResizeBuffers` zero-sentinel arguments (`0` means "keep current value").
    pub fn resolve_dxgi_resize_args(
        &self,
        width: u32,
        height: u32,
        buffer_count: u32,
        raw_dxgi_format: u32,
    ) -> InteropResult<(u32, u32, u32, InteropFormat)> {
        let cur = self.geometry();
        let w = if width == 0 { cur.width } else { width };
        let h = if height == 0 { cur.height } else { height };
        let bufs = if buffer_count == 0 { cur.buffer_count } else { buffer_count };
        let fmt = if raw_dxgi_format == dxgi_format::UNKNOWN {
            cur.format
        } else {
            InteropFormat::from_dxgi(raw_dxgi_format)
                .ok_or(InteropError::UnsupportedFormat(raw_dxgi_format))?
        };
        validate_surface_dims(w, h)?;
        validate_buffer_count(bufs)?;
        Ok((w, h, bufs, fmt))
    }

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
        self.active_mode.store(CutoverMode::StockUe as u32, Ordering::Release);
        let epoch = self.resize_epoch.fetch_add(1, Ordering::AcqRel) + 1;

        Ok(ResizeToken {
            epoch,
            new_width,
            new_height,
            new_buffer_count,
            new_format,
        })
    }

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
        self.buffer_count.store(token.new_buffer_count, Ordering::Release);
        self.dxgi_format.store(token.new_format.as_dxgi(), Ordering::Release);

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

    pub fn trigger_device_removed(&self) {
        self.device_removed.store(true, Ordering::Release);
        self.slate_ready.store(false, Ordering::Release);
        self.latch_fallback(FallbackReason::DeviceRemoved);
    }

    pub fn latch_abi_mismatch(&self) {
        self.slate_ready.store(false, Ordering::Release);
        self.latch_fallback(FallbackReason::AbiMismatch);
    }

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
        self.active_mode.store(CutoverMode::StockUe as u32, Ordering::Release);
        self.skip_cleanup_pending.store(false, Ordering::Release);
        self.last_fallback_reason.store(reason as u32, Ordering::Release);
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

// ---------------------------------------------------------------------------
// 4B. Explicit ASE Present Mode, Real Backbuffer Identity & Frame Receipts
// ---------------------------------------------------------------------------

/// Explicit operational mode reported in ASE telemetry, snapshots, and per-frame receipts.
/// Replaces the silent parallel-observer ambiguity flagged in Sol Audit P0 #8.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AsePresentMode {
    /// Parallel scene observation/extraction only: cutover is not armed or not yet ready,
    /// native UE4 3D + Slate render and present untouched.
    ObserverOnly = 0,
    /// Synchronized 3D-before-Slate handoff: completed Vulkan 3D scene was copied onto the
    /// real acquired D3D11 swapchain backbuffer (`CopyResource` + `IDXGIKeyedMutex`) before
    /// native UE4 Slate draws HUD/hotbar/menus on top; native UE4 3D was skipped.
    DirectD3d11BeforeSlate = 1,
    /// Fail-closed rollback to stock UE4 after resize failure, device loss, copy/mutex
    /// failure, backbuffer mismatch, or `'ARKP'`/ABI capability error.
    FailedClosed = 2,
}

impl AsePresentMode {
    #[inline]
    pub const fn from_u32(v: u32) -> Option<Self> {
        match v {
            0 => Some(Self::ObserverOnly),
            1 => Some(Self::DirectD3d11BeforeSlate),
            2 => Some(Self::FailedClosed),
            _ => None,
        }
    }

    #[inline]
    pub const fn label(self) -> &'static str {
        match self {
            Self::ObserverOnly => "ObserverOnly",
            Self::DirectD3d11BeforeSlate => "DirectD3d11BeforeSlate",
            Self::FailedClosed => "FailedClosed",
        }
    }
}

impl fmt::Display for AsePresentMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// Completion state of the Vulkan host frame associated with an [`AseFrameReceipt`].
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VulkanCompletionStatus {
    NotSubmitted = 0,
    Completed = 1,
    HostError = 2,
    SyncFailed = 3,
    CapabilityMismatch = 4,
}

impl VulkanCompletionStatus {
    #[inline]
    pub const fn from_u32(v: u32) -> Option<Self> {
        match v {
            0 => Some(Self::NotSubmitted),
            1 => Some(Self::Completed),
            2 => Some(Self::HostError),
            3 => Some(Self::SyncFailed),
            4 => Some(Self::CapabilityMismatch),
            _ => None,
        }
    }

    #[inline]
    pub const fn label(self) -> &'static str {
        match self {
            Self::NotSubmitted => "NotSubmitted",
            Self::Completed => "Completed",
            Self::HostError => "HostError",
            Self::SyncFailed => "SyncFailed",
            Self::CapabilityMismatch => "CapabilityMismatch",
        }
    }
}

impl fmt::Display for VulkanCompletionStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// Real acquired D3D11 swapchain backbuffer identity read from
/// `IDXGISwapChain::GetBuffer(0, IID_ID3D11Texture2D)` + `ID3D11Texture2D::GetDesc`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AcquiredBackbufferIdentity {
    /// Live COM `ID3D11Texture2D*` address returned by `GetBuffer(0)`.
    pub resource_ptr: u64,
    /// Monotonic generation incremented whenever `resource_ptr`, dimensions, format, MSAA, or epoch changes.
    pub generation: u64,
    /// Swapchain resize epoch active when this backbuffer was queried.
    pub resize_epoch: u64,
    pub width: u32,
    pub height: u32,
    pub dxgi_format: u32,
    pub sample_count: u32,
}

impl AcquiredBackbufferIdentity {
    #[inline]
    pub const fn is_valid(&self) -> bool {
        self.resource_ptr != 0
            && self.width > 0
            && self.height > 0
            && InteropFormat::from_dxgi(self.dxgi_format).is_some()
    }

    #[inline]
    pub const fn format(&self) -> Option<InteropFormat> {
        InteropFormat::from_dxgi(self.dxgi_format)
    }
}

/// Tracks real acquired swapchain backbuffers across presents and resizes (zero synthetic index counters).
#[derive(Clone, Debug, Default)]
pub struct BackbufferIdentityTracker {
    current: Option<AcquiredBackbufferIdentity>,
    generation_seq: u64,
    total_acquisitions: u64,
    generation_changes: u64,
}

impl BackbufferIdentityTracker {
    pub const fn new() -> Self {
        Self {
            current: None,
            generation_seq: 0,
            total_acquisitions: 0,
            generation_changes: 0,
        }
    }

    /// Records a real backbuffer queried via `IDXGISwapChain::GetBuffer(0, IID_ID3D11Texture2D)`.
    /// Bumps the monotonic `generation` whenever the underlying resource pointer, dimensions,
    /// DXGI format, sample count, or resize epoch changes.
    pub fn observe(
        &mut self,
        resource_ptr: u64,
        resize_epoch: u64,
        desc: D3d11Texture2dDesc,
    ) -> InteropResult<AcquiredBackbufferIdentity> {
        if resource_ptr == 0 {
            return Err(InteropError::NullHandle);
        }
        validate_surface_dims(desc.width, desc.height)?;
        if InteropFormat::from_dxgi(desc.format).is_none() {
            return Err(InteropError::UnsupportedFormat(desc.format));
        }
        let sample_count = desc.sample_count.max(1);
        let changed = match self.current {
            Some(prev) => {
                prev.resource_ptr != resource_ptr
                    || prev.resize_epoch != resize_epoch
                    || prev.width != desc.width
                    || prev.height != desc.height
                    || prev.dxgi_format != desc.format
                    || prev.sample_count != sample_count
            }
            None => true,
        };
        if changed {
            self.generation_seq = self.generation_seq.saturating_add(1);
            self.generation_changes = self.generation_changes.saturating_add(1);
        }
        self.total_acquisitions = self.total_acquisitions.saturating_add(1);
        let id = AcquiredBackbufferIdentity {
            resource_ptr,
            generation: self.generation_seq,
            resize_epoch,
            width: desc.width,
            height: desc.height,
            dxgi_format: desc.format,
            sample_count,
        };
        self.current = Some(id);
        Ok(id)
    }

    /// Invalidates the currently tracked backbuffer on `ResizeBuffers`, device loss, or shutdown
    /// while preserving `generation_seq` so post-resize backbuffers always get a strictly newer generation.
    pub fn invalidate(&mut self) {
        self.current = None;
    }

    #[inline]
    pub const fn current(&self) -> Option<AcquiredBackbufferIdentity> {
        self.current
    }

    #[inline]
    pub const fn generation(&self) -> u64 {
        self.generation_seq
    }

    #[inline]
    pub const fn total_acquisitions(&self) -> u64 {
        self.total_acquisitions
    }

    #[inline]
    pub const fn generation_changes(&self) -> u64 {
        self.generation_changes
    }
}

/// RAII handle to the real `ID3D11Texture2D*` acquired via `IDXGISwapChain::GetBuffer(0, IID_ID3D11Texture2D)`.
/// Automatically calls `IUnknown::Release()` on drop so every frame query/copy has zero COM leaks.
pub struct AcquiredD3d11Backbuffer {
    texture_ptr: *mut c_void,
    identity: AcquiredBackbufferIdentity,
    release_on_drop: bool,
}

impl AcquiredD3d11Backbuffer {
    #[inline]
    pub const fn identity(&self) -> AcquiredBackbufferIdentity {
        self.identity
    }

    #[inline]
    pub fn texture_ptr(&self) -> u64 {
        self.texture_ptr as u64
    }
}

impl Drop for AcquiredD3d11Backbuffer {
    fn drop(&mut self) {
        if self.release_on_drop && !self.texture_ptr.is_null() {
            type ReleaseFn = unsafe extern "system" fn(*mut c_void) -> u32;
            unsafe {
                let vt = *(self.texture_ptr as *const *const usize);
                let release: ReleaseFn = core::mem::transmute(*vt.add(2));
                release(self.texture_ptr);
            }
            self.texture_ptr = core::ptr::null_mut();
        }
    }
}

/// Actionable per-present decision returned by [`AseSwapChainCoordinator::begin_present_observed`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AsePresentDecision {
    pub mode: AsePresentMode,
    pub controller_decision: PresentDecision,
    pub backbuffer: Option<AcquiredBackbufferIdentity>,
    pub fallback_reason: FallbackReason,
}

/// Immutable per-frame receipt proving what actually ran and presented on D3D11.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AseFrameReceipt {
    pub frame_index: u64,
    pub present_mode: AsePresentMode,
    pub backbuffer: AcquiredBackbufferIdentity,
    pub vulkan_status: VulkanCompletionStatus,
    pub native_ue4_3d_skipped: bool,
    pub copy_before_slate_executed: bool,
    pub keyed_mutex_synced: bool,
    pub present_outcome: PresentOutcome,
    pub present_hresult: i32,
    pub fallback_reason: FallbackReason,
}

impl AseFrameReceipt {
    /// Returns `true` ONLY when a synchronized 3D-before-Slate cutover frame completed end-to-end
    /// with a real acquired backbuffer, completed Vulkan render, keyed-mutex synchronized
    /// `CopyResource`, skipped native UE4 3D, and `PresentOutcome::Ok`.
    #[inline]
    pub const fn is_verified_cutover(&self) -> bool {
        matches!(self.present_mode, AsePresentMode::DirectD3d11BeforeSlate)
            && self.backbuffer.is_valid()
            && matches!(self.vulkan_status, VulkanCompletionStatus::Completed)
            && self.native_ue4_3d_skipped
            && self.copy_before_slate_executed
            && self.keyed_mutex_synced
            && matches!(self.present_outcome, PresentOutcome::Ok)
            && self.present_hresult >= 0
    }

    pub fn summary_line(&self) -> String {
        format!(
            "receipt=#{} mode={} bb_ptr={:#x} bb_gen={} bb_epoch={} bb={}x{} fmt={} vk={} ue4_3d_skipped={} copy_before_slate={} km_sync={} outcome={:?} hr={:#010x} fallback={:?}",
            self.frame_index,
            self.present_mode,
            self.backbuffer.resource_ptr,
            self.backbuffer.generation,
            self.backbuffer.resize_epoch,
            self.backbuffer.width,
            self.backbuffer.height,
            self.backbuffer.dxgi_format,
            self.vulkan_status,
            self.native_ue4_3d_skipped,
            self.copy_before_slate_executed,
            self.keyed_mutex_synced,
            self.present_outcome,
            self.present_hresult,
            self.fallback_reason,
        )
    }

    /// Compact JSON object for this frame receipt, embedded in ASE real-shader
    /// `pass_receipts.json` to correlate Vulkan pass execution with the
    /// synchronized `DirectD3d11BeforeSlate` presentation proof.
    pub fn pass_receipt_json(&self) -> String {
        format!(
            "{{\"frame_index\":{},\"present_mode\":\"{}\",\"backbuffer_ptr\":{},\"backbuffer_generation\":{},\"backbuffer_epoch\":{},\"backbuffer_width\":{},\"backbuffer_height\":{},\"backbuffer_format\":{},\"vulkan_status\":\"{}\",\"native_ue4_3d_skipped\":{},\"copy_before_slate_executed\":{},\"keyed_mutex_synced\":{},\"present_outcome\":\"{:?}\",\"present_hresult\":{},\"fallback_reason\":\"{:?}\",\"verified_cutover\":{}}}",
            self.frame_index,
            self.present_mode,
            self.backbuffer.resource_ptr,
            self.backbuffer.generation,
            self.backbuffer.resize_epoch,
            self.backbuffer.width,
            self.backbuffer.height,
            self.backbuffer.dxgi_format,
            self.vulkan_status,
            self.native_ue4_3d_skipped,
            self.copy_before_slate_executed,
            self.keyed_mutex_synced,
            self.present_outcome,
            self.present_hresult,
            self.fallback_reason,
            self.is_verified_cutover(),
        )
    }
}

// ---------------------------------------------------------------------------
// 5. PDB-driven `FD3D11Viewport` / `FD3D11DynamicRHI` Readers & Live COM Export
// ---------------------------------------------------------------------------

/// Snapshot of an ASE `FD3D11Viewport` backbuffer chain read purely via PDB offsets.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct D3D11ViewportSnapshot {
    pub viewport_ptr: u64,
    pub d3d_rhi_ptr: u64,
    pub window_handle: u64,
    pub width: u32,
    pub height: u32,
    pub pixel_format: u32,
    pub fullscreen: bool,
    pub swap_chain_ptr: u64,
    pub backbuffer_rhi_ptr: u64,
    pub d3d11_texture_ptr: u64,
}

/// Snapshot of `FD3D11DynamicRHI` device, immediate context & active viewport pointers read via PDB offsets.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct D3D11RhiSnapshot {
    pub rhi_ptr: u64,
    pub d3d11_device_ptr: u64,
    pub d3d11_im_context_ptr: u64,
    pub drawing_viewport_ptr: u64,
    pub first_viewport_ptr: u64,
}

/// Reads `FD3D11DynamicRHI` (`Direct3DDevice`, `Direct3DDeviceIMContext`, `DrawingViewport`, `Viewports[0]`) via PDB offsets.
pub fn read_d3d11_rhi_snapshot(reader: &impl MemoryReader, rhi_ptr: u64) -> Option<D3D11RhiSnapshot> {
    if rhi_ptr == 0 {
        return None;
    }
    let d3d11_device_ptr = reader.read_u64(rhi_ptr.checked_add(rf::FD3D11DynamicRHI_Direct3DDevice as u64)?)?;
    let d3d11_im_context_ptr = reader
        .read_u64(rhi_ptr.checked_add(rf::FD3D11DynamicRHI_Direct3DDeviceIMContext as u64)?)
        .unwrap_or(0);
    let drawing_viewport_ptr = reader
        .read_u64(rhi_ptr.checked_add(rf::FD3D11DynamicRHI_DrawingViewport as u64)?)
        .unwrap_or(0);
    let first_viewport_ptr = reader
        .read_tarray_header(rhi_ptr.checked_add(rf::FD3D11DynamicRHI_Viewports as u64)?)
        .and_then(|arr| (arr.num > 0 && arr.data != 0).then(|| reader.read_u64(arr.data)).flatten())
        .unwrap_or(0);
    Some(D3D11RhiSnapshot {
        rhi_ptr,
        d3d11_device_ptr,
        d3d11_im_context_ptr,
        drawing_viewport_ptr,
        first_viewport_ptr,
    })
}

/// Reads `FD3D11Viewport` + `FD3D11TextureBase::Resource` using PDB-generated offsets.
pub fn read_d3d11_viewport_snapshot(
    reader: &impl MemoryReader,
    viewport_ptr: u64,
) -> Option<D3D11ViewportSnapshot> {
    if viewport_ptr == 0 {
        return None;
    }
    let d3d_rhi_ptr = reader.read_u64(viewport_ptr.checked_add(rf::FD3D11Viewport_D3DRHI as u64)?)?;
    let window_handle = reader.read_u64(viewport_ptr.checked_add(rf::FD3D11Viewport_WindowHandle as u64)?)?;
    let width = reader.read_u32(viewport_ptr.checked_add(rf::FD3D11Viewport_SizeX as u64)?)?;
    let height = reader.read_u32(viewport_ptr.checked_add(rf::FD3D11Viewport_SizeY as u64)?)?;
    let fullscreen =
        reader.read_u8(viewport_ptr.checked_add(rf::FD3D11Viewport_bIsFullscreen as u64)?)? != 0;
    let pixel_format = reader.read_u32(viewport_ptr.checked_add(rf::FD3D11Viewport_PixelFormat as u64)?)?;
    let swap_chain_ptr = reader.read_u64(viewport_ptr.checked_add(rf::FD3D11Viewport_SwapChain as u64)?)?;
    let backbuffer_rhi_ptr = reader.read_u64(viewport_ptr.checked_add(rf::FD3D11Viewport_BackBuffer as u64)?)?;
    // `FD3D11Viewport::BackBuffer` is `TRefCountPtr<TD3D11Texture2D<FD3D11BaseTexture2D>>`
    // where `FD3D11TextureBase` is a secondary base at +0x70 (resolved via PDB, zero hand-coded hex).
    let d3d11_texture_ptr = if backbuffer_rhi_ptr != 0 {
        reader
            .read_u64(backbuffer_rhi_ptr.checked_add(rf::TD3D11Texture2D_FD3D11BaseTexture2D__Resource as u64)?)
            .unwrap_or(0)
    } else {
        0
    };
    Some(D3D11ViewportSnapshot {
        viewport_ptr,
        d3d_rhi_ptr,
        window_handle,
        width,
        height,
        pixel_format,
        fullscreen,
        swap_chain_ptr,
        backbuffer_rhi_ptr,
        d3d11_texture_ptr,
    })
}

/// Queries the DXGI adapter LUID backing a live `ID3D11Device*` via `IDXGIDevice::GetAdapter`
/// -> `IDXGIAdapter::GetDesc`.
///
/// # Safety
/// `d3d11_device_ptr` must be a valid COM `ID3D11Device*`.
pub unsafe fn query_d3d11_adapter_luid(d3d11_device_ptr: u64) -> InteropResult<AdapterLuid> {
    if d3d11_device_ptr == 0 {
        return Err(InteropError::NullHandle);
    }
    type QueryInterfaceFn = unsafe extern "system" fn(*mut c_void, *const u8, *mut *mut c_void) -> i32;
    type ReleaseFn = unsafe extern "system" fn(*mut c_void) -> u32;
    type GetAdapterFn = unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> i32;
    type GetDescFn = unsafe extern "system" fn(*mut c_void, *mut DxgiAdapterDesc) -> i32;

    let dev = d3d11_device_ptr as *mut c_void;
    let dev_vt = unsafe { *(dev as *const *const usize) };
    let qi: QueryInterfaceFn = unsafe { core::mem::transmute(*dev_vt.add(0)) };
    let mut dxgi_dev: *mut c_void = core::ptr::null_mut();
    let hr = unsafe { qi(dev, IID_IDXGI_DEVICE.as_ptr(), &mut dxgi_dev) };
    if hr < 0 || dxgi_dev.is_null() {
        return Err(InteropError::Win32Api {
            api: "ID3D11Device::QueryInterface<IDXGIDevice>",
            code: hr,
        });
    }

    let dxgi_vt = unsafe { *(dxgi_dev as *const *const usize) };
    let get_adapter: GetAdapterFn = unsafe { core::mem::transmute(*dxgi_vt.add(7)) };
    let dxgi_release: ReleaseFn = unsafe { core::mem::transmute(*dxgi_vt.add(2)) };
    let mut adapter: *mut c_void = core::ptr::null_mut();
    let hr2 = unsafe { get_adapter(dxgi_dev, &mut adapter) };
    unsafe { dxgi_release(dxgi_dev) };
    if hr2 < 0 || adapter.is_null() {
        return Err(InteropError::Win32Api {
            api: "IDXGIDevice::GetAdapter",
            code: hr2,
        });
    }

    let ad_vt = unsafe { *(adapter as *const *const usize) };
    let get_desc: GetDescFn = unsafe { core::mem::transmute(*ad_vt.add(8)) };
    let ad_release: ReleaseFn = unsafe { core::mem::transmute(*ad_vt.add(2)) };
    let mut desc = DxgiAdapterDesc::default();
    let hr3 = unsafe { get_desc(adapter, &mut desc) };
    unsafe { ad_release(adapter) };
    if hr3 < 0 {
        return Err(InteropError::Win32Api {
            api: "IDXGIAdapter::GetDesc",
            code: hr3,
        });
    }

    let luid = AdapterLuid::from_parts(desc.adapter_luid_low, desc.adapter_luid_high);
    if luid.is_zero() {
        return Err(InteropError::ZeroLuid);
    }
    Ok(luid)
}

/// Queries live `DXGI_SWAP_CHAIN_DESC` from an `IDXGISwapChain*` (`vtable[12]`).
///
/// # Safety
/// `swap_chain_ptr` must be a valid COM `IDXGISwapChain*`.
pub unsafe fn query_swapchain_desc(swap_chain_ptr: u64) -> InteropResult<DxgiSwapChainDesc> {
    if swap_chain_ptr == 0 {
        return Err(InteropError::NullHandle);
    }
    type GetDescFn = unsafe extern "system" fn(*mut c_void, *mut DxgiSwapChainDesc) -> i32;
    let sc = swap_chain_ptr as *mut c_void;
    let vt = unsafe { *(sc as *const *const usize) };
    let get_desc: GetDescFn = unsafe { core::mem::transmute(*vt.add(IDXGISWAPCHAIN_SLOT_GET_DESC)) };
    let mut desc = DxgiSwapChainDesc::default();
    let hr = unsafe { get_desc(sc, &mut desc) };
    if hr < 0 {
        return Err(InteropError::Win32Api {
            api: "IDXGISwapChain::GetDesc",
            code: hr,
        });
    }
    Ok(desc)
}

/// Queries the real acquired D3D11 swapchain backbuffer via
/// `IDXGISwapChain::GetBuffer(0, IID_ID3D11Texture2D)` (slot 9) and reads its exact dimensions
/// and `DXGI_FORMAT` via `ID3D11Texture2D::GetDesc` (slot 10).
///
/// Returns an RAII [`AcquiredD3d11Backbuffer`] that releases the COM reference on drop.
///
/// # Safety
/// `swap_chain_ptr` must be a valid COM `IDXGISwapChain*`.
pub unsafe fn query_real_swapchain_backbuffer(
    swap_chain_ptr: u64,
    resize_epoch: u64,
    tracker: &mut BackbufferIdentityTracker,
) -> InteropResult<AcquiredD3d11Backbuffer> {
    if swap_chain_ptr == 0 {
        return Err(InteropError::NullHandle);
    }
    let mem = super::extract::ProcessMemory;
    let Some(vt_addr) = mem.read_u64(swap_chain_ptr) else {
        return Err(InteropError::NullHandle);
    };
    if vt_addr < 0x1_0000 {
        return Err(InteropError::NullHandle);
    }

    type GetBufferFn = unsafe extern "system" fn(*mut c_void, u32, *const u8, *mut *mut c_void) -> i32;
    type GetDescFn = unsafe extern "system" fn(*mut c_void, *mut D3d11Texture2dDesc);
    type ReleaseFn = unsafe extern "system" fn(*mut c_void) -> u32;

    let sc = swap_chain_ptr as *mut c_void;
    let sc_vt = vt_addr as *const usize;
    let get_buffer: GetBufferFn = unsafe { core::mem::transmute(*sc_vt.add(IDXGISWAPCHAIN_SLOT_GET_BUFFER)) };
    let mut tex_ptr: *mut c_void = core::ptr::null_mut();
    let hr = unsafe { get_buffer(sc, 0, IID_ID3D11_TEXTURE2D.as_ptr(), &mut tex_ptr) };
    if is_device_removed_hresult(hr) {
        return Err(InteropError::DeviceRemoved);
    }
    if hr < 0 || tex_ptr.is_null() {
        return Err(InteropError::Win32Api {
            api: "IDXGISwapChain::GetBuffer(0, ID3D11Texture2D)",
            code: hr,
        });
    }

    let tex_vt = unsafe { *(tex_ptr as *const *const usize) };
    let get_desc: GetDescFn = unsafe { core::mem::transmute(*tex_vt.add(ID3D11TEXTURE2D_SLOT_GET_DESC)) };
    let mut desc = D3d11Texture2dDesc::default();
    unsafe { get_desc(tex_ptr, &mut desc) };

    match tracker.observe(tex_ptr as u64, resize_epoch, desc) {
        Ok(identity) => Ok(AcquiredD3d11Backbuffer {
            texture_ptr: tex_ptr,
            identity,
            release_on_drop: true,
        }),
        Err(e) => {
            let release: ReleaseFn = unsafe { core::mem::transmute(*tex_vt.add(2)) };
            unsafe { release(tex_ptr) };
            Err(e)
        }
    }
}

/// Dedicated D3D11 <-> Vulkan shared scene texture (`D3D11_RESOURCE_MISC_SHARED_NTHANDLE |
/// D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX`) used to copy completed Vulkan 3D frames onto the real
/// D3D11 backbuffer before native UE4 Slate draws on top.
///
/// Owns its COM `ID3D11Texture2D*`, COM `IDXGIKeyedMutex*`, and Win32 NT `HANDLE` via RAII so
/// resize invalidation, fail-closed rollback, and shutdown leak `0` handles and `0` COM refs.
pub struct SharedVulkanSceneSurface {
    texture_ptr: *mut c_void,
    keyed_mutex_ptr: *mut c_void,
    handle: OwnedWin32Handle,
    pub width: u32,
    pub height: u32,
    pub format: InteropFormat,
    pub adapter_luid: AdapterLuid,
    pub resize_epoch: u64,
    pub protocol: KeyedMutexProtocol,
    com_owned: bool,
}

unsafe impl Send for SharedVulkanSceneSurface {}

impl SharedVulkanSceneSurface {
    /// Allocates a live shared `ID3D11Texture2D` with `SHARED_NTHANDLE | SHARED_KEYEDMUTEX`,
    /// exports its ReadWrite Win32 NT handle, and acquires its `IDXGIKeyedMutex` interface.
    ///
    /// # Safety
    /// `d3d11_device_ptr` must be a valid COM `ID3D11Device*`.
    pub unsafe fn create_live(
        d3d11_device_ptr: u64,
        width: u32,
        height: u32,
        format: InteropFormat,
        adapter_luid: AdapterLuid,
        resize_epoch: u64,
    ) -> InteropResult<Self> {
        validate_surface_dims(width, height)?;
        if adapter_luid.is_zero() {
            return Err(InteropError::ZeroLuid);
        }
        if d3d11_device_ptr == 0 {
            return Err(InteropError::NullHandle);
        }
        let mem = super::extract::ProcessMemory;
        let Some(dev_vt_addr) = mem.read_u64(d3d11_device_ptr) else {
            return Err(InteropError::NullHandle);
        };
        if dev_vt_addr < 0x1_0000 {
            return Err(InteropError::NullHandle);
        }

        type CreateTexture2dFn = unsafe extern "system" fn(
            *mut c_void,
            *const D3d11Texture2dDesc,
            *const c_void,
            *mut *mut c_void,
        ) -> i32;
        type QueryInterfaceFn = unsafe extern "system" fn(*mut c_void, *const u8, *mut *mut c_void) -> i32;
        type ReleaseFn = unsafe extern "system" fn(*mut c_void) -> u32;
        type CreateSharedHandleFn = unsafe extern "system" fn(
            *mut c_void,
            *const c_void,
            u32,
            *const u16,
            *mut HANDLE,
        ) -> i32;

        let desc = D3d11Texture2dDesc {
            width,
            height,
            mip_levels: 1,
            array_size: 1,
            format: format.as_dxgi(),
            sample_count: 1,
            sample_quality: 0,
            usage: D3D11_USAGE_DEFAULT,
            bind_flags: D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_RENDER_TARGET,
            cpu_access_flags: 0,
            misc_flags: D3D11_RESOURCE_MISC_SHARED_NTHANDLE | D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX,
        };

        let dev = d3d11_device_ptr as *mut c_void;
        let dev_vt = dev_vt_addr as *const usize;
        let create_tex: CreateTexture2dFn =
            unsafe { core::mem::transmute(*dev_vt.add(ID3D11DEVICE_SLOT_CREATE_TEXTURE2D)) };
        let mut tex_ptr: *mut c_void = core::ptr::null_mut();
        let hr = unsafe { create_tex(dev, &desc, core::ptr::null(), &mut tex_ptr) };
        if is_device_removed_hresult(hr) {
            return Err(InteropError::DeviceRemoved);
        }
        if hr < 0 || tex_ptr.is_null() {
            return Err(InteropError::Win32Api {
                api: "ID3D11Device::CreateTexture2D(SHARED_NTHANDLE|KEYEDMUTEX)",
                code: hr,
            });
        }

        let release_com = |ptr: *mut c_void| {
            if !ptr.is_null() {
                unsafe {
                    let vt = *(ptr as *const *const usize);
                    let rel: ReleaseFn = core::mem::transmute(*vt.add(2));
                    rel(ptr);
                }
            }
        };

        let tex_vt = unsafe { *(tex_ptr as *const *const usize) };
        let qi: QueryInterfaceFn = unsafe { core::mem::transmute(*tex_vt.add(0)) };

        // Export ReadWrite Win32 NT handle via IDXGIResource1::CreateSharedHandle.
        let mut dxgi_res1: *mut c_void = core::ptr::null_mut();
        let hr_res1 = unsafe { qi(tex_ptr, IID_IDXGI_RESOURCE1.as_ptr(), &mut dxgi_res1) };
        if hr_res1 < 0 || dxgi_res1.is_null() {
            release_com(tex_ptr);
            return Err(InteropError::Win32Api {
                api: "ID3D11Texture2D::QueryInterface<IDXGIResource1>",
                code: hr_res1,
            });
        }
        let res1_vt = unsafe { *(dxgi_res1 as *const *const usize) };
        let create_shared: CreateSharedHandleFn = unsafe { core::mem::transmute(*res1_vt.add(13)) };
        let mut nt_handle: HANDLE = core::ptr::null_mut();
        let hr_sh = unsafe {
            create_shared(
                dxgi_res1,
                core::ptr::null(),
                DXGI_SHARED_RESOURCE_READ | DXGI_SHARED_RESOURCE_WRITE,
                core::ptr::null(),
                &mut nt_handle,
            )
        };
        release_com(dxgi_res1);
        if hr_sh < 0 || nt_handle.is_null() {
            release_com(tex_ptr);
            return Err(InteropError::Win32Api {
                api: "IDXGIResource1::CreateSharedHandle(ReadWrite)",
                code: hr_sh,
            });
        }

        let owned = match unsafe { OwnedWin32Handle::from_raw_win32(nt_handle as isize, SharedHandleKind::D3d11Texture) } {
            Ok(h) => h,
            Err(e) => {
                release_com(tex_ptr);
                return Err(e);
            }
        };

        // Mandatory IDXGIKeyedMutex for synchronized Vulkan -> D3D11 CopyResource handoff.
        let mut km_ptr: *mut c_void = core::ptr::null_mut();
        let hr_km = unsafe { qi(tex_ptr, IID_IDXGI_KEYED_MUTEX.as_ptr(), &mut km_ptr) };
        if hr_km < 0 || km_ptr.is_null() {
            drop(owned);
            release_com(tex_ptr);
            return Err(InteropError::Win32Api {
                api: "ID3D11Texture2D::QueryInterface<IDXGIKeyedMutex>",
                code: hr_km,
            });
        }

        Ok(Self {
            texture_ptr: tex_ptr,
            keyed_mutex_ptr: km_ptr,
            handle: owned,
            width,
            height,
            format,
            adapter_luid,
            resize_epoch,
            protocol: KeyedMutexProtocol::default(),
            com_owned: true,
        })
    }

    /// Creates a mock shared Vulkan scene surface for deterministic offline unit tests
    /// (tracks `LIVE_WIN32_HANDLES` with `0`-leak verification without OS `CloseHandle`).
    pub fn new_mock(
        width: u32,
        height: u32,
        format: InteropFormat,
        adapter_luid: AdapterLuid,
        resize_epoch: u64,
        texture_ptr: u64,
        raw_handle: isize,
    ) -> InteropResult<Self> {
        validate_surface_dims(width, height)?;
        if adapter_luid.is_zero() {
            return Err(InteropError::ZeroLuid);
        }
        if texture_ptr == 0 {
            return Err(InteropError::NullHandle);
        }
        let handle = OwnedWin32Handle::new_mock(raw_handle, SharedHandleKind::D3d11Texture)?;
        Ok(Self {
            texture_ptr: texture_ptr as *mut c_void,
            keyed_mutex_ptr: core::ptr::null_mut(),
            handle,
            width,
            height,
            format,
            adapter_luid,
            resize_epoch,
            protocol: KeyedMutexProtocol::default(),
            com_owned: false,
        })
    }

    #[inline]
    pub fn texture_ptr(&self) -> u64 {
        self.texture_ptr as u64
    }

    #[inline]
    pub fn keyed_mutex_ptr(&self) -> *mut c_void {
        self.keyed_mutex_ptr
    }

    #[inline]
    pub const fn raw_handle_u64(&self) -> u64 {
        self.handle.as_raw_u64()
    }

    /// Value snapshot of this shared surface as a real-shader pass resource
    /// reference (see [`D3d11SharedResourceRef`]).
    pub fn shared_resource_ref(&self) -> D3d11SharedResourceRef {
        D3d11SharedResourceRef {
            kind: D3d11SharedKind::Texture2d,
            handle_u64: self.handle.as_raw_u64(),
            adapter_luid: self.adapter_luid,
            resize_epoch: self.resize_epoch,
            width: self.width,
            height: self.height,
            dxgi_format: self.format.as_dxgi(),
            size_bytes: u64::from(self.width) * u64::from(self.height) * 4,
        }
    }

    #[inline]
    pub const fn matches_backbuffer(&self, bb: &AcquiredBackbufferIdentity) -> bool {
        bb.is_valid()
            && self.width == bb.width
            && self.height == bb.height
            && self.format.as_dxgi() == bb.dxgi_format
            && self.resize_epoch == bb.resize_epoch
    }

    pub fn as_slate_handoff(&self) -> SlateCompositeHandoff {
        SlateCompositeHandoff::full_screen(
            self.width,
            self.height,
            self.format,
            self.handle.as_raw_u64(),
            SlateCompositeHandoff::FLAG_D3D11_KEYED_MUTEX,
        )
    }
}

impl Drop for SharedVulkanSceneSurface {
    fn drop(&mut self) {
        if self.com_owned {
            type ReleaseFn = unsafe extern "system" fn(*mut c_void) -> u32;
            unsafe {
                if !self.keyed_mutex_ptr.is_null() {
                    let vt = *(self.keyed_mutex_ptr as *const *const usize);
                    let release: ReleaseFn = core::mem::transmute(*vt.add(2));
                    release(self.keyed_mutex_ptr);
                    self.keyed_mutex_ptr = core::ptr::null_mut();
                }
                if !self.texture_ptr.is_null() {
                    let vt = *(self.texture_ptr as *const *const usize);
                    let release: ReleaseFn = core::mem::transmute(*vt.add(2));
                    release(self.texture_ptr);
                    self.texture_ptr = core::ptr::null_mut();
                }
            }
        }
    }
}

/// Abstraction over the live D3D11 keyed-mutex + `ID3D11DeviceContext::CopyResource` calls
/// so live COM execution and deterministic offline fault-injection tests share one state machine.
pub trait D3d11CopyOps {
    fn acquire_keyed_mutex(
        &mut self,
        surface: &SharedVulkanSceneSurface,
        key: u64,
        timeout_ms: u32,
    ) -> InteropResult<()>;
    fn copy_resource(&mut self, dst_backbuffer_ptr: u64, src_shared_texture_ptr: u64) -> InteropResult<()>;
    fn release_keyed_mutex(&mut self, surface: &SharedVulkanSceneSurface, key: u64) -> InteropResult<()>;
}

/// Live Win32/D3D11 implementation issuing `IDXGIKeyedMutex::AcquireSync` (slot 8) ->
/// `ID3D11DeviceContext::CopyResource` (slot 47) -> `IDXGIKeyedMutex::ReleaseSync` (slot 9).
pub struct LiveD3d11CopyOps {
    pub device_context_ptr: u64,
    pub device_ptr: u64,
}

impl D3d11CopyOps for LiveD3d11CopyOps {
    fn acquire_keyed_mutex(
        &mut self,
        surface: &SharedVulkanSceneSurface,
        key: u64,
        timeout_ms: u32,
    ) -> InteropResult<()> {
        let km = surface.keyed_mutex_ptr();
        if km.is_null() {
            return Err(InteropError::NullHandle);
        }
        type AcquireSyncFn = unsafe extern "system" fn(*mut c_void, u64, u32) -> i32;
        let hr = unsafe {
            let vt = *(km as *const *const usize);
            let acquire: AcquireSyncFn = core::mem::transmute(*vt.add(8));
            acquire(km, key, timeout_ms)
        };
        if is_device_removed_hresult(hr) {
            return Err(InteropError::DeviceRemoved);
        }
        if hr == DXGI_WAIT_TIMEOUT || hr == DXGI_WAIT_ABANDONED {
            return Err(InteropError::KeyedMutexTimeout { key, timeout_ms });
        }
        if hr < 0 {
            return Err(InteropError::Win32Api {
                api: "IDXGIKeyedMutex::AcquireSync",
                code: hr,
            });
        }
        Ok(())
    }

    fn copy_resource(&mut self, dst_backbuffer_ptr: u64, src_shared_texture_ptr: u64) -> InteropResult<()> {
        if self.device_context_ptr == 0 || dst_backbuffer_ptr == 0 || src_shared_texture_ptr == 0 {
            return Err(InteropError::NullHandle);
        }
        type CopyResourceFn = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void);
        type GetDeviceRemovedReasonFn = unsafe extern "system" fn(*mut c_void) -> i32;
        unsafe {
            let ctx = self.device_context_ptr as *mut c_void;
            let ctx_vt = *(ctx as *const *const usize);
            let copy: CopyResourceFn = core::mem::transmute(*ctx_vt.add(ID3D11DEVICECONTEXT_SLOT_COPY_RESOURCE));
            copy(ctx, dst_backbuffer_ptr as *mut c_void, src_shared_texture_ptr as *mut c_void);
            if self.device_ptr != 0 {
                let dev = self.device_ptr as *mut c_void;
                let dev_vt = *(dev as *const *const usize);
                let removed_reason: GetDeviceRemovedReasonFn =
                    core::mem::transmute(*dev_vt.add(ID3D11DEVICE_SLOT_GET_DEVICE_REMOVED_REASON));
                let hr = removed_reason(dev);
                if is_device_removed_hresult(hr) {
                    return Err(InteropError::DeviceRemoved);
                }
            }
        }
        Ok(())
    }

    fn release_keyed_mutex(&mut self, surface: &SharedVulkanSceneSurface, key: u64) -> InteropResult<()> {
        let km = surface.keyed_mutex_ptr();
        if km.is_null() {
            return Err(InteropError::NullHandle);
        }
        type ReleaseSyncFn = unsafe extern "system" fn(*mut c_void, u64) -> i32;
        let hr = unsafe {
            let vt = *(km as *const *const usize);
            let release: ReleaseSyncFn = core::mem::transmute(*vt.add(9));
            release(km, key)
        };
        if is_device_removed_hresult(hr) {
            return Err(InteropError::DeviceRemoved);
        }
        if hr < 0 {
            return Err(InteropError::Win32Api {
                api: "IDXGIKeyedMutex::ReleaseSync",
                code: hr,
            });
        }
        Ok(())
    }
}

/// RAII lock guard for a live `IDXGIKeyedMutex` that calls `ReleaseSync(release_key)` on drop.
pub struct LiveKeyedMutexGuard<'a> {
    keyed_mutex_ptr: *mut c_void,
    release_key: u64,
    _marker: core::marker::PhantomData<&'a SharedTextureHandle>,
}

impl Drop for LiveKeyedMutexGuard<'_> {
    fn drop(&mut self) {
        if !self.keyed_mutex_ptr.is_null() {
            type ReleaseSyncFn = unsafe extern "system" fn(*mut c_void, u64) -> i32;
            unsafe {
                let vt = *(self.keyed_mutex_ptr as *const *const usize);
                let release_sync: ReleaseSyncFn = core::mem::transmute(*vt.add(9));
                let _ = release_sync(self.keyed_mutex_ptr, self.release_key);
            }
        }
    }
}

/// RAII wrapper for a Win32 NT handle exported from `IDXGIResource1::CreateSharedHandle`
/// plus optional live `IDXGIKeyedMutex*` COM reference (`Release()`d on drop).
pub struct SharedTextureHandle {
    handle: OwnedWin32Handle,
    keyed_mutex_ptr: *mut c_void,
    pub source_texture_ptr: u64,
    pub width: u32,
    pub height: u32,
    pub pixel_format: u32,
    pub dxgi_format: u32,
    pub resize_epoch: u64,
    pub protocol: KeyedMutexProtocol,
}

unsafe impl Send for SharedTextureHandle {}

impl SharedTextureHandle {
    #[inline]
    pub fn raw(&self) -> HANDLE {
        self.handle.as_raw_handle()
    }

    /// Raw exported Win32 NT shared handle (`IDXGIResource1::CreateSharedHandle`).
    #[inline]
    pub fn shared_handle_u64(&self) -> u64 {
        self.handle.as_raw_u64()
    }

    /// Value snapshot as a real-shader pass resource reference. This scaffold
    /// does not track the adapter LUID, so the caller supplies the verified
    /// D3D11 adapter LUID (see [`D3d11SharedResourceRef`]).
    pub fn shared_resource_ref_with_luid(&self, adapter_luid: AdapterLuid) -> D3d11SharedResourceRef {
        D3d11SharedResourceRef {
            kind: D3d11SharedKind::Texture2d,
            handle_u64: self.handle.as_raw_u64(),
            adapter_luid,
            resize_epoch: self.resize_epoch,
            width: self.width,
            height: self.height,
            dxgi_format: self.dxgi_format,
            size_bytes: u64::from(self.width) * u64::from(self.height) * 4,
        }
    }

    #[inline]
    pub fn has_keyed_mutex(&self) -> bool {
        !self.keyed_mutex_ptr.is_null()
    }

    /// Produces the 56-byte `'ARKI'` [`SlateCompositeHandoff`] for `ark-vk-renderer`.
    pub fn as_slate_handoff(&self) -> SlateCompositeHandoff {
        let fmt = InteropFormat::from_dxgi(self.dxgi_format)
            .or_else(|| InteropFormat::from_ue45_pixel_format(self.pixel_format))
            .unwrap_or(InteropFormat::R8G8B8A8Unorm);
        let extra = if self.has_keyed_mutex() {
            SlateCompositeHandoff::FLAG_D3D11_KEYED_MUTEX
        } else {
            0
        };
        SlateCompositeHandoff::full_screen(
            self.width,
            self.height,
            fmt,
            self.handle.as_raw_u64(),
            extra,
        )
    }

    /// Acquires `IDXGIKeyedMutex::AcquireSync(acquire_key, timeout_ms)` when backed by a keyed mutex
    /// and returns an RAII guard that calls `ReleaseSync(release_key)` on drop.
    pub fn acquire_keyed_mutex(
        &self,
        acquire_key: u64,
        release_key: u64,
        timeout_ms: u32,
    ) -> InteropResult<Option<LiveKeyedMutexGuard<'_>>> {
        if self.keyed_mutex_ptr.is_null() {
            return Ok(None);
        }
        type AcquireSyncFn = unsafe extern "system" fn(*mut c_void, u64, u32) -> i32;
        let hr = unsafe {
            let vt = *(self.keyed_mutex_ptr as *const *const usize);
            let acquire_sync: AcquireSyncFn = core::mem::transmute(*vt.add(8));
            acquire_sync(self.keyed_mutex_ptr, acquire_key, timeout_ms)
        };
        if hr == DXGI_WAIT_TIMEOUT || hr == DXGI_WAIT_ABANDONED {
            return Err(InteropError::KeyedMutexTimeout {
                key: acquire_key,
                timeout_ms,
            });
        }
        if hr < 0 {
            return Err(InteropError::Win32Api {
                api: "IDXGIKeyedMutex::AcquireSync",
                code: hr,
            });
        }
        Ok(Some(LiveKeyedMutexGuard {
            keyed_mutex_ptr: self.keyed_mutex_ptr,
            release_key,
            _marker: core::marker::PhantomData,
        }))
    }
}

impl Drop for SharedTextureHandle {
    fn drop(&mut self) {
        if !self.keyed_mutex_ptr.is_null() {
            type ReleaseFn = unsafe extern "system" fn(*mut c_void) -> u32;
            unsafe {
                let vt = *(self.keyed_mutex_ptr as *const *const usize);
                let release: ReleaseFn = core::mem::transmute(*vt.add(2));
                release(self.keyed_mutex_ptr);
            }
            self.keyed_mutex_ptr = core::ptr::null_mut();
        }
    }
}

/// Manages the exported shared NT handle & optional `IDXGIKeyedMutex` for ASE's D3D11 Slate surface.
#[derive(Default)]
pub struct D3D11SlateExportScaffold {
    cached: Option<SharedTextureHandle>,
}

impl D3D11SlateExportScaffold {
    pub const fn new() -> Self {
        Self { cached: None }
    }

    /// Exports an `IDXGIResource1` NT shared handle (and queries `IDXGIKeyedMutex` when supported)
    /// from a live `ID3D11Texture2D*`.
    ///
    /// # Safety
    /// `snapshot.d3d11_texture_ptr` must point to a live COM `ID3D11Resource` on the active D3D11 device.
    pub unsafe fn export_from_snapshot(
        &mut self,
        snapshot: D3D11ViewportSnapshot,
    ) -> Result<&SharedTextureHandle, i32> {
        unsafe { self.export_from_snapshot_for_epoch(snapshot, 1, dxgi_format::R8G8B8A8_UNORM) }
    }

    /// Epoch-tagged variant used during live `Present` / `ResizeBuffers` transitions.
    ///
    /// # Safety
    /// `snapshot.d3d11_texture_ptr` must point to a live COM `ID3D11Resource`.
    pub unsafe fn export_from_snapshot_for_epoch(
        &mut self,
        snapshot: D3D11ViewportSnapshot,
        resize_epoch: u64,
        dxgi_fmt: u32,
    ) -> Result<&SharedTextureHandle, i32> {
        if let Some(ref existing) = self.cached {
            if existing.source_texture_ptr == snapshot.d3d11_texture_ptr
                && existing.width == snapshot.width
                && existing.height == snapshot.height
                && existing.resize_epoch == resize_epoch
            {
                return Ok(self.cached.as_ref().unwrap());
            }
        }
        self.cached = None;
        if snapshot.d3d11_texture_ptr == 0 {
            return Err(ARK_HOST_ERR_NULL_PTR);
        }
        // Guarded COM vtable validation so a stale or non-COM pointer fails closed instead of AVing.
        let mem = super::extract::ProcessMemory;
        let Some(vt_addr) = mem.read_u64(snapshot.d3d11_texture_ptr) else {
            return Err(ARK_HOST_ERR_NULL_PTR);
        };
        let Some(qi_addr) = mem.read_u64(vt_addr) else {
            return Err(ARK_HOST_ERR_NULL_PTR);
        };
        if vt_addr < 0x1_0000 || qi_addr < 0x1_0000 {
            return Err(ARK_HOST_ERR_NULL_PTR);
        }
        type QueryInterfaceFn = unsafe extern "system" fn(*mut c_void, *const u8, *mut *mut c_void) -> i32;
        type ReleaseFn = unsafe extern "system" fn(*mut c_void) -> u32;
        type CreateSharedHandleFn = unsafe extern "system" fn(
            *mut c_void,
            *const c_void,
            u32,
            *const u16,
            *mut HANDLE,
        ) -> i32;

        let unk = snapshot.d3d11_texture_ptr as *mut c_void;
        let vt = unsafe { *(unk as *const *const usize) };
        let qi: QueryInterfaceFn = unsafe { core::mem::transmute(*vt.add(0)) };
        let mut dxgi_res1: *mut c_void = core::ptr::null_mut();
        let hr = unsafe { qi(unk, IID_IDXGI_RESOURCE1.as_ptr(), &mut dxgi_res1) };
        if hr < 0 || dxgi_res1.is_null() {
            return Err(hr);
        }
        let res1_vt = unsafe { *(dxgi_res1 as *const *const usize) };
        let create_shared: CreateSharedHandleFn = unsafe { core::mem::transmute(*res1_vt.add(13)) };
        let release: ReleaseFn = unsafe { core::mem::transmute(*res1_vt.add(2)) };
        let mut nt_handle: HANDLE = core::ptr::null_mut();
        let hr2 = unsafe {
            create_shared(
                dxgi_res1,
                core::ptr::null(),
                DXGI_SHARED_RESOURCE_READ,
                core::ptr::null(),
                &mut nt_handle,
            )
        };
        unsafe { release(dxgi_res1) };
        if hr2 < 0 || nt_handle.is_null() {
            return Err(hr2);
        }

        // Optional IDXGIKeyedMutex (present when texture was created with MISC_SHARED_KEYEDMUTEX).
        let mut km_ptr: *mut c_void = core::ptr::null_mut();
        let hr_km = unsafe { qi(unk, IID_IDXGI_KEYED_MUTEX.as_ptr(), &mut km_ptr) };
        if hr_km < 0 {
            km_ptr = core::ptr::null_mut();
        }

        let owned = match unsafe { OwnedWin32Handle::from_raw_win32(nt_handle as isize, SharedHandleKind::D3d11Texture) } {
            Ok(h) => h,
            Err(_) => {
                if !km_ptr.is_null() {
                    let km_vt = unsafe { *(km_ptr as *const *const usize) };
                    let km_rel: ReleaseFn = unsafe { core::mem::transmute(*km_vt.add(2)) };
                    unsafe { km_rel(km_ptr) };
                }
                return Err(ARK_HOST_ERR_NULL_PTR);
            }
        };

        self.cached = Some(SharedTextureHandle {
            handle: owned,
            keyed_mutex_ptr: km_ptr,
            source_texture_ptr: snapshot.d3d11_texture_ptr,
            width: snapshot.width,
            height: snapshot.height,
            pixel_format: snapshot.pixel_format,
            dxgi_format: dxgi_fmt,
            resize_epoch,
            protocol: KeyedMutexProtocol::default(),
        });
        Ok(self.cached.as_ref().unwrap())
    }

    pub fn clear(&mut self) {
        self.cached = None;
    }

    pub fn cached(&self) -> Option<&SharedTextureHandle> {
        self.cached.as_ref()
    }
}

// ---------------------------------------------------------------------------
// 6. Unified ASE SwapChain Coordinator (in-process controller + optional `'ARKI'` DLL)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
struct PendingBeforeSlateCopy {
    backbuffer: AcquiredBackbufferIdentity,
    native_ue4_3d_skipped: bool,
    keyed_mutex_synced: bool,
}

#[derive(Clone, Copy, Debug)]
struct PendingPresentState {
    mode: AsePresentMode,
    backbuffer: AcquiredBackbufferIdentity,
    vulkan_status: VulkanCompletionStatus,
    native_ue4_3d_skipped: bool,
    copy_before_slate_executed: bool,
    keyed_mutex_synced: bool,
    fallback_reason: FallbackReason,
}

/// Coordinates ASE's D3D11 swapchain hooks (`Present` + `ResizeBuffers`), real backbuffer identity
/// tracking (`IDXGISwapChain::GetBuffer(0, IID_ID3D11Texture2D)`), synchronized 3D-before-Slate
/// `CopyResource` + `IDXGIKeyedMutex` handoff, per-frame [`AseFrameReceipt`]s, and optional
/// external `ark_swapchain_interop.dll` (`InteropSession`).
pub struct AseSwapChainCoordinator {
    pub controller: PresentHookController,
    pub interop_session: Option<InteropSession>,
    pub slate_export: D3D11SlateExportScaffold,
    pub mutex_tracker: KeyedMutexTracker,
    pub backbuffers: BackbufferIdentityTracker,
    pub shared_scene_surface: Option<SharedVulkanSceneSurface>,
    pub d3d_adapter_luid: AdapterLuid,
    cutover_armed: bool,
    present_mode: AsePresentMode,
    last_fallback_reason: FallbackReason,
    pending_resize: Option<ResizeToken>,
    pending_dll_epoch: Option<u64>,
    last_slate_handoff: Option<SlateCompositeHandoff>,
    pending_copy: Option<PendingBeforeSlateCopy>,
    pending_present: Option<PendingPresentState>,
    last_receipt: Option<AseFrameReceipt>,
    receipt_frame_seq: u64,
    observer_only_receipts: u64,
    verified_cutover_receipts: u64,
    failed_closed_receipts: u64,
}

impl AseSwapChainCoordinator {
    pub fn new(
        width: u32,
        height: u32,
        buffer_count: u32,
        format: InteropFormat,
        interop_session: Option<InteropSession>,
    ) -> InteropResult<Self> {
        let controller = PresentHookController::new(width, height, buffer_count, format)?;
        Ok(Self {
            controller,
            interop_session,
            slate_export: D3D11SlateExportScaffold::new(),
            mutex_tracker: KeyedMutexTracker::new(KeyedMutexProtocol::default()),
            backbuffers: BackbufferIdentityTracker::new(),
            shared_scene_surface: None,
            d3d_adapter_luid: AdapterLuid::ZERO,
            cutover_armed: false,
            present_mode: AsePresentMode::ObserverOnly,
            last_fallback_reason: FallbackReason::None,
            pending_resize: None,
            pending_dll_epoch: None,
            last_slate_handoff: None,
            pending_copy: None,
            pending_present: None,
            last_receipt: None,
            receipt_frame_seq: 0,
            observer_only_receipts: 0,
            verified_cutover_receipts: 0,
            failed_closed_receipts: 0,
        })
    }

    #[inline]
    pub const fn is_cutover_armed(&self) -> bool {
        self.cutover_armed
    }

    /// Arms or disarms opt-in `ARK_RUST_RENDERER_CUTOVER=1` synchronized 3D-before-Slate handoff.
    /// Disarming returns to explicit [`AsePresentMode::ObserverOnly`] (unless device-removed).
    pub fn set_cutover_armed(&mut self, armed: bool) {
        self.cutover_armed = armed;
        if !armed {
            self.pending_copy = None;
            if !self.controller.stats().device_removed && self.present_mode != AsePresentMode::FailedClosed {
                self.present_mode = AsePresentMode::ObserverOnly;
            }
            let _ = self.set_mode(CutoverMode::StockUe);
        }
    }

    #[inline]
    pub const fn present_mode(&self) -> AsePresentMode {
        self.present_mode
    }

    #[inline]
    pub const fn last_fallback_reason(&self) -> FallbackReason {
        self.last_fallback_reason
    }

    #[inline]
    pub const fn last_receipt(&self) -> Option<AseFrameReceipt> {
        self.last_receipt
    }

    /// Returns `(observer_only, verified_cutover, failed_closed)` receipt counts.
    #[inline]
    pub const fn receipt_counts(&self) -> (u64, u64, u64) {
        (
            self.observer_only_receipts,
            self.verified_cutover_receipts,
            self.failed_closed_receipts,
        )
    }

    /// Returns `true` ONLY when opt-in cutover is armed, fail-closed is not latched, a valid
    /// shared D3D11<->Vulkan scene surface is installed, and `PresentHookController` authorizes
    /// skipping native UE4 3D.
    #[inline]
    pub fn can_cutover_direct_before_slate(&self) -> bool {
        self.cutover_armed
            && self.present_mode != AsePresentMode::FailedClosed
            && self.shared_scene_surface.is_some()
            && self.controller.should_skip_ue_3d()
    }

    pub fn verify_luid(&mut self, d3d_luid: AdapterLuid, vk_luid: AdapterLuid) -> InteropResult<()> {
        self.d3d_adapter_luid = d3d_luid;
        if let Err(e) = self.controller.verify_adapter_luid(d3d_luid, vk_luid) {
            self.fail_closed(FallbackReason::LuidMismatch);
            return Err(e);
        }
        if let Some(ref mut sess) = self.interop_session {
            let rc = sess.verify_luid(d3d_luid, vk_luid);
            if rc != ARK_INTEROP_OK {
                self.fail_closed(FallbackReason::AbiMismatch);
                return Err(InteropError::LuidMismatch {
                    expected: d3d_luid,
                    actual: vk_luid,
                });
            }
        }
        Ok(())
    }

    pub fn set_mode(&mut self, mode: CutoverMode) -> InteropResult<CutoverMode> {
        let active = self.controller.set_hot_toggle(mode)?;
        if let Some(ref mut sess) = self.interop_session {
            let rc = sess.set_mode(mode as u32);
            if rc != ARK_INTEROP_OK {
                self.fail_closed(FallbackReason::AbiMismatch);
                return Ok(CutoverMode::StockUe);
            }
        }
        Ok(active)
    }

    pub fn register_slate_handoff(&mut self, handoff: SlateCompositeHandoff) -> InteropResult<()> {
        if !handoff.is_valid() {
            return Err(InteropError::NullHandle);
        }
        if let Some(ref mut sess) = self.interop_session {
            let rc = sess.set_slate_handoff(&handoff);
            if rc != ARK_INTEROP_OK {
                self.fail_closed(FallbackReason::AbiMismatch);
                return Err(InteropError::Win32Api {
                    api: "ark_interop_set_slate_handoff",
                    code: rc,
                });
            }
        }
        self.last_slate_handoff = Some(handoff);
        self.controller.set_slate_ready(true);
        Ok(())
    }

    /// Installs a newly created [`SharedVulkanSceneSurface`] for the active resize epoch,
    /// registering its NT handle + keyed-mutex flag with `PresentHookController` and `'ARKI'`.
    pub fn install_shared_scene_surface(&mut self, surface: SharedVulkanSceneSurface) -> InteropResult<()> {
        let cur_epoch = self.controller.resize_epoch();
        if surface.resize_epoch != cur_epoch {
            return Err(InteropError::ResizeEpochStale {
                expected: cur_epoch,
                actual: surface.resize_epoch,
            });
        }
        let handoff = surface.as_slate_handoff();
        self.register_slate_handoff(handoff)?;
        self.shared_scene_surface = Some(surface);
        self.mutex_tracker.reset();
        Ok(())
    }

    /// Records the Vulkan producer half of the `KeyedMutexProtocol` (`acquire_vulkan -> release_vulkan`)
    /// after a frame copy released key `vulkan_acquire_key` back to Vulkan.
    pub fn mark_vulkan_frame_produced(&mut self) -> InteropResult<()> {
        let proto = self.mutex_tracker.protocol();
        if self.mutex_tracker.current_key() == proto.vulkan_acquire_key {
            self.mutex_tracker.acquire_vulkan()?;
            self.mutex_tracker.release_vulkan()?;
        }
        Ok(())
    }

    pub fn last_slate_handoff(&self) -> Option<SlateCompositeHandoff> {
        self.last_slate_handoff
    }

    /// Immediately rolls back to stock UE4 (`AsePresentMode::FailedClosed`), dropping all shared
    /// interop handles & COM references with `0` leaks.
    pub fn fail_closed(&mut self, reason: FallbackReason) {
        self.shared_scene_surface = None;
        self.slate_export.clear();
        self.last_slate_handoff = None;
        self.pending_copy = None;
        self.backbuffers.invalidate();
        self.mutex_tracker.reset();
        self.present_mode = AsePresentMode::FailedClosed;
        self.last_fallback_reason = reason;
        self.controller.set_slate_ready(false);
        match reason {
            FallbackReason::DeviceRemoved => {
                self.controller.trigger_device_removed();
                if let Some(ref mut sess) = self.interop_session {
                    let _ = sess.report_device_removed();
                }
            }
            FallbackReason::AbiMismatch => {
                self.controller.latch_abi_mismatch();
            }
            FallbackReason::ImportFailed => {
                self.controller.complete_present(PresentOutcome::ImportFailed);
            }
            FallbackReason::HostRenderError => {
                self.controller.complete_present(PresentOutcome::HostRenderError);
            }
            _ => {
                let _ = self.controller.set_hot_toggle(CutoverMode::StockUe);
                self.controller.latch_abi_mismatch();
            }
        }
    }

    /// Executes the synchronized 3D-before-Slate D3D11 handoff:
    /// validates the real acquired backbuffer against the shared Vulkan scene surface, acquires
    /// `IDXGIKeyedMutex`, executes `ID3D11DeviceContext::CopyResource(real_backbuffer, shared_surface)`,
    /// and unconditionally releases `IDXGIKeyedMutex` BEFORE native UE4 Slate draws HUD/menus on top.
    ///
    /// Returns `Ok(false)` in [`AsePresentMode::ObserverOnly`] or [`AsePresentMode::FailedClosed`]
    /// (zero work). On any error while cutover is armed, fails closed immediately with `0` handle leaks.
    pub fn on_before_slate_copy(
        &mut self,
        backbuffer: AcquiredBackbufferIdentity,
        vulkan_status: VulkanCompletionStatus,
        native_ue4_3d_skipped: bool,
        ops: &mut impl D3d11CopyOps,
    ) -> InteropResult<bool> {
        self.pending_copy = None;
        if !self.cutover_armed || self.present_mode == AsePresentMode::FailedClosed {
            return Ok(false);
        }
        if vulkan_status != VulkanCompletionStatus::Completed {
            let reason = match vulkan_status {
                VulkanCompletionStatus::CapabilityMismatch => FallbackReason::AbiMismatch,
                VulkanCompletionStatus::SyncFailed => FallbackReason::ImportFailed,
                _ => FallbackReason::HostRenderError,
            };
            self.fail_closed(reason);
            return Err(InteropError::VulkanFrameNotReady);
        }
        if !self.controller.should_skip_ue_3d() {
            self.present_mode = AsePresentMode::ObserverOnly;
            return Ok(false);
        }
        let Some(ref surface) = self.shared_scene_surface else {
            self.fail_closed(FallbackReason::SlateNotReady);
            return Err(InteropError::SharedSurfaceNotReady);
        };
        if !surface.matches_backbuffer(&backbuffer) {
            let err = InteropError::BackbufferMismatch {
                expected_width: surface.width,
                expected_height: surface.height,
                expected_format: surface.format.as_dxgi(),
                expected_epoch: surface.resize_epoch,
                actual_width: backbuffer.width,
                actual_height: backbuffer.height,
                actual_format: backbuffer.dxgi_format,
                actual_epoch: backbuffer.resize_epoch,
            };
            self.fail_closed(FallbackReason::ImportFailed);
            return Err(err);
        }

        let proto = surface.protocol;
        let src_tex_ptr = surface.texture_ptr();
        if let Err(e) = self.mutex_tracker.acquire_d3d11() {
            self.fail_closed(FallbackReason::ImportFailed);
            return Err(e);
        }
        if let Err(e) = ops.acquire_keyed_mutex(surface, proto.d3d11_acquire_key, proto.timeout_ms) {
            let reason = if matches!(e, InteropError::DeviceRemoved) {
                FallbackReason::DeviceRemoved
            } else {
                FallbackReason::ImportFailed
            };
            self.fail_closed(reason);
            return Err(e);
        }

        let copy_res = ops.copy_resource(backbuffer.resource_ptr, src_tex_ptr);
        let rel_res = ops.release_keyed_mutex(surface, proto.vulkan_acquire_key);
        let track_rel_res = self.mutex_tracker.release_d3d11();

        if let Err(e) = copy_res.and(rel_res).and(track_rel_res) {
            let reason = if matches!(e, InteropError::DeviceRemoved) {
                FallbackReason::DeviceRemoved
            } else {
                FallbackReason::ImportFailed
            };
            self.fail_closed(reason);
            return Err(e);
        }

        self.present_mode = AsePresentMode::DirectD3d11BeforeSlate;
        self.last_fallback_reason = FallbackReason::None;
        self.pending_copy = Some(PendingBeforeSlateCopy {
            backbuffer,
            native_ue4_3d_skipped,
            keyed_mutex_synced: true,
        });
        Ok(true)
    }

    /// Consumes the real acquired D3D11 backbuffer from `IDXGISwapChain::GetBuffer(0, IID_ID3D11Texture2D)`
    /// and drives both `PresentHookController` and optional `'ARKI'` session (zero synthetic counters,
    /// zero discarded decisions).
    pub fn begin_present_observed(
        &mut self,
        backbuffer: InteropResult<AcquiredBackbufferIdentity>,
        vulkan_status: VulkanCompletionStatus,
        native_ue4_3d_skipped: bool,
    ) -> AsePresentDecision {
        // D3D11 DXGI swapchains always expose the active backbuffer at buffer index 0.
        let mut ctrl_dec = self.controller.begin_present(0);
        if let Some(ref mut sess) = self.interop_session {
            let (rc, dec) = sess.begin_present(0);
            if rc != ARK_INTEROP_OK {
                self.fail_closed(FallbackReason::AbiMismatch);
                ctrl_dec = PresentDecision::PassThroughStockUe {
                    reason: FallbackReason::AbiMismatch,
                    epoch: self.controller.resize_epoch(),
                };
            } else if dec.action == CutoverMode::StockUe as u32 {
                ctrl_dec = PresentDecision::PassThroughStockUe {
                    reason: FallbackReason::from_u32(dec.fallback_reason),
                    epoch: dec.resize_epoch,
                };
            }
        }

        let pending_copy = self.pending_copy.take();
        let bb = match backbuffer {
            Ok(id) if id.is_valid() => id,
            Ok(_) => {
                self.fail_closed(FallbackReason::ImportFailed);
                let reason = FallbackReason::ImportFailed;
                self.pending_present = Some(PendingPresentState {
                    mode: AsePresentMode::FailedClosed,
                    backbuffer: AcquiredBackbufferIdentity::default(),
                    vulkan_status: VulkanCompletionStatus::SyncFailed,
                    native_ue4_3d_skipped: false,
                    copy_before_slate_executed: false,
                    keyed_mutex_synced: false,
                    fallback_reason: reason,
                });
                return AsePresentDecision {
                    mode: AsePresentMode::FailedClosed,
                    controller_decision: PresentDecision::PassThroughStockUe {
                        reason,
                        epoch: self.controller.resize_epoch(),
                    },
                    backbuffer: None,
                    fallback_reason: reason,
                };
            }
            Err(e) => {
                let reason = if matches!(e, InteropError::DeviceRemoved) {
                    FallbackReason::DeviceRemoved
                } else {
                    FallbackReason::ImportFailed
                };
                self.fail_closed(reason);
                self.pending_present = Some(PendingPresentState {
                    mode: AsePresentMode::FailedClosed,
                    backbuffer: AcquiredBackbufferIdentity::default(),
                    vulkan_status: VulkanCompletionStatus::SyncFailed,
                    native_ue4_3d_skipped: false,
                    copy_before_slate_executed: false,
                    keyed_mutex_synced: false,
                    fallback_reason: reason,
                });
                return AsePresentDecision {
                    mode: AsePresentMode::FailedClosed,
                    controller_decision: PresentDecision::PassThroughStockUe {
                        reason,
                        epoch: self.controller.resize_epoch(),
                    },
                    backbuffer: None,
                    fallback_reason: reason,
                };
            }
        };

        let (mode, copy_executed, km_synced, skipped_3d, fallback_reason) =
            if self.present_mode == AsePresentMode::FailedClosed {
                (
                    AsePresentMode::FailedClosed,
                    false,
                    false,
                    false,
                    self.last_fallback_reason,
                )
            } else if !self.cutover_armed {
                self.present_mode = AsePresentMode::ObserverOnly;
                (
                    AsePresentMode::ObserverOnly,
                    false,
                    false,
                    false,
                    FallbackReason::None,
                )
            } else if let (
                PresentDecision::RunFullCutoverWithSlate { .. },
                Some(copied),
                VulkanCompletionStatus::Completed,
            ) = (ctrl_dec, pending_copy, vulkan_status)
            {
                if copied.backbuffer.resource_ptr == bb.resource_ptr
                    && copied.backbuffer.resize_epoch == bb.resize_epoch
                    && copied.backbuffer.width == bb.width
                    && copied.backbuffer.height == bb.height
                    && copied.backbuffer.dxgi_format == bb.dxgi_format
                    && copied.keyed_mutex_synced
                {
                    self.present_mode = AsePresentMode::DirectD3d11BeforeSlate;
                    (
                        AsePresentMode::DirectD3d11BeforeSlate,
                        true,
                        true,
                        copied.native_ue4_3d_skipped || native_ue4_3d_skipped,
                        FallbackReason::None,
                    )
                } else {
                    self.fail_closed(FallbackReason::ImportFailed);
                    (
                        AsePresentMode::FailedClosed,
                        false,
                        false,
                        false,
                        FallbackReason::ImportFailed,
                    )
                }
            } else if matches!(
                vulkan_status,
                VulkanCompletionStatus::HostError
                    | VulkanCompletionStatus::SyncFailed
                    | VulkanCompletionStatus::CapabilityMismatch
            ) {
                let reason = match vulkan_status {
                    VulkanCompletionStatus::CapabilityMismatch => FallbackReason::AbiMismatch,
                    VulkanCompletionStatus::SyncFailed => FallbackReason::ImportFailed,
                    _ => FallbackReason::HostRenderError,
                };
                self.fail_closed(reason);
                (AsePresentMode::FailedClosed, false, false, false, reason)
            } else {
                // Cutover armed, but benignly waiting (e.g. warmup frame / ResizeInProgress / SlateNotReady).
                let reason = match ctrl_dec {
                    PresentDecision::PassThroughStockUe { reason, .. } => reason,
                    _ => FallbackReason::SlateNotReady,
                };
                self.present_mode = AsePresentMode::ObserverOnly;
                (AsePresentMode::ObserverOnly, false, false, false, reason)
            };

        self.pending_present = Some(PendingPresentState {
            mode,
            backbuffer: bb,
            vulkan_status,
            native_ue4_3d_skipped: skipped_3d,
            copy_before_slate_executed: copy_executed,
            keyed_mutex_synced: km_synced,
            fallback_reason,
        });

        AsePresentDecision {
            mode,
            controller_decision: ctrl_dec,
            backbuffer: Some(bb),
            fallback_reason,
        }
    }

    /// Finalizes `IDXGISwapChain::Present` and records an immutable, verified [`AseFrameReceipt`].
    pub fn complete_present_with_receipt(
        &mut self,
        hr: i32,
        vulkan_status: VulkanCompletionStatus,
    ) -> AseFrameReceipt {
        let pending = self.pending_present.take().unwrap_or(PendingPresentState {
            mode: self.present_mode,
            backbuffer: self.backbuffers.current().unwrap_or_default(),
            vulkan_status,
            native_ue4_3d_skipped: false,
            copy_before_slate_executed: false,
            keyed_mutex_synced: false,
            fallback_reason: self.last_fallback_reason,
        });

        let effective_vk = if matches!(
            pending.vulkan_status,
            VulkanCompletionStatus::SyncFailed | VulkanCompletionStatus::CapabilityMismatch
        ) {
            pending.vulkan_status
        } else {
            vulkan_status
        };

        let outcome = if is_device_removed_hresult(hr) {
            PresentOutcome::DeviceRemoved
        } else if hr < 0 {
            PresentOutcome::ImportFailed
        } else if matches!(
            effective_vk,
            VulkanCompletionStatus::HostError | VulkanCompletionStatus::CapabilityMismatch
        ) {
            PresentOutcome::HostRenderError
        } else if matches!(effective_vk, VulkanCompletionStatus::SyncFailed) {
            PresentOutcome::ImportFailed
        } else {
            PresentOutcome::Ok
        };

        self.controller.complete_present(outcome);
        if let Some(ref mut sess) = self.interop_session {
            let _ = sess.complete_present(outcome.to_cabi_code());
        }

        let (final_mode, final_fallback) = match outcome {
            PresentOutcome::DeviceRemoved => {
                self.fail_closed(FallbackReason::DeviceRemoved);
                (AsePresentMode::FailedClosed, FallbackReason::DeviceRemoved)
            }
            PresentOutcome::ImportFailed => {
                if self.cutover_armed || pending.mode == AsePresentMode::FailedClosed {
                    self.fail_closed(FallbackReason::ImportFailed);
                    (AsePresentMode::FailedClosed, FallbackReason::ImportFailed)
                } else {
                    (AsePresentMode::ObserverOnly, FallbackReason::ImportFailed)
                }
            }
            PresentOutcome::HostRenderError => {
                let reason = if matches!(effective_vk, VulkanCompletionStatus::CapabilityMismatch) {
                    FallbackReason::AbiMismatch
                } else {
                    FallbackReason::HostRenderError
                };
                if self.cutover_armed || pending.mode == AsePresentMode::FailedClosed {
                    self.fail_closed(reason);
                    (AsePresentMode::FailedClosed, reason)
                } else {
                    (AsePresentMode::ObserverOnly, reason)
                }
            }
            PresentOutcome::Ok => (pending.mode, pending.fallback_reason),
        };

        self.receipt_frame_seq = self.receipt_frame_seq.saturating_add(1);
        let receipt = AseFrameReceipt {
            frame_index: self.receipt_frame_seq,
            present_mode: final_mode,
            backbuffer: pending.backbuffer,
            vulkan_status: effective_vk,
            native_ue4_3d_skipped: pending.native_ue4_3d_skipped,
            copy_before_slate_executed: pending.copy_before_slate_executed,
            keyed_mutex_synced: pending.keyed_mutex_synced,
            present_outcome: outcome,
            present_hresult: hr,
            fallback_reason: final_fallback,
        };
        match final_mode {
            AsePresentMode::ObserverOnly => {
                self.observer_only_receipts = self.observer_only_receipts.saturating_add(1);
            }
            AsePresentMode::DirectD3d11BeforeSlate => {
                if receipt.is_verified_cutover() {
                    self.verified_cutover_receipts = self.verified_cutover_receipts.saturating_add(1);
                }
            }
            AsePresentMode::FailedClosed => {
                self.failed_closed_receipts = self.failed_closed_receipts.saturating_add(1);
            }
        }
        self.last_receipt = Some(receipt);
        receipt
    }

    /// Pre-`ResizeBuffers`: releases shared Vulkan scene surface + cached Slate handle (`CloseHandle`
    /// + COM `Release` -> `0` leaks), invalidates backbuffer tracking, clears keyed-mutex state,
    /// bumps resize epoch, and drops active mode out of cutover.
    pub fn on_resize_begin(
        &mut self,
        width: u32,
        height: u32,
        buffer_count: u32,
        raw_dxgi_format: u32,
    ) -> InteropResult<ResizeToken> {
        self.shared_scene_surface = None;
        self.slate_export.clear();
        self.last_slate_handoff = None;
        self.pending_copy = None;
        self.pending_present = None;
        self.backbuffers.invalidate();
        self.mutex_tracker.reset();
        if self.present_mode == AsePresentMode::DirectD3d11BeforeSlate {
            self.present_mode = AsePresentMode::ObserverOnly;
        }

        let (w, h, bufs, fmt) = match self
            .controller
            .resolve_dxgi_resize_args(width, height, buffer_count, raw_dxgi_format)
        {
            Ok(v) => v,
            Err(e) => {
                self.fail_closed(FallbackReason::ResizeFailed);
                return Err(e);
            }
        };
        let tok = match self.controller.begin_resize_buffers(w, h, bufs, fmt) {
            Ok(t) => t,
            Err(e) => {
                self.fail_closed(FallbackReason::ResizeFailed);
                return Err(e);
            }
        };
        self.pending_resize = Some(tok);

        if let Some(ref mut sess) = self.interop_session {
            let (rc, dll_epoch) = sess.begin_resize(w, h, bufs, fmt.as_dxgi());
            if rc == ARK_INTEROP_OK {
                self.pending_dll_epoch = Some(dll_epoch);
            } else {
                self.fail_closed(FallbackReason::AbiMismatch);
                self.pending_dll_epoch = None;
            }
        }
        Ok(tok)
    }

    /// Post-`ResizeBuffers`: completes the resize epoch or fails closed immediately on error.
    pub fn on_resize_end(&mut self, hr: i32, luid_ok: bool) -> InteropResult<SwapChainGeometry> {
        let succeeded = hr >= 0 && !is_device_removed_hresult(hr);
        if is_device_removed_hresult(hr) {
            self.fail_closed(FallbackReason::DeviceRemoved);
        }
        let Some(tok) = self.pending_resize.take() else {
            self.fail_closed(FallbackReason::ResizeFailed);
            return Err(InteropError::ResizeEpochStale {
                expected: self.controller.resize_epoch(),
                actual: 0,
            });
        };
        if let (Some(sess), Some(dll_epoch)) = (self.interop_session.as_mut(), self.pending_dll_epoch.take()) {
            let rc = sess.complete_resize(dll_epoch, succeeded, luid_ok);
            if rc != ARK_INTEROP_OK && succeeded && luid_ok {
                self.fail_closed(FallbackReason::AbiMismatch);
            }
        }
        match self.controller.complete_resize_buffers(tok, succeeded, luid_ok) {
            Ok(geom) => Ok(geom),
            Err(e) => {
                let reason = if is_device_removed_hresult(hr) {
                    FallbackReason::DeviceRemoved
                } else if !luid_ok {
                    FallbackReason::LuidMismatch
                } else {
                    FallbackReason::ResizeFailed
                };
                self.fail_closed(reason);
                Err(e)
            }
        }
    }

    pub fn shutdown(&mut self) {
        self.shared_scene_surface = None;
        self.slate_export.clear();
        self.last_slate_handoff = None;
        self.pending_resize = None;
        self.pending_dll_epoch = None;
        self.pending_copy = None;
        self.pending_present = None;
        self.interop_session = None;
        self.backbuffers.invalidate();
        self.mutex_tracker.reset();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host_bridge::abi::{
        ARK_INTEROP_ERR_ABI_MISMATCH, ARK_INTEROP_ERR_DEVICE_REMOVED,
        ARK_INTEROP_ERR_LUID_MISMATCH, ARK_INTEROP_ERR_STALE_EPOCH, ArkInteropConfigC,
        ArkInteropHandle, INTEROP_ABI_MAGIC, InteropVtable,
    };
    use crate::host_bridge::extract::SliceMemory;

    const RTX_3070_MOCK_LUID: AdapterLuid = AdapterLuid::from_parts(0x0001_2A4F, 0);
    const IGPU_MOCK_LUID: AdapterLuid = AdapterLuid::from_parts(0x0000_9911, 0);

    fn put_u8(buf: &mut [u8], off: usize, v: u8) {
        buf[off] = v;
    }
    fn put_u32(buf: &mut [u8], off: usize, v: u32) {
        buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
    }
    fn put_u64(buf: &mut [u8], off: usize, v: u64) {
        buf[off..off + 8].copy_from_slice(&v.to_le_bytes());
    }

    #[test]
    fn d3d11_viewport_and_rhi_snapshot_read_via_pdb_offsets_and_null_fails_closed() {
        const BASE: u64 = 0x0000_0002_0000_0000;
        let mut mem = vec![0u8; 0x10000];

        let rhi_off = 0x2000;
        let vp_arr_off = 0x2F00;
        let vp_off = 0x6000;
        let bb_off = 0x6400;
        put_u64(&mut mem, rhi_off + rf::FD3D11DynamicRHI_Direct3DDevice, BASE + 0x8000);
        put_u64(&mut mem, rhi_off + rf::FD3D11DynamicRHI_Direct3DDeviceIMContext, BASE + 0x8080);
        put_u64(&mut mem, rhi_off + rf::FD3D11DynamicRHI_DrawingViewport, BASE + vp_off as u64);
        put_u64(&mut mem, rhi_off + rf::FD3D11DynamicRHI_Viewports, BASE + vp_arr_off as u64);
        put_u32(&mut mem, rhi_off + rf::FD3D11DynamicRHI_Viewports + 8, 1);
        put_u32(&mut mem, rhi_off + rf::FD3D11DynamicRHI_Viewports + 12, 1);
        put_u64(&mut mem, vp_arr_off, BASE + vp_off as u64);

        put_u64(&mut mem, vp_off + rf::FD3D11Viewport_D3DRHI, BASE + rhi_off as u64);
        put_u64(&mut mem, vp_off + rf::FD3D11Viewport_WindowHandle, 0x0012_3456);
        put_u32(&mut mem, vp_off + rf::FD3D11Viewport_SizeX, 1920);
        put_u32(&mut mem, vp_off + rf::FD3D11Viewport_SizeY, 1080);
        put_u8(&mut mem, vp_off + rf::FD3D11Viewport_bIsFullscreen, 0);
        put_u32(&mut mem, vp_off + rf::FD3D11Viewport_PixelFormat, 2);
        put_u64(&mut mem, vp_off + rf::FD3D11Viewport_SwapChain, BASE + 0x7100);
        put_u64(&mut mem, vp_off + rf::FD3D11Viewport_BackBuffer, BASE + bb_off as u64);
        // Multiple-inheritance regression proof: TD3D11Texture2D<FD3D11BaseTexture2D> puts
        // FD3D11TextureBase at a non-zero secondary base offset (+0x70), so Resource lives at
        // TD3D11Texture2D_FD3D11BaseTexture2D__Resource (+0xA8), NOT FD3D11TextureBase_Resource (+0x38).
        assert!(
            rf::TD3D11Texture2D_FD3D11BaseTexture2D__Resource > rf::FD3D11TextureBase_Resource,
            "TD3D11Texture2D<FD3D11BaseTexture2D>::Resource must include multiple-inheritance base offset"
        );
        put_u64(&mut mem, bb_off + rf::FD3D11TextureBase_Resource, 0xDEAD_BEEF_CAFE_0000);
        put_u64(&mut mem, bb_off + rf::TD3D11Texture2D_FD3D11BaseTexture2D__Resource, BASE + 0x7200);

        let reader = SliceMemory::new(BASE, &mem);
        let rhi = read_d3d11_rhi_snapshot(&reader, BASE + rhi_off as u64).expect("valid rhi");
        assert_eq!(rhi.d3d11_device_ptr, BASE + 0x8000);
        assert_eq!(rhi.d3d11_im_context_ptr, BASE + 0x8080);
        assert_eq!(rhi.drawing_viewport_ptr, BASE + vp_off as u64);
        assert_eq!(rhi.first_viewport_ptr, BASE + vp_off as u64);

        let vp = read_d3d11_viewport_snapshot(&reader, BASE + vp_off as u64).expect("valid viewport");
        assert_eq!((vp.width, vp.height), (1920, 1080));
        assert_eq!(vp.swap_chain_ptr, BASE + 0x7100);
        assert_eq!(vp.d3d11_texture_ptr, BASE + 0x7200);
        assert_eq!(
            InteropFormat::from_ue45_pixel_format(vp.pixel_format),
            Some(InteropFormat::B8G8R8A8Unorm)
        );

        let mut scaffold = D3D11SlateExportScaffold::new();
        assert!(scaffold.cached().is_none());
        let null_vp = D3D11ViewportSnapshot {
            d3d11_texture_ptr: 0,
            ..vp
        };
        assert_eq!(unsafe { scaffold.export_from_snapshot(null_vp) }.err(), Some(ARK_HOST_ERR_NULL_PTR));
    }

    #[test]
    fn keyed_mutex_ping_pong_0_to_1_to_0_and_invalid_transitions_fail_closed() {
        let mut tracker = KeyedMutexTracker::new(KeyedMutexProtocol::default());
        assert_eq!(tracker.current_key(), 0);

        // Vulkan cannot acquire before D3D11 releases key 1.
        assert!(matches!(tracker.acquire_vulkan(), Err(InteropError::KeyedMutexTimeout { key: 1, .. })));

        // Full 0 -> 1 -> 0 cycle across 5 frames.
        for _ in 0..5 {
            tracker.acquire_d3d11().unwrap();
            // Double acquire fails closed.
            assert!(tracker.acquire_d3d11().is_err());
            assert!(tracker.acquire_vulkan().is_err());
            tracker.release_d3d11().unwrap();
            assert_eq!(tracker.current_key(), 1);

            tracker.acquire_vulkan().unwrap();
            assert!(tracker.acquire_d3d11().is_err());
            tracker.release_vulkan().unwrap();
            assert_eq!(tracker.current_key(), 0);
        }

        // Release when not held fails closed.
        assert!(tracker.release_d3d11().is_err());
        assert!(tracker.release_vulkan().is_err());

        // Equal D3D11/Vulkan keys rejected at descriptor validation.
        let mut bad_desc = D3d11SlateSurfaceDesc::slate_rgba8_read_only(1920, 1080, true).unwrap();
        bad_desc.mutex_protocol.d3d11_acquire_key = 7;
        bad_desc.mutex_protocol.vulkan_acquire_key = 7;
        assert!(bad_desc.validate().is_err());
    }

    #[test]
    fn resize_epoch_invalidation_across_5_cycles_has_zero_handle_leaks() {
        let baseline_handles = live_win32_handle_count();
        let ctrl = PresentHookController::new(1920, 1080, 2, InteropFormat::R8G8B8A8Unorm).unwrap();
        ctrl.verify_adapter_luid(RTX_3070_MOCK_LUID, RTX_3070_MOCK_LUID).unwrap();
        ctrl.set_slate_ready(true);
        assert_eq!(
            ctrl.set_hot_toggle(CutoverMode::FullCutoverWithSlate).unwrap(),
            CutoverMode::FullCutoverWithSlate
        );

        let sizes = [
            (2560, 1440, 3, InteropFormat::R10G10B10A2Unorm),
            (1280, 720, 2, InteropFormat::B8G8R8A8Unorm),
            (3840, 2160, 4, InteropFormat::R16G16B16A16Float),
            (1920, 1080, 3, InteropFormat::R8G8B8A8Unorm),
            (1600, 900, 2, InteropFormat::R8G8B8A8Unorm),
        ];

        let mut active_surface: Option<ExportedD3d11Surface> = None;
        for (idx, &(w, h, bufs, fmt)) in sizes.iter().enumerate() {
            // Drop old epoch surface BEFORE DXGI ResizeBuffers!
            drop(active_surface.take());
            assert_eq!(live_win32_handle_count(), baseline_handles);

            let tok = ctrl.begin_resize_buffers(w, h, bufs, fmt).unwrap();
            assert_eq!(tok.epoch, (idx as u64) + 2);
            // Present during resize MUST pass through to StockUe.
            assert_eq!(
                ctrl.begin_present(0),
                PresentDecision::PassThroughStockUe {
                    reason: FallbackReason::ResizeInProgress,
                    epoch: tok.epoch,
                }
            );
            assert!(!ctrl.should_skip_ue_3d());

            let geom = ctrl.complete_resize_buffers(tok, true, true).unwrap();
            assert_eq!((geom.width, geom.height, geom.buffer_count, geom.format), (w, h, bufs, fmt));

            // Slate not yet re-exported -> soft StockUe fallback.
            assert_eq!(
                ctrl.begin_present(bufs - 1),
                PresentDecision::PassThroughStockUe {
                    reason: FallbackReason::SlateNotReady,
                    epoch: tok.epoch,
                }
            );

            let desc = D3d11SlateSurfaceDesc {
                width: w,
                height: h,
                format: fmt,
                access: D3d11ShareAccess::ReadOnly,
                use_keyed_mutex: true,
                mutex_protocol: KeyedMutexProtocol::default(),
            };
            let surf = ExportedD3d11Surface::new_mock(
                &desc,
                RTX_3070_MOCK_LUID,
                tok.epoch,
                0x4000 + (idx as isize) * 0x10,
            )
            .unwrap();
            let handoff = surf.as_slate_handoff();
            assert!(handoff.is_valid());
            assert_ne!(handoff.flags & SlateCompositeHandoff::FLAG_D3D11_KEYED_MUTEX, 0);
            assert_eq!(handoff.width, w);
            assert_eq!(handoff.height, h);
            active_surface = Some(surf);
            assert_eq!(live_win32_handle_count(), baseline_handles + 1);

            ctrl.set_slate_ready(true);
            assert!(ctrl.arm_skip_renderer_cleanup());
            assert_eq!(
                ctrl.begin_present(bufs - 1),
                PresentDecision::RunFullCutoverWithSlate {
                    epoch: tok.epoch,
                    backbuffer_index: bufs - 1,
                    skip_renderer_cleanup_armed: true,
                }
            );
            ctrl.ack_skip_renderer_cleanup();
            ctrl.complete_present(PresentOutcome::Ok);

            // Duplicate/stale token completion rejected cleanly.
            assert_eq!(
                ctrl.complete_resize_buffers(tok, true, true),
                Err(InteropError::ResizeEpochStale {
                    expected: tok.epoch,
                    actual: tok.epoch,
                })
            );
        }

        drop(active_surface);
        assert_eq!(live_win32_handle_count(), baseline_handles);
        assert_eq!(ctrl.stats().skip_cleanup_acks, 5);
        assert_eq!(ctrl.stats().cutover_frames, 5);
    }

    #[test]
    fn fail_closed_fallback_on_luid_mismatch_device_removed_resize_fail_and_zero_args() {
        let ctrl = PresentHookController::new(1920, 1080, 3, InteropFormat::B8G8R8A8Unorm).unwrap();

        // DXGI 0-sentinel resolution preserves current width/height/buffer_count/format.
        assert_eq!(
            ctrl.resolve_dxgi_resize_args(0, 0, 0, dxgi_format::UNKNOWN).unwrap(),
            (1920, 1080, 3, InteropFormat::B8G8R8A8Unorm)
        );
        assert!(ctrl.resolve_dxgi_resize_args(1280, 720, 2, 9999).is_err());

        // Cannot enter cutover before LUID verified.
        assert!(ctrl.set_hot_toggle(CutoverMode::ShadowPreview).is_err());
        assert_eq!(ctrl.active_mode(), CutoverMode::StockUe);

        // Mismatched LUID fails closed.
        assert!(ctrl.verify_adapter_luid(RTX_3070_MOCK_LUID, IGPU_MOCK_LUID).is_err());
        assert_eq!(ctrl.stats().last_fallback_reason, FallbackReason::LuidMismatch as u32);

        // Valid LUID allows ShadowPreview; out-of-range backbuffer fails closed.
        ctrl.verify_adapter_luid(RTX_3070_MOCK_LUID, RTX_3070_MOCK_LUID).unwrap();
        ctrl.set_hot_toggle(CutoverMode::ShadowPreview).unwrap();
        assert_eq!(
            ctrl.begin_present(9),
            PresentDecision::PassThroughStockUe {
                reason: FallbackReason::BackbufferOutOfRange,
                epoch: 1,
            }
        );
        assert_eq!(ctrl.active_mode(), CutoverMode::StockUe);

        // Resize failure falls back to StockUe.
        ctrl.set_hot_toggle(CutoverMode::ShadowPreview).unwrap();
        let tok = ctrl.begin_resize_buffers(1280, 720, 2, InteropFormat::R8G8B8A8Unorm).unwrap();
        assert!(ctrl.complete_resize_buffers(tok, false, true).is_err());
        assert_eq!(ctrl.active_mode(), CutoverMode::StockUe);
        assert_eq!(ctrl.stats().last_fallback_reason, FallbackReason::ResizeFailed as u32);

        // DeviceRemoved HRESULT latches permanently until explicit reset.
        assert!(is_device_removed_hresult(DXGI_ERROR_DEVICE_REMOVED));
        assert!(is_device_removed_hresult(DXGI_ERROR_DEVICE_RESET));
        assert!(!is_device_removed_hresult(0));
        ctrl.set_hot_toggle(CutoverMode::ShadowPreview).unwrap();
        ctrl.complete_present(PresentOutcome::DeviceRemoved);
        assert_eq!(ctrl.active_mode(), CutoverMode::StockUe);
        assert_eq!(ctrl.set_hot_toggle(CutoverMode::ShadowPreview), Err(InteropError::DeviceRemoved));
        assert!(ctrl.stats().device_removed);

        // Explicit recovery restores operation after adapter reset.
        ctrl.recover_after_device_reset(RTX_3070_MOCK_LUID, RTX_3070_MOCK_LUID).unwrap();
        assert_eq!(
            ctrl.set_hot_toggle(CutoverMode::ShadowPreview).unwrap(),
            CutoverMode::ShadowPreview
        );
    }

    #[test]
    fn coordinator_syncs_with_mock_arki_cabi_session_and_falls_back_on_error() {
        struct MockInteropState {
            ctrl: PresentHookController,
            pending_tok: Option<ResizeToken>,
            slate: Option<SlateCompositeHandoff>,
            force_present_err: bool,
        }

        unsafe extern "C" fn m_abi() -> u32 {
            INTEROP_ABI_VERSION
        }
        unsafe extern "C" fn m_create(cfg: *const ArkInteropConfigC, out: *mut *mut ArkInteropHandle) -> i32 {
            let c = unsafe { &*cfg };
            if c.magic != INTEROP_ABI_MAGIC || c.abi_version != INTEROP_ABI_VERSION {
                return ARK_INTEROP_ERR_ABI_MISMATCH;
            }
            let fmt = InteropFormat::from_dxgi(c.dxgi_format).unwrap();
            let ctrl = PresentHookController::new(c.width, c.height, c.buffer_count, fmt).unwrap();
            let st = Box::new(MockInteropState {
                ctrl,
                pending_tok: None,
                slate: None,
                force_present_err: false,
            });
            unsafe { *out = Box::into_raw(st).cast() };
            ARK_INTEROP_OK
        }
        unsafe extern "C" fn m_destroy(h: *mut ArkInteropHandle) -> i32 {
            if !h.is_null() {
                drop(unsafe { Box::from_raw(h.cast::<MockInteropState>()) });
            }
            ARK_INTEROP_OK
        }
        unsafe extern "C" fn m_verify_luid(h: *mut ArkInteropHandle, d3d: u64, vk: u64) -> i32 {
            let s = unsafe { &*h.cast::<MockInteropState>() };
            match s.ctrl.verify_adapter_luid(AdapterLuid::from_u64(d3d), AdapterLuid::from_u64(vk)) {
                Ok(()) => ARK_INTEROP_OK,
                Err(_) => ARK_INTEROP_ERR_LUID_MISMATCH,
            }
        }
        unsafe extern "C" fn m_set_mode(h: *mut ArkInteropHandle, mode: u32) -> i32 {
            let s = unsafe { &*h.cast::<MockInteropState>() };
            match s.ctrl.set_hot_toggle(CutoverMode::from_u32(mode).unwrap()) {
                Ok(_) => ARK_INTEROP_OK,
                Err(InteropError::DeviceRemoved) => ARK_INTEROP_ERR_DEVICE_REMOVED,
                Err(_) => ARK_INTEROP_ERR_LUID_MISMATCH,
            }
        }
        unsafe extern "C" fn m_get_mode(h: *const ArkInteropHandle) -> u32 {
            let s = unsafe { &*h.cast::<MockInteropState>() };
            s.ctrl.active_mode() as u32
        }
        unsafe extern "C" fn m_begin_present(
            h: *mut ArkInteropHandle,
            bb: u32,
            out: *mut ArkPresentDecisionC,
        ) -> i32 {
            let s = unsafe { &*h.cast::<MockInteropState>() };
            if s.force_present_err {
                return ARK_INTEROP_ERR_ABI_MISMATCH;
            }
            let dec = s.ctrl.begin_present(bb).to_cabi(bb);
            unsafe { *out = dec };
            ARK_INTEROP_OK
        }
        unsafe extern "C" fn m_complete_present(h: *mut ArkInteropHandle, code: i32) -> i32 {
            let s = unsafe { &*h.cast::<MockInteropState>() };
            let out = match code {
                ARK_PRESENT_OUTCOME_OK => PresentOutcome::Ok,
                ARK_PRESENT_OUTCOME_IMPORT_FAILED => PresentOutcome::ImportFailed,
                ARK_PRESENT_OUTCOME_DEVICE_REMOVED => PresentOutcome::DeviceRemoved,
                _ => PresentOutcome::HostRenderError,
            };
            s.ctrl.complete_present(out);
            ARK_INTEROP_OK
        }
        unsafe extern "C" fn m_begin_resize(
            h: *mut ArkInteropHandle,
            w: u32,
            ht: u32,
            bufs: u32,
            fmt: u32,
            out_epoch: *mut u64,
        ) -> i32 {
            let s = unsafe { &mut *h.cast::<MockInteropState>() };
            let tok = s
                .ctrl
                .begin_resize_buffers(w, ht, bufs, InteropFormat::from_dxgi(fmt).unwrap())
                .unwrap();
            s.pending_tok = Some(tok);
            s.slate = None;
            unsafe { *out_epoch = tok.epoch };
            ARK_INTEROP_OK
        }
        unsafe extern "C" fn m_complete_resize(
            h: *mut ArkInteropHandle,
            epoch: u64,
            ok: u32,
            luid_ok: u32,
        ) -> i32 {
            let s = unsafe { &mut *h.cast::<MockInteropState>() };
            let Some(tok) = s.pending_tok.take().filter(|t| t.epoch == epoch) else {
                return ARK_INTEROP_ERR_STALE_EPOCH;
            };
            match s.ctrl.complete_resize_buffers(tok, ok != 0, luid_ok != 0) {
                Ok(_) => ARK_INTEROP_OK,
                Err(_) => ARK_INTEROP_ERR_DEVICE_REMOVED,
            }
        }
        unsafe extern "C" fn m_set_slate(h: *mut ArkInteropHandle, d: *const SlateCompositeHandoff) -> i32 {
            let s = unsafe { &mut *h.cast::<MockInteropState>() };
            s.slate = Some(unsafe { *d });
            s.ctrl.set_slate_ready(true);
            ARK_INTEROP_OK
        }
        unsafe extern "C" fn m_get_slate(h: *const ArkInteropHandle, out: *mut SlateCompositeHandoff) -> i32 {
            let s = unsafe { &*h.cast::<MockInteropState>() };
            match s.slate {
                Some(v) => {
                    unsafe { *out = v };
                    ARK_INTEROP_OK
                }
                None => ARK_INTEROP_ERR_STALE_EPOCH,
            }
        }
        unsafe extern "C" fn m_arm(h: *mut ArkInteropHandle) -> i32 {
            let s = unsafe { &*h.cast::<MockInteropState>() };
            i32::from(s.ctrl.arm_skip_renderer_cleanup())
        }
        unsafe extern "C" fn m_ack(h: *mut ArkInteropHandle) -> i32 {
            let s = unsafe { &*h.cast::<MockInteropState>() };
            s.ctrl.ack_skip_renderer_cleanup();
            ARK_INTEROP_OK
        }
        unsafe extern "C" fn m_dev_rem(h: *mut ArkInteropHandle) -> i32 {
            let s = unsafe { &*h.cast::<MockInteropState>() };
            s.ctrl.trigger_device_removed();
            ARK_INTEROP_OK
        }
        unsafe extern "C" fn m_stats(h: *const ArkInteropHandle, out: *mut ArkInteropStatsC) -> i32 {
            let s = unsafe { &*h.cast::<MockInteropState>() };
            unsafe { *out = s.ctrl.stats().to_cabi() };
            ARK_INTEROP_OK
        }

        let vt = InteropVtable {
            abi_version: m_abi,
            create: m_create,
            destroy: m_destroy,
            verify_luid: m_verify_luid,
            set_mode: m_set_mode,
            get_mode: m_get_mode,
            begin_present: m_begin_present,
            complete_present: m_complete_present,
            begin_resize: m_begin_resize,
            complete_resize: m_complete_resize,
            set_slate_handoff: m_set_slate,
            get_slate_handoff: m_get_slate,
            try_arm_skip_cleanup: m_arm,
            ack_skip_cleanup: m_ack,
            report_device_removed: m_dev_rem,
            get_stats: m_stats,
        };
        let cfg = ArkInteropConfigC::new_ase_d3d11(1920, 1080, 2, dxgi_format::B8G8R8A8_UNORM);
        let sess = InteropSession::from_vtable(vt, None, cfg).unwrap();
        let mut coord =
            AseSwapChainCoordinator::new(1920, 1080, 2, InteropFormat::B8G8R8A8Unorm, Some(sess)).unwrap();

        coord.verify_luid(RTX_3070_MOCK_LUID, RTX_3070_MOCK_LUID).unwrap();
        let surf = SharedVulkanSceneSurface::new_mock(
            1920,
            1080,
            InteropFormat::B8G8R8A8Unorm,
            RTX_3070_MOCK_LUID,
            1,
            0x7000_0100,
            0x7777,
        )
        .unwrap();
        let expected_slate = surf.as_slate_handoff();
        coord.install_shared_scene_surface(surf).unwrap();
        assert_eq!(coord.last_slate_handoff(), Some(expected_slate));
        coord.set_cutover_armed(true);
        assert_eq!(
            coord.set_mode(CutoverMode::FullCutoverWithSlate).unwrap(),
            CutoverMode::FullCutoverWithSlate
        );

        let bb = coord
            .backbuffers
            .observe(
                0xBB00_0001,
                1,
                D3d11Texture2dDesc {
                    width: 1920,
                    height: 1080,
                    format: dxgi_format::B8G8R8A8_UNORM,
                    sample_count: 1,
                    ..Default::default()
                },
            )
            .unwrap();
        let mut ops = RecordingCopyOps::default();
        assert_eq!(
            coord
                .on_before_slate_copy(bb, VulkanCompletionStatus::Completed, true, &mut ops)
                .unwrap(),
            true
        );

        let dec = coord.begin_present_observed(Ok(bb), VulkanCompletionStatus::Completed, true);
        assert_eq!(dec.mode, AsePresentMode::DirectD3d11BeforeSlate);
        assert!(matches!(
            dec.controller_decision,
            PresentDecision::RunFullCutoverWithSlate {
                epoch: 1,
                backbuffer_index: 0,
                ..
            }
        ));
        let receipt = coord.complete_present_with_receipt(0, VulkanCompletionStatus::Completed);
        assert!(receipt.is_verified_cutover());
        assert_eq!(receipt.backbuffer, bb);

        // Resize via coordinator propagates to both local controller and DLL session and releases surface.
        let tok = coord.on_resize_begin(2560, 1440, 3, dxgi_format::R8G8B8A8_UNORM).unwrap();
        assert_eq!(tok.epoch, 2);
        assert!(coord.last_slate_handoff().is_none());
        assert!(coord.shared_scene_surface.is_none());
        let geom = coord.on_resize_end(0, true).unwrap();
        assert_eq!((geom.width, geom.height, geom.buffer_count), (2560, 1440, 3));

        // DeviceRemoved HRESULT on Present end latches fail-closed FailedClosed + StockUe.
        let dev_loss_receipt =
            coord.complete_present_with_receipt(DXGI_ERROR_DEVICE_REMOVED, VulkanCompletionStatus::Completed);
        assert_eq!(dev_loss_receipt.present_mode, AsePresentMode::FailedClosed);
        assert_eq!(dev_loss_receipt.present_outcome, PresentOutcome::DeviceRemoved);
        assert_eq!(coord.present_mode(), AsePresentMode::FailedClosed);
        assert_eq!(coord.controller.active_mode(), CutoverMode::StockUe);
        let (rc, dll_stats) = coord.interop_session.as_ref().unwrap().stats();
        assert_eq!(rc, ARK_INTEROP_OK);
        assert_eq!(dll_stats.engine_flavor, ASE_ENGINE_FLAVOR);
        assert_ne!(dll_stats.flags & ArkInteropStatsC::FLAG_DEVICE_REMOVED, 0);
        coord.shutdown();
    }

    #[derive(Default)]
    struct RecordingCopyOps {
        events: Vec<String>,
        fail_acquire: Option<InteropError>,
        fail_copy: Option<InteropError>,
        fail_release: Option<InteropError>,
    }

    impl D3d11CopyOps for RecordingCopyOps {
        fn acquire_keyed_mutex(
            &mut self,
            _surface: &SharedVulkanSceneSurface,
            key: u64,
            timeout_ms: u32,
        ) -> InteropResult<()> {
            self.events.push(format!("acquire:{key}:{timeout_ms}"));
            if let Some(ref e) = self.fail_acquire {
                return Err(e.clone());
            }
            Ok(())
        }

        fn copy_resource(&mut self, dst_backbuffer_ptr: u64, src_shared_texture_ptr: u64) -> InteropResult<()> {
            self.events.push(format!("copy:{dst_backbuffer_ptr:#x}<-{src_shared_texture_ptr:#x}"));
            if let Some(ref e) = self.fail_copy {
                return Err(e.clone());
            }
            Ok(())
        }

        fn release_keyed_mutex(&mut self, _surface: &SharedVulkanSceneSurface, key: u64) -> InteropResult<()> {
            self.events.push(format!("release:{key}"));
            if let Some(ref e) = self.fail_release {
                return Err(e.clone());
            }
            Ok(())
        }
    }

    #[test]
    fn real_backbuffer_get_buffer_com_vtable_and_identity_generation_tracking() {
        #[repr(C)]
        struct FakeTexture2D {
            vtable: *const usize,
            desc: D3d11Texture2dDesc,
            refs: AtomicU32,
        }

        #[repr(C)]
        struct FakeSwapChain {
            vtable: *const usize,
            active_tex: std::sync::atomic::AtomicPtr<FakeTexture2D>,
            last_buffer_idx: AtomicU32,
            iid_matched: AtomicBool,
            return_hr: std::sync::atomic::AtomicI32,
        }

        unsafe extern "system" fn tex_release(this: *mut c_void) -> u32 {
            let t = unsafe { &*(this as *const FakeTexture2D) };
            t.refs.fetch_sub(1, Ordering::SeqCst).saturating_sub(1)
        }
        unsafe extern "system" fn tex_get_desc(this: *mut c_void, out: *mut D3d11Texture2dDesc) {
            let t = unsafe { &*(this as *const FakeTexture2D) };
            unsafe { *out = t.desc };
        }
        unsafe extern "system" fn sc_get_buffer(
            this: *mut c_void,
            buffer: u32,
            riid: *const u8,
            out_surface: *mut *mut c_void,
        ) -> i32 {
            let sc = unsafe { &*(this as *const FakeSwapChain) };
            sc.last_buffer_idx.store(buffer, Ordering::SeqCst);
            let iid = unsafe { core::slice::from_raw_parts(riid, 16) };
            sc.iid_matched.store(iid == IID_ID3D11_TEXTURE2D, Ordering::SeqCst);
            let hr = sc.return_hr.load(Ordering::SeqCst);
            if hr < 0 {
                unsafe { *out_surface = core::ptr::null_mut() };
                return hr;
            }
            let active = sc.active_tex.load(Ordering::SeqCst);
            let tex = unsafe { &*active };
            tex.refs.fetch_add(1, Ordering::SeqCst);
            unsafe { *out_surface = active as *mut c_void };
            0
        }

        let mut tex_vt = [0usize; 12];
        tex_vt[2] = tex_release as *const () as usize;
        tex_vt[ID3D11TEXTURE2D_SLOT_GET_DESC] = tex_get_desc as *const () as usize;

        let mut sc_vt = [0usize; 16];
        sc_vt[IDXGISWAPCHAIN_SLOT_GET_BUFFER] = sc_get_buffer as *const () as usize;

        let mut tex_a = FakeTexture2D {
            vtable: tex_vt.as_ptr(),
            desc: D3d11Texture2dDesc {
                width: 1920,
                height: 1080,
                format: dxgi_format::B8G8R8A8_UNORM,
                sample_count: 1,
                ..Default::default()
            },
            refs: AtomicU32::new(1),
        };
        let mut tex_b = FakeTexture2D {
            vtable: tex_vt.as_ptr(),
            desc: D3d11Texture2dDesc {
                width: 2560,
                height: 1440,
                format: dxgi_format::R10G10B10A2_UNORM,
                sample_count: 1,
                ..Default::default()
            },
            refs: AtomicU32::new(1),
        };
        let sc = FakeSwapChain {
            vtable: sc_vt.as_ptr(),
            active_tex: std::sync::atomic::AtomicPtr::new(&mut tex_a),
            last_buffer_idx: AtomicU32::new(99),
            iid_matched: AtomicBool::new(false),
            return_hr: std::sync::atomic::AtomicI32::new(0),
        };

        let mut tracker = BackbufferIdentityTracker::new();
        let sc_ptr = (&sc as *const FakeSwapChain) as u64;
        let tex_a_ptr = (&tex_a as *const FakeTexture2D) as u64;
        let tex_b_ptr = (&mut tex_b as *mut FakeTexture2D) as u64;

        // First real GetBuffer(0, IID_ID3D11Texture2D) acquisition -> generation 1.
        {
            let bb1 = unsafe { query_real_swapchain_backbuffer(sc_ptr, 1, &mut tracker) }.unwrap();
            assert_eq!(sc.last_buffer_idx.load(Ordering::SeqCst), 0);
            assert!(sc.iid_matched.load(Ordering::SeqCst));
            assert_eq!(tex_a.refs.load(Ordering::SeqCst), 2);
            assert_eq!(bb1.texture_ptr(), tex_a_ptr);
            assert_eq!(bb1.identity().generation, 1);
            assert_eq!((bb1.identity().width, bb1.identity().height), (1920, 1080));
            assert_eq!(bb1.identity().format(), Some(InteropFormat::B8G8R8A8Unorm));
        }
        // RAII drop MUST Release() COM ref back to 1 (zero COM leaks).
        assert_eq!(tex_a.refs.load(Ordering::SeqCst), 1);

        // Same resource/epoch/dims/format -> generation stays 1 (no synthetic increment!).
        {
            let bb2 = unsafe { query_real_swapchain_backbuffer(sc_ptr, 1, &mut tracker) }.unwrap();
            assert_eq!(bb2.identity().generation, 1);
            assert_eq!(tracker.total_acquisitions(), 2);
            assert_eq!(tracker.generation_changes(), 1);
        }
        assert_eq!(tex_a.refs.load(Ordering::SeqCst), 1);

        // New resize epoch + new backbuffer texture -> generation bumps to 2.
        tracker.invalidate();
        assert!(tracker.current().is_none());
        sc.active_tex.store(&mut tex_b, Ordering::SeqCst);
        {
            let bb3 = unsafe { query_real_swapchain_backbuffer(sc_ptr, 2, &mut tracker) }.unwrap();
            assert_eq!(bb3.identity().resource_ptr, tex_b_ptr);
            assert_eq!(bb3.identity().generation, 2);
            assert_eq!(bb3.identity().resize_epoch, 2);
            assert_eq!((bb3.identity().width, bb3.identity().height), (2560, 1440));
            assert_eq!(bb3.identity().format(), Some(InteropFormat::R10G10B10A2Unorm));
        }
        assert_eq!(tex_b.refs.load(Ordering::SeqCst), 1);

        // Unsupported format -> Release() still runs and returns UnsupportedFormat.
        tex_b.desc.format = 9999;
        let bad_fmt = unsafe { query_real_swapchain_backbuffer(sc_ptr, 2, &mut tracker) };
        assert_eq!(bad_fmt.err(), Some(InteropError::UnsupportedFormat(9999)));
        assert_eq!(tex_b.refs.load(Ordering::SeqCst), 1);

        // DeviceRemoved HRESULT from GetBuffer -> InteropError::DeviceRemoved.
        sc.return_hr.store(DXGI_ERROR_DEVICE_REMOVED, Ordering::SeqCst);
        let dev_rem = unsafe { query_real_swapchain_backbuffer(sc_ptr, 2, &mut tracker) };
        assert_eq!(dev_rem.err(), Some(InteropError::DeviceRemoved));
    }

    #[test]
    fn ase_present_mode_observer_only_direct_before_slate_and_frame_receipt_lifecycle() {
        let baseline_handles = live_win32_handle_count();
        let mut coord =
            AseSwapChainCoordinator::new(1920, 1080, 2, InteropFormat::B8G8R8A8Unorm, None).unwrap();
        coord.verify_luid(RTX_3070_MOCK_LUID, RTX_3070_MOCK_LUID).unwrap();

        let bb = coord
            .backbuffers
            .observe(
                0xABCD_1000,
                1,
                D3d11Texture2dDesc {
                    width: 1920,
                    height: 1080,
                    format: dxgi_format::B8G8R8A8_UNORM,
                    sample_count: 1,
                    ..Default::default()
                },
            )
            .unwrap();

        // Default OFF cutover -> explicit ObserverOnly, zero CopyResource, native UE4 3D NOT skipped.
        let mut ops = RecordingCopyOps::default();
        assert!(!coord.is_cutover_armed());
        assert_eq!(coord.present_mode(), AsePresentMode::ObserverOnly);
        assert_eq!(
            coord
                .on_before_slate_copy(bb, VulkanCompletionStatus::Completed, false, &mut ops)
                .unwrap(),
            false
        );
        assert!(ops.events.is_empty());

        let obs_dec = coord.begin_present_observed(Ok(bb), VulkanCompletionStatus::Completed, false);
        assert_eq!(obs_dec.mode, AsePresentMode::ObserverOnly);
        assert_eq!(obs_dec.backbuffer, Some(bb));
        let obs_receipt = coord.complete_present_with_receipt(0, VulkanCompletionStatus::Completed);
        assert_eq!(obs_receipt.frame_index, 1);
        assert_eq!(obs_receipt.present_mode, AsePresentMode::ObserverOnly);
        assert!(!obs_receipt.native_ue4_3d_skipped);
        assert!(!obs_receipt.copy_before_slate_executed);
        assert!(!obs_receipt.keyed_mutex_synced);
        assert!(!obs_receipt.is_verified_cutover());
        assert!(obs_receipt.summary_line().contains("mode=ObserverOnly"));

        // Arm opt-in cutover + install shared keyed-mutex surface -> synchronized 3D-before-Slate!
        let surf = SharedVulkanSceneSurface::new_mock(
            1920,
            1080,
            InteropFormat::B8G8R8A8Unorm,
            RTX_3070_MOCK_LUID,
            1,
            0x5555_0000,
            0x9001,
        )
        .unwrap();
        assert_eq!(live_win32_handle_count(), baseline_handles + 1);
        coord.install_shared_scene_surface(surf).unwrap();
        coord.set_cutover_armed(true);
        coord.set_mode(CutoverMode::FullCutoverWithSlate).unwrap();
        assert!(coord.can_cutover_direct_before_slate());

        // Run 3 consecutive frames proving exact acquire(0) -> CopyResource -> release(1) + Vulkan ping-pong.
        for expected_frame in 2..=4u64 {
            ops.events.clear();
            let copied = coord
                .on_before_slate_copy(bb, VulkanCompletionStatus::Completed, true, &mut ops)
                .unwrap();
            assert!(copied);
            assert_eq!(
                ops.events,
                vec![
                    "acquire:0:100".to_string(),
                    "copy:0xabcd1000<-0x55550000".to_string(),
                    "release:1".to_string(),
                ]
            );
            let dec = coord.begin_present_observed(Ok(bb), VulkanCompletionStatus::Completed, true);
            assert_eq!(dec.mode, AsePresentMode::DirectD3d11BeforeSlate);
            let r = coord.complete_present_with_receipt(0, VulkanCompletionStatus::Completed);
            assert_eq!(r.frame_index, expected_frame);
            assert!(r.is_verified_cutover());
            assert_eq!(r.present_mode, AsePresentMode::DirectD3d11BeforeSlate);
            assert!(r.native_ue4_3d_skipped);
            assert!(r.copy_before_slate_executed);
            assert!(r.keyed_mutex_synced);
            assert_eq!(r.backbuffer.resource_ptr, 0xABCD_1000);
            assert_eq!(r.backbuffer.generation, 1);
            // Vulkan produces next frame, returning keyed-mutex ownership to D3D11 key 0.
            coord.mark_vulkan_frame_produced().unwrap();
        }

        assert_eq!(coord.receipt_counts(), (1, 3, 0));
        coord.shutdown();
        assert_eq!(live_win32_handle_count(), baseline_handles);
    }

    #[test]
    fn fail_closed_rollback_on_resize_device_loss_mutex_timeout_and_backbuffer_mismatch_zero_handle_leaks() {
        let baseline_handles = live_win32_handle_count();

        let make_armed = |handle_id: isize| {
            let mut coord =
                AseSwapChainCoordinator::new(1920, 1080, 2, InteropFormat::B8G8R8A8Unorm, None).unwrap();
            coord.verify_luid(RTX_3070_MOCK_LUID, RTX_3070_MOCK_LUID).unwrap();
            let surf = SharedVulkanSceneSurface::new_mock(
                1920,
                1080,
                InteropFormat::B8G8R8A8Unorm,
                RTX_3070_MOCK_LUID,
                1,
                0x6000_0000 + handle_id as u64,
                handle_id,
            )
            .unwrap();
            coord.install_shared_scene_surface(surf).unwrap();
            coord.set_cutover_armed(true);
            coord.set_mode(CutoverMode::FullCutoverWithSlate).unwrap();
            coord
        };

        let bb_1080 = AcquiredBackbufferIdentity {
            resource_ptr: 0xDEAD_1080,
            generation: 1,
            resize_epoch: 1,
            width: 1920,
            height: 1080,
            dxgi_format: dxgi_format::B8G8R8A8_UNORM,
            sample_count: 1,
        };

        // 1. Backbuffer dimension mismatch -> immediate FailedClosed + handle released.
        {
            let mut coord = make_armed(0xA101);
            assert_eq!(live_win32_handle_count(), baseline_handles + 1);
            let mismatched_bb = AcquiredBackbufferIdentity {
                width: 2560,
                height: 1440,
                ..bb_1080
            };
            let mut ops = RecordingCopyOps::default();
            let err = coord
                .on_before_slate_copy(mismatched_bb, VulkanCompletionStatus::Completed, true, &mut ops)
                .unwrap_err();
            assert!(matches!(err, InteropError::BackbufferMismatch { .. }));
            assert!(ops.events.is_empty());
            assert_eq!(coord.present_mode(), AsePresentMode::FailedClosed);
            assert!(coord.shared_scene_surface.is_none());
            assert_eq!(live_win32_handle_count(), baseline_handles);
        }

        // 2. Keyed-mutex AcquireSync timeout -> immediate FailedClosed + zero CopyResource + zero leaks.
        {
            let mut coord = make_armed(0xA102);
            let mut ops = RecordingCopyOps {
                fail_acquire: Some(InteropError::KeyedMutexTimeout { key: 0, timeout_ms: 100 }),
                ..Default::default()
            };
            let err = coord
                .on_before_slate_copy(bb_1080, VulkanCompletionStatus::Completed, true, &mut ops)
                .unwrap_err();
            assert!(matches!(err, InteropError::KeyedMutexTimeout { .. }));
            assert_eq!(ops.events, vec!["acquire:0:100".to_string()]);
            assert_eq!(coord.present_mode(), AsePresentMode::FailedClosed);
            assert_eq!(live_win32_handle_count(), baseline_handles);
        }

        // 3. CopyResource device-removed -> keyed mutex STILL released + FailedClosed + DeviceRemoved latched.
        {
            let mut coord = make_armed(0xA103);
            let mut ops = RecordingCopyOps {
                fail_copy: Some(InteropError::DeviceRemoved),
                ..Default::default()
            };
            let err = coord
                .on_before_slate_copy(bb_1080, VulkanCompletionStatus::Completed, true, &mut ops)
                .unwrap_err();
            assert_eq!(err, InteropError::DeviceRemoved);
            // Verify ReleaseSync ran even though CopyResource failed!
            assert_eq!(ops.events.last().map(String::as_str), Some("release:1"));
            assert_eq!(coord.present_mode(), AsePresentMode::FailedClosed);
            assert!(coord.controller.stats().device_removed);
            assert_eq!(live_win32_handle_count(), baseline_handles);
        }

        // 4. ResizeBuffers error -> shared surface dropped BEFORE DXGI call, FailedClosed on error, 0 leaks.
        {
            let mut coord = make_armed(0xA104);
            assert_eq!(live_win32_handle_count(), baseline_handles + 1);
            let tok = coord.on_resize_begin(2560, 1440, 3, dxgi_format::B8G8R8A8_UNORM).unwrap();
            assert_eq!(tok.epoch, 2);
            // Surface MUST be closed before DXGI ResizeBuffers executes!
            assert_eq!(live_win32_handle_count(), baseline_handles);
            assert!(coord.on_resize_end(DXGI_ERROR_DEVICE_RESET, true).is_err());
            assert_eq!(coord.present_mode(), AsePresentMode::FailedClosed);
            assert!(coord.controller.stats().device_removed);
            assert!(!coord.can_cutover_direct_before_slate());
        }

        // 5. Capability mismatch status -> FailedClosed receipt with FallbackReason::AbiMismatch.
        {
            let mut coord = make_armed(0xA105);
            let dec = coord.begin_present_observed(
                Ok(bb_1080),
                VulkanCompletionStatus::CapabilityMismatch,
                false,
            );
            assert_eq!(dec.mode, AsePresentMode::FailedClosed);
            let receipt =
                coord.complete_present_with_receipt(0, VulkanCompletionStatus::CapabilityMismatch);
            assert_eq!(receipt.present_mode, AsePresentMode::FailedClosed);
            assert_eq!(receipt.vulkan_status, VulkanCompletionStatus::CapabilityMismatch);
            assert_eq!(receipt.fallback_reason, FallbackReason::AbiMismatch);
            assert!(!receipt.is_verified_cutover());
            assert_eq!(live_win32_handle_count(), baseline_handles);
        }

        assert_eq!(live_win32_handle_count(), baseline_handles);
    }

    #[test]
    fn concurrent_lock_free_present_resize_and_hot_toggle_stress() {
        use std::sync::Arc;
        use std::thread;

        let ctrl = Arc::new(PresentHookController::new(1920, 1080, 3, InteropFormat::R8G8B8A8Unorm).unwrap());
        ctrl.verify_adapter_luid(RTX_3070_MOCK_LUID, RTX_3070_MOCK_LUID).unwrap();
        ctrl.set_slate_ready(true);
        ctrl.set_hot_toggle(CutoverMode::FullCutoverWithSlate).unwrap();

        let c1 = Arc::clone(&ctrl);
        let t_present = thread::spawn(move || {
            for i in 0..1_000u32 {
                let dec = c1.begin_present(i % 2);
                match dec {
                    PresentDecision::PassThroughStockUe { epoch, .. }
                    | PresentDecision::RunShadowPreview { epoch, .. }
                    | PresentDecision::RunFullCutoverWithSlate { epoch, .. } => assert!(epoch >= 1),
                }
                c1.complete_present(PresentOutcome::Ok);
            }
        });

        let c2 = Arc::clone(&ctrl);
        let t_toggle = thread::spawn(move || {
            for i in 0..500u32 {
                let mode = match i % 3 {
                    0 => CutoverMode::StockUe,
                    1 => CutoverMode::ShadowPreview,
                    _ => CutoverMode::FullCutoverWithSlate,
                };
                let _ = c2.set_hot_toggle(mode);
                if c2.arm_skip_renderer_cleanup() {
                    c2.ack_skip_renderer_cleanup();
                }
            }
        });

        let c3 = Arc::clone(&ctrl);
        let t_resize = thread::spawn(move || {
            for i in 0..50u32 {
                let (w, h, bufs) = if i % 2 == 0 { (2560, 1440, 3) } else { (1920, 1080, 2) };
                if let Ok(tok) = c3.begin_resize_buffers(w, h, bufs, InteropFormat::R8G8B8A8Unorm) {
                    let _ = c3.complete_resize_buffers(tok, true, true);
                    c3.set_slate_ready(true);
                }
            }
        });

        t_present.join().unwrap();
        t_toggle.join().unwrap();
        t_resize.join().unwrap();

        let stats = ctrl.stats();
        assert_eq!(stats.total_presents, 1_000);
        assert_eq!(stats.resize_epoch, 51);
        assert!(!stats.resize_in_progress);
    }
}
