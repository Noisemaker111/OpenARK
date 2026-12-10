# Phase 2E: Standalone D3D12/D3D11 ↔ Vulkan SwapChain & Slate HUD Interop (`crates/ark-swapchain-interop`)

**Date:** `2026-12-10`  
**Crate:** [`crates/ark-swapchain-interop/`](../crates/ark-swapchain-interop/) (`cdylib` + `rlib`, standalone Cargo `[workspace]`, `CARGO_TARGET_DIR=crates/ark-swapchain-interop/target`)  
**Targets:** **ASA** (`ArkAscended.exe`, UE `5.8.3` DX12 via `VERSION.dll` / `asa-client-prof`) and **ASE** (`ShooterGame.exe`, UE `4.5` D3D11 via `d3d11.dll` / `ark-render`)

---

## 1. Architecture & Modules

`ark-swapchain-interop` isolates all cross-API Win32 handle export/import, adapter LUID matching, resize-epoch invalidation, and lock-free `Present`/`ResizeBuffers` cutover state into one standalone crate with zero dependencies on `ark-vk-renderer`, `ark-renderer-host`, or `ark-ue-bridge`:

| Module | Responsibility |
| --- | --- |
| [`src/lib.rs`](../crates/ark-swapchain-interop/src/lib.rs) | `AdapterLuid`, `InteropFormat` (`DXGI_FORMAT` ↔ `vk::Format`), RAII `OwnedWin32Handle` (`CloseHandle` + live handle leak counter), 56-byte `SlateCompositeHandoff` (binary-identical to `ark_vk_renderer::scene_abi::SlateCompositeDesc`), `InteropError` |
| [`src/d3d12_export.rs`](../crates/ark-swapchain-interop/src/d3d12_export.rs) | D3D12 alpha-cleared `R8G8B8A8_UNORM` Slate overlay (`D3D12_HEAP_FLAG_SHARED` + `ALLOW_SIMULTANEOUS_ACCESS`), swapchain backbuffer exporter (direct `CreateSharedHandle` with automatic shared proxy RT fallback for non-shared flip-model backbuffers), shared `ID3D12Fence` timeline handle exporter, and headless D3D12 test context |
| [`src/d3d11_export.rs`](../crates/ark-swapchain-interop/src/d3d11_export.rs) | ASE D3D11 `ID3D11Texture2D` exporter (`IDXGIResource1::CreateSharedHandle(DXGI_SHARED_RESOURCE_READ)`) + `IDXGIKeyedMutex` RAII guard (`KeyedMutexGuard`) and deterministic `0 -> 1 -> 0` ping-pong tracker |
| [`src/vk_import.rs`](../crates/ark-swapchain-interop/src/vk_import.rs) | Raw `ash` Vulkan 1.2 device matching `VkPhysicalDeviceIDProperties::deviceLUID` strictly (fail-closed `LuidMismatch`), importing Win32 NT handles via `VK_KHR_external_memory_win32` (`D3D12_RESOURCE` / `D3D11_TEXTURE` + `MemoryDedicatedAllocateInfo`) and `VK_KHR_external_semaphore_win32` (`D3D12_FENCE` timeline/binary), plus clean resize teardown and live Vulkan object leak tracking |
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

## 4. Exact 3-Line Phase 2E Wiring Plan

1. **In `asa-client-prof` (`IDXGISwapChain3::Present`/`ResizeBuffers` + `DrawWindows_Private` hook):** link `ark_swapchain_interop` (or load `ark_swapchain_interop.dll`), export the Slate overlay + backbuffers via `d3d12_export::win32::create_shared_slate_overlay` / `export_swapchain_backbuffers`, and gate every frame through `ark_interop_begin_present` / `ark_interop_begin_resize` / `ark_interop_complete_resize`.
2. **In `FRendererModule::BeginRenderingViewFamily`:** check `ark_interop_try_arm_skip_cleanup(interop) == 1`, submit the `LiveWorldSubmission` + `SlateCompositeHandoff` to `ark_renderer_host`, and call UE's `PerFrameCleanupIfSkipRenderer` + `ark_interop_ack_skip_cleanup(interop)` so UE5 skips its 3D RDG passes cleanly.
3. **In `ark-renderer-host` / `ark-vk-renderer`:** import `SlateCompositeDesc::shared_handle_raw` and the active backbuffer/fence handles via `vk_import::VkInteropDevice::import_win32_image` + `import_d3d12_fence`, render Pass 6 directly into the imported backbuffer with Slate alpha composite, and report `ark_interop_complete_present(interop, status)` (automatic fail-closed fallback to `StockUe` on any error).
