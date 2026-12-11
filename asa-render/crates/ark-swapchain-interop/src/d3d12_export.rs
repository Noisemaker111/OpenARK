//! D3D12 shared resource & timeline fence exporter for ASA (UE 5.8.3 DX12).
//!
//! Exports:
//! - Alpha-cleared `DXGI_FORMAT_R8G8B8A8_UNORM` Slate overlay textures via
//!   `ID3D12Device::CreateSharedHandle` (`D3D12_HEAP_FLAG_SHARED` + `ALLOW_SIMULTANEOUS_ACCESS`).
//! - SwapChain backbuffer shared handles (or matching shared copy targets when DXGI flip-model
//!   backbuffers are not created with `D3D12_HEAP_FLAG_SHARED`).
//! - `ID3D12Fence` shared timeline handles (`D3D12_FENCE_FLAG_SHARED`) for zero-CPU GPU-to-GPU
//!   synchronization with Vulkan (`VK_KHR_external_semaphore_win32`).
//! - Strict adapter LUID verification (`ID3D12Device::GetAdapterLuid`) and RAII `HANDLE` teardown
//!   via [`OwnedWin32Handle`] (`0` handle leaks).

use crate::{
    validate_buffer_count, validate_surface_dims, AdapterLuid, InteropError, InteropFormat,
    InteropResult, OwnedWin32Handle, SharedHandleKind, SlateCompositeHandoff,
};

/// Descriptor for a D3D12 alpha-cleared Slate overlay surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct D3d12SlateSurfaceDesc {
    pub width: u32,
    pub height: u32,
    pub format: InteropFormat,
    /// Clear color applied before UE5 Slate draws (`[0.0, 0.0, 0.0, 0.0]` for transparent HUD).
    pub clear_rgba_bits: [u32; 4],
}

impl D3d12SlateSurfaceDesc {
    /// Standard transparent `DXGI_FORMAT_R8G8B8A8_UNORM` Slate overlay descriptor.
    pub fn alpha_cleared_rgba8(width: u32, height: u32) -> InteropResult<Self> {
        validate_surface_dims(width, height)?;
        Ok(Self {
            width,
            height,
            format: InteropFormat::R8G8B8A8Unorm,
            clear_rgba_bits: [0.0f32.to_bits(); 4],
        })
    }

    pub fn validate(&self) -> InteropResult<()> {
        validate_surface_dims(self.width, self.height)
    }

    /// Expected row pitch aligned to D3D12's 256-byte `D3D12_TEXTURE_DATA_PITCH_ALIGNMENT`.
    #[inline]
    pub const fn aligned_row_pitch(&self) -> u32 {
        let raw = self.width * self.format.bytes_per_pixel();
        (raw + 255) & !255
    }
}

/// Metadata + RAII handle for one exported D3D12 shared texture (Slate overlay or backbuffer slot).
#[derive(Debug)]
pub struct ExportedD3d12Surface {
    pub width: u32,
    pub height: u32,
    pub format: InteropFormat,
    pub adapter_luid: AdapterLuid,
    pub resize_epoch: u64,
    pub slot_index: u32,
    pub direct_swapchain_share: bool,
    pub handle: OwnedWin32Handle,
}

impl ExportedD3d12Surface {
    /// Produces the binary-compatible [`SlateCompositeHandoff`] for `ark-vk-renderer`.
    pub fn as_slate_handoff(&self) -> SlateCompositeHandoff {
        SlateCompositeHandoff::full_screen(
            self.width,
            self.height,
            self.format,
            self.handle.as_raw_u64(),
            SlateCompositeHandoff::FLAG_D3D12_RESOURCE,
        )
    }
}

/// Metadata + RAII handle for an exported `ID3D12Fence` shared timeline semaphore.
#[derive(Debug)]
pub struct ExportedD3d12Fence {
    pub adapter_luid: AdapterLuid,
    pub initial_value: u64,
    pub handle: OwnedWin32Handle,
}

/// Offline-testable export bundle tying a Slate overlay, swapchain backbuffer slots,
/// and shared timeline fence to one [`AdapterLuid`] and monotonic `resize_epoch`.
#[derive(Debug)]
pub struct D3d12ExportSet {
    pub adapter_luid: AdapterLuid,
    pub resize_epoch: u64,
    pub slate: ExportedD3d12Surface,
    pub backbuffers: Vec<ExportedD3d12Surface>,
    pub timeline_fence: ExportedD3d12Fence,
}

impl D3d12ExportSet {
    /// Validates that `actual_luid` strictly matches `expected_luid` (fail-closed on zero or mismatch).
    pub fn verify_luid(expected: AdapterLuid, actual: AdapterLuid) -> InteropResult<()> {
        if expected.is_zero() || actual.is_zero() {
            return Err(InteropError::ZeroLuid);
        }
        if !expected.matches_strict(actual) {
            return Err(InteropError::LuidMismatch { expected, actual });
        }
        Ok(())
    }

    /// Constructs a synthetic export set for offline CPU tests (all RAII handles tracked for 0 leaks).
    pub fn new_mock(
        adapter_luid: AdapterLuid,
        resize_epoch: u64,
        width: u32,
        height: u32,
        buffer_count: u32,
        format: InteropFormat,
        base_handle: isize,
    ) -> InteropResult<Self> {
        if adapter_luid.is_zero() {
            return Err(InteropError::ZeroLuid);
        }
        validate_surface_dims(width, height)?;
        validate_buffer_count(buffer_count)?;

        let slate = ExportedD3d12Surface {
            width,
            height,
            format: InteropFormat::R8G8B8A8Unorm,
            adapter_luid,
            resize_epoch,
            slot_index: 0,
            direct_swapchain_share: false,
            handle: OwnedWin32Handle::new_mock(base_handle, SharedHandleKind::D3d12Resource)?,
        };

        let mut backbuffers = Vec::with_capacity(buffer_count as usize);
        for i in 0..buffer_count {
            backbuffers.push(ExportedD3d12Surface {
                width,
                height,
                format,
                adapter_luid,
                resize_epoch,
                slot_index: i,
                direct_swapchain_share: true,
                handle: OwnedWin32Handle::new_mock(
                    base_handle + 1 + i as isize,
                    SharedHandleKind::D3d12Resource,
                )?,
            });
        }

        let timeline_fence = ExportedD3d12Fence {
            adapter_luid,
            initial_value: 0,
            handle: OwnedWin32Handle::new_mock(
                base_handle + 100,
                SharedHandleKind::D3d12Fence,
            )?,
        };

        Ok(Self {
            adapter_luid,
            resize_epoch,
            slate,
            backbuffers,
            timeline_fence,
        })
    }

    /// Verifies that this export set matches `expected_epoch` and returns the requested backbuffer slot.
    pub fn backbuffer_for_epoch(
        &self,
        expected_epoch: u64,
        slot_index: u32,
    ) -> InteropResult<&ExportedD3d12Surface> {
        if self.resize_epoch != expected_epoch {
            return Err(InteropError::ResizeEpochStale {
                expected: expected_epoch,
                actual: self.resize_epoch,
            });
        }
        self.backbuffers
            .get(slot_index as usize)
            .ok_or(InteropError::InvalidBufferCount(slot_index))
    }
}

/// Generates a deterministic RGBA8 Slate-style test pattern (checkerboard + alpha=0 clear region
/// + crisp white center crosshair + gold active-slot border) used to prove exact pixel-for-pixel
/// D3D12 → Vulkan shared-handle fidelity.
pub fn generate_slate_test_pattern_rgba8(width: u32, height: u32, seed: u8) -> Vec<u8> {
    let mut pixels = vec![0u8; (width as usize) * (height as usize) * 4];
    let cx = width / 2;
    let cy = height / 2;
    for y in 0..height {
        for x in 0..width {
            let idx = ((y * width + x) * 4) as usize;
            let rgba: [u8; 4] = if x == cx && y.abs_diff(cy) <= 6
                || y == cy && x.abs_diff(cx) <= 6
            {
                // Crisp opaque white center crosshair
                [255, 255, 255, 255]
            } else if x >= 4 && x < 20 && y >= 4 && y < 20 {
                // Gold active-slot badge
                [245, 200, 72, 255]
            } else if x < width / 2 && y < height / 2 {
                // Top-left transparent alpha-cleared region (3D scene shows through)
                [0, 0, 0, 0]
            } else {
                // Deterministic checkerboard with semi-transparent Slate alpha
                let cell = ((x / 8) ^ (y / 8)) & 1;
                if cell == 0 {
                    [32u8.wrapping_add(seed), 164, 224, 210]
                } else {
                    [20, 44u8.wrapping_add(seed), 72, 180]
                }
            };
            pixels[idx..idx + 4].copy_from_slice(&rgba);
        }
    }
    pixels
}

#[cfg(windows)]
pub mod win32 {
    //! Live Windows D3D12 COM exporter and headless upload helper.

    use windows::core::{Interface, PCWSTR};
    use windows::Win32::Foundation::{GENERIC_ALL, LUID};
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
    use windows::Win32::Graphics::Direct3D12::{
        D3D12CreateDevice, ID3D12CommandAllocator, ID3D12CommandList, ID3D12CommandQueue,
        ID3D12DescriptorHeap, ID3D12Device, ID3D12DeviceChild, ID3D12Fence,
        ID3D12GraphicsCommandList, ID3D12Resource, D3D12_CLEAR_VALUE, D3D12_CLEAR_VALUE_0,
        D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_COMMAND_QUEUE_DESC, D3D12_COMMAND_QUEUE_FLAG_NONE,
        D3D12_COMMAND_QUEUE_PRIORITY_NORMAL, D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
        D3D12_DESCRIPTOR_HEAP_DESC, D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
        D3D12_DESCRIPTOR_HEAP_TYPE_RTV, D3D12_FENCE_FLAG_NONE, D3D12_FENCE_FLAG_SHARED,
        D3D12_HEAP_FLAG_NONE, D3D12_HEAP_FLAG_SHARED, D3D12_HEAP_PROPERTIES,
        D3D12_HEAP_TYPE_DEFAULT, D3D12_HEAP_TYPE_READBACK, D3D12_HEAP_TYPE_UPLOAD,
        D3D12_MEMORY_POOL_UNKNOWN, D3D12_PLACED_SUBRESOURCE_FOOTPRINT, D3D12_RESOURCE_BARRIER,
        D3D12_RESOURCE_BARRIER_0, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
        D3D12_RESOURCE_BARRIER_FLAG_NONE, D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_BUFFER,
        D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS, D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATES, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST,
        D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_GENERIC_READ,
        D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_RENDER_TARGET,
        D3D12_RESOURCE_TRANSITION_BARRIER, D3D12_SUBRESOURCE_FOOTPRINT,
        D3D12_TEXTURE_COPY_LOCATION, D3D12_TEXTURE_COPY_LOCATION_0,
        D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT, D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        D3D12_TEXTURE_LAYOUT_ROW_MAJOR, D3D12_TEXTURE_LAYOUT_UNKNOWN,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory2, IDXGIAdapter1, IDXGIFactory4, IDXGISwapChain3, DXGI_ADAPTER_FLAG_SOFTWARE,
        DXGI_CREATE_FACTORY_FLAGS,
    };

    use super::{
        D3d12ExportSet, D3d12SlateSurfaceDesc, ExportedD3d12Fence, ExportedD3d12Surface,
    };
    use crate::{
        validate_buffer_count, validate_surface_dims, AdapterLuid, InteropError, InteropFormat,
        InteropResult, OwnedWin32Handle, SharedHandleKind,
    };

    #[inline]
    fn map_hresult(api: &'static str, err: windows::core::Error) -> InteropError {
        InteropError::Win32Api {
            api,
            code: err.code().0,
        }
    }

    #[inline]
    pub fn luid_from_win32(luid: LUID) -> AdapterLuid {
        AdapterLuid::from_parts(luid.LowPart, luid.HighPart)
    }

    /// Queries the hardware adapter LUID backing an `ID3D12Device`.
    pub fn query_d3d12_adapter_luid(device: &ID3D12Device) -> InteropResult<AdapterLuid> {
        let luid = unsafe { device.GetAdapterLuid() };
        let canonical = luid_from_win32(luid);
        if canonical.is_zero() {
            return Err(InteropError::ZeroLuid);
        }
        Ok(canonical)
    }

    /// Live D3D12 shared resource bundle holding both the COM object and its RAII NT handle.
    pub struct LiveD3d12SharedTexture {
        pub resource: ID3D12Resource,
        pub export: ExportedD3d12Surface,
    }

    /// Live D3D12 shared timeline fence holding both `ID3D12Fence` and its RAII NT handle.
    pub struct LiveD3d12SharedFence {
        pub fence: ID3D12Fence,
        pub export: ExportedD3d12Fence,
    }

    impl LiveD3d12SharedFence {
        /// Signals `value` on `queue`.
        pub fn signal_on_queue(&self, queue: &ID3D12CommandQueue, value: u64) -> InteropResult<()> {
            unsafe { queue.Signal(&self.fence, value) }
                .map_err(|e| map_hresult("ID3D12CommandQueue::Signal", e))
        }

        /// Reads the latest GPU-completed timeline value.
        pub fn completed_value(&self) -> u64 {
            unsafe { self.fence.GetCompletedValue() }
        }
    }

    /// Creates a shared D3D12 `TEXTURE2D` (`D3D12_HEAP_FLAG_SHARED` + `ALLOW_SIMULTANEOUS_ACCESS`)
    /// suitable for UE5 Slate rendering and exports its Win32 NT handle via `CreateSharedHandle`.
    pub fn create_shared_slate_overlay(
        device: &ID3D12Device,
        desc: &D3d12SlateSurfaceDesc,
        resize_epoch: u64,
        slot_index: u32,
        expected_luid: Option<AdapterLuid>,
    ) -> InteropResult<LiveD3d12SharedTexture> {
        desc.validate()?;
        let adapter_luid = query_d3d12_adapter_luid(device)?;
        if let Some(expected) = expected_luid {
            D3d12ExportSet::verify_luid(expected, adapter_luid)?;
        }

        let heap_props = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
            MemoryPoolPreference: D3D12_MEMORY_POOL_UNKNOWN,
            CreationNodeMask: 1,
            VisibleNodeMask: 1,
        };

        let res_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Alignment: 0,
            Width: u64::from(desc.width),
            Height: desc.height,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT(desc.format.as_dxgi() as i32),
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET
                | D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS,
        };

        let clear_value = D3D12_CLEAR_VALUE {
            Format: res_desc.Format,
            Anonymous: D3D12_CLEAR_VALUE_0 {
                Color: [
                    f32::from_bits(desc.clear_rgba_bits[0]),
                    f32::from_bits(desc.clear_rgba_bits[1]),
                    f32::from_bits(desc.clear_rgba_bits[2]),
                    f32::from_bits(desc.clear_rgba_bits[3]),
                ],
            },
        };

        let mut resource: Option<ID3D12Resource> = None;
        unsafe {
            device.CreateCommittedResource(
                &heap_props,
                D3D12_HEAP_FLAG_SHARED,
                &res_desc,
                D3D12_RESOURCE_STATE_COMMON,
                Some(&clear_value),
                &mut resource,
            )
        }
        .map_err(|e| map_hresult("ID3D12Device::CreateCommittedResource(SharedSlate)", e))?;

        let resource = resource.ok_or(InteropError::NullHandle)?;
        let child: ID3D12DeviceChild = resource
            .cast()
            .map_err(|e| map_hresult("ID3D12Resource::cast<ID3D12DeviceChild>", e))?;

        let raw_handle = unsafe {
            device.CreateSharedHandle(&child, None, GENERIC_ALL.0, PCWSTR::null())
        }
        .map_err(|e| map_hresult("ID3D12Device::CreateSharedHandle(Texture)", e))?;

        let owned = unsafe {
            OwnedWin32Handle::from_raw_win32(raw_handle.0 as isize, SharedHandleKind::D3d12Resource)
        }?;

        Ok(LiveD3d12SharedTexture {
            resource,
            export: ExportedD3d12Surface {
                width: desc.width,
                height: desc.height,
                format: desc.format,
                adapter_luid,
                resize_epoch,
                slot_index,
                direct_swapchain_share: false,
                handle: owned,
            },
        })
    }

    /// Exports each swapchain backbuffer (2..=4 buffers) into a shared NT handle.
    ///
    /// If the swapchain's DXGI backbuffer does not have `D3D12_HEAP_FLAG_SHARED` (standard
    /// flip-model swapchains on Windows), falls back automatically to allocating a matching
    /// shared render-target texture per slot (`direct_swapchain_share = false`) so the caller
    /// can `CopyResource` into the backbuffer right before `Present`.
    pub fn export_swapchain_backbuffers(
        device: &ID3D12Device,
        swapchain: &IDXGISwapChain3,
        resize_epoch: u64,
        expected_luid: AdapterLuid,
    ) -> InteropResult<Vec<LiveD3d12SharedTexture>> {
        let adapter_luid = query_d3d12_adapter_luid(device)?;
        D3d12ExportSet::verify_luid(expected_luid, adapter_luid)?;

        let sc_desc = unsafe { swapchain.GetDesc1() }
            .map_err(|e| map_hresult("IDXGISwapChain3::GetDesc1", e))?;
        validate_surface_dims(sc_desc.Width, sc_desc.Height)?;
        validate_buffer_count(sc_desc.BufferCount)?;
        let format = InteropFormat::from_dxgi(sc_desc.Format.0 as u32)
            .ok_or(InteropError::UnsupportedFormat(sc_desc.Format.0 as u32))?;

        let mut out = Vec::with_capacity(sc_desc.BufferCount as usize);
        for slot in 0..sc_desc.BufferCount {
            let bb: ID3D12Resource = unsafe { swapchain.GetBuffer(slot) }
                .map_err(|e| map_hresult("IDXGISwapChain3::GetBuffer", e))?;
            let child: ID3D12DeviceChild = bb
                .cast()
                .map_err(|e| map_hresult("BackBuffer::cast<ID3D12DeviceChild>", e))?;

            match unsafe { device.CreateSharedHandle(&child, None, GENERIC_ALL.0, PCWSTR::null()) }
            {
                Ok(raw_handle) => {
                    let owned = unsafe {
                        OwnedWin32Handle::from_raw_win32(
                            raw_handle.0 as isize,
                            SharedHandleKind::D3d12Resource,
                        )
                    }?;
                    out.push(LiveD3d12SharedTexture {
                        resource: bb,
                        export: ExportedD3d12Surface {
                            width: sc_desc.Width,
                            height: sc_desc.Height,
                            format,
                            adapter_luid,
                            resize_epoch,
                            slot_index: slot,
                            direct_swapchain_share: true,
                            handle: owned,
                        },
                    });
                }
                Err(_) => {
                    // Flip-model swapchain backbuffers are frequently non-shared; allocate a
                    // matching shared proxy RT for this slot so Vulkan writes zero-copy into it
                    // and D3D12 performs one GPU-local CopyResource into the real backbuffer.
                    let proxy_desc = D3d12SlateSurfaceDesc {
                        width: sc_desc.Width,
                        height: sc_desc.Height,
                        format,
                        clear_rgba_bits: [0; 4],
                    };
                    out.push(create_shared_slate_overlay(
                        device,
                        &proxy_desc,
                        resize_epoch,
                        slot,
                        Some(adapter_luid),
                    )?);
                }
            }
        }
        Ok(out)
    }

    /// Creates a shared `ID3D12Fence` (`D3D12_FENCE_FLAG_SHARED`) and exports its Win32 NT handle.
    pub fn create_shared_timeline_fence(
        device: &ID3D12Device,
        initial_value: u64,
        expected_luid: Option<AdapterLuid>,
    ) -> InteropResult<LiveD3d12SharedFence> {
        let adapter_luid = query_d3d12_adapter_luid(device)?;
        if let Some(expected) = expected_luid {
            D3d12ExportSet::verify_luid(expected, adapter_luid)?;
        }

        let fence: ID3D12Fence = unsafe { device.CreateFence(initial_value, D3D12_FENCE_FLAG_SHARED) }
            .map_err(|e| map_hresult("ID3D12Device::CreateFence(SHARED)", e))?;
        let child: ID3D12DeviceChild = fence
            .cast()
            .map_err(|e| map_hresult("ID3D12Fence::cast<ID3D12DeviceChild>", e))?;

        let raw_handle = unsafe {
            device.CreateSharedHandle(&child, None, GENERIC_ALL.0, PCWSTR::null())
        }
        .map_err(|e| map_hresult("ID3D12Device::CreateSharedHandle(Fence)", e))?;

        let owned = unsafe {
            OwnedWin32Handle::from_raw_win32(raw_handle.0 as isize, SharedHandleKind::D3d12Fence)
        }?;

        Ok(LiveD3d12SharedFence {
            fence,
            export: ExportedD3d12Fence {
                adapter_luid,
                initial_value,
                handle: owned,
            },
        })
    }

    /// Self-contained headless D3D12 device + direct queue used for standalone interop tests
    /// (creates zero windows, zero swapchains).
    pub struct D3d12HeadlessContext {
        pub device: ID3D12Device,
        pub queue: ID3D12CommandQueue,
        pub allocator: ID3D12CommandAllocator,
        pub cmd_list: ID3D12GraphicsCommandList,
        pub adapter_luid: AdapterLuid,
        pub adapter_name: String,
    }

    impl D3d12HeadlessContext {
        /// Picks the first non-software hardware adapter (or a specific `target_luid` if supplied)
        /// and initializes a headless D3D12 device + direct command queue.
        pub fn new_hardware(target_luid: Option<AdapterLuid>) -> InteropResult<Self> {
            let factory: IDXGIFactory4 =
                unsafe { CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)) }
                    .map_err(|e| map_hresult("CreateDXGIFactory2", e))?;

            let mut chosen: Option<(IDXGIAdapter1, AdapterLuid, String)> = None;
            let mut idx = 0u32;
            while let Ok(adapter) = unsafe { factory.EnumAdapters1(idx) } {
                idx += 1;
                let desc = unsafe { adapter.GetDesc1() }
                    .map_err(|e| map_hresult("IDXGIAdapter1::GetDesc1", e))?;
                if (desc.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32)) != 0 {
                    continue;
                }
                let luid = luid_from_win32(desc.AdapterLuid);
                if luid.is_zero() {
                    continue;
                }
                if let Some(req) = target_luid {
                    if !req.matches_strict(luid) {
                        continue;
                    }
                }
                let name_len = desc
                    .Description
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(desc.Description.len());
                let name = String::from_utf16_lossy(&desc.Description[..name_len]);
                chosen = Some((adapter, luid, name));
                break;
            }

            let (adapter, expected_luid, adapter_name) =
                chosen.ok_or(InteropError::DeviceRemoved)?;

            let mut device: Option<ID3D12Device> = None;
            unsafe { D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device) }
                .map_err(|e| map_hresult("D3D12CreateDevice", e))?;
            let device = device.ok_or(InteropError::DeviceRemoved)?;

            let actual_luid = query_d3d12_adapter_luid(&device)?;
            D3d12ExportSet::verify_luid(expected_luid, actual_luid)?;

            let qdesc = D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                Priority: D3D12_COMMAND_QUEUE_PRIORITY_NORMAL.0,
                Flags: D3D12_COMMAND_QUEUE_FLAG_NONE,
                NodeMask: 0,
            };
            let queue: ID3D12CommandQueue = unsafe { device.CreateCommandQueue(&qdesc) }
                .map_err(|e| map_hresult("ID3D12Device::CreateCommandQueue", e))?;

            let allocator: ID3D12CommandAllocator =
                unsafe { device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT) }
                    .map_err(|e| map_hresult("ID3D12Device::CreateCommandAllocator", e))?;

            let cmd_list: ID3D12GraphicsCommandList = unsafe {
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)
            }
            .map_err(|e| map_hresult("ID3D12Device::CreateCommandList", e))?;
            unsafe { cmd_list.Close() }
                .map_err(|e| map_hresult("ID3D12GraphicsCommandList::Close", e))?;

            Ok(Self {
                device,
                queue,
                allocator,
                cmd_list,
                adapter_luid: actual_luid,
                adapter_name,
            })
        }

        /// Uploads `rgba8_pixels` (tightly packed `width * height * 4` bytes) into `target`
        /// (`COMMON -> COPY_DEST -> COMMON`) and signals `fence` to `signal_value` on the direct queue.
        pub fn upload_rgba8_and_signal(
            &self,
            target: &LiveD3d12SharedTexture,
            rgba8_pixels: &[u8],
            fence: &LiveD3d12SharedFence,
            signal_value: u64,
        ) -> InteropResult<()> {
            let width = target.export.width;
            let height = target.export.height;
            let bpp = target.export.format.bytes_per_pixel();
            let src_row_bytes = (width * bpp) as usize;
            if rgba8_pixels.len() != src_row_bytes * (height as usize) {
                return Err(InteropError::InvalidDimensions { width, height });
            }

            let aligned_pitch = ((width * bpp) + 255) & !255;
            let upload_size = u64::from(aligned_pitch) * u64::from(height);

            let upload_heap = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_UPLOAD,
                CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
                MemoryPoolPreference: D3D12_MEMORY_POOL_UNKNOWN,
                CreationNodeMask: 1,
                VisibleNodeMask: 1,
            };
            let buf_desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Alignment: 0,
                Width: upload_size,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT(0),
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: D3D12_RESOURCE_FLAG_NONE,
            };

            let mut upload_buf: Option<ID3D12Resource> = None;
            unsafe {
                self.device.CreateCommittedResource(
                    &upload_heap,
                    D3D12_HEAP_FLAG_NONE,
                    &buf_desc,
                    D3D12_RESOURCE_STATE_GENERIC_READ,
                    None,
                    &mut upload_buf,
                )
            }
            .map_err(|e| map_hresult("ID3D12Device::CreateCommittedResource(Upload)", e))?;
            let upload_buf = upload_buf.ok_or(InteropError::NullHandle)?;

            unsafe {
                let mut mapped: *mut core::ffi::c_void = core::ptr::null_mut();
                upload_buf
                    .Map(0, None, Some(&mut mapped))
                    .map_err(|e| map_hresult("ID3D12Resource::Map", e))?;
                let dst = mapped as *mut u8;
                for y in 0..height as usize {
                    core::ptr::copy_nonoverlapping(
                        rgba8_pixels.as_ptr().add(y * src_row_bytes),
                        dst.add(y * aligned_pitch as usize),
                        src_row_bytes,
                    );
                }
                upload_buf.Unmap(0, None);
            }

            unsafe {
                self.allocator
                    .Reset()
                    .map_err(|e| map_hresult("ID3D12CommandAllocator::Reset", e))?;
                self.cmd_list
                    .Reset(&self.allocator, None)
                    .map_err(|e| map_hresult("ID3D12GraphicsCommandList::Reset", e))?;

                let mut b_copy = [transition_barrier(
                    &target.resource,
                    D3D12_RESOURCE_STATE_COMMON,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                )];
                emit_transition_barriers(&self.cmd_list, &mut b_copy);

                let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: core::mem::ManuallyDrop::new(Some(target.resource.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                };
                let src_loc = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: core::mem::ManuallyDrop::new(Some(upload_buf.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: 0,
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                Format: DXGI_FORMAT(target.export.format.as_dxgi() as i32),
                                Width: width,
                                Height: height,
                                Depth: 1,
                                RowPitch: aligned_pitch,
                            },
                        },
                    },
                };
                self.cmd_list
                    .CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, None);
                // Release the cloned COM refs inside ManuallyDrop copy locations.
                let mut dst_loc = dst_loc;
                let mut src_loc = src_loc;
                core::mem::ManuallyDrop::drop(&mut dst_loc.pResource);
                core::mem::ManuallyDrop::drop(&mut src_loc.pResource);

                let mut b_common = [transition_barrier(
                    &target.resource,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_COMMON,
                )];
                emit_transition_barriers(&self.cmd_list, &mut b_common);
                self.cmd_list
                    .Close()
                    .map_err(|e| map_hresult("ID3D12GraphicsCommandList::Close", e))?;

                let lists: [Option<ID3D12CommandList>; 1] = [Some(
                    self.cmd_list
                        .cast()
                        .map_err(|e| map_hresult("CommandList::cast", e))?,
                )];
                self.queue.ExecuteCommandLists(&lists);
                fence.signal_on_queue(&self.queue, signal_value)?;

                // Keep `upload_buf` alive until D3D12 copy completes on the GPU before dropping it.
                let event = windows::Win32::System::Threading::CreateEventW(
                    None,
                    false,
                    false,
                    PCWSTR::null(),
                )
                .map_err(|e| map_hresult("CreateEventW", e))?;
                fence
                    .fence
                    .SetEventOnCompletion(signal_value, event)
                    .map_err(|e| map_hresult("ID3D12Fence::SetEventOnCompletion", e))?;
                windows::Win32::System::Threading::WaitForSingleObject(event, 5_000);
                let _ = windows::Win32::Foundation::CloseHandle(event);
            }

            Ok(())
        }

        /// Reads back a shared D3D12 texture (`COMMON -> COPY_SOURCE -> COMMON`) into tightly
        /// packed host RGBA8 bytes after waiting for `fence >= wait_value` on the direct queue.
        pub fn wait_and_readback_rgba8(
            &self,
            source: &LiveD3d12SharedTexture,
            fence: &LiveD3d12SharedFence,
            wait_value: u64,
        ) -> InteropResult<Vec<u8>> {
            let width = source.export.width;
            let height = source.export.height;
            let bpp = source.export.format.bytes_per_pixel();
            let row_bytes = (width * bpp) as usize;
            let aligned_pitch = ((width * bpp) + 255) & !255;
            let buf_size = u64::from(aligned_pitch) * u64::from(height);

            let readback_heap = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_READBACK,
                CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
                MemoryPoolPreference: D3D12_MEMORY_POOL_UNKNOWN,
                CreationNodeMask: 1,
                VisibleNodeMask: 1,
            };
            let buf_desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Alignment: 0,
                Width: buf_size,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT(0),
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: D3D12_RESOURCE_FLAG_NONE,
            };
            let mut rb_buf: Option<ID3D12Resource> = None;
            unsafe {
                self.device.CreateCommittedResource(
                    &readback_heap,
                    D3D12_HEAP_FLAG_NONE,
                    &buf_desc,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut rb_buf,
                )
            }
            .map_err(|e| map_hresult("ID3D12Device::CreateCommittedResource(Readback)", e))?;
            let rb_buf = rb_buf.ok_or(InteropError::NullHandle)?;

            let done_fence: ID3D12Fence =
                unsafe { self.device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }
                    .map_err(|e| map_hresult("ID3D12Device::CreateFence(Readback)", e))?;

            unsafe {
                self.queue
                    .Wait(&fence.fence, wait_value)
                    .map_err(|e| map_hresult("ID3D12CommandQueue::Wait", e))?;
                self.allocator
                    .Reset()
                    .map_err(|e| map_hresult("ID3D12CommandAllocator::Reset", e))?;
                self.cmd_list
                    .Reset(&self.allocator, None)
                    .map_err(|e| map_hresult("ID3D12GraphicsCommandList::Reset", e))?;

                let mut b_src = [transition_barrier(
                    &source.resource,
                    D3D12_RESOURCE_STATE_COMMON,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                )];
                emit_transition_barriers(&self.cmd_list, &mut b_src);

                let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: core::mem::ManuallyDrop::new(Some(rb_buf.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: 0,
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                Format: DXGI_FORMAT(source.export.format.as_dxgi() as i32),
                                Width: width,
                                Height: height,
                                Depth: 1,
                                RowPitch: aligned_pitch,
                            },
                        },
                    },
                };
                let src_loc = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: core::mem::ManuallyDrop::new(Some(source.resource.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                };
                self.cmd_list
                    .CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, None);
                let mut dst_loc = dst_loc;
                let mut src_loc = src_loc;
                core::mem::ManuallyDrop::drop(&mut dst_loc.pResource);
                core::mem::ManuallyDrop::drop(&mut src_loc.pResource);

                let mut b_common = [transition_barrier(
                    &source.resource,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                    D3D12_RESOURCE_STATE_COMMON,
                )];
                emit_transition_barriers(&self.cmd_list, &mut b_common);
                self.cmd_list
                    .Close()
                    .map_err(|e| map_hresult("ID3D12GraphicsCommandList::Close", e))?;

                let lists: [Option<ID3D12CommandList>; 1] = [Some(
                    self.cmd_list
                        .cast()
                        .map_err(|e| map_hresult("CommandList::cast", e))?,
                )];
                self.queue.ExecuteCommandLists(&lists);
                self.queue
                    .Signal(&done_fence, 1)
                    .map_err(|e| map_hresult("ID3D12CommandQueue::Signal(Readback)", e))?;

                let event = windows::Win32::System::Threading::CreateEventW(
                    None,
                    false,
                    false,
                    PCWSTR::null(),
                )
                .map_err(|e| map_hresult("CreateEventW", e))?;
                done_fence
                    .SetEventOnCompletion(1, event)
                    .map_err(|e| map_hresult("ID3D12Fence::SetEventOnCompletion", e))?;
                windows::Win32::System::Threading::WaitForSingleObject(event, 5_000);
                let _ = windows::Win32::Foundation::CloseHandle(event);

                let mut mapped: *mut core::ffi::c_void = core::ptr::null_mut();
                rb_buf
                    .Map(0, None, Some(&mut mapped))
                    .map_err(|e| map_hresult("ID3D12Resource::Map(Readback)", e))?;
                let src = mapped as *const u8;
                let mut out = vec![0u8; row_bytes * (height as usize)];
                for y in 0..height as usize {
                    core::ptr::copy_nonoverlapping(
                        src.add(y * aligned_pitch as usize),
                        out.as_mut_ptr().add(y * row_bytes),
                        row_bytes,
                    );
                }
                rb_buf.Unmap(0, None);
                Ok(out)
            }
        }
    }

    /// Ring-buffered D3D12 command recorder on UE5's live `ID3D12Device` + `ID3D12CommandQueue`
    /// for zero-CPU-stall `Present` cutover:
    /// - Copies UE5's Slate-drawn backbuffer into the shared Slate overlay & signals the timeline fence
    /// - GPU-waits for Vulkan's composite pass and copies the shared composite target into the backbuffer
    /// - Alpha-clears the next swapchain backbuffer to `[0, 0, 0, 0]` right after `Present` so the
    ///   next frame's native Slate HUD draws onto a clean transparent canvas.
    pub struct D3d12PresentCopier {
        device: ID3D12Device,
        allocators: Vec<ID3D12CommandAllocator>,
        allocator_fence_vals: Vec<u64>,
        cmd_list: ID3D12GraphicsCommandList,
        rtv_heap: ID3D12DescriptorHeap,
        rtv_stride: usize,
        ring_cursor: usize,
        ring_fence: ID3D12Fence,
        ring_seq: u64,
    }

    impl D3d12PresentCopier {
        const RING_SIZE: usize = 8;

        pub fn new(device: &ID3D12Device) -> InteropResult<Self> {
            let mut allocators = Vec::with_capacity(Self::RING_SIZE);
            for _ in 0..Self::RING_SIZE {
                let alloc: ID3D12CommandAllocator =
                    unsafe { device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT) }
                        .map_err(|e| map_hresult("CreateCommandAllocator(PresentCopier)", e))?;
                allocators.push(alloc);
            }
            let cmd_list: ID3D12GraphicsCommandList = unsafe {
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocators[0], None)
            }
            .map_err(|e| map_hresult("CreateCommandList(PresentCopier)", e))?;
            unsafe { cmd_list.Close() }
                .map_err(|e| map_hresult("CommandList::Close(PresentCopier)", e))?;

            let heap_desc = D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                NumDescriptors: 4,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
                NodeMask: 0,
            };
            let rtv_heap: ID3D12DescriptorHeap =
                unsafe { device.CreateDescriptorHeap(&heap_desc) }
                    .map_err(|e| map_hresult("CreateDescriptorHeap(RTV)", e))?;
            let rtv_stride =
                unsafe { device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV) }
                    as usize;
            let ring_fence: ID3D12Fence =
                unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }
                    .map_err(|e| map_hresult("CreateFence(PresentCopier)", e))?;

            Ok(Self {
                device: device.clone(),
                allocators,
                allocator_fence_vals: vec![0; Self::RING_SIZE],
                cmd_list,
                rtv_heap,
                rtv_stride,
                ring_cursor: 0,
                ring_fence,
                ring_seq: 0,
            })
        }

        fn begin_cmd(&mut self) -> InteropResult<usize> {
            let slot = self.ring_cursor;
            self.ring_cursor = (self.ring_cursor + 1) % Self::RING_SIZE;
            let needed = self.allocator_fence_vals[slot];
            if needed > 0 && unsafe { self.ring_fence.GetCompletedValue() } < needed {
                self.wait_ring_value(needed, 2_000)?;
            }
            unsafe {
                self.allocators[slot]
                    .Reset()
                    .map_err(|e| map_hresult("CommandAllocator::Reset", e))?;
                self.cmd_list
                    .Reset(&self.allocators[slot], None)
                    .map_err(|e| map_hresult("CommandList::Reset", e))?;
            }
            Ok(slot)
        }

        fn submit_cmd(&mut self, queue: &ID3D12CommandQueue, slot: usize) -> InteropResult<()> {
            unsafe {
                self.cmd_list
                    .Close()
                    .map_err(|e| map_hresult("CommandList::Close", e))?;
                let list: ID3D12CommandList = self
                    .cmd_list
                    .cast()
                    .map_err(|e| map_hresult("CommandList::cast", e))?;
                let lists = [Some(list)];
                queue.ExecuteCommandLists(&lists);
                self.ring_seq += 1;
                queue
                    .Signal(&self.ring_fence, self.ring_seq)
                    .map_err(|e| map_hresult("CommandQueue::Signal(Ring)", e))?;
                self.allocator_fence_vals[slot] = self.ring_seq;
            }
            Ok(())
        }

        fn wait_ring_value(&self, target: u64, timeout_ms: u32) -> InteropResult<()> {
            if unsafe { self.ring_fence.GetCompletedValue() } >= target {
                return Ok(());
            }
            let event = unsafe {
                windows::Win32::System::Threading::CreateEventW(
                    None,
                    false,
                    false,
                    PCWSTR::null(),
                )
            }
            .map_err(|e| map_hresult("CreateEventW(Ring)", e))?;
            let set_res = unsafe { self.ring_fence.SetEventOnCompletion(target, event) };
            if set_res.is_ok() {
                unsafe { windows::Win32::System::Threading::WaitForSingleObject(event, timeout_ms) };
            }
            unsafe {
                let _ = windows::Win32::Foundation::CloseHandle(event);
            }
            set_res.map_err(|e| map_hresult("ID3D12Fence::SetEventOnCompletion(Ring)", e))
        }

        /// Drains all in-flight copier commands on `queue` (required before `ResizeBuffers` / teardown).
        pub fn drain(&mut self, queue: &ID3D12CommandQueue) -> InteropResult<()> {
            self.ring_seq += 1;
            let target = self.ring_seq;
            unsafe { queue.Signal(&self.ring_fence, target) }
                .map_err(|e| map_hresult("CommandQueue::Signal(Drain)", e))?;
            self.wait_ring_value(target, 5_000)
        }

        /// Copies `backbuffer` (`PRESENT` -> `COPY_SOURCE` -> `PRESENT`) into `slate_target`
        /// (`COMMON` -> `COPY_DEST` -> `COMMON`) and signals `shared_fence` to `signal_value`.
        pub fn copy_backbuffer_to_slate_and_signal(
            &mut self,
            queue: &ID3D12CommandQueue,
            backbuffer: &ID3D12Resource,
            slate_target: &ID3D12Resource,
            shared_fence: &LiveD3d12SharedFence,
            signal_value: u64,
        ) -> InteropResult<()> {
            let slot = self.begin_cmd()?;
            unsafe {
                let mut pre = [
                    transition_barrier(
                        backbuffer,
                        D3D12_RESOURCE_STATE_PRESENT,
                        D3D12_RESOURCE_STATE_COPY_SOURCE,
                    ),
                    transition_barrier(
                        slate_target,
                        D3D12_RESOURCE_STATE_COMMON,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                    ),
                ];
                emit_transition_barriers(&self.cmd_list, &mut pre);
                self.cmd_list.CopyResource(slate_target, backbuffer);
                let mut post = [
                    transition_barrier(
                        backbuffer,
                        D3D12_RESOURCE_STATE_COPY_SOURCE,
                        D3D12_RESOURCE_STATE_PRESENT,
                    ),
                    transition_barrier(
                        slate_target,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                        D3D12_RESOURCE_STATE_COMMON,
                    ),
                ];
                emit_transition_barriers(&self.cmd_list, &mut post);
            }
            self.submit_cmd(queue, slot)?;
            shared_fence.signal_on_queue(queue, signal_value)
        }

        /// GPU-waits on `shared_fence >= wait_value` on `queue`, then (if `!direct_share`)
        /// copies `composite_source` (`COMMON`) into `backbuffer` (`PRESENT`).
        pub fn wait_and_copy_composite_to_backbuffer(
            &mut self,
            queue: &ID3D12CommandQueue,
            composite_source: &ID3D12Resource,
            backbuffer: &ID3D12Resource,
            shared_fence: &LiveD3d12SharedFence,
            wait_value: u64,
            direct_share: bool,
        ) -> InteropResult<()> {
            unsafe { queue.Wait(&shared_fence.fence, wait_value) }
                .map_err(|e| map_hresult("CommandQueue::Wait(SharedFence)", e))?;
            if direct_share {
                return Ok(());
            }
            let slot = self.begin_cmd()?;
            unsafe {
                let mut pre = [
                    transition_barrier(
                        composite_source,
                        D3D12_RESOURCE_STATE_COMMON,
                        D3D12_RESOURCE_STATE_COPY_SOURCE,
                    ),
                    transition_barrier(
                        backbuffer,
                        D3D12_RESOURCE_STATE_PRESENT,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                    ),
                ];
                emit_transition_barriers(&self.cmd_list, &mut pre);
                self.cmd_list.CopyResource(backbuffer, composite_source);
                let mut post = [
                    transition_barrier(
                        backbuffer,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                        D3D12_RESOURCE_STATE_PRESENT,
                    ),
                    transition_barrier(
                        composite_source,
                        D3D12_RESOURCE_STATE_COPY_SOURCE,
                        D3D12_RESOURCE_STATE_COMMON,
                    ),
                ];
                emit_transition_barriers(&self.cmd_list, &mut post);
            }
            self.submit_cmd(queue, slot)
        }

        /// Clears `backbuffer` (`PRESENT -> RENDER_TARGET -> PRESENT`) to `[0.0, 0.0, 0.0, clear_alpha]`
        /// right after `Present` so UE5's native Slate HUD draws onto a clean canvas on the next frame
        /// (`clear_alpha = 1.0` for UE5 transmittance alpha `BF_Zero, BF_InverseSourceAlpha`; `0.0` for
        /// premultiplied/straight alpha).
        pub fn clear_backbuffer_transparent(
            &mut self,
            queue: &ID3D12CommandQueue,
            backbuffer: &ID3D12Resource,
            rtv_slot: u32,
            clear_alpha: f32,
        ) -> InteropResult<()> {
            let slot = self.begin_cmd()?;
            unsafe {
                let mut rtv = self.rtv_heap.GetCPUDescriptorHandleForHeapStart();
                rtv.ptr += (rtv_slot as usize % 4) * self.rtv_stride;
                self.device
                    .CreateRenderTargetView(backbuffer, None, rtv);
                let mut to_rt = [transition_barrier(
                    backbuffer,
                    D3D12_RESOURCE_STATE_PRESENT,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                )];
                emit_transition_barriers(&self.cmd_list, &mut to_rt);
                self.cmd_list
                    .ClearRenderTargetView(rtv, &[0.0, 0.0, 0.0, clear_alpha], None);
                let mut to_present = [transition_barrier(
                    backbuffer,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                    D3D12_RESOURCE_STATE_PRESENT,
                )];
                emit_transition_barriers(&self.cmd_list, &mut to_present);
            }
            self.submit_cmd(queue, slot)
        }
    }

    fn transition_barrier(
        resource: &ID3D12Resource,
        before: D3D12_RESOURCE_STATES,
        after: D3D12_RESOURCE_STATES,
    ) -> D3D12_RESOURCE_BARRIER {
        D3D12_RESOURCE_BARRIER {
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
        }
    }

    /// Submits transition barriers on `cmd_list` and releases every cloned `ID3D12Resource` COM ref.
    unsafe fn emit_transition_barriers(
        cmd_list: &ID3D12GraphicsCommandList,
        barriers: &mut [D3D12_RESOURCE_BARRIER],
    ) {
        unsafe {
            cmd_list.ResourceBarrier(barriers);
            for barrier in barriers {
                let trans = &mut *barrier.Anonymous.Transition;
                core::mem::ManuallyDrop::drop(&mut trans.pResource);
            }
        }
    }
}
