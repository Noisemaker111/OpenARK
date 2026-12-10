# ASE (UE 4.5) Rust Vulkan Renderer Bridge (`ark_renderer_host.dll`)

Connects ARK: Survival Evolved (`ShooterGame.exe`, UE 4.5, `ark_payload.dll`) directly to the
shared dual-game Rust Vulkan renderer (`ark_renderer_host.dll`, ABI 2, `EngineFlavor::AseUe45 = 2`)
with **zero hand-coded hex offsets** and **zero overhead when disabled**.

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

2. **Opt-In Bridge & ABI-2 Dynamic Loader (`crates/ark-render/src/host_bridge.rs`):**
   - **Default OFF (`0` overhead):** Activated only when `-arkrustrenderer` is passed on the
     command line or `ARK_RUST_RENDERER=1` (also accepts `true` / `yes` / `on`) is set in the
     environment. When unset, `install()` is skipped, no hooks are placed, no DLL is loaded, and
     stock D3D11 runs untouched.
   - **Fail-Closed Dynamic Loader (`HostLibrary` / `HostSession`):**
     - Resolves `ARK_RENDERER_HOST_DLL` if set, otherwise `<exe_dir>/ark_renderer_host.dll`.
     - Loads via `LoadLibraryW` + `GetProcAddress` for all 7 C-ABI functions
       (`ark_host_abi_version`, `ark_host_create`, `ark_host_submit_world`, `ark_host_render_frame`,
       `ark_host_toggle_subsystem`, `ark_host_get_telemetry`, `ark_host_destroy`).
     - Enforces `ark_host_abi_version() == 2` (`HOST_ABI_VERSION`) and `HOST_ABI_MAGIC = "ARKH"`.
       If the DLL is missing, incomplete, or mismatches ABI 2, the bridge frees the module and
       leaves stock D3D11 intact.
     - Creates the host session with `EngineFlavor::AseUe45 = 2` and `mode = HOST_LIVE_INGRESS (1)`.

3. **PDB-Driven Incremental UE 4.5 Scene Extraction (`AseSceneExtractor` + `AseLiveSceneCache`):**
   - Uses guarded `ReadProcessMemory` (`ProcessMemory`) on live runs and `SliceMemory` in offline
     unit tests.
   - Converts UE 4.5 single-precision `f32` engine math into ABI 2 LWC `f64` wire PODs:
     - 48-byte UE 4.5 `FTransform` -> 80-byte `TransformPod`
     - `FSceneViewFamily` -> `FSceneView` -> `FViewMatrices` (`f32`) -> 280-byte `CameraSnapshot` (`f64`)
     - `UWorld` -> `WorldSnapshotHeader`
     - `ULevel::Actors` -> `AActor::{RootComponent, OwnedComponents}` -> `USceneComponent::AttachChildren`
     - RTTI classification via `UObjectBase::Class` + `UStruct::SuperStruct` walk against live
       PDB-resolved `UClass*` pointers (`AseComponentClasses`).
     - Emits all 5 contiguous POD streams (`StaticMeshInstancePod`, `InstancedStaticMeshBatchPod`,
       `SkeletalMeshPod`, `LightPod`, `LandscapeTilePod`) plus PDB-driven LOD0 static-mesh
       (`UStaticMesh -> FStaticMeshRenderData -> FStaticMeshLODResources -> FPositionVertexBuffer / FStaticMeshVertexBuffer / FRawStaticIndexBuffer`)
       and `UTexture2D` (`FTexturePlatformData -> FTexture2DMipMap -> FUntypedBulkData`) readers.
   - Discovers level actors incrementally under a bounded per-frame actor budget and refreshes
     only dynamic skeletal and dirty static transforms in steady state.

4. **D3D11 Shared-Handle Slate Export Scaffold (`D3D11SlateExportScaffold`):**
   - Reads `FD3D11Viewport` (`SwapChain`, `BackBuffer`, `SizeX`, `SizeY`, `PixelFormat`) and
     `FD3D11TextureBase::Resource` (`ID3D11Texture2D*`) purely from PDB offsets.
   - Queries `IDXGIResource1::CreateSharedHandle(..., DXGI_SHARED_RESOURCE_READ, ...)` into an
     RAII `SharedTextureHandle` (`CloseHandle` on resize/deactivation) for zero-copy Vulkan
     `VK_KHR_external_memory_win32` Slate HUD compositing.

## Verification

- **Offline PDB verification (`arkpdb`):** `verify_ase_renderer_bridge_against_shootergame_pdb`
  opens `ShooterGame.pdb` and asserts all 58 classes, 279 fields, 8 virtual slots, and 31
  symbol RVAs resolve with `0` missing entries.
- **Offline ABI-2 & extractor tests (`ark-render` via VPS Wine):** `bun tools/vps.ts test dll`
  verifies exact `size_of`, `align_of`, and `offset_of!` byte parity for all 12 ABI-2 structs,
  default-off gating, fail-closed DLL/ABI checks, mock `HostSession` lifecycle, incremental
  multi-frame UE 4.5 memory traversal across all component types, camera/mesh/texture extraction,
  and D3D11 viewport snapshot reading.

## Live Hidden ASE RTX 3070 Proof (Once GPU Is Free)

Build `ark_payload.dll` and place `ark_renderer_host.dll` next to `ShooterGame.exe` (or set
`ARK_RENDERER_HOST_DLL`), then launch a hidden-desktop proof run via `tools/bench/run.ts`:

```powershell
$env:ARK_RUST_RENDERER="1"; $env:ARK_RENDERER_HOST_DLL="C:\Users\Jk101\Projects\asa-render\target\release\ark_renderer_host.dll"; bun tools/bench/run.ts --hidden --extra-args "-arkrustrenderer" --timeout 60
```
