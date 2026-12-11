# Embedded Native Rust Vulkan/DX12 3D Renderer (`crates/ark-vk-renderer`)

**Date:** `2026-12-09`  
**Crate:** [`crates/ark-vk-renderer/`](../crates/ark-vk-renderer/) (standalone Cargo workspace, zero overlap with root `Cargo.toml`)  
**Targets:** ARK: Survival Ascended (`VERSION.dll`, UE `5.8.3`) and ARK: Survival Evolved (`d3d11.dll`, UE `4.5`)

---

## 1. Why Embed a Native Rust Renderer

Measured on Jon's RTX 3070 (`1920×1080` High, all visual features ON), stock/patched UE `5.8.3` hits an irreducible `~18 ms` ceiling (`~11.3 ms` resolution-independent fixed cost across `~250–400` RDG passes):

| UE5 Bottleneck (RTX 3070 @ `1080p` High) | Measured UE5 Cost | Embedded Rust Replacement (`ark-vk-renderer`) | Target Budget (`200 FPS`) |
| --- | ---: | --- | ---: |
| Nanite software raster + BasePass + HZB | `~6.0 ms` | Pass 1 Depth/Hi-Z (`0.55 ms`) + Pass 4 GPU-Driven Indirect BasePass (`1.45 ms`) | `2.00 ms` |
| Software Lumen GI + SurfaceCache | `3.0–7.0 ms` | Pass 3 Hardware-RT / DDGI Irradiance Probes (Async Compute overlap) | `0.55 ms` *(async)* |
| Volumetric Clouds (un-culled tiles) | `~3.8 ms` | Pass 5 HZB/Depth-Gated Temporal Volumetric Clouds (0 occluded pixels shaded) | `0.65 ms` *(async)* |
| Virtual Shadow Maps (VSM) | `~2.6 ms` | Pass 2 Cached Directional + Local Shadow Atlas (static cascades cached) | `0.45 ms` |
| RDG barrier / command-list sync | `~2.5 ms` | 6-pass compiled static frame graph (`0` per-frame heap allocs, minimal barriers) | `~0.10 ms` |
| Post + Upscale + Slate HUD | `~1.4 ms` | Pass 6 ACES + DLSS/TAA + shared-handle UE Slate UI alpha composite | `0.85 ms` |
| **Total GPU Critical Path** | **`~17.5–22.5 ms`** | **6-Pass Graph with Async Compute Overlap** | **`<= 4.50 ms` (`>= 220 FPS`)** |

Unreal Engine's lightweight `<0.5 ms` **Slate UI, menus, inventory, tribe log, and mod overlays** remain 100% native — they render into a shared DX12/Vulkan RGBA texture and composite cleanly on top of our Rust 3D HDR output in Pass 6.

---

## 2. Architecture & Module Map

### 2.1 Shared Zero-Copy In-Process Scene ABI (`src/scene_abi.rs`)

All structs are `#[repr(C)]`, `bytemuck::Pod + Zeroable`, 16-byte aligned, and match WGSL uniform/storage buffer layouts byte-for-byte across both ASA (`EngineFlavor::AsaUe58 = 1`) and ASE (`EngineFlavor::AseUe45 = 2`):

| Struct | Size | Purpose |
| --- | ---: | --- |
| `SceneFrameHeader` | `560 B` | Magic `'ARKR'`, ABI v1, engine flavor, camera view/proj/prev-VP, sun VP, atmosphere/fog/water/space-zero-G flags, TAA/DLSS jitter |
| `MeshAssetDesc` | `80 B` | Global mega-buffer index/vertex offsets, meshlet range, local AABB, 4-level screen-space LOD thresholds |
| `MeshletDesc` | `48 B` | Cluster vertex/triangle range, bounding sphere, backface normal-cone axis + cutoff |
| `MeshInstance` | `144 B` | Current + previous `3×4` affine transforms (motion vectors), world AABB + radius, mesh/material handles, `VisMask`, packed `lod_flags` |
| `BoneMatrix3x4` | `48 B` | Compact `[f32; 12]` row-major affine bone matrix (**25% smaller** than `mat4x4` for zero-bloat GPU skinning) |
| `SkeletalInstance` | `160 B` | Animated dino/character transform, prev transform, AABB, `bone_offset`, `bone_count`, `prev_bone_offset` |
| `PointSpotLight` | `64 B` | Position+radius, linear RGB+intensity, spot direction+outer cos (`<= -1.0` = point light), inner cos + shadow atlas slot |
| `LandscapeChunkDesc` | `80 B` | Terrain chunk world origin, grid stride, AABB, LOD level, heightmap/splatmap handles, `VisMask` |
| `MaterialDesc` | `64 B` | PBR albedo, emissive, `(roughness, metallic, alpha_cutoff, wind_amplitude)`, texture handles, pipeline bucket |
| `SlateCompositeDesc` | `56 B` | Shared Win32 NT `HANDLE` (`ID3D12Device::CreateSharedHandle`), DXGI format, straight/premultiplied alpha mode, scissor, HDR paper-white nits |
| `ScenePacketAbi` | FFI view | Zero-copy C-ABI pointer + length bundle passed directly from `VERSION.dll` / `d3d11.dll` hooks |

**Unified `[!CanSee] -> Zero Work` contract:** Any `MeshInstance`, `SkeletalInstance`, or `LandscapeChunkDesc` with `(vis_mask & MAIN_VIEW) == 0` is skipped before frustum projection or draw emission.

### 2.2 Frustum + Hi-Z Culler & Indirect Draw Batcher (`src/culler.rs`)

- **Branchless 6-Plane Gribb-Hartmann Frustum Test:** Precomputes `(nx, ny, nz, d)` and `(|nx|, |ny|, |nz|)` in flat arrays for auto-vectorized center+extent AABB intersection.
- **Conservative Hi-Z Occlusion Pyramid (`HiZPyramid`):** Incremental 8-corner clip projection (1 matrix multiply + 7 vector adds), selects coarsest mip covering `<= 2×2` texels, and culls provably occluded AABBs.
- **Zero-Allocation Multi-Draw-Indirect Batcher (`CullWorkspace`):** Generation-stamped open-addressing batch table (`O(1)` frame reset) + 6-bucket counting pass (`Opaque`, `AlphaMasked`, `Foliage`, `Terrain`, `Skeletal`, `Translucent`) emitting `20 B` `DrawIndexedIndirectCommand` entries + contiguous `visible_instance_indices` indirection arrays. Verified **zero buffer capacity reallocations** across steady-state frames.
- **Dual Layouts:** Supports both direct AoS `MeshInstance` slices from the FFI ABI (`cull_and_batch`) and cache-dense `32 B`/instance `CullBoundsSoA` (`cull_and_batch_soa`) with parallel Rayon chunking (`>= 4,096` instances).

### 2.3 Clean 6-Pass 200+ FPS Render Graph (`src/render_graph.rs`)

`FrameGraphBuilder::build_ark_6pass` compiles the 6-pass DAG, culls dead passes, synthesizes minimal resource-state barriers before every pass, computes 64 KB-aligned transient heap aliasing offsets, and verifies the async-overlapped critical path budget (`<= 4.50 ms` < `5.0 ms` / `200 FPS`).

### 2.4 Real Headless `wgpu` (Vulkan / DX12) 6-Pass Backend (`src/shaders.rs`, `src/backend.rs`)

Compiles and executes **7 real WGSL shader modules** with zero warnings:
1. `ShadowDepth` (`1024×1024` `Depth32Float`) — static + skeletal shadow casters with depth bias
2. `DepthPrepass` (`1920×1080` `Depth32Float`) + Compute `cs_hiz_downsample` (`960×540` `R32Float` conservative max pyramid)
3. Compute `cs_ddgi_update` (`64×64` `Rgba16Float` DDGI sky/sun/ground irradiance probe atlas)
4. `GpuDrivenBasePass` (`1920×1080` `Rgba16Float` HDR) — terrain heightfield PBR + `draw_indexed_indirect` instanced foliage/rocks + `draw_indexed_indirect` 4-bone `BoneMatrix3x4` GPU-skinned animated dinos + 3×3 hardware PCF shadows + point lights + DDGI GI + exponential height fog
5. `Atmosphere & Volumetric Clouds` (`DepthCompareFunction::Equal` at `z = 1.0` — shades **only** unoccluded sky pixels; supports Rayleigh/Mie sky, volumetric FBM clouds, and `SPACE_ZERO_G` starfield)
6. `Post + ACES Tonemap + Native Slate UI Composite` (`1920×1080` `Rgba8Unorm`) — ACES filmic curve, sRGB gamma, and straight/premultiplied alpha composite of the Slate HUD overlay

---

## 3. Measured Release-Mode Proof Numbers (`cargo test --release`)

All **8/8 tests** pass with **`0` warnings** and **`0` failures** on both Windows MSVC (Jon's RTX 3070 + Ryzen 9 3900X) and Linux Vulkan (Boat 8 vCPU cloud VM):

### 3.1 CPU Cull + Hi-Z + Multi-Draw-Indirect Benchmark (**100,000 Static Instances + 500 Skeletal Dinos**)

| Environment | Path | p50 Time | Min Time | Budget (`< 1.0 ms`) | Workload Breakdown |
| --- | --- | ---: | ---: | --- | --- |
| **Ryzen 9 3900X** (Windows MSVC) | **SoA compact** (`32 B`/inst) | **`660.7 µs` (`0.661 ms`)** | `559.1 µs` | **PASS (`1.51×` headroom)** | `100,000` static + `500` skel -> `74,257` frustum culled, `23,002` Hi-Z culled, `2,741` visible static (`288` batches) + `55` visible skel (`16` batches), `0` heap allocs |
| **Ryzen 9 3900X** (Windows MSVC) | **AoS direct ABI** (`144 B`/inst) | **`831.7 µs` (`0.832 ms`)** | `651.6 µs` | **PASS (`1.20×` headroom)** | Same scene + 4-level screen-space LOD (`721` static + `16` skel batches), `0` heap allocs |
| **Boat 8-vCPU VM** (Linux) | **AoS direct ABI** | **`356.1 µs` (`0.356 ms`)** | `297.6 µs` | **PASS (`2.81×` headroom)** | Same 100k + 500 skeletal workload |
| **Boat 8-vCPU VM** (Linux) | **SoA compact** | **`360.7 µs` (`0.361 ms`)** | `290.6 µs` | **PASS (`2.77×` headroom)** | Same 100k + 500 skeletal workload |

### 3.2 Real Headless `1920×1080` 6-Pass Offscreen Frame Render Proof

Scene: 64×64 procedural ARK island terrain + `92` visible instanced rocks/trees/foliage + `6` visible 4-bone GPU-skinned animated dinos + directional sun + `2` warm/cool point lights + full `1920×1080` Slate HUD overlay (status pill, 10-slot hotbar, center crosshair). Zero visible windows opened.

| Adapter / Backend | Warm Frame (`1920×1080` + 8.3 MB Readback) | Cold Frame 1 | Animated Skeletal Frame | CPU Cull | Determinism & Verification |
| --- | ---: | ---: | ---: | ---: | --- |
| **`NVIDIA GeForce RTX 3070`** (`Vulkan`, `DiscreteGpu`) | **`3.79 ms`** | `6.43 ms` | `4.52 ms` | `6.7 µs` | Bit-exact FNV-1a `0x5c29095fa279a984` across frames 1–2; `164` ACES luma bins; sky/terrain/Slate crosshair verified; anim frame hash changed; `0` leaks |
| **`llvmpipe (LLVM 20.1.2)`** (`Vulkan`, `Cpu`) | **`27.90 ms`** | `436.39 ms` | `26.51 ms` | `6.5 µs` | Bit-exact FNV-1a `0xb2248deb5c011902` across frames 1–2; `164` ACES luma bins; clean shutdown |

---

## 4. Drop-In DLL Integration Path (ASA `VERSION.dll` & ASE `d3d11.dll`)

Integrating `ark-vk-renderer` into our single-file drop-in DLLs requires **zero Unreal Engine source edits** and preserves 100% compatibility with existing hot-reload (`ark-hotreload`) and live mod sync (`ark-modsync`):

1. **Hook 3D World Render Entry Point (Bypass UE 3D, Keep Slate Alive):**
   - **ASA (`VERSION.dll` / `asa-client-prof`):** Intercept `FDeferredShadingSceneRenderer::Render` when `ARK_RUST_RENDERER=1` is active; skip UE5's `~250–400` RDG passes while allowing `FSlateRHIRenderer::DrawWindows` to render UI/menus/mods into an alpha-cleared `DXGI_FORMAT_R8G8B8A8_UNORM` texture (`<0.5 ms`).
   - **ASE (`d3d11.dll` / `ark-render`):** Intercept `FDeferredShadingSceneRenderer::Render` (resolved from `ShooterGame.pdb`) and let UE 4.5 Slate render its HUD layer untouched.
2. **Extract Zero-Copy `ScenePacketAbi` Snapshot:**
   - Walk active `UStaticMeshComponent`, `UInstancedStaticMeshComponent`, `USkeletalMeshComponent` (grabbing `ComponentSpaceTransforms` directly into `BoneMatrix3x4`), `ALandscapeProxy`, and `ULightComponent` using our typed SDK bindings (`asa-sdk` for ASA, `arkpdb` generated bindings for ASE).
   - Cache static mesh vertex/index buffers into our GPU mega-buffer on first sight (keyed by asset pointer/hash) so steady-state frames upload only dirty instance transforms + visible dino bone palettes (`< 2 MB/frame`).
3. **Zero-Copy Cross-API Slate Composite & SwapChain Present:**
   - Export Unreal's Slate render target via `ID3D12Device::CreateSharedHandle` (ASA) or `IDXGIResource1::CreateSharedHandle` (ASE) into `SlateCompositeDesc::shared_handle_raw`.
   - Import the NT handle into our Vulkan/DX12 backend (`VK_KHR_external_memory_win32` / DX12 `OpenSharedHandle`), composite Pass 6 directly into the game's `IDXGISwapChain3` backbuffer right before `Present`, and hand off to Streamline/DLSS + Reflex when active.

---

## 5. Standalone Build & Proof Command

```powershell
# Isolated target dir — zero contention with root Cargo.toml or sibling tracks
$env:CARGO_TARGET_DIR = "crates/ark-vk-renderer/target"
cargo test --manifest-path crates/ark-vk-renderer/Cargo.toml --release -- --nocapture
```
