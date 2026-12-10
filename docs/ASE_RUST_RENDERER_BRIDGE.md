# ASE (UE 4.5) Rust Vulkan Renderer Bridge (`ark_renderer_host.dll` + `'ARKI'` Interop)

Connects ARK: Survival Evolved (`ShooterGame.exe`, UE 4.5, `ark_payload.dll`) directly to the
shared dual-game Rust Vulkan renderer (`ark_renderer_host.dll`, `'ARKH'` ABI 2, `EngineFlavor::AseUe45 = 2`)
and Phase 2E D3D11↔Vulkan swapchain interop (`ark_swapchain_interop.dll`, `'ARKI'` ABI 1) with
**zero hand-coded hex offsets** and **zero overhead when disabled**.

## Architecture

1. **Build-Time PDB Binding Generation (`crates/arkpdb/src/bindings.rs` + `crates/ark-render/build.rs`):**
   - `arkpdb::bindings::generate_renderer_bridge(&types, &mut pdb)` reads `ShooterGame.pdb`
     at compile time and generates `OUT_DIR/renderer_bridge.rs`:
     - `size::<Class>` — 58 UE 4.5 world, scene, component, mesh, material, texture, Slate, and D3D11 class sizes.
     - `field::<Class>_<Field>` (+ `_MASK` for bitfields) — 279 scene-extraction, geometry,
       camera, Slate, and D3D11 backbuffer field offsets (direct and inherited).
     - `slot::<Class>_<Method>` — 8 virtual vtable slot indices (`IRendererModule::BeginRenderingViewFamily`,
       `FSceneRenderer::Render`, `USceneComponent::IsVisible`, `UPrimitiveComponent::CreateSceneProxy`,
       `ULightComponent::GetLightType`, `UMaterialInterface::GetBlendMode_Internal`,
       `UMaterialInterface::IsTwoSided_Internal`, `UMaterialInterface::GetOpacityMaskClipValue_Internal`).
     - `rva::<Symbol>` and `sym::<Symbol>` — 31 exact public symbol RVAs and mangled names
       covering 3D render entry points, Slate UI draw points, D3D11 present/backbuffer handoff,
       engine globals (`GWorld`, `GEngine`, `GDynamicRHI`), vtables, and `UClass` `StaticClass` /
       `Z_Construct_UClass_*` getters.
   - Because every constant is emitted from `ShooterGame.pdb`, any future game patch regenerates
     all offsets and RVAs cleanly without hand-editing hex constants.

2. **Modular `crates/ark-render/src/host_bridge/` Layout:**
   - **`mod.rs` — Opt-In Gating & Live Runtime Hooks:**
     - **Default OFF (`0` overhead):** Activated only when `-arkrustrenderer` is passed on the
       command line or `ARK_RUST_RENDERER=1` (also accepts `true` / `yes` / `on`) is set in the
       environment. When unset, `install()` is skipped, `is_installed()` returns `false`,
       `on_d3d11_device_created()` is a zero-cost no-op, no hooks are placed, no DLL is loaded,
       and stock D3D11 runs untouched.
     - Hooks `FRendererModule::BeginRenderingViewFamily` via `LoaderHostV1::hook_vtable`,
       wires `d3d11.dll` / `ark-loader`'s `on_device` proxy callback into `on_d3d11_device_created()`,
       and attaches `IDXGISwapChain::Present` (slot `8`) & `ResizeBuffers` (slot `13`) via
       `LoaderHostV1::hook_vtable_slot`.
   - **`abi.rs` — `'ARKH'` ABI-2 & `'ARKI'` ABI-1 Wire Contracts + Dynamic Loaders:**
     - Byte-exact parity with `ark_renderer_host.dll` (`HOST_ABI_MAGIC = "ARKH"`, `HOST_ABI_VERSION = 2`,
       `EngineFlavor::AseUe45 = 2`, all 12 POD structs) via `HostLibrary` / `HostSession`.
     - Byte-exact parity with `ark_swapchain_interop.dll` (`INTEROP_ABI_MAGIC = "ARKI"`,
       `INTEROP_ABI_VERSION = 1`, 56-byte `SlateCompositeHandoff`, 48-byte `ArkInteropConfigC`,
       24-byte `ArkPresentDecisionC`, 96-byte `ArkInteropStatsC`, 8-byte `AdapterLuid`, all 16
       `ark_interop_*` C-ABI exports) via `InteropLibrary` / `InteropSession` (`ARK_SWAPCHAIN_INTEROP_DLL`
       or `<exe_dir>/ark_swapchain_interop.dll`).
     - Both loaders fail closed on missing DLLs, missing exports, or ABI mismatch, preserving stock D3D11.
   - **`extract.rs` — PDB-Driven Incremental UE 4.5 Scene Extraction:**
     - Guarded `ReadProcessMemory` (`ProcessMemory`) live and `SliceMemory` offline.
     - Promotes UE 4.5 single-precision `f32` engine math (`FTransform`, `FViewMatrices`,
       `FVector4`) into ABI-2 LWC `f64` PODs across all 5 contiguous streams (`statics`, `ism`,
       `skeletal`, `lights`, `landscapes`) plus PDB-driven LOD0 static-mesh and `UTexture2D`
       mip0 bulk-data readers.
     - Bounded per-frame actor discovery with steady-state skeletal + dirty-static refresh.
   - **`d3d11_interop.rs` — D3D11 Shared-Handle Slate Export & `Present`/`ResizeBuffers` State Machine:**
     - Reads `FD3D11DynamicRHI` (`Direct3DDevice`, `DrawingViewport`, `Viewports`) and
       `FD3D11Viewport` (`SwapChain`, `BackBuffer`, `SizeX`, `SizeY`, `PixelFormat`) purely via PDB offsets.
     - Exports `ID3D11Texture2D` shared NT handles via `IDXGIResource1::CreateSharedHandle` +
       optional `IDXGIKeyedMutex` (`0 -> 1 -> 0` deterministic handoff via `KeyedMutexProtocol` /
       `KeyedMutexTracker` and RAII `LiveKeyedMutexGuard`) wrapped in leak-tracked `OwnedWin32Handle`
       (`live_win32_handle_count()`).
     - Queries live D3D11 adapter LUID via `IDXGIDevice::GetAdapter` -> `IDXGIAdapter::GetDesc`.
     - Lock-free `PresentHookController` + `AseSwapChainCoordinator` synchronizes local state and
       optional `ark_swapchain_interop.dll`, resolves DXGI `0`-sentinel `ResizeBuffers` arguments,
       releases cached NT handles before DXGI reallocates buffers, monotonically bumps `resize_epoch`,
       and fails closed to `CutoverMode::StockUe` on any resize error, LUID mismatch,
       `DXGI_ERROR_DEVICE_REMOVED`/`DXGI_ERROR_DEVICE_RESET`, host render error, or ABI mismatch.
   - **`snapshot.rs` — Offline Binary World Snapshot Capture & Replay (`ARK_RENDERER_SNAPSHOT_OUT`):**
     - Self-describing little-endian `'ARKW'` v1 format with FNV-1a 64-bit payload integrity checksum.
     - When `ARK_RENDERER_SNAPSHOT_OUT=<path>` is set, `SnapshotCaptureLatch` dumps one complete
       captured live ASE UE 4.5 world snapshot atomically (`<path>.arkw.tmp` -> rename) once
       incremental discovery completes, then disarms (`0` overhead on subsequent frames).
     - `CapturedWorldSnapshot::read_from_path` + `as_submission()` replays the exact live ASE world
       into `ark_renderer_host.dll` offline in `<1 s` without launching `ShooterGame.exe`.

## Verification

- **Offline PDB verification (`arkpdb`):** `verify_ase_renderer_bridge_against_shootergame_pdb`
  opens `ShooterGame.pdb` and asserts all 58 classes, 279 fields, 8 virtual slots, and 31
  symbol RVAs resolve with `0` missing entries.
- **Offline ABI-2, `'ARKI'` interop, extractor, & snapshot tests (`ark-render` via VPS Wine):**
  `bun tools/vps.ts test dll` verifies:
  - Byte-exact `size_of`, `align_of`, and `offset_of!` parity for all 12 `'ARKH'` ABI-2 structs
    and all 5 `'ARKI'` swapchain-interop structs (`SlateCompositeHandoff` 56 B, `ArkInteropConfigC`
    48 B, `ArkPresentDecisionC` 24 B, `ArkInteropStatsC` 96 B, `AdapterLuid` 8 B).
  - Keyed-mutex `0 -> 1 -> 0` state machine, 5 resize cycles across 2/3/4 backbuffers with `0`
    Win32 handle leaks, fail-closed fallback (LUID mismatch, resize failure, `DXGI_ERROR_DEVICE_REMOVED`,
    ABI/host error), concurrent lock-free `Present`/`ResizeBuffers`/`HotToggle` stress, and mock
    `'ARKI'` C-ABI coordinator round-trip.
  - Binary `'ARKW'` world snapshot write/read byte-exact round-trip, corruption/truncation rejection,
    and one-shot `SnapshotCaptureLatch` gating.
  - Default-off `0` overhead (`is_installed() == false`, no-op `on_d3d11_device_created()`).

## Live Hidden ASE RTX 3070 Proof (Once GPU Is Free)

Build `ark_payload.dll` and place `ark_renderer_host.dll` (+ optional `ark_swapchain_interop.dll`)
next to `ShooterGame.exe` (or point via env vars), then launch a hidden-desktop proof run + live
world snapshot capture via `tools/bench/run.ts`:

```powershell
$env:ARK_RUST_RENDERER="1"; $env:ARK_RENDERER_HOST_DLL="C:\Users\Jk101\Projects\asa-render\target\release\ark_renderer_host.dll"; $env:ARK_SWAPCHAIN_INTEROP_DLL="C:\Users\Jk101\Projects\asa-render\crates\ark-swapchain-interop\target\release\ark_swapchain_interop.dll"; $env:ARK_RENDERER_SNAPSHOT_OUT="C:\Users\Jk101\Projects\ark-render\target\ase_live_snapshot.arkw"; bun tools/bench/run.ts --hidden --extra-args "-arkrustrenderer" --timeout 60
```
