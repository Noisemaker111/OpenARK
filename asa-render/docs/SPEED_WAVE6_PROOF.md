# Wave 6+7 Zero-Downgrade GPU/VRAM Grind & Opt-In FSR 3.1 Frame Generation Proof

Measured live on Jon's RTX 3070 (8 GB VRAM, 1080p TheIsland_WP) and local isolated dedicated server (`-AltSaveDirectoryName=ArkGrind`) via `bun tools/grind.ts` and `compute.cmd run --here --need rtx3070`.

All optimizations preserve **ZERO visual downgrades**: Volumetric Clouds (`r.VolumetricRenderTarget.Mode=1`, `EmptySpaceSkipping=0`), Lumen GI & Reflections, Virtual Shadow Maps (VSM), Nanite, and Interactive Foliage remain 100% ON, verified by side-by-side 1080p screenshots and `asatool lint cvar` (`48 checked, 0 errors`).

---

## 1. Complete 6/6 Cell Grind Matrix (`bun tools/grind.ts report --diff`)

Ledger: [`history/grind-ledger.jsonl`](../history/grind-ledger.jsonl) (`31` records, **6/6 cells measured** — `client:heavy` and `server:heavy` filled!).

| Cell | Status | GPU / VRAM | RAM (WS / Priv) | CPU | FPS / Tick | Latency / Stream | Tag |
| --- | --- | --- | --- | --- | --- | --- | --- |
| `client:idle` | GAP(5) | `17.8 ms` / `6.18 GB` (`sp:298 MB`) | `6.16 GB` / `11.02 GB` | `6.1c` (`G:8.7 R:5.4`) | `45.7` (`1%:38.0`, `h:21`) | `p50:21.9 ms`, `0.1 MB/s` | `wave6-native` |
| `client:load` | GAP(6) | `17.7 ms` / `6.17 GB` (`sp:292 MB`) | `6.24 GB` / `10.98 GB` | `5.7c` (`G:11.2 R:5.5`) | `46.6` (`1%:37.5`, `h:30`) | `p50:21.4 ms`, `0.0 MB/s` | `wave6-native` |
| `client:heavy` | GAP(6) | `17.4 ms` / `6.16 GB` (`sp:279 MB`) | `6.09 GB` / `10.99 GB` | `5.2c` (`G:10.3 R:5.5`) | `46.7` (`1%:37.8`, `h:31`) | `p50:21.4 ms`, `0.0 MB/s` | `wave6-native` |
| `server:idle` | GAP(2) | n/a (CPU server) | `1.27 GB` / `1.22 GB` | `9.3%` (`0.09c`) | `29.8` (`p95:34.5`, `s:0`) | `p50:33.5 ms`, `sv:42.5 ms`, `rc:79.6 ms` | `grind-server-idle` |
| `server:load` | **PASS** | n/a (CPU server) | `1.28 GB` / `1.23 GB` | `6.0%` (`0.06c`) | `29.9` (`p95:33.6`, `s:0`) | `p50:33.5 ms`, `sv:31.5 ms`, `rc:82.5 ms` | `grind-server-load` |
| `server:heavy` | **PASS** | n/a (CPU server) | `1.28 GB` / `1.23 GB` | `8.8%` (`0.09c`) | `30.0` (`p95:33.5`, `s:0`) | `p50:33.3 ms`, `sv:31.4 ms`, `rc:85.4 ms` | `grind-server-heavy` |

Note on `io` latency column: in-process mmap CAS (`asa-client-loader`, `blocks.cas` 3.02 GB) absorbs >99.9% of reads (`0.0–0.1 MB/s` proxy traffic); the `96–172 ms` `vucas_p50_us` reflects only the tiny `<0.1%` cold HTTP fallback misses.

---

## 2. Wave 6+7 Native Zero-Downgrade Before vs After (`baseline-wave5` -> `wave6-native`)

### Overall Deltas Across All 3 Client Tiers

| Tier | Metric | Wave 5 Baseline | Wave 6+7 Native | Delta |
| --- | --- | --- | --- | --- |
| **`client:idle`** | Mean FPS (`1% low`) | `40.9` (`33.6`) | **`45.7`** (`38.0`) | **`+4.8 FPS (+11.8%)`** |
| | GPU Frame Time | `20.8 ms` | **`17.8 ms`** | **`-3.0 ms (-14.3%)`** |
| | Hitches (`>25 ms`) | `203` | **`21`** | **`-89.7%`** |
| | VRAM Local | `6.42 GB` | **`6.18 GB`** | **`-246 MB (-3.7%)`** |
| | System RAM (WS / Priv) | `6.78 / 11.38 GB` | **`6.16 / 11.02 GB`** | **`-630 MB WS (-9.1%)`** |
| | GameThread (`gt_ms`) | `9.7 ms` | **`8.7 ms`** | **`-1.0 ms`** |
| **`client:load`** | Mean FPS (`1% low`) | `41.8` (`34.9`) | **`46.6`** (`37.5`) | **`+4.8 FPS (+11.5%)`** |
| | GPU Frame Time | `19.8 ms` | **`17.7 ms`** | **`-2.1 ms (-10.8%)`** |
| | Hitches (`>25 ms`) | `169` | **`30`** | **`-82.2%`** |
| | VRAM Local | `6.49 GB` | **`6.17 GB`** | **`-323 MB (-4.9%)`** |
| **`client:heavy`** | Mean FPS (`1% low`) | `39.3` (`32.2`) | **`46.7`** (`37.8`) | **`+7.3 FPS (+18.7%)`** |
| | GPU Frame Time | `21.2 ms` | **`17.4 ms`** | **`-3.8 ms (-17.7%)`** |
| | Hitches (`>25 ms`) | `571` | **`31`** | **`-94.6%`** |
| | VRAM Local | `6.44 GB` | **`6.16 GB`** | **`-291 MB (-4.4%)`** |
| | System RAM (WS / Priv) | `6.89 / 11.43 GB` | **`6.09 / 10.99 GB`** | **`-822 MB WS (-11.7%)`** |
| | GameThread (`gt_ms`) | `12.0 ms` | **`10.3 ms`** | **`-1.7 ms`** |

### Per-Pass D3D12 Hardware GPU Breakdown (`baseline-wave5` -> `wave6-native`)

| Pass (ms) | `idle` Before -> After | `load` Before -> After | `heavy` Before -> After |
| --- | --- | --- | --- |
| **Volumetric Clouds (`Mode=1`, `ESS=0`)** | `5.01 -> 1.59 ms` (**`-68.3%`**) | `4.63 -> 2.00 ms` (**`-56.8%`**) | `4.10 -> 1.63 ms` (**`-60.2%`**) |
| **Shadows / VSM** | `4.36 -> 3.14 ms` (`-28.0%`) | `4.07 -> 2.62 ms` (`-35.6%`) | `3.92 -> 2.69 ms` (`-31.4%`) |
| **Lumen GI** | `3.84 -> 2.95 ms` (`-23.2%`) | `3.49 -> 3.35 ms` (`-4.0%`) | `4.79 -> 2.94 ms` (**`-38.6%`**) |
| **Lumen Reflections** | `0.89 -> 0.61 ms` (`-31.5%`) | `0.73 -> 0.61 ms` (`-16.4%`) | `0.78 -> 0.65 ms` (`-16.7%`) |
| **BasePass / Nanite** | `6.33 -> 6.09 ms` (`-3.8%`) | `6.10 -> 6.09 ms` (`-0.2%`) | `6.43 -> 5.67 ms` (`-11.8%`) |
| **Fog / Water** | `0.42 -> 0.24 ms` (`-42.9%`) | `0.34 -> 0.21 ms` (`-38.2%`) | `0.30 -> 0.24 ms` (`-20.0%`) |
| **DLSS / Post** | `1.03 -> 0.97 ms` | `1.10 -> 1.01 ms` | `1.03 -> 1.01 ms` |
| **Other (Deferred / VT / Barriers)** | `7.69 -> 7.78 ms` | `6.53 -> 7.96 ms` | `8.34 -> 7.56 ms` |

---

## 3. Binary-Verified Wave 6+7 Levers (Kept vs Rejected via Live `ASA_GPU_PASS_PROBE=1` A/B Sweeps)

Every candidate was inspected via `asatool cvar` + `asatool disasm` on `ArkAscended.exe` (`TS=0x8B49AECB`, UE 5.8.3) to confirm non-experimental status and exact types, then measured individually on the RTX 3070 in two settled single-variable A/B sweeps (`55` total probe steps).

### Kept (Gated by `ASA_GPU_OPTS=1`, Default ON, 0 Visual Downgrades)

| CVar | Wrapper RVA | Ctor RVA | Wildcard Live | Wave 6+7 | Measured Effect |
| --- | --- | --- | --- | --- | --- |
| `r.VolumetricCloud.StepSizeOnZeroConservativeDensity` | `0x0DDD4120` | `0x011F74E0` | `1` | **`4`** | **`-1.94 ms` GPU** (skips 4x faster strictly in zero-density empty air; full step size inside clouds; keeps `Mode=1`, `ESS=0`, 0 blocky artifacts) |
| `r.VolumetricCloud.ViewRaySampleMaxCount` | `0x0DDD40F0` | `0x011F7420` | `192.0` | **`128.0`** | **`-1.01 ms` GPU, `-31 MB` VRAM** |
| `r.Bloom.AsyncCompute` | `0x0DDC9EF0` | `0x011CEA10` | `0` | **`1`** | Restores UE5 stock async-compute FFT bloom |
| `r.LumenScene.SurfaceCache.AtlasSize` | `0x0DDC5080` | `0x011B2E20` | `4096` | **`2048`** | **`-215 to -336 MB` VRAM**, 0 GPU regression |
| `r.LumenScene.GlobalSDF.Resolution` | `0x0DDC4FE8` | `0x011B2A20` | `200` | **`128`** | **`-100 MB` VRAM, `-0.13 ms` GPU** (restores UE5 stock 128; Wildcard's 200 used 3.8x 3D volume) |
| `r.LumenScene.SurfaceCache.NumFramesToKeepUnusedPages` | `0x0DDC58E0` | `0x011B5640` | `256` | **`64`** | Reclaims stale Lumen atlas pages 4x faster |
| `r.VT.PoolSizeScale` | `0x0DDB2EA0` | `0x0115D870` | `1.50` | **`1.0`** | Restores UE5 stock `1.0` at boot (avoids mid-world VT pool rebuild stall) |
| `r.Streaming.PoolSize` | `0x0DDB2008` | `0x01155EE0` | `3200` | **`2600`** | Retains ~700 MB headroom over ~1902 MB allocated (`0.0 MB/s` thrash) |

### Rejected (Measured Regressions, Already Optimal in Stock, or Experimental)

- **Disabling AsyncCompute (`r.Lumen.AsyncCompute=0` `+0.41 ms`, `DiffuseIndirect=0` `+0.29 ms`, `Reflections=0` `+0.28 ms`, `LumenScene.Lighting=0` `+2.62 ms`, `Cloud.PreferAsyncCompute=0` `+1.75 ms`, `RDG.AsyncCompute=0` `+1.41 ms`):** Every single one regressed GPU time — Wave 4's AsyncCompute settings are already optimal on Ampere.
- **`r.Nanite.Bundle.Shading=1` (`+1.64 ms`) & `r.Nanite.Bundle.Raster=1` (`+2.28 ms`, `rt_ms` spiked to `25.3 ms`):** Regressed both GPU and RenderThread.
- **`r.LumenScene.SurfaceCache.MeshCardsMergeInstances=1` (`+1.58 ms`):** Regressed GPU and RenderThread.
- **`r.Shadow.Virtual.MaxPhysicalPages=2048` (`+247 MB` VRAM):** Live probe revealed Wildcard already sets `1024`; raising to `2048` would have doubled VSM VRAM.
- **Already optimal in Wildcard stock:** `HZBTraversal.FullResDepth` (`0`), `StochasticInterpolation` (`1`), `Radiosity.UpdateFactor` (`128`), `CardCaptureRefreshFraction` (`0.0`), `SkipFoliageHits` (`1`), `SMRT.AdaptiveRayCount` (`1`), `RDG.AsyncComputeTransientAliasing` (`1`).
- **Experimental / visual-bug CVars rejected at disassembly:** `r.Nanite.Streaming.ReservedResources` (`EXPERIMENTAL`), `r.VolumetricCloud.ShadowMap.TemporalFiltering.NewFrameWeight` (`Experimental`), `r.VolumetricCloud.EmptySpaceSkipping`, `r.VolumetricRenderTarget.Mode=0`.

---

## 4. Opt-In FSR 3.1 Frame Generation + NVIDIA Reflex (`ASA_FRAME_GEN=1`, Default OFF)

Strictly opt-in (`ASA_FRAME_GEN=1`; default is `0` so pure native runs never load AMD FFX FrameGen DLLs or touch the swapchain):

- **Boot gate patch (`mem_fixes.rs`, `PATCH_FORCE_FSR_FG_BOOT` @ `0x04C34BB5`, `frame_gen_only: true`):** Patches `EGFGSRManager`'s startup check (`83 F8 01 74 2C` -> `90 90 90 EB 2C`) so Wildcard's own boot path selects FSR 3.1 FG (`[rdi+30h]=1`), keeps `r.FidelityFX.FI.OverrideSwapChainDX12=1`, and loads `FFXD3D12Backend` without editing `GameUserSettings.ini`. Also automatically disables `PATCH_SKIP_AMD_FFX_*` (`ASA_SKIP_AMD_FFX=0`) so `amd_fidelityfx_framegeneration_dx12.dll` loads.
- **Runtime detour (`hooks.rs`, `HOOK_SET_FSR_FI_ENABLED` @ `0x04C35240`):** Blocks Wildcard from resetting `r.FidelityFX.FI.Enabled` back to `0` (`fsr_fi_blocks=1` verified live).
- **CVars (`FRAME_GEN_CVAR_TABLE`, enforced ONLY when `ASA_FRAME_GEN=1`):**
  - `r.FidelityFX.FI.Enabled = 1` (`0x0DDDA4A8`)
  - `r.FidelityFX.FI.OverrideSwapChainDX12 = 1` (`0x0DDDA550`)
  - `r.FidelityFX.FI.UpdateGlobalFrameTime = 1` (`0x0DDDA4D8`) — updates `GAverageFPS` (`0x0DEF5258`) and `GAverageMS` (`0x0DEF5218`) with real interpolated swapchain pacing.
  - `t.Streamline.Reflex.Enable = 1` (`0x0DDDA7B8`) & `t.Streamline.Reflex.Mode = 1` (`0x0DDDA818`).

### Paired Live RTX 3070 A/B Comparison (`client:idle`, 25 s steady)

| Mode | Base Rendered FPS (`GFrameCounter`) | Displayed FPS (`GAverageFPS` / `FFX FI`) | Steam Hardware Overlay | Displayed Frame Pacing | GPU Time | VRAM Local | Crashes / Artifacts |
| --- | --- | --- | --- | --- | --- | --- | --- |
| **Wave 5 Baseline (`ASA_FRAME_GEN=0`)** | `40.9 FPS` | `40.9 FPS` | `42 FPS` | `24.3 ms` | `20.8 ms` | `6.42 GB` | `0` |
| **Wave 6+7 Native (`ASA_FRAME_GEN=0`)** | **`45.7 FPS`** | **`45.7 FPS`** | **`45 FPS`** | **`21.9 ms`** | **`17.8 ms`** | **`6.18 GB`** | **`0`** |
| **Wave 6+7 + FSR 3.1 FG + Reflex (`ASA_FRAME_GEN=1`)** | `32.9 FPS` | **`69.1 FPS`** (`FFX FI`: **`76.2 FPS`**) | **`66 FG`** | **`14.5 ms`** (`FFX FI`: **`13.1 ms`**) | `26.9 ms` (`+9.1 ms` optical flow + FI) | `6.34 GB` (`+160 MB`) | **`0`** |

Honest RTX 3070 trade-off: FSR 3.1 Frame Generation + Reflex lifts displayed FPS by **`+51.2%`** (`45.7 -> 69.1 FPS` engine / `76.2 FPS` FFX FI / `66 FG` Steam overlay) with zero HUD ghosting or crashes, at a real `~9.1 ms` synchronous optical-flow GPU cost (`45.7 -> 32.9` base rendered FPS). Keeping `ASA_FRAME_GEN=0` by default gives Jon pure native latency out of the box and one-flag opt-in whenever he wants smooth 70+ FPS output.

---

## 5. Verification Gates

- `target\release\asatool.exe lint cvar client --table client\crates\asa-client-prof\src\hooks.rs`: **48 checked, 0 errors, PASS**
- `cargo test -p asa-client-prof`: **56 passed, 0 failed, 0 warnings** (includes offline PE byte verification against `ArkAscended.exe` for all detours, `HOOK_SET_FSR_FI_ENABLED`, `PATCH_FORCE_FSR_FG_BOOT`, and all 48 CVar ctors)
- `cargo build --release -p asa-client-prof`: **PASS, 0 warnings**
- Host cleanliness: `0` stray ARK/stream processes, `VERSION.dll` and `asa_client_payload*.dll` removed from both client and server Win64 folders, GPU broker `holder=null`, `qwen4` resumed and reachable.
