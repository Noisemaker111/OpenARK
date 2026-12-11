# ASE (UE 4.5) Rust Vulkan Renderer Bridge (`ark_renderer_host.dll` + `'ARKI'` Interop)

Connects ARK: Survival Evolved (`ShooterGame.exe`, UE 4.5, `ark_payload.dll`) directly to the
shared dual-game Rust Vulkan renderer (`ark_renderer_host.dll`, `'ARKH'` ABI 3, `EngineFlavor::AseUe45 = 2`)
and Phase 2E D3D11↔Vulkan swapchain interop (`ark_swapchain_interop.dll`, `'ARKI'` ABI 1) with
**zero hand-coded hex offsets** and **zero overhead when disabled**.

## Architecture

1. **Build-Time PDB Binding Generation (`crates/arkpdb/src/bindings.rs` + `crates/ark-render/build.rs`):**
   - `arkpdb::bindings::generate_renderer_bridge(&types, &mut pdb)` reads `ShooterGame.pdb`
     at compile time and generates `OUT_DIR/renderer_bridge.rs`:
     - `size::<Class>` — 102 UE 4.5 world, scene, component, lighting, fog, mesh, PBR material (`UMaterialInstance`, `FScalarParameterValue`, `FVectorParameterValue`, `FTextureParameterValue`, `FStaticParameterSet`, `FStaticSwitchParameter`), texture (`UTexture2D`, `FTexturePlatformData`, `FTexture2DMipMap`, `FUntypedBulkData`, `FTexture2DResource`), landscape (`ALandscapeProxy`, `ULandscapeComponent`, `FWeightmapLayerAllocationInfo`, `ULandscapeLayerInfoObject`), skeletal (`USkeletalMesh`, `TSharedPtr<FSkeletalMeshResource,0>`, `FSkeletalMeshResource`, `FStaticLODModel`, `FSkeletalMeshVertexBuffer`, `FMultiSizeIndexContainer`, `FRawStaticIndexBuffer16or32<u16|u32>`, `FSkelMeshSection`, `FSkelMeshChunk`, `FSoftSkinVertex`, `FRigidSkinVertex`, `TGPUSkinVertexBase<0|1>`, `TGPUSkinVertexFloat16/32Uvs`, `FSkeletalMaterial`, `FReferenceSkeleton`, `FMeshBoneInfo`, `FSkeletalMeshObjectGPUSkin`, `FDynamicSkelMeshObjectDataGPUSkin`), `FName`/`FNameEntry`/`GUObjectArray`/`FWeakObjectPtr`, Slate, and D3D11 class sizes.
     - `field::<Class>_<Field>` (+ `_MASK` for bitfields) — 463 scene-extraction, UE 4.5 scene lighting/fog, PBR material parent-chain & parameter overrides, resident `UTexture2D` mip bulk-data & `FTexture2DResource` offsets, `ALandscapeProxy` / `ULandscapeComponent` heightmap/weightmap/layer-allocation offsets, `USkeletalMeshComponent` (`SpaceBases`, `CachedSpaceBases`, `MasterPoseComponent`, `MasterBoneMap`, `MeshObject`) & `FSkeletalMeshResource` LOD0 vertex/weight/index/bone-map/inverse-bind offsets, `FName`/`FUObjectArray` lookup offsets, camera, Slate, and D3D11 backbuffer field offsets (direct and multiple-inheritance inherited, including `TD3D11Texture2D<FD3D11BaseTexture2D>::Resource` at `+0xA8`).
     - `slot::<Class>_<Method>` — 8 virtual vtable slot indices (`IRendererModule::BeginRenderingViewFamily`,
       `FSceneRenderer::Render`, `USceneComponent::IsVisible`, `UPrimitiveComponent::CreateSceneProxy`,
       `ULightComponent::GetLightType`, `UMaterialInterface::GetBlendMode_Internal`,
       `UMaterialInterface::IsTwoSided_Internal`, `UMaterialInterface::GetOpacityMaskClipValue_Internal`).
     - `rva::<Symbol>` and `sym::<Symbol>` — 40 exact public symbol RVAs and mangled names
       covering 3D render entry points, Slate UI draw points, D3D11 present/backbuffer handoff,
       engine globals (`GWorld`, `GEngine`, `GDynamicRHI`, `GUObjectArray`, `FName::GetNames`), vtables, and `UClass` `StaticClass` /
       `Z_Construct_UClass_*` getters (including `ALandscapeProxy`, `USkeletalMesh`, `UMaterial`, `UMaterialInterface`, `UTexture2D`, `USkyLightComponent`, and
       `UExponentialHeightFogComponent`).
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
   - **`abi.rs` — `'ARKH'` ABI-3, `'ARKP'` Visual-Parity Extension & `'ARKI'` ABI-1 Wire Contracts + Dynamic Loaders:**
     - Byte-exact parity with `ark_renderer_host.dll` (`HOST_ABI_MAGIC = "ARKH"`, `HOST_ABI_VERSION = 3`,
       `EngineFlavor::AseUe45 = 2`, 192-byte 16B-size-aligned `LiveSceneLightingPod`, 648-byte `LiveWorldSubmission`,
       208-byte `HostTelemetry`, 832-byte `ArkWorldSubmissionC`, and all remaining POD structs) via
       `HostLibrary` / `HostSession`, including optional `ark_host_dump_parity_audit` and
       `ark_host_submit_ase_parity` symbol lookups and
       `SceneFrameHeader::apply_scene_lighting` propagation for `StandaloneGpu` mode.
     - Zero-copy `'ARKP'` v1 `LiveWorldParitySubmission` (784 B, embedding the exact 648-byte ABI-3
       `LiveWorldSubmission` at offset `0`) carrying `AseMaterialPbrPod` (152 B), `AseTextureMipPod` (72 B) +
       flat `texture_bytes`, `AseLandscapeSurfacePod` (208 B) + `AseLandscapeLayerPod` (48 B), and
       `AseSkeletalSkinningPod` (40 B) + `AseBoneMatrixPod` (48 B, matching `LiveBoneMatrix`) +
       `AseSkeletalLod0Pod` (120 B).
     - Byte-exact parity with `ark_swapchain_interop.dll` (`INTEROP_ABI_MAGIC = "ARKI"`,
       `INTEROP_ABI_VERSION = 1`, 56-byte `SlateCompositeHandoff`, 48-byte `ArkInteropConfigC`,
       24-byte `ArkPresentDecisionC`, 96-byte `ArkInteropStatsC`, 8-byte `AdapterLuid`, all 16
       `ark_interop_*` C-ABI exports) via `InteropLibrary` / `InteropSession` (`ARK_SWAPCHAIN_INTEROP_DLL`
       or `<exe_dir>/ark_swapchain_interop.dll`).
     - Both loaders fail closed on missing DLLs, missing exports, or ABI mismatch, preserving stock D3D11.
   - **`extract.rs` — PDB-Driven Incremental UE 4.5 Scene, PBR Material, Texture, Landscape & Skeletal Extraction:**
     - Guarded `ReadProcessMemory` (`ProcessMemory`) live and `SliceMemory` offline.
     - Promotes UE 4.5 single-precision `f32` engine math (`FTransform`, `FViewMatrices`,
       `FVector4`) into ABI-3 LWC `f64` PODs across all 5 contiguous streams (`statics`, `ism`,
       `skeletal`, `lights`, `landscapes`) plus PDB-driven `FName`/`GUObjectArray` resolution:
       - **Materials (`read_material_pbr`):** walks `UMaterialInstance::Parent` chains to root `UMaterial` (child-wins `ScalarParameterValues`, `VectorParameterValues`, `TextureParameterValues`, `BasePropertyOverrides`, `ExpressionTextureReferences`) into `AseMaterialPbrPod`.
       - **Resident Textures (`read_texture2d_resident_mip`):** extracts highest-resolution resident CPU mip via `UTexture2D::PlatformData -> Mips -> BulkData` (with `FTexture2DResource::MipData` fallback) into bounded `texture_bytes` (`4 MiB`/tex, `64 MiB` total).
       - **Landscape Surfaces (`read_landscape_surface`):** discovers tiles from both `ULandscapeComponent` and `ALandscapeProxy::LandscapeComponents`, extracting `HeightmapTexture`, `WeightmapTextures`, `WeightmapLayerAllocations` -> `ULandscapeLayerInfoObject`, `SectionBaseX/Y`, `ComponentSizeQuads` (with proxy fallback), and `HeightmapScaleBias`/`WeightmapScaleBias`.
       - **Skeletal Skinning & LOD0 (`read_skeletal_mesh_lod0`, `extract_skeletal_skinning`):** reads `USkeletalMesh::ImportedResource -> FSkeletalMeshResource::LODModels[0]` (`VertexBufferGPUSkin`, `MultiSizeIndexContainer`, `Sections`, `Chunks`, `RefBasesInvMatrix`) and evaluates live per-frame 3x4 affine skinning matrices (`ComponentSpace * RefBasesInvMatrix`) across `SpaceBases` -> `CachedSpaceBases` -> `MasterPoseComponent` (+ `MasterBoneMap` via `GUObjectArray`) -> `FSkeletalMeshObjectGPUSkin::DynamicData::ReferenceToLocal`, plus `bOwnerNoSee`/`bOnlyOwnerSee` visibility flags on `SkeletalMeshPod`.
     - Extracts live UE 4.5 sun (`UDirectionalLightComponent`), sky (`USkyLightComponent`), and
       exponential height fog (`UExponentialHeightFogComponent`) truth into `LiveSceneLightingPod`
       every frame (`<1 us`) using strictly PDB-generated offsets and `StaticClass` RTTI.
     - Bounded per-frame actor discovery with steady-state skeletal bone-matrix + dirty-static + live-lighting refresh.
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
   - **`real_shader.rs` — Opt-in Real-Shader Bridge to Shared `'ARKV'` ABI v2 (`ark_vk_pipeline.dll`):**
      - **Default OFF (`0` overhead):** activated only by `ARK_REAL_SHADER_CUTOVER=1` or
        `-arkrealshader` (plus `ARK_VK_PIPELINE_DLL`, `ARK_REAL_SHADER_RECEIPTS_OUT`,
        `ARK_VK_PIPELINE_CACHE_DIR`, `ARK_VK_ICD_PATH`, `ARK_REAL_SHADER_ENABLE_GPU`,
        `ARK_REAL_SHADER_VALIDATE_SPIRV`, `ARK_REAL_SHADER_ALLOW_CPU_SCRATCH` overrides).
        Wired from `host_bridge::install()` alongside — never instead of — the existing
        `DirectD3d11BeforeSlate` handoff, and torn down from `on_deactivate()`.
      - **Zero duplicated wire structs:** `arkv_abi` is compiled directly from the single
        source of truth `asa-render/crates/ark-vk-pipeline/src/abi.rs` via
        `#[path = "../../../../../asa-render/crates/ark-vk-pipeline/src/abi.rs"]`, so ASE and
        ASA share byte-exact `'ARKV'` v2 layout parity (sizes/offsets asserted at compile time
        in that file and re-asserted in the ASE unit tests).
      - **DXBC -> SPIR-V locally:** UE 4.5 D3D11 shader containers are translated with the
        verified `dxbc` crate (`dxbc::spirv::translate`), stage- and SPIR-V-magic-checked,
        then registered with the backend over `'ARKV'`. The backend is a mockable trait
        (`VkPipelineBackend`): the live Windows loader (`ArkVkPipelineDll`) verifies
        `ark_vk_pipeline_abi_version() == 2` fail-closed before `ark_vk_pipeline_create`.
      - **Zero-TDR gate (client-side, pre-submit):** a pass submits only when 100% of its
        bound resources are real imported D3D11 shared resources (non-zero NT handle +
        non-zero adapter LUID, registered via `ark_vk_pipeline_import_resource` from
        `D3d11SharedResourceRef` snapshots exported by `d3d11_interop`). Any unbound,
        unshared, or missing binding returns `NativeOnly(UnboundRealResource)` with **zero**
        backend submits; a backend `ARK_VK_ERR_UNBOUND_RESOURCE` is mapped the same way.
        Slate/`DrawWindows` passes always fail closed to native D3D11 — unmodified native
        Slate still draws on top via `DirectD3d11BeforeSlate`.
      - **Receipts:** every routed pass records an `AseRealShaderReceipt` (decision, fallback
        reason, SPIR-V hash, E010 hash, imported count) correlated with the latest
        `AseFrameReceipt` (`ase_frame_receipt` JSON from `d3d11_interop`), flushed atomically
        to `pass_receipts.json` (`schema_version: 1`). `detach()` evicts all imports, destroys
        the pipeline handle before `FreeLibrary`, and leaks `0` handles.
      - **Known upstream limitation (fail-closed):** today's `ark_vk_pipeline.dll` re-translates
        the `vs_or_cs_dxil`/`ps_dxil` slots as DXIL containers (ASA-owned code). ASE forwards
        its locally translated SPIR-V there, so live registration is rejected by the current
        DLL (`backend_accepted = false`, passes route `NativeOnly`, `0` submits) until the
        pipeline gains a SPIR-V passthrough — no ASE change is needed when that lands.
    - **`snapshot.rs` — Offline Binary World Snapshot Capture & Replay (`ARK_RENDERER_SNAPSHOT_OUT`):**
     - Self-describing little-endian `'ARKW'` v3 format (backwards-compatible with v1 and v2 reads) carrying
       ABI-3 `LiveSceneLightingPod` plus all ASE visual-parity streams (PBR materials, resident texture mips +
       bounded `texture_bytes`, landscape heightmap/weightmap surfaces & layer allocations, skeletal LOD0
       descriptors, and live animated bone matrices) with FNV-1a 64-bit payload integrity checksum and slice-bounds validation.
     - When `ARK_RENDERER_SNAPSHOT_OUT=<path>` is set, `SnapshotCaptureLatch` dumps one complete
       captured live ASE UE 4.5 world snapshot atomically (`<path>.arkw.tmp` -> rename) once
       incremental discovery completes, then disarms (`0` overhead on subsequent frames).
     - `CapturedWorldSnapshot::read_from_path` + `as_submission()` / `as_parity_submission()` replays the exact live ASE world
       into `ark_renderer_host.dll` offline in `<1 s` without launching `ShooterGame.exe`.

## Verification

- **Offline PDB verification (`arkpdb`):** `verify_ase_renderer_bridge_against_shootergame_pdb`
  opens `ShooterGame.pdb` and asserts all 102 classes, 463 fields, 8 virtual slots, and 40
  symbol RVAs resolve with `0` missing entries.
- **Offline ABI-3, `'ARKI'` interop, extractor, & snapshot tests (`ark-render` via VPS Wine):**
  `bun tools/vps.ts test dll` verifies:
  - Byte-exact `size_of`, `align_of`, and `offset_of!` parity for all `'ARKH'` ABI-3 structs
    (`LiveSceneLightingPod` 192 B, `LiveWorldSubmission` 648 B, `HostTelemetry` 208 B,
    `ArkWorldSubmissionC` 832 B) and all 5 `'ARKI'` swapchain-interop structs (`SlateCompositeHandoff` 56 B, `ArkInteropConfigC`
    48 B, `ArkPresentDecisionC` 24 B, `ArkInteropStatsC` 96 B, `AdapterLuid` 8 B), plus optional
    `ark_host_dump_parity_audit` lookup and `SceneFrameHeader::apply_scene_lighting`.
  - Keyed-mutex `0 -> 1 -> 0` state machine, 5 resize cycles across 2/3/4 backbuffers with `0`
    Win32 handle leaks, fail-closed fallback (LUID mismatch, resize failure, `DXGI_ERROR_DEVICE_REMOVED`,
    ABI/host error), concurrent lock-free `Present`/`ResizeBuffers`/`HotToggle` stress, and mock
    `'ARKI'` C-ABI coordinator round-trip.
  - Binary `'ARKW'` world snapshot write/read byte-exact round-trip, corruption/truncation rejection,
    and one-shot `SnapshotCaptureLatch` gating.
  - Default-off `0` overhead (`is_installed() == false`, no-op `on_d3d11_device_created()`).
  - ASE real-shader tests (`real_shader`, 12 tests): `'ARKV'` ABI v2 layout parity, default-off
    gating (`ARK_REAL_SHADER_CUTOVER` / `-arkrealshader`), synthetic-DXBC -> SPIR-V registration
    (graphics VS+PS and compute CS, stable content hash), ABI-mismatch and garbage/stage-mismatch
    fail-closed paths, Zero-TDR `NativeOnly(UnboundRealResource)` gate with **0** backend submits
    (plus backend `-11` mapping), imported-resource pixel-exact cutover, Slate guard, missing-E010
    fail-closed, `pass_receipts.json` emission/flush correlated with `AseFrameReceipt`, and clean
    detach with `0` Win32 handle leaks.

## Live Hidden ASE RTX 3070 Proof (Verified 2026-12-10)

Executed completely hidden on `ArkHiddenBench` (`mode=hidden-desktop`, `default_desktop_visible_windows=0`) via `compute run --need rtx3070` with `tools/bench/host-bridge-proof.txt` and `tools/bench/preserve.ts` keeping Jon's v1 signed Steam `d3d11.dll` (`FCABDFA68D0E7F8718B62B32843B9C399F45432838FAE5B4E68B79292BD5FDEB`) untouched in-place:

```powershell
$env:ARK_RUST_RENDERER="1"; $env:ARK_RENDERER_HOST_DLL="C:\Users\Jk101\Projects\asa-render\crates\ark-renderer-host\target\release\ark_renderer_host.dll"; $env:ARK_SWAPCHAIN_INTEROP_DLL="C:\Users\Jk101\Projects\asa-render\crates\ark-swapchain-interop\target\release\ark_swapchain_interop.dll"; $env:ARK_RENDERER_SNAPSHOT_OUT="C:\Users\Jk101\Projects\ark-render\target\ase_live_snapshot.arkw"; compute run --need rtx3070 -- bun tools/bench/run.ts tools/bench/host-bridge-proof.txt --renderer d3d11 --hidden --no-build --extra-args "-arkrustrenderer"
```

### Measured Live Numbers (`TheIsland`, `2026-12-10-20-39--host-bridge-proof`)

| Metric | Live Measured Value |
| --- | --- |
| Visibility / Exit / Steam Integrity | `mode=hidden-desktop` (`ArkHiddenBench`), **`0` visible windows** on `Default`, **`exit=0` (`0` crashes, `0` exceptions)**, **`0` stray `ShooterGame.exe`**, Steam v1 `d3d11.dll` SHA256 unchanged, `ark-payload/` restored intact |
| Extracted UE 4.5 Entities (`TheIsland`) | **`4,308` static meshes** (`4,127` visible), **`395` ISM batches (`1,653,385` instances)**, **`338` skeletal meshes** (`310` visible), **`36` lights**, **`254` landscape tiles** |
| `ark_renderer_host.dll` (`EngineFlavor::AseUe45 = 2`, ABI 2) | **`587` live frames submitted & rendered** (`0` submit errors, `0` render errors), negotiated `mode=0` (`StandaloneGpu`) cleanly after `mode=1` (`HOST_LIVE_INGRESS`) returned `-6` (`HOST_ERR_PRESENT_UNAVAILABLE`) |
| `ark_host_submit_world` / Vulkan GPU Time | **`0.253` ms avg** (`0.011` min / `0.684` max; steady-state `0.257–0.259` ms); **`4.14–4.31` ms** steady-state Vulkan GPU (`13.903` ms avg `render_frame` incl. readback) |
| `'ARKI'` D3D11 Interop (`ark_swapchain_interop.dll`) | **`arki_dll=true`**, D3D11 adapter **`LUID(0x00000000:0x0000c9fd)`** (`arki_luid_verify=Ok(())`), `IDXGISwapChain::Present[8]` & `ResizeBuffers[13]` hooked (`1920x1080`, **`575` coordinated presents**), D3D11 shared-handle probe on `ID3D11Texture2D*` returned `E_INVALIDARG (0x80070057)` (expected for stock UE4 non-shared swapchain backbuffer; fail-closed with `live_handles=0`) |
| `'ARKW'` World Snapshot (`target/ase_live_snapshot.arkw`) | **`600,328` bytes**, magic `'ARKW'`, version `1`, `EngineFlavor::AseUe45 = 2`, FNV-1a checksum **`0xf856fba8641f4187` verified**, exact entity counts `4308 / 395 / 338 / 36 / 254` |

### 3 Live Bugs Caught, Proven Offline, and Fixed During Proof

1. **`HOST_ERR_PRESENT_UNAVAILABLE (-6)` on ASE `HOST_LIVE_INGRESS` (`mode=1`):** The pre-built `ark_renderer_host.dll` currently gates `mode=1` live-memory ingress to ASA UE 5.8 (`EngineFlavor::AsaUe58`). Added byte-exact `SceneFrameHeader` (560 B), `SlateCompositeDesc` (56 B), and `ArkWorldSubmissionC` (832 B) ABI-2 parity + `HostSession::load_and_create_ase_negotiated` (`mode=1 -> mode=0` `EngineFlavor::AseUe45` `StandaloneGpu` fallback) with regression test `ase_live_ingress_present_unavailable_negotiates_standalone_gpu_mode`.
2. **Multiple-Inheritance `BackBuffer->Resource` Offset Crash (`0xC0000005`):** `FD3D11Viewport::BackBuffer` points to `TD3D11Texture2D<FD3D11BaseTexture2D>`, which places `FD3D11TextureBase` at secondary base `+0x70`, so `Resource` lives at `+0xA8` rather than `+0x38`. Added `TD3D11Texture2D<FD3D11BaseTexture2D>::Resource` to `arkpdb::bindings`, switched `read_d3d11_viewport_snapshot` to the PDB-generated constant with a guarded COM vtable probe, and added an offline regression assertion.
3. **Teardown `0xC0000005` After `FreeLibrary(ark_renderer_host.dll)`:** Unmapping the Rust Vulkan/Rayon `cdylib` during `Step::Quit` left parked Rayon worker threads executing unmapped `.text` pages during process exit. Pinned live `HostLibrary`/`InteropLibrary` modules for process lifetime once `create` succeeds while still calling `ark_host_destroy`/`ark_interop_destroy` cleanly (`live_handles=0`, final `exit=0`).
