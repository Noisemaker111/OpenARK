# Phase 2E: Standalone D3D12/D3D11 ↔ Vulkan SwapChain & Slate HUD Interop (`crates/ark-swapchain-interop`)

**Date:** `2026-12-10`  
**Crate:** [`crates/ark-swapchain-interop/`](../crates/ark-swapchain-interop/) (`cdylib` + `rlib`, standalone Cargo `[workspace]`, `CARGO_TARGET_DIR=crates/ark-swapchain-interop/target`)  
**Targets:** **ASA** (`ArkAscended.exe`, UE `5.8.3` DX12 via `VERSION.dll` / `asa-client-prof`) and **ASE** (`ShooterGame.exe`, UE `4.5` D3D11 via `d3d11.dll` / `ark-render`)

---

## 1. Architecture & Modules

`ark-swapchain-interop` isolates all cross-API Win32 handle export/import, adapter LUID matching, resize-epoch invalidation, and lock-free `Present`/`ResizeBuffers` cutover state into one standalone crate with zero dependencies on `ark-vk-renderer`, `ark-renderer-host`, or `ark-ue-bridge`:

| Module | Responsibility |
| --- | --- |
| [`src/lib.rs`](../crates/ark-swapchain-interop/src/lib.rs) | `AdapterLuid`, `InteropFormat` (`DXGI_FORMAT` ↔ `vk::Format`), expanded `dxgi_format` constants, RAII `OwnedWin32Handle` (`CloseHandle` + live handle leak counter), 56-byte `SlateCompositeHandoff`, `InteropError`, and generic resource-import re-exports |
| [`src/d3d12_export.rs`](../crates/ark-swapchain-interop/src/d3d12_export.rs) | D3D12 alpha-cleared `R8G8B8A8_UNORM` Slate overlay (`D3D12_HEAP_FLAG_SHARED` + `ALLOW_SIMULTANEOUS_ACCESS`), swapchain backbuffer exporter (direct `CreateSharedHandle` with automatic shared proxy RT fallback for non-shared flip-model backbuffers), shared `ID3D12Fence` timeline handle exporter, and headless D3D12 test context |
| [`src/d3d12_resource_import.rs`](../crates/ark-swapchain-interop/src/d3d12_resource_import.rs) | Generic zero-copy D3D12 → Vulkan 1.3 GPU resource descriptors (`D3d12ResourceFormat`, `SharedD3d12TextureDesc` 2D/Array/3D + mips, `SharedD3d12BufferDesc` vertex/index/uniform/storage/indirect, `ImportedResourceKind`), LUID-locked generation/eviction table (`ImportedResourceTable`), bidirectional `ID3D12Fence` ↔ `VkSemaphore` pass sync (`PassSyncToken`, `PassTimelineClock`), and Windows D3D12 shared-handle export helpers |
| [`src/d3d11_export.rs`](../crates/ark-swapchain-interop/src/d3d11_export.rs) | ASE D3D11 `ID3D11Texture2D` exporter (`IDXGIResource1::CreateSharedHandle(DXGI_SHARED_RESOURCE_READ)`) + `IDXGIKeyedMutex` RAII guard (`KeyedMutexGuard`) and deterministic `0 -> 1 -> 0` ping-pong tracker |
| [`src/vk_import.rs`](../crates/ark-swapchain-interop/src/vk_import.rs) | Raw `ash` Vulkan device matching `VkPhysicalDeviceIDProperties::deviceLUID` strictly (fail-closed `LuidMismatch`), importing Win32 NT handles via `VK_KHR_external_memory_win32` + `VK_KHR_dedicated_allocation` for swapchain surfaces and generic textures/buffers (`import_win32_texture_on_device`, `import_win32_buffer_on_device`) plus `VK_KHR_external_semaphore_win32` (`D3D12_FENCE` timeline/binary), clean resize/pass teardown, and live Vulkan image/buffer/semaphore leak tracking |
| [`src/present_hook.rs`](../crates/ark-swapchain-interop/src/present_hook.rs) | Lock-free `IDXGISwapChain3::Present` + `ResizeBuffers` state machine (`StockUe` → `ShadowPreview` → `FullCutoverWithSlate`), monotonic `resize_epoch` invalidation across 2/3/4 backbuffers, automatic fail-closed fallback to `StockUe` on any resize/device-removed/LUID/import/render error, and `PerFrameCleanupIfSkipRenderer` coordination |
| [`src/cabi.rs`](../crates/ark-swapchain-interop/src/cabi.rs) | `#[repr(C)]` `ark_interop_*` FFI surface (`'ARKI'` magic + `INTEROP_ABI_VERSION = 1`, null/range validation, `catch_unwind` boundaries) for direct linking or `GetProcAddress` |

### Win32 NT Handle Ownership Contract
Per the Vulkan Win32 external memory/semaphore specification (`VUID-VkImportMemoryWin32HandleInfoKHR-handle-00660`), importing a Win32 NT handle (`D3D12_RESOURCE`, `D3D11_TEXTURE`, `D3D12_FENCE`) does **not** transfer Win32 `HANDLE` ownership to Vulkan. `OwnedWin32Handle` retains sole ownership and closes the NT handle deterministically via `CloseHandle` on `Drop` after Vulkan finishes draining (`vkDeviceWaitIdle`) and destroying its imported `VkImage`/`VkDeviceMemory`/`VkSemaphore`.

---

## 2. Verification & Measured RTX 3070 Proof

### 2.1 Offline CPU-Only Suite (`tests/offline_interop.rs`, `-D warnings` clean)
- **9/9 tests passed (`0` warnings, `0` failures, `0.00 s`):**
  - Strict LUID matching, zero-LUID rejection, multi-GPU selection, missing `VK_KHR_external_*_win32` fail-closed checks
  - Resize-epoch invalidation across `2 -> 3 -> 2 -> 4` backbuffer transitions, stale token rejection, and `ResizeInProgress` safe pass-through
  - `HotToggle` transitions (`StockUe` ↔ `ShadowPreview` ↔ `FullCutoverWithSlate`), `PerFrameCleanupIfSkipRenderer` arm/ack/disarm, automatic fail-closed on `ImportFailed` / `HostRenderError` / `DeviceRemoved` + post-reset recovery
  - RAII `OwnedWin32Handle` teardown (`0` leaks across 5 resize cycles for both D3D12 and D3D11 exports)
  - D3D11 keyed-mutex ping-pong protocol & Vulkan `DEVICE_LOCAL` external memory type selection
  - Exact 56-byte `SlateCompositeHandoff` binary layout compatibility with `SlateCompositeDesc` and full `ark_interop_*` C-ABI validation
  - 3-thread concurrent lock-free stress test (`2,000` Presents + `1,000` HotToggles + `100` ResizeBuffers)

### 2.2 Live Headless RTX 3070 D3D12 → Vulkan Round-Trip (`tests/gpu_d3d12_vk_roundtrip.rs`)
Executed on `NVIDIA GeForce RTX 3070` (`LUID(0x00000000:0x0000c9fd)`):
- Bogus LUID (`0x1337:0xdeadbeef`) failed closed with `InteropError::LuidMismatch` before device creation.
- Exact LUID match established between headless `ID3D12Device` and `ash` Vulkan 1.2 `VkDevice`.
- **5/5 resize cycles passed in `0.51 s`** (`256×256`, `320×180`, `512×288`, `192×192`, `384×216` — `390,400` total pixels):
  - **100% bit-exact RGBA8 pixel match** on every cycle (transparent `[0,0,0,0]` Slate clear region, gold `[245,200,72,255]` active badge, crisp white `[255,255,255,255]` crosshair, semi-transparent checkerboard).
  - **Bidirectional timeline fence verified** (`ID3D12CommandQueue::Signal` → `vkWaitSemaphores`, then `vkSignalSemaphore` → `ID3D12Fence::GetCompletedValue`).
  - **Zero leaks:** `0` Win32 NT handles leaked, `0` Vulkan images leaked, `0` Vulkan semaphores leaked.

---

## 3. Standalone Build & Test Commands

```powershell
$env:CARGO_TARGET_DIR = "crates/ark-swapchain-interop/target"
$env:RUSTFLAGS = "-D warnings"

# Offline CPU-only suite (zero GPU usage)
cargo test --manifest-path crates/ark-swapchain-interop/Cargo.toml -- --nocapture

# Live headless D3D12 -> Vulkan RTX 3070 round-trip (run when GPU is idle)
cargo test --manifest-path crates/ark-swapchain-interop/Cargo.toml --test gpu_d3d12_vk_roundtrip -- --ignored --nocapture
```

---

## 4. Phase 2E Full Cutover Wiring & Live Hidden RTX 3070 Proof (SHIPPED — Opt-In)

Phase 2E is wired end-to-end behind opt-in `ASA_RUST_RENDERER=1` + `ASA_RUST_RENDERER_CUTOVER=1` (default OFF so Wave 10 stock and Phase 2D shadow preview stay 100% untouched):

1. **Client D3D12/DXGI + Slate + `PerFrameCleanupIfSkipRenderer` Cutover (`client/crates/asa-client-prof/src/{cutover.rs,renderer.rs}` + `client/crates/asa-client-loader/src/view_family.rs`):**
   - Hooks `FD3D12Viewport::PresentChecked` (`0x0499A9A0`, 14 RIP-free bytes) to lazily bind the live `IDXGISwapChain3` (`+0xA0`), `ID3D12CommandQueue` (`[adapter+0x7E8]+0xB50`), and `ID3D12Device` (`Queue::GetDevice`), verifying strict `AdapterLuid` match against Vulkan before patching COM vtable slots `IDXGISwapChain3::Present` (slot 8) and `ResizeBuffers` (slot 13), plus `FSlateRHIRenderer::DrawWindows_Private` (`0x039DA020`, 16 RIP-free bytes).
   - Uses `D3d12PresentCopier` (ring-buffered D3D12 command allocators, zero CPU stalls) to copy UE5's Slate-drawn backbuffer into `SharedSlateOverlay`, signal the shared `ID3D12Fence` timeline handle, wait GPU-side for Vulkan Pass 6 composite (`direct_swapchain_share=true` writes directly into the live `R10G10B10A2_UNORM` swapchain backbuffer with zero copyback!), and clear the next backbuffer right after `Present`.
   - Inside `FRendererModule::BeginRenderingViewFamily` (`0x04026F90`): pushes per-frame snapshots through a lock-decoupled `pending_live` staging mailbox (and `<2 us` camera-only updates via `ark_host_update_camera` during incremental World Partition discovery so UE5 3D never falls back!), calls UE5's native `FRendererModule::PerFrameCleanupIfSkipRenderer` (`0x04028230`), and acks `ark_interop_ack_skip_cleanup`. Instant `HotToggle` rollback (`ASA_RUST_RENDERER_CUTOVER=0`) or any error fails closed to `StockUe` immediately with `0` crashes.
2. **Vulkan Direct Backbuffer Composite + Native Slate HUD (`crates/ark-vk-renderer/src/live/{resources.rs,passes.rs,pipelines.rs,mod.rs}`, `live.wgsl`, `crates/ark-renderer-host/src/{cabi.rs,live/mod.rs}`):**
   - Opens `wgpu::Device` on the exact LUID-matched Vulkan GPU via `wgpu::hal::vulkan::Adapter::open_with_callback` with `VK_KHR_external_memory_win32` + `VK_KHR_external_semaphore_win32`.
   - Imports shared Slate + swapchain backbuffers + `ID3D12Fence` timeline semaphore directly onto `wgpu-hal`'s `ash::Device`, renders Passes 1–4 + Pass 6 (`fs_post_composite`, ACES filmic + sRGB + native Slate composite) directly into the imported target with **zero CPU staging readback**, GPU-only timeline semaphore wait (`FRAGMENT_SHADER`) / signal via `wgpu::hal::vulkan::Queue::{add_wait_semaphore, add_signal_semaphore}`, and non-blocking 2-slot GPU timestamp readback.

### 4.1 Live Hidden RTX 3070 `TheIsland_WP` OFF → ON (`FullCutoverWithSlate`) → Rollback Proof

Run `.runs/renderer/island-qMqUNg` (`1920×1080`, `fmt=24` `R10G10B10A2_UNORM`, `direct_swapchain_share=true`, `sync=0`, `flags=0x200`, hidden `ArkHiddenBench`, `0` visible windows, `exitCode: 0`, `forcedExit: false`, `versionDllPresent: false`):

| Metric | Stock UE5 OFF (Win 10–12) | Rust Vulkan Cutover ON (Win 15–17 steady) | Live Rollback OFF (Win 19) |
| --- | ---: | ---: | ---: |
| **Live FPS** | **30.43–33.84** (mean **32.43**) | **102.71–113.05** (mean **108.44**, **3.34×**) | **25.30** (RDG re-warm) |
| **1% Low FPS** | **19.22–27.81** (mean **23.80**) | **45.94–57.66** (mean **50.96**, **2.14×**) | **2.13** (transition) |
| **GameThread (`gt_ms`)** | 9.84–14.75 ms | **7.49–7.97 ms** | 10.37 ms |
| **RenderThread (`rt_ms`)** | 5.62–8.56 ms | **0.90–0.98 ms** (**6.8× faster**) | 29.32 ms |
| **RHIThread (`rhi_ms`)** | 4.75–6.59 ms | **1.10–1.18 ms** (**4.7× faster**) | 11.20 ms |
| **UE5 D3D12 GPU (`ue_gpu`)** | 25.77–28.27 ms | **0.74–2.55 ms** (**0.737 ms** steady Slate-only) | 28.78 ms |
| **Rust Vulkan GPU (`vk_gpu`)** | — | **3.195–3.199 ms** (**8.3× faster GPU**) | — |
| **CPU Cull / Submit** | — | **0.816–0.984 ms** / **0.971–1.085 ms** | — |
| **VRAM (`vram_local_mb`)** | 6,418–6,709 MiB | **3,716.7 MiB** (**−2.70 GB** steady!) | 6,518.1 MiB |
| **UE5 3D (`dlss_passes`)** | 153–169 / win | **0 / win** (**2,145 / 2,145** skipped, `0` fallbacks) | 129 / win |

*(Clean-PC steady soak `.runs/renderer/island-uacdxd` before the harness `inWorld` fix also sustained **125.94–129.02 FPS**, **80.19–92.58 FPS** 1% low, **6.72–6.80 ms** GT, **0.74–0.78 ms** RT, **0.93 ms** RHI, **0.62 ms** UE5 Slate GPU, **3.35–3.38 ms** Rust Vulkan GPU, and **3,308–3,977 MiB** VRAM across **21,134** consecutive frames with **0** fallbacks.)*

### 4.2 Visual Audit & Remaining Gaps Before Default-On
- **Verified on live swapchain (`renderer-cutover-on.png` vs `renderer-off.png`):** Textured Rust Vulkan 3D world (`12,427 / 607,197` instances, `816` meshes, `170` textures, `154` decoded VTs, GPU-skinned 1P hands, 2-cascade beach palm shadows, coastal water + foam, Obelisk) + crisp native UE5 Slate HUD (`112 FPS` overlay, bottom hotbar digits `1..0`, all 7 right-side survival status icons) composited cleanly on `ArkAscended.exe`'s live swapchain.
- **Remaining gaps before default-on:**
  1. **Translucent dark UI panels / hotbar slot backgrounds:** `FSlateRHIRenderingPolicy` on ASA 98.15 leaves low-opacity dark UI boxes (`1..0` slot squares) nearly transparent on `R10G10B10A2_UNORM` (2-bit alpha / `CW_RGB` writes). Redirecting Slate's backbuffer RT inside `DrawWindows_Private` to a dedicated `R8G8B8A8_UNORM` offscreen target with `CW_RGBA` alpha retention will restore exact dark translucent hotbar boxes, inventory panels, and escape menus.
  2. **3D visual parity & full UI/menu validation:** Track A/B visual parity (higher-res VT mips, wet beach/SSR, tropical GI/foliage LODs) plus interactive menu/inventory/alt-tab live resize soak testing.

---

## 5. Generic Zero-Copy D3D12 → Vulkan 1.3 GPU Resource Import (`d3d12_resource_import.rs` + `vk_import.rs`)

To let `ark-vk-pipeline` execute real UE5 RDG graphics and compute passes directly on live D3D12 resources with **zero VRAM duplication**, `ark-swapchain-interop` provides generic texture and buffer sharing alongside monotonic pass timeline handoff:

1. **Typed Resource Descriptors & Format Matrix (`src/d3d12_resource_import.rs`):**
   - `D3d12ResourceFormat` & `dxgi_format_to_vk(u32)` map UE5 RDG `DXGI_FORMAT` values (including common `_TYPELESS` resource formats) 1:1 to `vk::Format`:
     - **SDR / Display:** `RGBA8` (`UNORM`/`SRGB`/`SNORM`/`UINT`), `BGRA8` (`UNORM`/`SRGB`), `R10G10B10A2` (`UNORM`/`UINT`)
     - **HDR / Float / Scalar / Integer:** `RGBA32F`/`RGBA32U`, `RGBA16F`/`RGBA16_UNORM`, `RG32F`/`RG32U`, `R11G11B10F` (`B10G11R11_UFLOAT_PACK32`), `R9G9B9E5_SHAREDEXP`, `RG16F`/`RG16_UNORM`, `R32F`/`R32_UINT`/`R32_SINT`, `RG8_UNORM`, `R16F`/`R16_UNORM`/`R16_UINT`, `R8_UNORM`/`R8_UINT`
     - **Depth / Stencil:** `D32_FLOAT`, `D32_FLOAT_S8X24_UINT`, `D24_UNORM_S8_UINT`, `D16_UNORM` (with separate barrier aspect `DEPTH | STENCIL` vs default view aspect `DEPTH`)
     - **Block-Compressed:** `BC1` (`UNORM`/`SRGB`), `BC2`, `BC3` (`UNORM`/`SRGB`), `BC4` (`UNORM`/`SNORM`), `BC5` (`UNORM`/`SNORM`), `BC6H` (`UF16`/`SF16`), `BC7` (`UNORM`/`SRGB`)
   - `SharedD3d12TextureDesc` supports `Tex2D`, `Tex2DArray`, and `Tex3D` with mip-chain bounds, MSAA checks, and format-safe `vk::ImageUsageFlags` derivation; `SharedD3d12BufferDesc` covers vertex, index, uniform/CBV, storage SRV/UAV, indirect, and optional `SHADER_DEVICE_ADDRESS` buffers; both unify under `ImportedResourceKind`.
2. **LUID-Locked Generation Table & Zero-Leak Teardown (`ImportedResourceTable<V>`):**
   - Rejects zero or mismatched `AdapterLuid` fail-closed (immediately dropping the supplied `OwnedWin32Handle` so `live_win32_handle_count()` stays exact).
   - Assigns a monotonic `generation` on every `insert_or_replace`, returns displaced entries on replacement/eviction (`invalidate`, `evict_stale`, `drain_all`, `clear_with`), and guarantees `ImportedResourceEntry<V>` drops Vulkan payload `V` **before** closing the Win32 NT handle.
3. **Windows D3D12 Export & Vulkan Dedicated-Memory Import (`d3d12_resource_import::win32` + `vk_import.rs`):**
   - Windows D3D12 helpers: `describe_d3d12_resource`, `export_existing_d3d12_resource_handle`, `create_shared_d3d12_texture`, `create_shared_d3d12_buffer`, `signal_pass_acquire_d3d12`, and `wait_pass_signal_d3d12`.
   - Vulkan `VK_KHR_external_memory_win32` + `VK_KHR_dedicated_allocation` helpers on any Vulkan 1.2/1.3 `ash::Device`: `import_win32_texture_on_device` / `destroy_imported_texture_on_device` (`VkImportedTexture`), `import_win32_buffer_on_device` / `destroy_imported_buffer_on_device` (`VkImportedBuffer`, chaining `VK_MEMORY_ALLOCATE_DEVICE_ADDRESS_BIT` when BDA is requested), and live leak counters (`live_vk_image_count`, `live_vk_buffer_count`, `live_vk_semaphore_count`).
4. **Bidirectional Pass Timeline Sync (`PassSyncToken` + `PassTimelineClock`):**
   - Encodes per-pass `acquire_value` / `signal_value` (`0 < acquire_value < signal_value`), `wait_stage_mask`, and direction (`D3d12ToVulkan` / `VulkanToD3d12`), enforcing strict monotonic ordering and LUID agreement across consecutive passes and bidirectional D3D12/Vulkan completion retirement.
5. **Offline Proof (`RUSTFLAGS="-D warnings"`):**
   - Linux `cargo test --manifest-path crates/ark-swapchain-interop/Cargo.toml`: **15/15 passed (`6` unit tests in `d3d12_resource_import::tests` + `9` integration tests in `tests/offline_interop.rs`, `0` warnings, `0` failures, `0` leaked Win32 handles)**.
   - Windows MSVC `cargo xwin check --manifest-path crates/ark-swapchain-interop/Cargo.toml --target x86_64-pc-windows-msvc --tests`: **0 warnings, 0 errors**.
