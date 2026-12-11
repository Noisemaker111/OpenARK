# ASE Real Shader Bridge (`dxbc` + `vulkan` -> `host_bridge`)

This document specifies how ASE (`ark-render`) replaces heuristic `'ARKP'` material name-scoring (`AseMaterialPbrPod` parameter classification) with execution of UE 4.5's real cooked D3D11 shaders (`DXBC` -> `SPIR-V`) and D3D11 resource bindings, coupled to `host_bridge`'s synchronized `DirectD3d11BeforeSlate` D3D11-to-Vulkan handoff (Sol Audit P0 #1 & #8).

> **Single source of truth:** Do not duplicate wire offsets or PDB offsets here. Struct layouts live in `crates/ark-render/src/host_bridge/abi.rs`, PDB bindings live in `crates/arkpdb/src/bindings.rs`, and shader/binding contracts live in `crates/dxbc/src/` and `crates/ark-render/src/vulkan/mod.rs`.

## 1. Why `'ARKP'` Name Scoring Must Be Replaced

`host_bridge/extract.rs` previously harvested `UMaterialInstance` scalar/vector/texture parameters by name into `AseMaterialPbrPod` and sent them over `'ARKP'` for fixed PBR evaluation in the Vulkan host. That architecture fails on real ARK content because:

- **Shader graph semantics are lost:** custom UVs, dino `ColorizationMask` / dye regions, material layers with repeated parameter names, vertex-color blends, world-position offsets, and arbitrary HLSL custom nodes cannot be reconstructed by scoring parameter names.
- **Render state & bindings are approximated:** per-draw blend/depth/rasterizer state, sampler descriptors, and constant buffer layouts are flattened into a fixed material descriptor instead of executing the compiled UE4 permutation.
- **Silent downgrade hides contract drift:** when `ark_renderer_host.dll` lacked `'ARKP'`, `host_bridge` previously fell back silently to `submit_ase_world` while reporting parallel observer frames.

`host_bridge` now enforces explicit capability negotiation (`HostSession::require_ase_parity_capability` / `ArkpCapabilityError`) and explicit per-frame operational reporting (`AsePresentMode::{ObserverOnly, DirectD3d11BeforeSlate, FailedClosed}` + `AseFrameReceipt`), establishing the clean boundary for real shader execution.

## 2. Existing Real Shader Pipeline Already in `ark-render`

ASE already ships a verified, end-to-end cooked-DXBC-to-SPIR-V translation and Vulkan execution stack:

| Layer | Owning Files | What It Already Does |
| --- | --- | --- |
| **Cooked UE4 D3D11 Shader Parser & Converter** | `crates/dxbc/src/unreal.rs` | `parse_d3d11()` extracts UE4's `resource_table_bits`, `srv_map`, `sampler_map`, `uav_map`, `layout_hashes`, raw `DXBC` container, and `needs_globals` (`$Globals` flag). `convert()` / `convert_instanced()` produce Vulkan shader binaries + `Remap` register maps (`srv[128]`, `sampler[16]`, `uav[8]`, `uniform_buffer[16]`, `instanced_prim_d3d`). |
| **DXBC -> SPIR-V Translator** | `crates/dxbc/src/spirv/mod.rs` (+ `alu.rs`, `ctx.rs`, `io.rs`, `mem.rs`, `tex.rs`) | `translate_with()` translates SM4/SM5 DXBC into SPIR-V with exact D3D11-aligned descriptor bindings: `set = stage` (`compute = 0`), constant buffers `b# -> b`, samplers `s# -> 16 + s`, textures/SRVs `t# -> 32 + t`, UAVs `u# -> 160 + u`. Also emits `Translated::{inputs, outputs, bindings, constant_types}` and optional widened `Primitive` UB auto-instancing (`MAX_INSTANCES_PER_BATCH = 240`, `PRIMITIVE_UB_VEC4S = 17`). |
| **In-Game RHI Interception & Remap** | `crates/ark-render/src/vulkan/mod.rs` (+ `batcher.rs`, `tables.rs`; historically referred to as `vulkan.rs`) | Hooks `RHICreate{Vertex,Pixel,Geometry,Compute}Shader*`, `RHICreateUniformBuffer`, `RHICreateBoundShaderState`, and `RHISetShader{Texture,ResourceViewParameter,Sampler,UniformBuffer,Parameter}` / `RHISetUAVParameter`. Hashes every cooked DXBC container with `dxbc::hash()` (FNV-1a), translates once on creation, caches `Remap` in wait-free lookup tables, and remaps D3D11 slot bindings at draw time. |
| **Direct-Slot Vulkan 1.3 Backend** | `crates/vkrhi/src/{device,context,pipeline,resource}.rs` | Speaks D3D11's per-stage `b#`/`t#`/`s#`/`u#` binding model directly (`Context::slots`), with `VK_EXT_robustness2` (`nullDescriptor`, `robustBufferAccess2`, `robustImageAccess2`) matching D3D11's unbound-slot-reads-zero semantics and timeline-semaphore submission tracking. |

## 3. Connecting `crates/dxbc` + `vulkan/mod.rs` to `host_bridge`

Instead of extracting `UMaterialInstance` parameters by name and guessing a fixed PBR shader in the host, `host_bridge` connects to the real shader pipeline along four explicit interfaces:

```text
UE 4.5 ShooterGame.exe (D3D11)
  │
  ├─ 1. Shader Creation Hook (vulkan/mod.rs -> dxbc::unreal::parse_d3d11 + dxbc::spirv::translate_with)
  │      Captures cooked DXBC blob + FNV-1a shader_hash + Translated SPIR-V + Binding[] + Remap
  │      Unsupported DXBC opcode/permutation -> mark shader_hash unsupported (fail-closed per pass/frame)
  │
  ├─ 2. Per-Draw Binding Capture (BoundShaderState + RHI state/resource slots)
  │      Captures resolved (VS, PS, GS) shader hashes, vertex declaration, blend/depth/raster state,
  │      uniform buffers ($Globals, FPrimitiveUniformShaderParameters, material uniform expressions),
  │      and live D3D11 SRV / Sampler / UAV handles per (stage, b#/t#/s#/u#) slot
  │
  ├─ 3. Vulkan Execution (vkrhi / ark_renderer_host)
  │      Compiles/caches VkPipeline from translated SPIR-V + captured state, binds exact translated
  │      b#/t#/s#/u# descriptors, and renders the 3D scene into SharedVulkanSceneSurface
  │      (D3D11_RESOURCE_MISC_SHARED_NTHANDLE | D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX)
  │
  └─ 4. Synchronized 3D-Before-Slate Handoff (host_bridge/mod.rs + d3d11_interop.rs)
         FRendererModule::BeginRenderingViewFamily -> skips native UE4 3D ONLY when cutover armed & ready
         FSlateRHIRenderer::DrawWindows            -> IDXGISwapChain::GetBuffer(0, IID_ID3D11Texture2D)
                                                   -> IDXGIKeyedMutex::AcquireSync(0)
                                                   -> ID3D11DeviceContext::CopyResource(real_bb, shared_vk)
                                                   -> IDXGIKeyedMutex::ReleaseSync(1)
                                                   -> native UE4 Slate draws HUD/hotbar/menus on top
         IDXGISwapChain::Present                   -> verifies real backbuffer identity & emits AseFrameReceipt
```

### 3.1 Shader Permutation & Binding Ingress Contract

1. **Zero name scoring:** A draw packet identifies its shader permutation strictly by `dxbc::hash(dxbc_blob)` for each active stage (`VS`, `PS`, optional `GS`) plus the `dxbc::spirv::Translated` reflection (`bindings`, `inputs`, `outputs`, `instanced_primitive_slot`). Material parameter names (`BaseColor`, `Roughness`, `ColorizationMask`, etc.) are never inspected or scored.
2. **Exact D3D11 slot binding:** Each stage carries its active `(b#, t#, s#, u#)` bindings from UE4's `RHISetShaderUniformBuffer`, `RHISetShaderParameter` (`$Globals`), `RHISetShaderTexture` / `RHISetShaderResourceViewParameter`, `RHISetShaderSampler`, and `RHISetUAVParameter` calls—matching `crates/vkrhi/src/context.rs` and `crates/dxbc/src/spirv/mod.rs` (`BINDING_SAMPLER = 16`, `BINDING_TEXTURE = 32`, `BINDING_UAV = 160`) 1-to-1.
3. **Explicit capability & permutation fail-closed:**
   - If the host DLL does not advertise real SPIR-V shader-bridge execution (or `'ARKP'` during transition), `host_bridge` surfaces `ArkpCapabilityError` loudly and latches `AsePresentMode::FailedClosed` when cutover is armed—never silently downgrading.
   - If any draw in a frame binds an untranslatable DXBC permutation or an unimported D3D11 resource, that frame falls back cleanly to stock UE4 (`native_ue4_3d_skipped = false`, `AsePresentMode::FailedClosed` or `ObserverOnly`) rather than substituting a guessed PBR shader.

### 3.2 Synchronized Output Boundary (`DirectD3d11BeforeSlate`)

The shader execution path reuses the exact D3D11 boundary now implemented in `host_bridge/d3d11_interop.rs` and `host_bridge/mod.rs`:

- **Opt-in gating:** Default OFF (`0` overhead). Requires both `-arkrustrenderer` / `ARK_RUST_RENDERER=1` and `ARK_RUST_RENDERER_CUTOVER=1` (or `-arkrustrenderercutover`). Without cutover armed, every frame explicitly reports `AsePresentMode::ObserverOnly` in telemetry, `AseFrameReceipt`, and `.arkw` v4 snapshots.
- **Real backbuffer identity:** `query_real_swapchain_backbuffer()` calls `IDXGISwapChain::GetBuffer(0, IID_ID3D11Texture2D)` and `ID3D11Texture2D::GetDesc()` on every handoff/present (zero synthetic backbuffer index counters), tracking actual `resource_ptr`, monotonic `generation`, `resize_epoch`, dimensions, and `DXGI_FORMAT` via `BackbufferIdentityTracker` with RAII COM `Release()`.
- **Keyed-mutex copy before Slate:** `hook_slate_draw_windows` (`FSlateRHIRenderer::DrawWindows`) copies the completed Vulkan 3D scene from `SharedVulkanSceneSurface` onto the real backbuffer via `IDXGIKeyedMutex::AcquireSync(0)` -> `ID3D11DeviceContext::CopyResource` -> `IDXGIKeyedMutex::ReleaseSync(1)` before unmodified native UE4 Slate renders HUD, hotbar, inventory, and menus on top.
- **Fail-closed teardown with zero leaks:** Any `ResizeBuffers`, `DXGI_ERROR_DEVICE_REMOVED`/`RESET`, keyed-mutex timeout, backbuffer mismatch, or capability error drops `SharedVulkanSceneSurface` (closing the Win32 NT handle and releasing COM interfaces -> `live_win32_handle_count() == 0` delta) and transitions immediately to `AsePresentMode::FailedClosed`.

## 4. Verification & Proof Gates

Every stage of the real shader bridge is verified at the smallest real scope:

1. **Shader translation parity:** `difftest` (same GPU, D3D11 vs Vulkan `vkrhi` output value-by-value), `vkcheck`, and `ueconvert` over cooked `DXBC` blobs from `ShooterGame`.
2. **Unreal shader format parity:** `enginecheck` proving UE4's own `FVulkanShaderHeader` reader accepts converted shaders.
3. **Host bridge & interop contract tests:** `bun tools/vps.ts test dll` (`ark-render` unit tests covering `AsePresentMode`, `AseFrameReceipt`, `query_real_swapchain_backbuffer` COM vtable dispatch + zero-leak `Release()`, non-silent `ArkpCapabilityError`, keyed-mutex `AcquireSync -> CopyResource -> ReleaseSync` ordering, and fail-closed rollback on resize/device-loss/timeout/mismatch) and `bun tools/check.ts`.
4. **Live cutover proof:** A verified `AseFrameReceipt` (`is_verified_cutover() == true`) plus same-frame differential against stock UE4 D3D11 output before any pass is promoted from `ObserverOnly` to `DirectD3d11BeforeSlate`.
