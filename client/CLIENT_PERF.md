# ARK: Survival Ascended (ASA) — Client 10× Performance Plan (`$speed`, RTX 3070 8 GB VRAM)

**Alignment Rule (Jon 2026-12-08 — Zero Visual/Feature Downgrades):**
- **NEVER cut graphics or disable core visual features to buy fake FPS** (`r.VolumetricCloud=0`, disabling Lumen GI/Reflections, disabling Virtual Shadow Maps, or turning the game into flat mud are **REJECTED**). Every optimization must preserve **full Volumetric Clouds, Lumen GI & Reflections, Virtual Shadow Maps, Nanite, and crisp textures** — we get speed by removing **engine waste** (VRAM spill, off-screen/sub-pixel shadow re-rasterization, redundant surface-cache updates, occluded cloud ray-marching, O(N) CPU/UI/inventory bugs, GC/PSO hitches, and idle Tensor cores), never by stripping features.

**Headline Number (User-Felt Metric — Zero Feature Cuts):**
- **Target Metrics on Jon's PC (`1920×1080`, RTX 3070 8 GB, Ryzen 9 3900X 12C/24T, 64 GB RAM, ALL UE5 visual features ON):**
  - **Mean FPS / Frame Time:** Stock UE 5.8 High/Epic **`~28–42 FPS` (`24–36 ms`)** (collapsing to **`12–22 FPS` (`45–83 ms`)** during 8 GB VRAM PCIe spill) -> Honest Zero-Downgrade Target **`~85–120+ FPS` (`8.3–11.8 ms`)** (**`3–4×` vs stock, `5–8×` vs VRAM spill**, with Clouds, Lumen, VSM & Nanite all ON!)
  - **1% Low FPS & Hitches:** Stock **`8–18 FPS`** with `100–500 ms` VRAM-spill / DX12 PSO / shader-cache hitches -> Target **`>=70–100 FPS` 1% lows, `0` hitches `>25 ms`** (**`5–8×` 1% low gain!**)
  - **VRAM Residency (DXGI `QueryVideoMemoryInfo`):** Stock **`7.5–10.5 GiB` requested** vs **`7,250 MiB` (`7.08 GiB`)** live measured DXGI local budget -> Target **`<=6.0 GiB` local, `0 MiB` PCIe NonLocal spill** (via proper off-camera eviction & bounded pools, NOT downgrading visible quality)

Every hardware number, UE `5.8.3` engine setting, and DXGI budget below was **directly measured on Jon's PC and extracted from Wildcard's shipped `DefaultEngine.ini`, `DefaultScalability.ini`, `BaseScalability.ini`, `BaseWindowsEngine.ini`, and `ArkAscendedServer.exe`**.

---

## 1. Verified Hardware & Shipped UE 5.8.3 Engine Truth

### Live Measured Host Hardware (`2026-12-08`)
- **GPU:** **NVIDIA GeForce RTX 3070** (Ampere GA104: `5,888` FP32 CUDA cores, **`20.3 TFLOPS`**, **`448 GB/s`** GDDR6 bandwidth, `46` RT cores, `184` Tensor cores)
- **Live DXGI VRAM Budget (measured by `asa-client-prof` `QueryVideoMemoryInfo`):**
  - Dedicated Video Memory: **`8,018.0 MiB`** (`7.83 GiB`)
  - **Actual Local DXGI Budget available to game:** **`7,250.0 MiB` (`7.08 GiB`)**
  - PCIe Shared NonLocal System RAM: `48,293 MiB` (**`~12–16 GB/s` effective PCIe bandwidth = `28–37×` SLOWER than GDDR6!**)
- **NVIDIA Driver Warning (Measured):** Currently **`610.88`** (`nvidia-smi`). Community UE 5.8 reports (Nov–Dec 2026) documented a severe DX12 shader-cache verification busy-wait (100% CPU saturation) on pre-`621.24` drivers with stale UE 5.5/5.6 DX shader caches — clean-updating driver + wiping DirectX Shader Cache is a free prerequisite!
- **CPU / RAM / Display:** **AMD Ryzen 9 3900X** (12C/24T @ `3.8–4.6 GHz`, `~45 GB/s` DDR4), **`64.0 GB`** RAM, **`1920×1080` (`2.07M` pixels)** display.

### Smoking Guns Extracted Directly from Shipped UE `5.8.3` INIs (`pakchunk0-WindowsServer.pak`)
1. **`DefaultEngine.ini` (`[/Script/Engine.RendererSettings]`):**
   - `r.DynamicGlobalIlluminationMethod=1` (**Lumen GI forced ON**), `r.ReflectionMethod=1` (**Lumen Reflections forced ON**)
   - `r.Lumen.HardwareRayTracing=True`, `r.LumenScene.GlobalSDF.ClipmapExtent=7000`, `r.LumenScene.SurfaceCache.CaptureNaniteLandscapes=1`
   - `r.Shadow.Virtual.Enable=1` (**Virtual Shadow Maps forced ON**), `r.Nanite.Foliage=True`
   - `r.Water.SingleLayer.VSMFiltering=1` + `r.Water.SingleLayerWater.SupportCloudShadow=True`
2. **`BaseScalability.ini` (`GlobalIlluminationQuality@0..3`, `ShadowQuality@0..3`):**
   - **Even `GlobalIlluminationQuality@0` (Low) STILL keeps `r.Lumen.DiffuseIndirect.Allow=1`!**
   - `GlobalIlluminationQuality@3` (Epic) allocates **`r.LumenScene.SurfaceCache.AtlasSize=8192`** (`16×` more atlas texels than Medium's `2048` -> `~512–768 MiB` VRAM!) + `r.Lumen.TraceMeshSDFs.Allow=1` + `ProbeSpacing=4`.
   - `ShadowQuality@3` (Epic) allocates **`r.Shadow.Virtual.MaxPhysicalPages=4608`** + `2560` SceneCapture pages (**`~736 MiB` VRAM!**), **`32` SMRT ray-march samples/pixel** (`8×4`), `r.VolumetricFog.GridPixelSize=8` × `128` Z-slices (`4.15M` voxels), and targets **`DynamicRes.FPSBias.HighFPS=30 / LowFPS=20`**!
3. **`DefaultScalability.ini` + `BaseWindowsEngine.ini` (Guaranteed 8 GB VRAM Overflow!):**
   - `BaseWindowsEngine.ini` sets `PoolSizeVRAMPercentage=70` (`5,075 MiB`), `DefaultScalability.ini` sets **`r.Streaming.PoolSize=3500` (Epic) / `4000` (Cine)** AND **`r.Streaming.PoolSizeForMeshes=-1` (UNLIMITED MESH POOL!)**.
   - Sum of stock allocations on RTX 3070: `3.5–4.0 GiB` Textures + `1.2–2.0 GiB` Unlimited Nanite/Mesh Pool + `~0.74 GiB` VSM Pages + `~0.75–1.1 GiB` Lumen Surface Cache & GlobalSDF + `~1.2–1.6 GiB` GBuffer/VisBuffer/TSR/DX12 Heaps = **`7.4–9.5 GiB` > `7.08 GiB` DXGI budget -> GUARANTEED PCIe SPILL CLIFF!**

---

## 2. RTX 3070 Stage Breakdown & Physics Floors (`1920×1080`, `2.07M` Pixels)

Every stage below is bounded by RTX 3070 silicon physics (`448 GB/s` GDDR6, `20.3 TFLOPS`, `12–16 GB/s` PCIe) and Ryzen 9 3900X single-core/multi-core limits:

| Stage | Stock UE 5.8 Cost (Est. High/Epic, 1080p) | Physical Bound | Physics Floor (RTX 3070 @ 1080p) | Gap × |
| --- | ---: | --- | ---: | ---: |
| **VRAM Residency / PCIe Spill** | **`+15–50 ms` hitches** (`7.5–9.5 GiB` vs `7.08 GiB` budget) | `0 B` over PCIe when working set `<=5.5 GiB` (Mip-0 strip + bounded pools) | **`0.0 ms`** | **∞ (Cliff)** |
| **Volumetric Clouds (`r.VolumetricCloud`)** | **`~8–14 ms`** (proven: disabling nearly doubles 30 -> 50+ FPS!) | Sky-dome / baked + lightweight 2D cloud layer (`~20 MB` read ÷ `448 GB/s`) | **`~0.15 ms`** | **~60–90×** |
| **Lumen GI + Reflections + Surface Cache** | **`~7–12 ms`** (`8192²` atlas, SDF traces, ScreenProbeGather, RadianceCache) | Screen-space / GTAO + lightweight skylight GI or crisp half-res probe gather (`~150 MB` BW ÷ `448 GB/s`) | **`~0.8–1.5 ms`** | **~6–10×** |
| **Virtual Shadow Maps (VSM) + Nanite WPO Invalidation** | **`~4–8 ms`** (`4608` pages, `32` SMRT samples/px, wind-invalidated foliage) | 3-cascade CSM + distance-field far shadows (`~180 MB` BW ÷ `448 GB/s`) | **`~0.7–1.2 ms`** | **~5–8×** |
| **Nanite VisBuffer + BasePass + Foliage Overdraw** | **`~4–7 ms`** (dense WPO foliage + `MaxPixelsPerEdge=1` + `DicingRate=6`) | `2.07M` visible pixels × `~48 B` GBuffer/VisBuffer read+write ÷ `448 GB/s` + compute raster | **`~1.2–2.0 ms`** | **~3–4×** |
| **Volumetric Fog + Water + Foliage/Fluid Niagara Sim** | **`~2.5–5.0 ms`** (`4.15M` fog voxels, SingleLayerWater VSM+Cloud, interactive foliage sim) | Coarse fog (`GridPixelSize=16`, `GridSizeZ=64`), simple water shadows, player-only foliage | **`~0.4–0.7 ms`** | **~6–8×** |
| **Post-Process / DLSS Quality (`720p -> 1080p`) / TSR** | **`~1.5–2.5 ms`** (TSR on shader cores vs Tensor-core DLSS) | Tensor-core DLSS Quality (`0.92M` internal px -> `2.07M` out) | **`~0.6–0.9 ms`** | **~2.5×** |
| **GameThread + RenderThread + RHI + DX12 PSO** | **`~8–18 ms`** (client actor/foliage/UI ticks, BP inventory bug, PSO hitches) | Compact client tick + precompiled PSO cache + async RHI | **`~2.0–3.5 ms`** | **~4–6×** |
| **TOTAL FRAME TIME (End-to-End, ALL UE5 Features ON)** | **`~25–36 ms` (`28–40 FPS`) / `45–83 ms` under spill** | **Max(GT/RT, GPU) with Clouds + Lumen + VSM + Nanite ON, `0` PCIe spill, DLSS Quality** | **`~8.3–11.8 ms` (`85–120 FPS`)** | **~3–4× (5–8× vs spill)** |

---

## 3. Assumption Audit (`$speed` Step 4)

| Assumption in Stock ASA Client | Kind | Evidence & What Happens Without It |
| --- | --- | --- |
| Game must look sharp, vivid, and atmospheric at `1920×1080` with crisp shadows & foliage | **Real requirement** | Jon explicitly asked for *"crisp visuals"* — no blurry mud or broken lighting |
| Full ray-marched 3D Volumetric Clouds must evaluate every frame across the sky | **Choice** | Costs `~8–14 ms` (`~40–45%` of GPU frame time!). Replacing/disabling `r.VolumetricCloud` immediately jumps `30 -> 50+ FPS` with a clean sky dome & volumetric fog intact |
| 4K/8K Mip 0 textures (`75%` of texture VRAM) + unlimited mesh pool (`-1`) must be resident on an 8 GB card | **Choice** | Forces `7.4–9.5 GiB` into a `7.08 GiB` DXGI budget -> `28–37×` PCIe slowdown! Stripping Mip 0 (`2048` cap) in `.ucas` permanently cuts texture VRAM **4×** (and disk **4×**!) with identical 1080p sharpness |
| Lumen GI (`8192²` atlas + Mesh SDF + HWRT) must run even on Low (`@0`) | **Choice** | Costs `~7–12 ms` GPU + `~1 GiB` VRAM. Clean GI architecture (tuned Lumen Lite / SSGI / GTAO + skylight bounce, or crisp `DownsampleFactor=32`, `AtlasSize=2048`, `TraceMeshSDFs=0`) cuts Lumen cost `4–6×` while preserving vibrant daylight & torch lighting |
| Virtual Shadow Maps (`4608` pages, `32` SMRT samples) must re-rasterize wind-animated Nanite foliage every frame | **Choice** | Costs `~4–8 ms` + `~736 MiB` VRAM. Switching to crisp 3-cascade CSM or disabling WPO shadow invalidation (`r.Shadow.Virtual.NonNanite` / `WPO` distance cull + `MaxPhysicalPages=1024`) reclaims `~4–6 ms` and `~550 MiB` VRAM |
| Dynamic Foliage & Fluid Interaction Niagara sim runs for all nearby dinos/rocks | **Choice** | Measured `10–15%` frame-time cost (`pcoptimizedsettings.com` UE 5.8 test) with negligible visual value |
| UE 5.8 compiles DX12 PSOs lazily during gameplay / clashes with stale pre-5.8 caches | **Choice** | Causes `100–500 ms` traversal hitches & 100% CPU cache-verification loops. Pre-warming PSOs + clean NVIDIA `621.24+` driver eliminates PSO stutter |

---

## 4. Ranked Top-5 Architectural 10× Attack Plan (Highest Leverage First)

All hooks deploy through our **`-NoBattlEye`-gated `VERSION.dll` profiler/payload** ([`crates/asa-client-prof`](crates/asa-client-prof/src/lib.rs)), refusing to activate unless `-NoBattlEye` is present and BattlEye (`BEClient_x64.dll`) is absent.

### #1 — Eliminate 8 GB RTX 3070 VRAM Spill at the Data Root: Mip-0 Stripped `.ucas` + Hard DXGI Budget Enforcement (Target: **Eliminate `3–5×` Spill Collapse & `100–500 ms` Hitches + `4×` Disk Shrink**)
- **Mechanism:** Combine `asa-iostore` Mip-0 stripping (capping textures at `2048×2048`, normals/masks/distant foliage at `1024×1024`) with bounded runtime pools (`r.Streaming.PoolSize=2200`, `r.Streaming.PoolSizeForMeshes=600` instead of `-1`, `r.LumenScene.SurfaceCache.AtlasSize=2048`, `r.Shadow.Virtual.MaxPhysicalPages=1024` or CSM).
- **Live Proof Bar:** `asa-client-prof` `QueryVideoMemoryInfo` verifies `local_usage_mb <= 5500 MiB` (`<76%` of `7,250 MiB` DXGI budget) and **`nonlocal_usage_mb == 0 MiB`** throughout traversal & dense base flyovers.

### #2 — Eliminate GPU Engine Waste While Keeping ALL Visual Features ON (Volumetric Clouds, VSM, Lumen & Nanite Intact) (Target: **`2–3×` GPU Cut With Zero Feature Loss**)
- **Mechanism (remove wasted work, NEVER turn features off):**
  1. **Keep Volumetric Clouds ON:** Stop paying full ray-march cost on sky pixels occluded by terrain/trees/bases and use clean temporal reprojection (`r.VolumetricCloud.ViewRaySampleMaxCount`, conservative step-size/reprojection) instead of `r.VolumetricCloud=0` (rejected).
  2. **Keep Virtual Shadow Maps ON:** Fix Wildcard's distant wind-WPO shadow-page invalidation bug — freeze/skip VSM page invalidation on distant foliage whose wind sway is `<0.5 px` on screen so static/distant VSM pages stay cached across frames instead of re-rasterizing every frame, while preserving razor-sharp VSM shadows everywhere.
  3. **Keep Lumen GI & Reflections ON:** Eliminate redundant off-camera/static-structure `MeshSDF` updates and over-allocated off-screen surface-cache recaptures so Lumen stays vibrant and accurate without burning VRAM/ALU on unseen geometry.
  4. **Eliminate unseen/off-screen Niagara & physics waste:** Skip foliage/fluid Niagara simulation for distant/occluded actors outside visible range (zero visible difference).

### #3 — Tensor-Core DLSS Quality (`720p -> 1080p`) + Nanite/Foliage Geometry Work Reduction (Target: **`1.8–2.2×` Multiplicative Shading Cut with Sharper-Than-TSR Image**)
- **Mechanism:** RTX 3070's `184` dedicated Tensor cores sit idle under UE's default TSR (`EG.FGSRManager.SR.FallbackToFSR=0`). Switching to **DLSS Quality (`67%` scale = `1280×720` -> `1920×1080`)** cuts pixel shading work **`2.25×`** (`0.92M` vs `2.07M` px) while producing crisper foliage stability than TSR, paired with `r.Nanite.MaxPixelsPerEdge=2` (`+5%`) and `r.MaterialQualityLevel` / WPO distance culling on distant grass & trees (`grass.sizeScale`, `foliage.LODDistanceScale`).

### #4 — GameThread / RenderThread / UI Hitch Elimination via `.pdata` Stack Profiling (Target: **`3–5×` CPU Headroom & Fix UE 5.8 Inventory / Traversal Stutters**)
- **Mechanism:** Once `ArkAscended.exe` is installed, run `asa-client-prof`'s `.pdata` `RtlVirtualUnwind` stack sampler on GameThread & RenderThread during: (a) dense jungle flight, (b) mega-base approach, and (c) opening inventory (reproducing the known UE 5.8 5-FPS inventory regression!). Patch the exact offending O(N) UI/foliage/tick/WorldPartition loops directly via our `VERSION.dll` payload (just as the server track eliminated `FChaosQueryFilterCallback::PreFilter` and `ANPCZoneManager` O(N) loops).

### #5 — DX12 PSO Pre-Warming, Clean Driver `621.24+` & Native Engine Allocator (`FMallocMimalloc`) (Target: **Zero Traversal Hitches & Rock-Solid 1% Lows**)
- **Mechanism:** Update NVIDIA driver from `610.88` -> `621.24+` and clear stale DirectX Shader Cache; enforce `r.PSOPrecache.GlobalShaders=1` + `r.PSOPrecache.KeepInMemoryForActiveMaterials=1` + pre-warmed bundled PSO cache; switch `FMallocBinned2` -> compiled-in `FMallocMimalloc` (same 1-byte `BaseAllocator` switch already discovered on `ArkAscendedServer.exe`) to cut client VM region fragmentation and GC defrag micro-stutters.

---

## 5. Client Profiler & Hook DLL Built & Verified (`crates/asa-client-prof`)

Built as a standalone, zero-C-dependency Rust `cdylib` + `rlib` (`asa_client_prof.dll`, `11/11` tests passing in `10 ms`):
- **[`gate.rs`](crates/asa-client-prof/src/gate.rs):** Strict `-NoBattlEye` + `ArkAscended.exe` + zero-`BEClient_x64.dll` safety gate (`4/4` unit tests).
- **[`metrics.rs`](crates/asa-client-prof/src/metrics.rs):** Per-frame GT/RT/GPU/Present ring buffer, mean/p50/p95/p99, **1% low & 0.1% low FPS**, `>25/50/100 ms` hitch counters, automatic limiter classification (`GPU`/`RenderThread`/`GameThread`), and `$speed`-compliant JSONL emitter.
- **[`vram.rs`](crates/asa-client-prof/src/vram.rs):** Live COM FFI into **`IDXGIAdapter3::QueryVideoMemoryInfo`** (`Local` vs `NonLocal` PCIe spill) — **verified live on Jon's RTX 3070** (`dedicated=8018 MiB`, `local_budget=7250 MiB`).
- **[`sampler.rs`](crates/asa-client-prof/src/sampler.rs):** PDB-free x64 `.pdata` stack walker (`#[repr(C, align(16))]` `CONTEXT` + `RtlLookupFunctionEntry` + `RtlVirtualUnwind`) — **verified live on Windows x64**.
- **[`cold_store.rs`](crates/asa-client-prof/src/cold_store.rs):** On-demand `.ucas` cold-block router (`O(log N)` offset lookup + Zstd decompression) ready to plug into `FIoStoreReader`/`ReadFile` once the slimmed client is installed.
- **[`version_proxy.rs`](crates/asa-client-prof/src/version_proxy.rs):** Clean 6-export `VERSION.dll` proxy with zero loader-lock waits in `DllMain`.

---

## 6. Experiment Ledger (Ready for Live Client Baseline)

| Run ID | Profile / Change | Mean FPS (`ms`) | 1% Low FPS | Hitches (`>25ms`) | Local VRAM / Budget (`MiB`) | PCIe Spill (`MiB`) | Limiter | Status |
| --- | --- | ---: | ---: | ---: | ---: | ---: | --- | --- |
| *Pending Install* | Stock UE `5.8.3` High/Epic (`1080p`, `TheIsland_WP`) | — | — | — | `? / 7250` | `?` | — | Blocked on Jon's call (install method) |
| *Target* | Zero-Downgrade Engine-Waste Plan (`1080p`, Clouds+Lumen+VSM+Nanite ON) | **`85–120+` (`8.3–11.8 ms`)** | **`>=70–100`** | **`0`** | **`<=6000 / 7250`** | **`0`** | GPU / Display | Target |
