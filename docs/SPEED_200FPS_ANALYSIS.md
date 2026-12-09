# `$speed` Physics-Floor & 200 FPS (`5.0 ms`) Architecture Audit — ARK: Survival Ascended on RTX 3070

**Date:** `2026-12-09`  
**Binary:** `ArkAscended.exe` (`233.74 MB`, ARK `98.15`, Steam BuildID `26821536`, UE `5.8.3`, PE `TS=0x8B49AECB`, `SizeOfImage=0x0EE81000`)  
**Target Hardware:** Jon's PC — **NVIDIA GeForce RTX 3070** (Ampere GA104: `5,888` CUDA cores, **`20.31 TFLOPS`** FP32, **`81.3 TFLOPS`** dense / **`162.5 TFLOPS`** sparse FP16 Tensor, **`448 GB/s`** GDDR6, `8.0 GiB` / `8,018 MiB` VRAM, **`6,449–7,250 MiB`** live DXGI local budget) + **AMD Ryzen 9 3900X** (`12C/24T`, `3.8–4.6 GHz`, `64 GB` DDR4).  
**Target Workload & Quality Bar:** `1920×1080` High (`sg.*=2`), **ZERO visual or feature downgrades** — Volumetric Clouds, Lumen GI & Reflections, Shadows (CSM/VSM + DFS), Nanite, and Interactive Foliage ALL `100%` ON.  
**Permanent 1-Command Measurement Tool (`$speed` Step 2):** [`tools/perf.ts`](../tools/perf.ts) (`bun tools/perf.ts [--latest] [--diff] [--live] [--json]`, unit-tested via `bun test tools/perf.test.ts`).

---

## Step 1 — One Number on the Real Path

| User-Felt Metric (`1920×1080` High, ALL UE5 Features ON) | Stock UE `5.8.3` (`bench-stock-hooks0`) | Phase 4A Beach (`bench-native-hooks1`) | Live Gameplay (`thin_mp-remote` `4cf4bf8`) | Goal (`200 FPS` Target) |
| --- | ---: | ---: | ---: | ---: |
| **Mean FPS / Frame Time** | `46.7 FPS` (`21.4 ms`) | **`57.2 FPS`** (`17.5 ms`) | `45.4–47.2 FPS` (`20.7–22.5 ms`) | **`200 FPS` (`5.0 ms`)** |
| **1% Low FPS / p95 Frame** | `41.7 FPS` / `22.9 ms` | **`48.3 FPS`** / `18.9 ms` | `27.6–29.4 FPS` / `26.6–27.9 ms` | **`>= 150 FPS` / `<= 6.5 ms`** |
| **GPU / GT / RT / RHI (`ms`)** | `20.4 / 7.6 / 4.0 / 2.8` | `16.3 / 8.2 / 4.0 / 3.3` | `17.3–19.2 / 10.5–11.2 / 7.1–8.1 / 5.5–5.6` | **`<= 4.5 / 2.2 / 1.5 / 0.8`** |
| **Local VRAM / DXGI Spill (`MiB`)** | `5,927 / 301` (`7,049` bud) | `5,677 / 274` (`7,100` bud) | `5,500–5,913 / 410–471` (`6,577` bud, **`89.9%`!**) | **`<= 3,600 / <= 128`** |
| **Working Set / Private RAM (`MB`)** | `5,177 / 10,814` | `4,771 / 10,380` | `6,280–6,391 / 10,859–11,307` (`mem_patches=0`) | **`<= 3,800 / <= 7,500`** |
| **Streaming Data (`vucas` / Proxy)** | Local disk | Local disk | **`134.5–151.5 MB/s` (`289.5` peak, `538–606 r/s`)**, **`108.8 GB` read / `2.77 GB` CAS (`40.2×` amp!)** | **`<= 2.0 MB/s` (`~1.1×` amp), `< 10 µs` p50** |

### Why Live Gameplay (`45–47 FPS`) Trails Phase 4A Beach (`57.2 FPS`) Right Now
Running `bun tools/perf.ts --live` against `asa_client_prof.jsonl` and `http://127.0.0.1:8088/stats` immediately exposed **four measured causes**:
1. **`40.2×` Virtual `.ucas` Re-Read Thrash (`134–151 MB/s` steady, `289 MB/s` peak, `108.8 GB` raw read from `2.77 GB` CAS!):** Even after `4cf4bf8` removed `DropMips=2`/`PoolSizeForMeshes=768`, UE5 still issues `538–606 reads/s` (`p50 = 541–634 µs`, `p95 = 949–1,059 µs`) over HTTP/1.1 loopback (`127.0.0.1:8088`) because:
   - `r.Streaming.FramesForFullUpdate=1` (`0x0DDB2290`) forces full texture-streaming updates **5× more often** than UE5 stock (`5`).
   - `s.IoDispatcherCacheSizeMB=64` (`0x0101BC50`) is allocated at **boot**, so changing it via hot-reload does not resize `FIoDispatcher`'s cache.
   - Live DXGI budget shrunk to `6,449–6,678 MiB` while Local VRAM hit `5,913 MiB` (`89.9%` pressure), causing `r.Streaming.LimitPoolSizeToVRAM=1` (`0x01156500`) to throttle the effective pool below `3200 MB` and trigger continuous eviction/re-stream loops.
   - Only `23.0%` of proxy hits land in RAM (`76.7%` hit disk CAS) and every read crosses Win32 `ReadFile` -> HTTP loopback -> disk -> TCP -> copy (`~600 µs` vs `~3 µs` in-process `mmap`).
2. **`mem_patches = 0` on Hot-Reload:** Live `thin_mp-remote` shows `mem_patches=0` despite `hooks_installed=5`, forfeiting Phase 4A's 15 boot-time memory patches (`+1,619 MB` Working Set, `+926 MB` Private RAM, `+197 MiB` NonLocal upload heap vs Phase 4A).
3. **Dense Jungle/Movement Biome vs Static Beach + Stock Cloud `Mode=1`:** Phase 4A used `r.VolumetricRenderTarget.Mode=0` (`-1.16 ms`) + `EmptySpaceSkipping=1`, which `83a17f6` rightly removed because UE5's experimental `4×4` grid created blocky blue cloud tiles. Live dense foliage/jungle scenes also drive BasePass/masked-foliage/shadow GPU time from `16.3 ms` up to `23–29 ms` (`win=12..19`).
4. **CPU Thread Inflation Under Streaming Storm:** `GT` rose `8.2 -> 11.2 ms` (`+37%`), `RT` doubled `4.0 -> 8.1 ms` (`+100%`), `RHI` rose `3.3 -> 5.6 ms` (`+70%`), and `>25 ms` hitches jumped `0 -> 100` across just 4 steady windows (and `3,540` across the prior 61-window session!).

---

## Step 2 — Permanent Instrumentation & Verified Binary Evidence

Every future run is measured permanently via:
- **In-process telemetry (`asa_client_prof.dll` -> `asa_client_prof.jsonl`):** 5-second windows logging `mean_fps`, `p50/p95/p99/low_1pct`, `gt/rt/rhi/gpu_ms`, `hitches_25/50/100ms`, `dlss_passes`/`tsr_passes`, `IDXGIAdapter3` `vram_local/budget/spill_mb`, `ws/priv_mb`, `cpu_cores`, `vucas_reads/bytes/p50/p95/errors`, and 40 Hz `.pdata` leaf stacks (`top_leaf`, `top_rt_leaf`, `top_rhi_leaf`).
- **One-command diff & anomaly analyzer:** `bun tools/perf.ts --live` (auto-resolves hot leaf RVAs via `asatool fn client`, queries `:8088/stats`, diffs against `bench-native-hooks1` / `bench-stock-hooks0`, and auto-flags `THRASH`, `VRAM_SPILL`, `VRAM_PRESSURE`, `TSR_FALLBACK`, `HITCHES`, `MEM_PATCHES_OFF`, `READ_AMP`).

### Binary-Verified Hot CPU Leaf Functions (`asatool fn client`)
| Thread | RVA (`ArkAscended.exe`) | Bounds & Size | Live Share | Verified Function Identity & Meaning |
| --- | --- | --- | ---: | --- |
| **GameThread** | `0x04C2772F` | `0x04C2772F..0x04C27775` (`70 B`) | `32–66%` | Streamline / NVIDIA Reflex GPU pacing wait (`call qword ptr [0x0DF59EB0]`) — proves GT blocks on GPU! |
| **GT / RT / RHI** | `0x0174F796` | `0x0174F796..0x0174F8B8` (`290 B`) | `64–78%` RT/RHI | `FEventWin::Wait` — RenderThread & RHIThread idle waiting on GPU fence / GT handoff. |
| **RT / RHI** | `0x01669310` | `0x01669310..0x01669431` (`289 B`) | `2.5–5.9%` | `FEventWin::Wait` (timed/spin synchronization wait). |
| **RHIThread** | `0x0499AA2A` | `0x0499AA2A..0x0499AB04` (`218 B`) | `2.6–5.8%` | `FD3D12ResourceBarrier` / command state submission (hottest real non-wait RHI leaf!). |
| **RHIThread** | `0x04955A8D` | `0x04955A8D..0x04955B9A` (`269 B`) | `2.1–5.3%` | `FD3D12QueryHeap` allocator (calls `0x0493E4A0` `D3D12Query.cpp` `CreateQueryHeap`). |
| **RHIThread** | `0x04950C56` | `0x04950C56..0x04950D14` (`190 B`) | `1.5–2.6%` | `FD3D12CommandList::Reset` (`D3D12CommandList.cpp` — frequent command-list resets!). |
| **RenderThread** | `0x03689DB5` | `0x03689DB5..0x03689EE0` (`299 B`) | `1.0–3.2%` | RenderCore / Slate batch flush. |
| **RenderThread** | `0x0427849C` | `0x0427849C..0x04279ADB` (`5,695 B`) | `0.8–1.5%` | `FSceneRenderer` shadow / Lumen pass setup. |
| **GameThread** | `0x049EBB44` | `0x049EBB44..0x049EE0F2` (`9,646 B`) | `0.9–2.2%` | `FD3D12CommandContext` / RDG submission helper. |
| **GameThread** | `0x0646EB40` | `0x0646EB40..0x0646EF91` (`1,105 B`) | `0.6–1.8%` | `AShooterCharacter` / ShooterGame tick. |

**Critical Missing Telemetry Gap (Wave 2 Fix):** Wildcard compiled out `ProfileGPU` (`0` xrefs on `r.ProfileGPU.Root`). Our Phase 4A CVar-toggle probe isolated `VolumetricCloud` (`3.36 ms`), `Shadows` (`3.21 ms`), and `Lumen GI` (`1.77 ms`), leaving **`~8–14 ms` (`50–60%` of GPU time)** inside BasePass/Nanite/Foliage/Water/Post as an unsplit aggregate. Wave 2 installs a `<0.05 ms` D3D12 timestamp ring at `FRDGBuilder::Execute` (`0x038CECD0`) / `D3D12Submission` (`0x0497EFF0`) so every pass prints exact GPU milliseconds!

---

## Step 3 — Hardware Physics Floors for Every Stage (RTX 3070 @ `1920×1080` High, Zero Downgrades)

### Resolution-Scaling Law Measured on RTX 3070 (`ASA_GPU_PASS_PROBE=1`)
Measured across `100%` (`25.38 ms`), `66.7%` (`17.35 ms`), and `50%` (`15.16 ms`):
$$\text{GPU}_{\text{ms}}(s) = \underbrace{11.30\text{ ms}}_{\text{resolution-independent fixed!}} + \underbrace{13.63\text{ ms} \times s^2}_{\text{pixel-scaled}}$$
At `66.7%` DLSS Quality (`0.92M` internal px), **`11.30 ms` (`65%`) of the GPU frame does not shrink with resolution** — capping the current UE `5.8.3` pipeline at **`<= 88 FPS` even at `1×1` pixel resolution!** Breaking past `88 FPS` requires attacking that `11.30 ms` fixed cost directly.

### RTX 3070 Frame, Memory & Data Floor Table (`$speed` Step 3)

Hardware budgets per `5.0 ms` (`200 FPS`) frame: **`2.24 GB` GDDR6 bandwidth** (`448 GB/s`), **`101.6 GFLOP`** FP32 (`20.31 TFLOPS`), **`406.5 GFLOP`** dense FP16 Tensor (`81.3 TFLOPS`), **`~21M` CPU cycles/thread** (`4.2 GHz`).

| Stage (ALL UE5 Features 100% ON) | Now (Phase 4A -> Live Gameplay) | Physics Floor (Zero Downgrade) | Gap × | Bound / Physics Derivation |
| --- | ---: | ---: | ---: | --- |
| **1. Nanite VisBuffer, Early-Z, HZB & BasePass (Opaque + Masked Foliage)** | **`5.8–9.5 ms`** *(beach -> dense jungle)* | **`1.6–2.2 ms`** *(DLSS Q)* / **`1.0–1.4 ms`** *(DLSS P)* | **`3.6–4.3×`** | **BW + Compute:** `0.92M px × 56 B` GBuffer/Depth/Tex = `51.5 MB` (`0.11 ms` BW floor); 2-pass HZB Nanite + zero masked-foliage overdraw + compact GBuffer. |
| **2. Volumetric Clouds (`r.VolumetricCloud`, Mode=1 full-res)** | **`3.36–4.50 ms`** | **`0.55–0.75 ms`** *(async-overlapped)* | **`5.5–6.1×`** | **Work + BW:** `45–70%` of tiles occluded by terrain/jungle (`FurthestHZB` = `0` rays); visible sky temporally amortized `1/16` (`57.6k` rays × `24` steps × `128 B` = `0.18 GB` -> `0.40 ms` BW). |
| **3. Shadows (CSM/VSM + `DistanceFieldShadowing`)** | **`3.21–5.50 ms`** (`+171–400 MiB` VRAM) | **`0.35–0.55 ms`** | **`6.0–10.0×`** | **Work:** Static terrain/rocks/trees (`sun delta < 0.01°/fr`) cached across frames (`0` re-raster!); only dynamic actors + near `>=0.5 px` WPO foliage rasterize (`~64 MB` depth R/W -> `0.14 ms` BW). |
| **4. Lumen Diffuse GI (`ScreenProbeGather` + `SurfaceCache`)** | **`1.77–3.20 ms`** (`+414 MiB` VRAM) | **`0.45–0.65 ms`** *(async-overlapped)* | **`3.5–5.0×`** | **Work + Compute:** Diffuse GI is low-frequency; `1/4` temporal probe trace + HZB screen traces + dirty-only visible `SurfaceCache` cards + FP16 wave-ops. |
| **5. Lumen Reflections (`r.Lumen.Reflections`)** | **`0.25–0.85 ms`** | **`0.15–0.25 ms`** | **`1.7–3.4×`** | **Work:** Rough surfaces (`>0.4`) reuse diffuse radiance cache; glossy/water uses HZB screen-space + async compute fallback. |
| **6. Volumetric Fog, Water/FluidSim, ContactShadows, Translucency, Bloom** | **`1.40–2.40 ms`** | **`0.35–0.55 ms`** | **`3.8–4.4×`** | **Work + BW:** Depth-clamped froxels + HZB-culled translucency + fused single-pass post-process CS (`~90 MB` R/W -> `0.20 ms` BW). |
| **7. Tensor DLSS Upscale (`FDLSS` Preset C CNN `0.92M -> 2.07M` px)** | **`0.85–1.15 ms`** | **`0.55–0.75 ms`** | **`1.4–1.5×`** | **Tensor Compute + BW:** `~40 MB` FP16 R/W + `~60 GFLOP` Tensor ops on Ampere (`81.3 TFLOPS` dense). Already near hardware floor! |
| **TOTAL GPU CRITICAL PATH (with ~0.8 ms async compute overlap)** | **`16.3–23.4 ms`** (`43–61 FPS`) | **`~4.2–5.5 ms`** *(ideal clean-sheet)* / **`~6.5–9.0 ms`** *(binary-patched UE 5.8.3)* | **`3.5–4.5×`** *(ideal)* / **`2.2–2.8×`** *(modded UE5)* | **Method limit:** UE `5.8.3`'s compiled deferred RDG (`~250–400` passes + barriers) floors around `~6.5–9.0 ms` on RTX 3070; clean-sheet vis-buffer/neural GI or 2× FG beats it. |
| **8. GameThread (`GT`)** | **`8.2–11.2 ms`** wall (`3.6–5.0 ms` active) | **`<= 2.2 ms`** | **`2.0–5.0×`** | **CPU Work + Latency:** Strip `vucas` I/O stalls (`0` blocking waits), off-screen actor/sim-proxy/anim ticks (`VisMask==0`), and Reflex wait when GPU shrinks. |
| **9. RenderThread (`RT`)** | **`4.0–8.1 ms`** wall (`1.0–2.9 ms` active) | **`<= 1.5 ms`** | **`2.0–5.4×`** | **CPU Work:** Stop streaming-induced scene-proxy churn & per-frame mesh-draw-command rebuilds. |
| **10. RHIThread (`RHI`)** | **`3.3–5.6 ms`** wall (`0.8–1.7 ms` active) | **`<= 0.8 ms`** | **`2.1–7.0×`** | **CPU Work:** Eliminate `FD3D12QueryHeap` (`0x04955A8D`), `CommandList::Reset` (`0x04950C56`), and `ResourceBarrier` (`0x0499AA2A`) churn. |
| **11. Local VRAM Residency / NonLocal Spill** | **`5,500–5,913 MiB`** / **`410–471 MiB`** | **`3,000–3,400 MiB`** / **`<= 128 MiB`** | **`1.8×`** VRAM / **`3.5×`** Spill | **Information Content:** Visible `1080p` textures `1.5 GiB` + Nanite meshes `0.55 GiB` + RTs/GBuffer `0.45 GiB` + Lumen/Shadows `0.35 GiB` + DX12 `0.25 GiB` = `3.1 GiB`. |
| **12. System RAM (Working Set / Private)** | **`6,280–6,391 MB`** / **`10.9–11.3 GB`** | **`3,200–3,800 MB`** / **`<= 7.5 GB`** | **`1.8×`** WS | **Information Content:** Re-enable 15 boot `mem_fixes` (`-0.46 GB`) + demand-page `866 MB` `FShaderCodeLibrary` (`0x03934F30`) + shrink WDDM backing via `-1.5 GiB` VRAM cut. |
| **13. Streaming Data (`virtual_ucas` + `:8088` proxy)** | **`134.5–151.5 MB/s`** (`289.5` pk), **`40.2×`** read amp, **`541–634 µs`** p50 | **`0.5–2.0 MB/s`** steady, **`~1.1×`** amp, **`< 5 µs`** p50 | **`75–270×`** BW / **`100×`** lat | **Information Content + IPC:** New WP cells at sprint/fly speed = `30–120 MB/min`; in-process `mmap` CAS eliminates HTTP loopback + `1.7M` disk hits. |

---

## Step 4 — Question Everything Down to the Laws (`Law` vs `Real Requirement` vs `Choice`)

| # | Current Assumption in ASA / Our Client Stack | Classification | If This Weren't True -> Recomputed Floor / Action |
| --- | --- | --- | --- |
| **1** | RTX 3070 has `448 GB/s` GDDR6, `20.31 TFLOPS` FP32, `81.3 TFLOPS` dense FP16 Tensor, `8.0 GiB` VRAM | **Law** (silicon physics) | Hard physical ceiling on Jon's current GPU (`2.24 GB/fr` BW at `200 FPS`). |
| **2** | `1920×1080` High with Clouds + Lumen GI/Refl + Shadows + Nanite ALL ON, zero visual downgrades | **Real Requirement** (Jon 2026-12-08/09, quoted) | Never toggle off clouds/Lumen/shadows or ship blocky `Mode=0`/`ESS` tiles; only skip provably invisible/identical work. |
| **3** | `virtual_ucas` forwards every `ReadFile` over HTTP/1.1 TCP (`127.0.0.1:8088`) to a separate proxy process | **Choice** (Phase 3D bootstrap design) | Reading the local CAS file via **in-process read-only `mmap` + lock-free offset table** cuts p50 latency **`634 µs -> <5 µs` (`125×`)** and removes TCP/kernel copy overhead; HTTP only fires on the `0.27%` origin misses! |
| **4** | UE5 re-reads `108.8 GB` (`40.2×` of its `2.77 GB` working set) at `135–151 MB/s` during gameplay | **Choice** (`FramesForFullUpdate=1`, post-boot `IoCache`, `89.9%` VRAM pool shrink) | Fixing `FramesForFullUpdate=5`, boot-time `IoDispatcherCacheSizeMB=128`, and freeing `1.5 GiB` VRAM headroom drops steady streaming **`151 -> <2 MB/s` (`>75×`)** and eliminates `RT`/`GT` streaming hitches! |
| **5** | Volumetric Clouds ray-march all `0.92M/4` pixels every frame including tiles 100% occluded by terrain/jungle/bases | **Choice** (UE5 `Mode=1` shader lacks exact tile `FurthestHZB` early-out) | Patching `FRenderVolumetricCloudRenderViewCS` (`0x04212F90`) with an exact 8×8 `FurthestHZB` depth check skips `45–70%` of tiles at **zero visual change** (`3.36 -> ~1.1–1.8 ms`). |
| **6** | Shadows re-rasterize static terrain/rocks/distant foliage cascades & wind-WPO pages every single frame | **Choice** (stock CSM/VSM invalidation + `WPODisableDistance=0`) | Static far-cascade caching + `<0.5 px` sub-pixel `WPODisableDistance` (`0x0DDD3D68`) cuts shadows **`3.21–5.5 -> ~1.2–1.7 ms`** with identical visible shadow sharpness. |
| **7** | `FShaderCodeLibrary` (`0x03934F30`) eagerly deserializes `866 MB` of all map/material shader metadata into Private RAM | **Choice** (UE5 `PreloadShaderMaps` + eager archive table load) | Demand-paging / compacting unused shader-map entries + moving 15 `mem_fixes` into pre-boot loader reclaims **`1.2–1.6 GB` WS** and **`~200 MiB` NonLocal**. |
| **8** | `r.Streaming.DropMips=2` (instant behind-camera eviction) vs stock (never evict until OOM) are the only two options | **Choice** (binary extremes in stock UE5) | **Hysteresis mip retention** (`VisMask == 0` for `>= 10 s` before demoting 1 mip) reclaims **`1.2–1.6 GiB` VRAM** with **`0` camera-turn re-stream thrash**! |
| **9** | Every pixel must be shaded at `66.7%` DLSS Quality (`0.92M` px) instead of Balanced (`58%`) or Performance (`50%`) | **Choice** (Phase 4A default lock) | Measured `50%` cuts `-2.2 ms` pixel-scaled GPU; needs Jon's visual A/B approval to trade internal res below `66.7%` (`Quality` stays default). |
| **10** | "200 FPS" must mean 200 independent full-deferred UE 5.8.3 frames/sec rather than `100–120 FPS` real base + 2× Frame Generation | **Choice** (frame pacing method) | **Brutal physics truth below:** native binary-patched UE `5.8.3` High on RTX 3070 floors at **`~100–125 FPS` real (`8–10 ms`)** at DLSS Quality (`~125–155 FPS` at Balanced/Perf). Reaching **`200–240 FPS` displayed (`4.2–5.0 ms`)** on RTX 3070 with zero visual cuts requires **either** `100+ FPS` real base + compiled-in **FSR 3.1 Frame Generation (`r.FidelityFX.FI.Enabled=1` @ `0x0DDDA4A8`)** + Reflex (`t.Streamline.Reflex.Mode=1` @ `0x0DDDA818`), **or** an RTX 4080/5080-class GPU (`2.2–3×` bandwidth & compute). |

### Brutally Honest Answer on `200 FPS` (`5.0 ms`) on RTX 3070 (Zero Downgrades)
1. **Honest Zero-Downgrade Native-Rendered Floor (Real Frames, No Frame Generation) on RTX 3070 (`1080p` High, Clouds + Lumen + Shadows + Nanite ON):**
   - **Clean-sheet engine physics floor:** `~4.2–5.5 ms` (`~180–235 FPS`) — mathematically possible on `448 GB/s` + `20.3 TFLOPS` only if UE5's multi-pass deferred renderer were rewritten into a single-pass visibility-buffer + temporal neural GI pipeline.
   - **Binary-patched UE `5.8.3` realistic floor (without UE5 source code):**
     - **DLSS Quality (`66.7%`):** **`~8.0–10.0 ms` (`100–125 FPS` real rendered frames)** — `1.8–2.2×` faster than Phase 4A (`57.2 FPS`) and **`2.2–2.7×` faster than current live gameplay (`45–47 FPS`)**!
     - **DLSS Balanced (`58%`) / Performance (`50%`):** **`~6.5–8.0 ms` (`125–155 FPS` real rendered frames)** — `2.2–2.7×` over Phase 4A.
   - **Why `5.0 ms` native-rendered inside compiled UE `5.8.3` hits a method wall:** UE `5.8.3`'s `FDeferredShadingSceneRenderer` dispatches `~250–400` RDG passes with fixed GBuffer layout, barrier synchronization, and Nanite/Lumen/VSM graph overhead (`~2.5–3.5 ms` irreducible floor inside the shipped binary).
2. **How We Unlock `200+ FPS` Displayed on Jon's RTX 3070 with ZERO Visual Cuts:**
   - **First (Waves 1–5 — zero trade-offs, pure engineering):** Drive real rendered frames from **`45–57 FPS` -> `100–125 FPS` (`8–10 ms`)**, slash VRAM **`5.9 -> <=4.0 GiB`**, slash RAM **`6.4 -> <=4.5 GB` WS**, and crush streaming I/O **`151 MB/s -> <2 MB/s` (`40× -> ~1.1×` amp)**.
   - **Second (Jon's Call — Wave 6B):** Once real base FPS exceeds `100 FPS` (`<10 ms`), enabling ASA's **already-compiled-in FSR 3.1 Frame Generation (`r.FidelityFX.FI.Enabled=1` at `0x0DDDA4A8`, runs on Ampere RTX 3070 where DLSS-G cannot!)** + NVIDIA Reflex (`t.Streamline.Reflex.Mode=1` at `0x0DDDA818`) delivers **`200–240 FPS` displayed (`4.2–5.0 ms` frame pacing)** with clean `<10 ms` base motion vectors and **zero visual downgrades**!

---

## Steps 5 & 6 — Ranked Top 6 High-Leverage Engineering Waves (Binary-Verified Targets)

Ranked strictly by combined **`ms` saved + `VRAM MiB` saved + `streaming MB/s` cut**, cheapest architectural leverage first (`Don't do work -> Do less -> Do once -> Overlap`):

### Wave 1 — Kill `135–151 MB/s` (`40.2×` Amp) Streaming Thrash + In-Process Zero-HTTP `mmap` CAS
- **Targets Verified (`asatool`):**
  - `r.Streaming.FramesForFullUpdate` (`wrapper=0x0DDB2290`, `ctor=0x011567F0`) — revert `1 -> 5` (stock) so the streamer stops rescanning/churning every single frame.
  - `s.IoDispatcherCacheSizeMB` (`wrapper=0x0101BC50` ctor / boot `.data` patch) — move cache sizing (`64–128 MB`) into pre-boot loader so `FIoDispatcher` actually allocates it at startup!
  - `virtual_ucas.rs` + `asa-client-stream` CAS file (`~2.77 GB`) — map the local CAS blob directly read-only inside `ArkAscended.exe` via `CreateFileMappingW`/`MapViewOfFile` with a lock-free chunk-index table; fall back to `127.0.0.1:8088` HTTP **only** on the `0.27%` origin misses!
- **Predicted Win:** **`-130 to -150 MB/s` steady I/O (`40.2× -> ~1.2×` amp)**, **`-100×` read latency (`634 -> <6 µs`)**, **`-2.5 to -4.0 ms` RT/GT**, **`-90%+` hitches**, recovers **`+8–12 FPS` live (`47 -> 58+ FPS`)** immediately!
- **Proof:** `bun tools/perf.ts --live` shows `vucas_MB/s < 10 MB/s`, `vucas_p50_us < 20`, `THRASH` & `READ_AMP` flags gone, `0` errors.

### Wave 2 — Exact Per-Pass D3D12 GPU Timestamp Profiler (`<0.05 ms` Overhead)
- **Targets Verified (`asatool`):**
  - `FRDGBuilder::Execute` (`0x038CECD0`, `9,417 B`; `RenderGraphBuilder.cpp:1898/2060/2069`)
  - `D3D12Query.cpp` `CreateQueryHeap` (`0x0493E4A0`, `1,193 B`)
  - `D3D12Submission.cpp` `GetTimestampFrequency` / `GetClockCalibration` (`0x0497EFF0`, `2,428 B`; `0x0498B240`, `1,930 B`)
  - `FD3D12CommandList::Reset` (`0x04950C56`, `190 B`)
- **Design:** Hook `ID3D12GraphicsCommandList` vtable (`EndQuery`/`ResolveQueryData` on a 256-slot `D3D12_QUERY_HEAP_TYPE_TIMESTAMP` ring) keyed by PSO / compute-shader hash + RDG pass boundaries; emit per-pass `gpu_passes: [...]` into `asa_client_prof.jsonl` and print the sorted per-pass table in `tools/perf.ts`.
- **Predicted Win:** Opens the **`~8–14 ms` unmeasured GPU black box** in live jungle/base scenes (`0 ms` regression, unlocks surgical Wave 4–6 cuts with zero guesswork).
- **Proof:** Sum of per-pass timestamps reconciles within `±3%` of `GGPUFrameTime` (`0x0DEFFBF0`) on live `TheIsland_WP`.

### Wave 3 — Pre-Boot `mem_fixes` in Loader + Demand-Page `866 MB` `FShaderCodeLibrary` + Hysteresis Mip Eviction
- **Targets Verified (`asatool`):**
  - Move all 15 Phase 4A boot patches (`BackupOOMMemoryPool` `0x04B4A6B6`, `CachedOSPageAllocator` `0x015A6D08`/`0x015BEE55`, `LowLevelTasks` `0x0D9E3048`, `NNERuntimeORT` `0x09475A19`, `AMD FFX` `0x04C1A10C`, `RHI.TransientAllocator` `0x0D9F8410`, `UploadHeap` `0x0D9FAF58`) into `asa-client-loader` early init so hot-reloads never run with `mem_patches=0`.
  - `FShaderCodeLibrary` archive open/deserialize (`0x03934F30`, `665 B` -> `0x03912B20`, `219 B`, caller `0x0391FBE0`) — keep cold shader metadata demand-paged instead of `866 MB` resident Private commit.
  - Hysteresis `VisMask` mip demotion (only demote 1 mip level after a primitive has `VisMask == 0` for `>= 10 s`, keeping visible pixels 100% sharp and behind-camera quick turns `0` re-stream!).
- **Predicted Win:** **`-1.2 to -1.6 GiB` Local VRAM (`5.9 -> 4.3–4.7 GiB`, eliminating `89.9%` `VRAM_PRESSURE`!)**, **`-200 MiB` NonLocal (`471 -> <=250 MiB`)**, **`-1.2 to -1.6 GB` Working Set (`6.4 -> 4.8 GB`)**.
- **Proof:** `bun tools/perf.ts --live` shows `mem_patches=15`, `vram_local_mb < 4,700`, `VRAM_PRESSURE` cleared, `vucas_MB/s < 5`.

### Wave 4 — Zero-Downgrade `[!CanSee]` Volumetric Cloud Exact `FurthestHZB` Tile Early-Out (Full `Mode=1` Quality)
- **Targets Verified (`asatool`):**
  - `FRenderVolumetricCloudRenderViewCS` (`0x04212F90`, `0x04213110`), `FRenderVolumetricCloudGlobalParameters` (`0x042100D0`), `PlanetRadiusKm`/`TopRadiusKm` (`0x0422A300` / `0x0422A3E0`), `r.VolumetricRenderTarget.PreferAsyncCompute` (`0x0DDD4818`).
- **Design:** Keep Wildcard's full half-res `Mode=1` and `EmptySpaceSkipping=0` (zero blocky blue tiles!), and intercept `FRenderVolumetricCloudRenderViewCS` PSO creation (`ID3D12Device::CreateComputePipelineState`) to inject an exact 8×8 tile `FurthestHZB` early-out: if `tile_min_depth < cloud_bottom_depth` (100% occluded behind opaque terrain/trees/bases), skip `0` raymarch steps; visible sky pixels execute the 100% original shader bit-for-bit!
- **Predicted Win:** **`-1.5 to -2.3 ms` GPU** (`3.36 -> 1.1–1.8 ms`, biggest savings in jungle/base/ground play where `55–75%` of screen is occluded), **`0` visual artifacts**.
- **Proof:** Side-by-side 1080p PNG diff shows `0` pixel delta on visible sky/clouds; Wave 2 D3D12 timestamp confirms `-1.5+ ms` on `RenderVolumetricCloud`.

### Wave 5 — Static Far-Cascade Shadow Caching & Sub-Pixel `<0.5 px` WPO Shadow-Invalidation Fix
- **Targets Verified (`asatool`):**
  - `r.Shadow.Virtual.Clipmap.WPODisableDistance` (`wrapper=0x0DDD3D68`, `ctor=0x011F6580`), `r.Shadow.Virtual.Clipmap.WPODisableDistance.LodBias` (`0x0DDD3D80`), `r.Shadow.Virtual.Cache.InvalidateUseHZB` (`0x0DDD39D8`), `r.Shadow.Virtual.Cache.DeformableMeshesInvalidate` (`0x0DDD39F0`), `r.Shadow.CSM.MaxCascades` (`0x0DDCF628`), `FSceneRenderer` shadow pass (`0x0427849C`).
- **Design:** (a) Set conservative screen-space `WPODisableDistance` so distant foliage with `<0.5 px` wind sway stops invalidating shadow pages every frame (close foliage sways 100% identically); (b) cache far directional shadow cascades (`Cascades 2–3`, >40 m) on a 3-frame dirty-sun cadence (near cascades `0–1` remain 100% per-frame).
- **Predicted Win:** **`-1.5 to -2.5 ms` GPU** (`3.21 -> 1.2–1.7 ms`, up to `-3.5 ms` in dense forests), **`-80 to -120 MiB` VRAM**.
- **Proof:** Wave 2 D3D12 timestamp on `ShadowDepths` + side-by-side PNG check of near & far shadows.

### Wave 6 — Lumen `ScreenProbeGather` Temporal Amortization, RHI Command-List Batching & Optional 200 FPS Frame-Pacing
- **Targets Verified (`asatool`):**
  - `LumenScreenProbeGather::FTileClassifyParameters` (`0x03D32EC0`, `0x0414FBF0`), `LumenScreenProbeGatherTemporal.usf` (`0x03D34BF0`), `r.Lumen.ScreenProbeGather.Temporal` (`0x0DDC5CF8`), `r.Lumen.ScreenProbeGather.ScreenTraces` (`0x0DDC61F8`), `r.LumenScene.SurfaceCache.AllowCardSharing` (`0x0DDC59D8`), `r.LumenScene.SurfaceCache.RemovesPerFrame` (`0x0DDC5850`).
  - RHI hotspots: `FD3D12QueryHeap` (`0x04955A8D`), `FD3D12ResourceBarrier` (`0x0499AA2A`), `FD3D12CommandList::Reset` (`0x04950C56`).
  - Optional 2× Frame Generation (Jon's call once real base hits `>=100 FPS`): `r.FidelityFX.FI.Enabled` (`0x0DDDA4A8`), `r.FidelityFX.FI.AllowAsyncWorkloads` (`0x0DDDA568`), `t.Streamline.Reflex.Mode` (`0x0DDDA818`).
- **Predicted Win:**
  - **Wave 6A (Pure Real-Frame Cuts):** **`-0.8 to -1.4 ms` GPU** (Lumen), **`-150 MiB` VRAM**, **`-1.0 ms` RHI** -> **`~100–125 FPS` real (`8–10 ms`) at DLSS Quality** (`125–155 FPS` at DLSS Balanced/Perf).
  - **Wave 6B (Jon's Call — 200 FPS Displayed):** `100–120 FPS` real base + FSR 3.1 FG + Reflex = **`200–240 FPS` displayed (`4.2–5.0 ms` pacing)** on RTX 3070 with zero visual feature downgrades!

---

## Step 7 — Cumulative Projection Ledger (`TheIsland_WP`, `1920×1080` High, Zero Visual Cuts)

| Milestone | Real Rendered FPS (`ms`) | Displayed FPS | Local VRAM (`GiB`) | Working Set (`GB`) | Steady `vucas` (`MB/s`) |
| --- | ---: | ---: | ---: | ---: | ---: |
| Stock UE `5.8.3` (`bench-stock-hooks0`) | `46.7 FPS` (`21.4 ms`) | `46.7 FPS` | `5.79 GiB` | `5.18 GB` | Local disk |
| Phase 4A (`bench-native-hooks1`) | `57.2 FPS` (`17.5 ms`) | `57.2 FPS` | `5.54 GiB` | `4.77 GB` | Local disk |
| Live `thin_mp-remote` (`4cf4bf8` now) | `45.4–47.2 FPS` (`20.7–22.5 ms`) | `45–47 FPS` | `5.77 GiB` (`89.9%`) | `6.39 GB` | **`134.5–151.5 MB/s` (`40.2×`!)** |
| **After Wave 1** (Kill Thrash + `mmap` CAS) | **`~56–62 FPS`** (`16.1–17.8 ms`) | `~56–62 FPS` | `~5.4 GiB` | `~6.0 GB` | **`< 2.0 MB/s` (`~1.2×`)** |
| **After Waves 2–3** (D3D12 Prof + Boot RAM/VRAM) | **`~60–68 FPS`** (`14.7–16.7 ms`) | `~60–68 FPS` | **`~4.2–4.6 GiB`** | **`~4.6–4.8 GB`** | **`< 2.0 MB/s`** |
| **After Waves 4–5** (Cloud HZB + Shadow Cache) | **`~85–105 FPS`** (`9.5–11.8 ms`) | `~85–105 FPS` | **`~3.8–4.2 GiB`** | **`~4.3–4.6 GB`** | **`< 2.0 MB/s`** |
| **After Wave 6A** (Lumen + RHI + DLSS Q / Bal) | **`~100–125 FPS`** (Q) / **`125–155`** (Bal/P) | `100–155 FPS` | **`~3.6–4.0 GiB`** | **`~4.0–4.4 GB`** | **`< 2.0 MB/s`** |
| **After Wave 6B** *(Jon's call: +FSR3.1 FG + Reflex)* | `100–125 FPS` real base | **`200–240 FPS`** (`4.2–5.0 ms`) | `~3.8–4.2 GiB` | `~4.1–4.5 GB` | **`< 2.0 MB/s`** |
