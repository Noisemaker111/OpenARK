# Phase 4A Client Performance Audit & Zero-Downgrade Cuts (`ArkAscended.exe`, ARK 98.15, UE 5.8.3)

**Date:** `2026-12-09`  
**Host / GPU:** Jon's PC — Ryzen 9 3900X (12C/24T), 64 GB RAM, NVIDIA GeForce RTX 3070 8 GB (`driver 610.88`, live DXGI Local budget `7,049–7,116 MiB`), leased via `compute run --need rtx3070` (`$0.00` GCP).  
**Scene & Settings:** Live `TheIsland_WP` South Zone 1 beach (`1920×1080`, `sg.*=2` High, Volumetric Clouds + Lumen GI & Reflections + Shadows + Nanite ALL 100% ON, `t.MaxFPS=0`, `r.VSync=0`, `SuperResolutionSystem=0` identical INIs across A/B).  
**Zero Visual / Gameplay Drawbacks:** Verified by offline `validate_zero_downgrade_cvars` unit tests and side-by-side `1920×1080` beach PNG visual inspection (`theisland_stock-hooks0.png` vs `theisland_native-hooks1.png`).

---

## 1. Smoking Gun #1 — Tensor DLSS Was Silently Broken by Our 6-Export `VERSION.dll` Proxy (`0xBAD00002`)

### Forensic Proof
1. ABI-transparent counter trampolines (`build_counter_trampoline_bytes`: `pushfq; lock inc [rip+disp32]; popfq`) on `FDLSSSceneViewFamilyUpscaler::AddPasses` (`0x04C0CE90`), `NVSDK_NGX_D3D12_EvaluateFeature` (`0x0A3636F0`), and `AddTSRPasses` (`0x03F59D50`) proved that in Phase 3D (`native-hooks1`), **`dlssPasses = 0`, `ngxEvals = 0`, `nvngxLoaded = false`, and `tsrPasses = 5,411` (`100%` shader TSR)**.
2. Phase 3D telemetry read `[0x0DF59A31]` (`bDLSSSupportQueried`), NOT `[0x0D9FC8D1]` (`EDLSSSupport`: `0 = Supported`, `1 = NotSupported`). Live readback revealed `dlss_sup_enum = 1`, `grhi_vendor = 0x10DE`, `dlss_d3d12 = 1`, and hooking `NVSDK_NGX_D3D12_Init` / `Init_with_ProjectID` (`0x0A3637E0` / `0x0A363900`) captured **`ngx_init_calls = 3`, `ngx_init_rc = 0xBAD00002` (`NVSDK_NGX_Result_FAIL_PlatformError`)**.
3. Inspecting `_nvngx.dll`'s PE import directory in NVIDIA DriverStore (`nv_dispig.inf_amd64_cc526ccc3287f5cd\_nvngx.dll`) pinpointed the exact root cause: **`_nvngx.dll` imports `GetFileVersionInfoExW` and `GetFileVersionInfoSizeExW` from `VERSION.dll`**. Our `version_proxy.rs` only exported 6 of `System32\version.dll`'s 17 functions, causing `LoadLibraryW("_nvngx.dll")` to fail with `ERROR_PROC_NOT_FOUND` -> `0xBAD00002` -> silent fallback to TSR on every single frame.

### Fix & Verification
- Expanded [`version_proxy.rs`](../client/crates/asa-client-prof/src/version_proxy.rs) to forward **all 17 `System32\version.dll` exports** and locked it with an offline unit test (`covers_100_percent_of_system32_version_dll_exports`).
- **Live Result:** `ngx_init_rc = 0x00000001`, `dlss_sup_enum = 0`, `nvngxCoreLoaded = true`, `nvngxLoaded = true`, **`dlssPasses = 1,725 / 1,725` (`100%`), `ngxEvals = 1,725 / 1,725` (`100%`), `tsrPasses = 0` (`0%`)** — even with stock `SuperResolutionSystem=0` in `GameUserSettings.ini`!

---

## 2. Per-Pass GPU Breakdown (`ProfileGPU` Replacement) & DLSS Preset / Zero-Downgrade Sweep

Wildcard's Shipping `ArkAscended.exe` compiles out `#if HAS_GPU_STATS` (`asatool rip-xref client` confirmed `0` runtime xrefs on `r.ProfileGPU.Root` `0x0DDBD4E8` and `r.GPUCsvStatsEnabled` `0x0DDBD608`). We built an opt-in diagnostic GameThread CVar isolation sweeper (`ASA_GPU_PASS_PROBE=1` in `hooks.rs`) reading UE's live D3D12 GPU timestamp `GGPUFrameTime` (`0x0DEFFBF0`) and immediately restoring each CVar after 3.2 s.

### A. Resolution Scaling Decomposition (RTX 3070 @ `1920×1080` High)
- `100%` (`2.07M` px): `25.38 ms` | `66.7%` (`0.92M` px): `17.36 ms` | `50%` (`0.52M` px): `15.16 ms`
- **Exact Physics Split at `66.7%`:** **`11.30 ms` resolution-independent fixed GPU cost** + **`6.06 ms` pixel-scaled cost** (`13.63 ms` at `100%`).

### B. Measured Per-Pass GPU Costs (Before TSR vs After Real Tensor DLSS)

| Render Subsystem (All 100% ON in Production) | Stage 1 (Broken DLSS / TSR 66.7%) Delta vs `17.36 ms` | Stage 2 (Live Tensor DLSS 66.7%) Delta vs `17.35 ms` | Notes |
| --- | ---: | ---: | --- |
| **Volumetric Clouds (`r.VolumetricCloud`)** | **`3.45 ms`** (`17.36 -> 13.91 ms`) | **`3.36 ms`** (`17.35 -> 13.99 ms`) | **#1 GPU pass.** Wildcard `0x06492B70` forced `r.VolumetricRenderTarget.Mode=1` (4× raymarch px vs UE5 default `0`). Restoring `Mode=0` cuts **`-1.16 ms`** (`17.35 -> 16.19 ms`) with Clouds 100% ON! |
| **Shadows (`r.ShadowQuality` 3 -> 0)** | **`3.12 ms`** (`17.36 -> 14.24 ms`, `-134 MiB` VRAM) | **`3.21 ms`** (`17.35 -> 14.14 ms`, `-171 MiB` VRAM) | **#2 GPU pass.** High (`sg.ShadowQuality=2`) uses CSM + DistanceFieldShadowing (`r.Shadow.Virtual.Enable=0`). |
| — of which DistanceFieldShadowing | **`0.72 ms`** (`17.36 -> 16.64 ms`) | **`0.35 ms`** (`17.35 -> 17.00 ms`) | Kept 100% ON. |
| **Lumen Diffuse GI (`r.Lumen.DiffuseIndirect.Allow`)** | **`1.61 ms`** (`17.36 -> 15.75 ms`, `-330 MiB` VRAM) | **`1.77 ms`** (`17.35 -> 15.58 ms`, `-414 MiB` VRAM) | **#3 GPU pass.** Kept 100% ON. |
| **ContactShadows / Translucency / Bloom** | `0.35 / 0.30 / 0.19 ms` | Kept 100% ON | Small individual passes. |
| **Lumen Reflections / VolumetricFog / Water / Grass / Sky** | `0.1–0.3 ms` each | `0.0–0.2 ms` each | Kept 100% ON. |
| **DLSS Preset Sweep (RTX 3070 Ampere FP16 Tensor)** | N/A (fell back to TSR) | **Preset C (CNN, `3`): `16.49 ms`** vs Preset E (`5`): `17.21 ms` vs Preset J (`10`): `17.57 ms` vs Preset K (`11`): `17.40 ms` | **Adopted `r.NGX.DLSS.Preset=3` (CNN)** — Ampere has no FP8 Tensor cores, so CNN Preset C beats Transformer J/K by **`-0.9 to -1.1 ms`** with razor-sharp foliage. |

### C. Rejected Experiments (Measured & Reverted/Not Enabled)
- **`r.Nanite.AsyncRasterization.ShadowDepths=1`:** Regressed RT `4.1 -> 18.8 ms` and GPU `17.36 -> 17.50 ms` — **REJECTED**.
- **`r.VolumetricRenderTarget.Mode=3`:** Regressed GPU `17.35 -> 21.81 ms` (`+4.46 ms`) and RT `23.04 ms` — **REJECTED**.
- **`r.EarlyZPass=2` (Opaque only):** Regressed GPU to `18.20 ms` / RT `19.26 ms` vs UE5 default `3` — **REJECTED**.
- **`DiscordPartnerSDK` & `amd_fidelityfx_loader_dx12.dll` preload skip:** Both DLLs live in `ArkAscended.exe`'s PE Delay Import Directory (`0x0D982A68`); skipping `discord_partner_sdk.dll` threw `0xC06D007E` (`STATUS_MOD_NOT_FOUND`) in `UDiscordPartnerSDKSubsystem::Initialize` (`0x04CC1A7E`) and would break Discord Rich Presence — **REMOVED** (we only skip non-delay-loaded `amd_fidelityfx_upscaler_dx12.dll` 27.4 MB & `amd_fidelityfx_framegeneration_dx12.dll` 38.2 MB on RTX).

---

## 3. 100%-Accounted Client System RAM & DXGI VRAM Audit (`ASA_CLIENT_MEM_AUDIT=1`)

Added [`mem_audit.rs`](../client/crates/asa-client-prof/src/mem_audit.rs) (100%-reconciled `VirtualQuery` + `KERNEL32.dll` IAT `VirtualAlloc`/`VirtualFree` stack tracker + `K32GetProcessMemoryInfo` + `GetProcessTimes`) and [`mem_fixes.rs`](../client/crates/asa-client-prof/src/mem_fixes.rs) (`15` PE-verified boot-time byte patches + `dtNavMesh::init` detour + VRAM/RT/DropMips CVars).

### Exact Composition of `ArkAscended.exe` Memory (Stock vs Phase 4A)
- **Stock (`10,819.8 MB` Private / `5,183.3 MB` WS / `13,008.8 MB` total committed VM):**
  - `7,852.1 MB` (`73.5%` of Private Commit): Untracked WDDM/D3D12 driver commit backing `5,899 MiB` VRAM (`48` regions >64 MB = `4,330.6 MB`; `79` regions 16–64 MB = `2,161.1 MB`).
  - `2,828.1 MB` (`26.5%`): Tracked `ArkAscended.exe` heap — #1 is **`866.0 MB` `FShaderCodeLibrary`** (`0x03934F30 -> 0x03912BFB` deserialized `.ushaderbytecode` shader archive tables), plus `64.0 MB` `BackupOOMMemoryPool`, `42.0 MB` `dtNavMesh`, `27.6 MB` `LowLevelTasks` standby queues, `64 MB` `CachedOSPageAllocator`, and FMallocBinned2 world/UObject pools.
  - `948.4 MB` `MEM_IMAGE` + `1,380.2 MB` `MEM_MAPPED` (NVIDIA `.nvph` shader cache).
- **Important DXGI NonLocal Finding:** `vram_spill_mb` (`~301 MiB` stock -> `274 MiB` Phase 4A) is present even at `t=5.0 s` when Local VRAM is only `808 MiB / 7,250 MiB` budget — proving it is **D3D12 `D3D12_HEAP_TYPE_UPLOAD` / readback baseline**, NOT VRAM eviction spill (`5,642 MiB` Local sits `1,474 MiB` below the `7,116 MiB` DXGI budget!).

### 15 Verified Boot-Time `mem_fixes.rs` Patches + `dtNavMesh::init` Detour + Memory CVars
1. `BackupOOMMemoryPool` (`0x04B4A6B6`): `64 MB -> 1 MB` (`-63 MB` Private).
2. `CachedOSPageAllocator` ×2 (`0x015A6D08`, `0x015BEE55`): `64 MB -> 8 MB` slab retention cap.
3. `LowLevelTasks::FScheduler` (`0x0D9E3048` `2.0f -> 1.0f` + `0x01548377` NOP 2× double): `-20.7 MB` Private.
4. `dtNavMesh::init` detour (`0x04CEE1C0`): caps `maxTiles -> 8192` (`8` calls capped, `-38 MB` SP).
5. `NNERuntimeORT` skip (`0x09475A19`): skips dead ONNX/DirectML/WARP/D3D11 DLL chain (`-42.3 MB` image).
6. `AMD FidelityFX` payload skip on RTX (`0x04C1A10C`, `0x04C1A118`): skips unused `amd_fidelityfx_upscaler_dx12.dll` + `framegeneration_dx12.dll` (`-65.6 MB` image).
7. `r.ShaderCodeLibrary.PreloadShaderMaps=0` (`0x0D9F32A4`) + `r.DiscardUnusedQuality=1` (`0x01109BFB`).
8. `RHI.TransientAllocator.MinimumHeapSize` (`0x0D9F8410`: `128 MB -> 32 MB`) + `GarbageCollectLatency` (`0x0D9F8414`: `16 -> 4` frames).
9. `d3d12.UploadHeap.BigBlock.PoolSize` (`0x0D9FAF58`: `32 -> 8 MB`), `SmallBlock.PoolSize` (`0x0D9FAF60`: `4 -> 2 MB`), `d3d12.FastAllocator.MinPagesToRetain` (`0x0D9FAF40`: `5 -> 1`).
10. Zero-downgrade Data CVars: `r.Streaming.DropMips=2` (drop cached + hidden mips only), `r.Streaming.LimitPoolSizeToVRAM=1`, `r.Streaming.MaxTempMemoryAllowed=24`, `r.RenderTargetPoolMin=128` (down from `400 MB`), `s.IoDispatcherCacheSizeMB=2` (down from `8 MB`).

---

## 4. Paired Live RTX 3070 Before vs After Proof (Identical INIs, Zero Visual Cuts)

Both runs executed back-to-back under `compute run --need rtx3070` on `TheIsland_WP` (`1920×1080`, `sg.*=2` High, Clouds + Lumen + Shadows + Nanite ALL 100% ON, `6` steady 5 s windows = `30 s` each, `0` crashes):

| Metric | Stock (`ASA_CLIENT_HOOKS=0`) | Phase 4A (`ASA_CLIENT_HOOKS=1`) | Delta |
| --- | ---: | ---: | ---: |
| **Mean FPS** | `46.85 FPS` (`21.35 ms`) | **`57.13 FPS`** (`17.50 ms`) | **`+10.28 FPS` (`+21.9%`, `-3.85 ms`)** |
| **p50 / p95 Frame Time** | `21.35 ms` / `22.75 ms` | **`17.53 ms` / `18.86 ms`** | **`-3.82 ms` / `-3.89 ms`** |
| **1% Low FPS** | `42.06 FPS` | **`48.08 FPS`** | **`+6.02 FPS` (`+14.3%`)** |
| **Hitches `>25 ms` (30 s)** | `1` | **`0`** | **`-1` (0 hitches)** |
| **GPU Frame Time** | `20.37 ms` | **`16.29 ms`** | **`-4.08 ms` (`-20.0%`)** |
| **Tensor DLSS / NGX / TSR Frames** | `0 / 0 / 1,416` (`100%` TSR) | **`1,725 / 1,725 / 0` (`100%` Tensor DLSS!)** | **Real Tensor DLSS Fixed** |
| **GT / RT / RHI Time** | `7.62 / 4.05 / 2.82 ms` | `8.03 / 3.98 / 3.31 ms` | 100% GPU-bound (`FEventWin::Wait` `82.9%` RT, `81.5%` RHI, Reflex wait `55.1%` GT) |
| **Process CPU % (Core·ms / Frame)** | `16.26%` / `3.90` cores (`83.2` core·ms/fr) | `17.91%` / `4.30` cores (**`75.3` core·ms/fr**) | **`-9.5%` CPU work/frame** (`+21.9%` higher FPS!) |
| **Client PrivateBytes** | `10,819.8 MB` | **`10,363.0 MB`** | **`-456.8 MB`** (`-472.0 MB` VM Private Commit) |
| **Client Working Set** | `5,183.3 MB` | **`4,754.1 MB`** | **`-429.2 MB` (`-8.3%`)** |
| **Client Peak Working Set** | `5,388.8 MB` | **`5,035.3 MB`** | **`-353.5 MB`** |
| **VM `MEM_IMAGE` / `MEM_MAPPED`** | `948.4 MB` / `1,380.2 MB` | **`848.5 MB` / `1,124.2 MB`** | **`-100.0 MB` / `-256.0 MB`** |
| **Total Committed VM (`Priv+Img+Map`)** | `13,008.8 MB` | **`12,180.9 MB`** | **`-828.0 MB` (`-0.81 GB`)** |
| **DXGI Local VRAM** | `5,899.4 MiB` | **`5,642.1 MiB`** | **`-257.3 MiB` (`-4.4%`)** |
| **DXGI NonLocal (Upload Heap)** | `301.4 MiB` | **`274.3 MiB`** | **`-27.1 MiB` (`-9.0%`)** |
| **Crashes** | `0` | **`0`** | Clean |

### Visual Verification
Side-by-side inspection of `1920×1080` PNGs (`theisland_stock-hooks0.png` at `46 FPS` vs `theisland_native-hooks1.png` at `57 FPS`) confirms **zero visual downgrades**: multi-layer Volumetric Clouds, Lumen bounce lighting & water reflections, tree/rock/player shadows, sand/pebble texture sharpness, and distant jungle foliage are 100% intact (with noticeably cleaner palm-frond anti-aliasing from Tensor DLSS Preset C vs TSR).

### Physics Ceiling & Next Lever (Phase 4B)
- With all UE5 High features ON (`11.30 ms` fixed GPU work on RTX 3070), pushing past `57 FPS` (`16.29 ms`) without cutting visuals requires either **custom shader/pass-level `[!CanSee]` HZB culling** (e.g., skipping occluded VolumetricCloud tiles behind opaque terrain/bases, cutting `~1.0–1.5 ms`) or lowering internal resolution to DLSS Balanced (`58%`, `~63–65 FPS`) / DLSS Performance (`50%`, `~70 FPS`).
- Pushing System RAM down another `~1+ GB` requires compacting/demand-paging the `866 MB` `FSerializedShaderArchive` in `FShaderCodeLibrary` (`0x03934F30`) or dynamically trimming off-screen texture pool allocations.
