//! D3D11 shared handle exporter for ASE (UE 4.5 D3D11).
//!
//! Exports `ID3D11Texture2D` Slate UI surfaces via
//! `IDXGIResource1::CreateSharedHandle(DXGI_SHARED_RESOURCE_READ)` (with optional
//! `D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX` handoff keys) so both ASA (DX12) and ASE (D3D11)
//! share a single Vulkan interop & `SlateCompositeHandoff` pipeline.

use crate::{
    validate_surface_dims, AdapterLuid, InteropError, InteropFormat, InteropResult,
    OwnedWin32Handle, SharedHandleKind, SlateCompositeHandoff,
};

/// Access mode requested from `IDXGIResource1::CreateSharedHandle`.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum D3d11ShareAccess {
    /// `DXGI_SHARED_RESOURCE_READ` (`0x80000000`) — ideal for read-only Slate UI composite.
    ReadOnly = 0x8000_0000,
    /// `DXGI_SHARED_RESOURCE_READ | DXGI_SHARED_RESOURCE_WRITE` (`0x80000001`).
    ReadWrite = 0x8000_0001,
}

/// Deterministic keyed-mutex ownership protocol between D3D11 (UE 4.5 Slate) and Vulkan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyedMutexProtocol {
    /// Key acquired by D3D11 before drawing Slate (default `0`).
    pub d3d11_acquire_key: u64,
    /// Key released by D3D11 after Slate finishes -> Vulkan acquires this key (default `1`).
    pub vulkan_acquire_key: u64,
    /// Acquire timeout in milliseconds (default `100 ms`; fail-closed on timeout).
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
    /// Standard ASE `DXGI_FORMAT_R8G8B8A8_UNORM` read-only shared Slate texture with keyed mutex.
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
    /// Creates an offline mock D3D11 export for CPU-only unit tests.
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

    /// Produces the unified [`SlateCompositeHandoff`] consumed by `ark-vk-renderer`.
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
}

/// Pure offline state machine for validating keyed-mutex ownership ping-pong
/// (`D3D11 key 0 -> release 1 -> Vulkan key 1 -> release 0`).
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
}

#[cfg(windows)]
pub mod win32 {
    //! Live Windows D3D11 COM exporter using `IDXGIResource1::CreateSharedHandle` & `IDXGIKeyedMutex`.

    use windows::core::{Interface, PCWSTR};
    use windows::Win32::Foundation::WAIT_TIMEOUT;
    use windows::Win32::Graphics::Direct3D11::{
        ID3D11Device, ID3D11Texture2D, D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE,
        D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX, D3D11_RESOURCE_MISC_SHARED_NTHANDLE,
        D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};
    use windows::Win32::Graphics::Dxgi::{IDXGIDevice, IDXGIKeyedMutex, IDXGIResource1};

    use super::{
        D3d11ShareAccess, D3d11SlateSurfaceDesc, ExportedD3d11Surface, KeyedMutexProtocol,
    };
    use crate::d3d12_export::D3d12ExportSet;
    use crate::{
        AdapterLuid, InteropError, InteropFormat, InteropResult, OwnedWin32Handle, SharedHandleKind,
    };

    #[inline]
    fn map_hresult(api: &'static str, err: windows::core::Error) -> InteropError {
        InteropError::Win32Api {
            api,
            code: err.code().0,
        }
    }

    /// Queries the DXGI adapter LUID backing an `ID3D11Device`.
    pub fn query_d3d11_adapter_luid(device: &ID3D11Device) -> InteropResult<AdapterLuid> {
        let dxgi_dev: IDXGIDevice = device
            .cast()
            .map_err(|e| map_hresult("ID3D11Device::cast<IDXGIDevice>", e))?;
        let adapter = unsafe { dxgi_dev.GetAdapter() }
            .map_err(|e| map_hresult("IDXGIDevice::GetAdapter", e))?;
        let desc = unsafe { adapter.GetDesc() }
            .map_err(|e| map_hresult("IDXGIAdapter::GetDesc", e))?;
        let luid = AdapterLuid::from_parts(desc.AdapterLuid.LowPart, desc.AdapterLuid.HighPart);
        if luid.is_zero() {
            return Err(InteropError::ZeroLuid);
        }
        Ok(luid)
    }

    /// Live D3D11 shared texture holding COM refs (`ID3D11Texture2D`, optional `IDXGIKeyedMutex`)
    /// and its RAII Win32 NT handle.
    pub struct LiveD3d11SharedTexture {
        pub texture: ID3D11Texture2D,
        pub keyed_mutex: Option<IDXGIKeyedMutex>,
        pub export: ExportedD3d11Surface,
    }

    /// RAII lock guard for an `IDXGIKeyedMutex` that automatically calls `ReleaseSync(release_key)` on drop.
    pub struct KeyedMutexGuard<'a> {
        mutex: &'a IDXGIKeyedMutex,
        release_key: u64,
    }

    impl<'a> Drop for KeyedMutexGuard<'a> {
        fn drop(&mut self) {
            unsafe {
                let _ = self.mutex.ReleaseSync(self.release_key);
            }
        }
    }

    impl LiveD3d11SharedTexture {
        /// Acquires the D3D11 keyed mutex (when enabled) and returns a guard that releases
        /// `release_key` on drop.
        pub fn acquire_keyed_mutex(
            &self,
            acquire_key: u64,
            release_key: u64,
            timeout_ms: u32,
        ) -> InteropResult<Option<KeyedMutexGuard<'_>>> {
            let Some(mutex) = &self.keyed_mutex else {
                return Ok(None);
            };
            match unsafe { mutex.AcquireSync(acquire_key, timeout_ms) } {
                Ok(()) => Ok(Some(KeyedMutexGuard { mutex, release_key })),
                Err(e) if e.code().0 as u32 == WAIT_TIMEOUT.0 => {
                    Err(InteropError::KeyedMutexTimeout {
                        key: acquire_key,
                        timeout_ms,
                    })
                }
                Err(e) => Err(map_hresult("IDXGIKeyedMutex::AcquireSync", e)),
            }
        }
    }

    /// Creates a shared D3D11 `ID3D11Texture2D` with `D3D11_RESOURCE_MISC_SHARED_NTHANDLE`
    /// (and optional `D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX`) and exports its Win32 NT handle via
    /// `IDXGIResource1::CreateSharedHandle`.
    pub fn create_shared_slate_texture(
        device: &ID3D11Device,
        desc: &D3d11SlateSurfaceDesc,
        resize_epoch: u64,
        expected_luid: Option<AdapterLuid>,
    ) -> InteropResult<LiveD3d11SharedTexture> {
        desc.validate()?;
        let adapter_luid = query_d3d11_adapter_luid(device)?;
        if let Some(expected) = expected_luid {
            D3d12ExportSet::verify_luid(expected, adapter_luid)?;
        }

        let mut misc_flags = D3D11_RESOURCE_MISC_SHARED_NTHANDLE.0 as u32;
        if desc.use_keyed_mutex {
            misc_flags |= D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX.0 as u32;
        }

        let tex_desc = D3D11_TEXTURE2D_DESC {
            Width: desc.width,
            Height: desc.height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT(desc.format.as_dxgi() as i32),
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: misc_flags,
        };

        let mut texture: Option<ID3D11Texture2D> = None;
        unsafe { device.CreateTexture2D(&tex_desc, None, Some(&mut texture)) }
            .map_err(|e| map_hresult("ID3D11Device::CreateTexture2D(SharedSlate)", e))?;
        let texture = texture.ok_or(InteropError::NullHandle)?;

        export_existing_d3d11_texture(
            device,
            texture,
            desc.access,
            desc.use_keyed_mutex.then_some(desc.mutex_protocol),
            resize_epoch,
            Some(adapter_luid),
        )
    }

    /// Exports an existing `ID3D11Texture2D` (already created with `SHARED_NTHANDLE`) via
    /// `IDXGIResource1::CreateSharedHandle`.
    pub fn export_existing_d3d11_texture(
        device: &ID3D11Device,
        texture: ID3D11Texture2D,
        access: D3d11ShareAccess,
        mutex_protocol: Option<KeyedMutexProtocol>,
        resize_epoch: u64,
        expected_luid: Option<AdapterLuid>,
    ) -> InteropResult<LiveD3d11SharedTexture> {
        let adapter_luid = query_d3d11_adapter_luid(device)?;
        if let Some(expected) = expected_luid {
            D3d12ExportSet::verify_luid(expected, adapter_luid)?;
        }

        let mut tex_desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { texture.GetDesc(&mut tex_desc) };
        let format = InteropFormat::from_dxgi(tex_desc.Format.0 as u32)
            .ok_or(InteropError::UnsupportedFormat(tex_desc.Format.0 as u32))?;

        let resource1: IDXGIResource1 = texture
            .cast()
            .map_err(|e| map_hresult("ID3D11Texture2D::cast<IDXGIResource1>", e))?;
        let raw_handle =
            unsafe { resource1.CreateSharedHandle(None, access as u32, PCWSTR::null()) }
                .map_err(|e| map_hresult("IDXGIResource1::CreateSharedHandle", e))?;
        let handle = unsafe {
            OwnedWin32Handle::from_raw_win32(raw_handle.0 as isize, SharedHandleKind::D3d11Texture)
        }?;

        let keyed_mutex = if mutex_protocol.is_some() {
            Some(
                texture
                    .cast::<IDXGIKeyedMutex>()
                    .map_err(|e| map_hresult("ID3D11Texture2D::cast<IDXGIKeyedMutex>", e))?,
            )
        } else {
            None
        };

        Ok(LiveD3d11SharedTexture {
            texture,
            keyed_mutex,
            export: ExportedD3d11Surface {
                width: tex_desc.Width,
                height: tex_desc.Height,
                format,
                adapter_luid,
                resize_epoch,
                access,
                keyed_mutex: mutex_protocol,
                handle,
            },
        })
    }
}
