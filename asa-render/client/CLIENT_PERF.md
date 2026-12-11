# ARK: Survival Ascended (UE 5.8.3) — Unified `[!CanSee] -> Zero Work` Client Performance Ledger (`$speed`, RTX 3070 8 GB)

> **Alignment Rule (Jon 2026-12-08/09 — Zero Visual/Feature Downgrades, No Piecemeal Patches):**
> - **NEVER cut graphics or disable UE5 features** (`r.VolumetricCloud=0`, disabling Lumen GI/Reflections, replacing shadows with flat lighting, or experimental blocky cloud CVars like `r.VolumetricCloud.EmptySpaceSkipping=1` / `r.VolumetricRenderTarget.Mode=0` are **REJECTED** and enforced by compile/runtime checks in [`visibility.rs`](crates/asa-client-prof/src/visibility.rs) & [`hooks.rs`](crates/asa-client-prof/src/hooks.rs)).
> - **One Universal Architecture, Zero Band-Aids:** Every optimization derives from one invariant across all **5 domains** — **Data, Position, Computations, Graphics, Animations** — driven by [`VisibilityOracle`](crates/asa-client-prof/src/visibility.rs) (`VisMask` 6-bit bitfield): if no camera, visible shadow frustum, visible Lumen bounce shell, active local player/mount, or interaction radius can observe it (`VisMask == 0`), EVERY domain performs strictly ZERO work on it.
> - **Permanent 1-Command Measurement Tool (`$speed` Step 2):**
>   ```
>   bun tools/perf.ts --live                                             # Live session + :8088/stats + diff vs Phase 4A + asatool RVA lookup + anomaly flags
>   bun tools/perf.ts --diff --baseline bench-stock-hooks0 --target bench-native-hooks1
>   bun tools/perf.ts --latest [--json]
>   ```
> - **Full `$speed` 200 FPS (`5.0 ms`) Physics-Floor, Assumption Audit & Ranked 6-Wave Roadmap:** [`docs/SPEED_200FPS_ANALYSIS.md`](../docs/SPEED_200FPS_ANALYSIS.md).
> - **Forensic 5-Domain Audit & Phase 4A Report:** [`docs/VISIBILITY_ARCHITECTURE.md`](../docs/VISIBILITY_ARCHITECTURE.md), [`docs/PHASE4_CLIENT_PERF_AUDIT.md`](../docs/PHASE4_CLIENT_PERF_AUDIT.md).

**Headline Number (User-Felt Metric — `1920×1080` High `sg.*=2`, Volumetric Clouds + Lumen GI/Refl + Shadows + Nanite ALL 100% ON):**
- **Hardware:** NVIDIA GeForce **RTX 3070** (`20.31 TFLOPS` FP32, `81.3`/`162.5 TFLOPS` FP16 Tensor, **`448 GB/s`** GDDR6, `8,018 MiB` VRAM, **`6,449–7,250 MiB`** live DXGI local budget) + **AMD Ryzen 9 3900X** (`12C/24T`, `64 GB` RAM).
- **Measured Now (`2026-12-09`):**
  - Stock UE `5.8.3` High (`bench-stock-hooks0`): **`46.7 FPS`** (`21.4 ms` p50, `20.4 ms` GPU, `41.7` 1% low, `5,927 MiB` VRAM, `5,177 MB` WS, `100%` TSR).
  - Phase 4A Beach (`bench-native-hooks1`): **`57.2 FPS`** (`17.5 ms` p50, `16.3 ms` GPU, `48.3` 1% low, `0` hitches, `5,677 MiB` VRAM, `4,771 MB` WS, `100%` Tensor DLSS).
  - Live `thin_mp-remote` (`4cf4bf8`, active gameplay + `--virtual-ucas`): **`45.4–47.2 FPS`** (`20.7–22.5 ms` p50, `17.3–19.2 ms` GPU, `27.6–29.4` 1% low, `5,500–5,913 / 6,577 MiB` VRAM = `89.9%` pressure, `6,280–6,391 MB` WS, **`134.5–151.5 MB/s` `vucas` thrash / `40.2×` read amp**, `mem_patches=0`).
- **Honest Zero-Downgrade Physics Floor to `200 FPS` (`5.0 ms`):**
  - **Native-rendered real frames inside binary-patched UE `5.8.3`:** **`~100–125 FPS` (`8.0–10.0 ms`)** at DLSS Quality (`66.7%`) and **`~125–155 FPS` (`6.5–8.0 ms`)** at DLSS Balanced/Performance (`58–50%`), `<= 3.8–4.0 GiB` Local VRAM, `<= 4.4 GB` WS, **`< 2.0 MB/s` steady streaming** (`~1.1×` amp).
  - **`200–240 FPS` displayed (`4.2–5.0 ms` pacing) on RTX 3070 today (Jon's call — Wave 6B):** `100–125 FPS` real base + compiled-in **FSR 3.1 Frame Generation (`r.FidelityFX.FI.Enabled=1` @ `0x0DDDA4A8`)** + NVIDIA Reflex (`t.Streamline.Reflex.Mode=1` @ `0x0DDDA818`).

---

## 1. Stage-by-Stage `$speed` Physics Floor Summary (Full Math in [`docs/SPEED_200FPS_ANALYSIS.md`](../docs/SPEED_200FPS_ANALYSIS.md))

Measured RTX 3070 scaling law (`ASA_GPU_PASS_PROBE=1`): **`GPU_ms(s) = 11.30 ms (fixed) + 13.63 ms × s²`** (`65%` of GPU time at DLSS Quality is resolution-independent!).

| Stage (ALL UE5 Features 100% ON) | Now (Phase 4A -> Live) | Zero-Downgrade Floor (RTX 3070) | Gap × | Primary Lever |
| --- | ---: | ---: | ---: | --- |
| **Streaming I/O (`virtual_ucas` + `:8088`)** | **`134.5–151.5 MB/s`** (`40.2×` amp, `541–634 µs` p50) | **`0.5–2.0 MB/s`** (`~1.1×` amp, `< 5 µs` p50) | **`75–270×`** | **Wave 1:** `FramesForFullUpdate=5`, boot `IoCache=128 MB`, in-process `mmap` CAS |
| **Volumetric Clouds (`Mode=1` full-res)** | **`3.36–4.50 ms`** | **`0.55–0.75 ms`** (async) | **`5.5–6.1×`** | **Wave 4:** Exact 8×8 `FurthestHZB` tile early-out in `FRenderVolumetricCloudRenderViewCS` (`0x04212F90`) |
| **Shadows (CSM/VSM + DFS)** | **`3.21–5.50 ms`** (`+171–400 MiB`) | **`0.35–0.55 ms`** | **`6.0–10.0×`** | **Wave 5:** Static far-cascade cache + `<0.5 px` `WPODisableDistance` (`0x0DDD3D68`) |
| **Nanite VisBuffer, Early-Z & BasePass** | **`5.8–9.5 ms`** | **`1.6–2.2 ms`** (Q) / **`1.0–1.4 ms`** (P) | **`3.6–4.3×`** | **Wave 2 + 6:** D3D12 timestamp profiler (`0x038CECD0`) -> cut masked-foliage overdraw |
| **Lumen GI & Reflections** | **`2.0–4.0 ms`** (`+414 MiB`) | **`0.60–0.90 ms`** (async) | **`3.3–4.4×`** | **Wave 6:** `LumenScreenProbeGather` (`0x03D32EC0`/`0x03D34BF0`) temporal amortization + card sharing |
| **Fog, Water, ContactShadows, Post** | **`1.4–2.4 ms`** | **`0.35–0.55 ms`** | **`3.8–4.4×`** | Depth-clamped froxels + HZB translucency + fused post CS |
| **Tensor DLSS CNN (`Preset C`)** | **`0.85–1.15 ms`** | **`0.55–0.75 ms`** | **`1.4–1.5×`** | Near Ampere Tensor floor (already optimal vs Transformer J/K `-1.0 ms`) |
| **CPU Threads (`GT / RT / RHI`)** | **`11.2 / 8.1 / 5.6 ms`** live | **`<= 2.2 / 1.5 / 0.8 ms`** | **`2.5–7.0×`** | Kill `vucas` stalls + off-screen ticks + RHI `QueryHeap`/`Reset`/`Barrier` churn |
| **VRAM Local / Spill / WS RAM** | **`5,913 / 471 MiB` / `6,391 MB`** | **`3,000–3,400 / <=128 MiB` / `<=3,800 MB`** | **`1.8–3.5×`** | **Wave 3:** Pre-boot 15 `mem_fixes` in loader + demand-page `866 MB` `FShaderCodeLibrary` (`0x03934F30`) + hysteresis mip demotion |

---

## 2. Verified Lessons & Rejected / Removed CVars (Do NOT Re-Introduce!)

- **`r.VolumetricCloud.EmptySpaceSkipping=1` (`0x0DDD4420`) & `r.VolumetricRenderTarget.Mode=0` (`0x0DDD47D0`):** **REMOVED in `83a17f6`.** UE5's experimental `4×4` ESS grid and quarter-res `Mode=0` caused visible blocky blue 4×4 cloud tiles. Replaced by Wave 4's exact per-tile `FurthestHZB` early-out at full `Mode=1` resolution.
- **`r.VolumetricFog.ConservativeDepth` (`0x011F91B0`):** **REMOVED in `83a17f6`** (UE5 `[Experimental]` help string).
- **`r.Streaming.DropMips=2`, `r.Streaming.MaxTempMemoryAllowed=24`, `r.RenderTargetPoolMin=128`, `r.Streaming.PoolSizeForMeshes=768`, `s.IoDispatcherCacheSizeMB=2`:** **REMOVED in `4cf4bf8`** after live proxy proof showed instant behind-camera eviction drove `25.35 GB` re-reads in 3 min (`140–259 MB/s` camera-turn thrash). Replaced by Wave 1 (`FramesForFullUpdate=5` + boot `IoCache=128 MB` + in-process `mmap` CAS) + Wave 3 (hysteresis mip demotion).
- **`r.Nanite.AsyncRasterization.ShadowDepths=1`, `r.VolumetricRenderTarget.Mode=3`, `r.EarlyZPass=2`:** **REJECTED in Phase 4A** (measured GPU/RT regressions).
- **`r.D3D12.PreferredBarrierImplementation=0/2` (Enhanced Barriers), `r.Shadow.Virtual.DynamicHZB=1`, `r.SceneDepthHZBAsyncCompute=1`:** **REJECTED in Wave 9** (live hidden RTX 3070 proofs on `ArkHiddenBench`: Enhanced Barriers regressed GPU `+4–6 ms` & exploded `rdg_sync_clear_ms` `1.94 -> 4.8–11.5 ms`; `DynamicHZB=1` regressed `+0.60 ms` / `+21 MB`; `SceneDepthHZBAsyncCompute=0` beat `=1` by `-0.20 ms` GPU / `-0.18 ms` RT / `-0.15 ms` RHI across both rounds).
- **Skipping `discord_partner_sdk.dll` / `amd_fidelityfx_loader_dx12.dll`:** **REJECTED in Phase 4A** (PE Delay Imports; skipping threw `0xC06D007E`).

---

## 3. Client Architecture Built & Verified (`crates/asa-client-loader` + `crates/asa-client-prof`)

- **`asa-client-loader` (`VERSION.dll`):** Hot-reloadable 17-export `VERSION.dll` proxy covering `100%` of `System32\version.dll` (fixing `_nvngx.dll` `0xBAD00002` and unlocking real Tensor DLSS), atomic hook registry, persistent `vucas` bridge (`10` Win32 IAT hooks), and zero-retravel DLL hot-swap (`tools/ship.ts`).
- **`asa-client-prof` (`asa_client_payload.dll`):** `-NoBattlEye` + PE64 identity gate, inline x64 trampolines (`ApplySettings`, `SetResolutionScaleNormalized`, `EnableDLSS`, `UShooterEngine::Tick`, `dtNavMesh::init`), ABI-transparent DLSS/NGX/TSR frame counters, 15 boot-time `mem_fixes`, `mem_audit`, `vram.rs` (`IDXGIAdapter3`), 40 Hz `.pdata` stack unwinder (`GT` + `RT` + `RHI`), `invariants.rs` trap, and `visibility.rs` 5-domain `VisibilityOracle`.
- **`tools/perf.ts` (+ `tools/perf.test.ts`):** Permanent 1-command `$speed` perf diff, stage breakdown, `:8088/stats` proxy telemetry, `asatool fn client` hot-leaf RVA resolver, and automatic anomaly detector (`THRASH`, `VRAM_SPILL`, `VRAM_PRESSURE`, `TSR_FALLBACK`, `HITCHES`, `MEM_PATCHES_OFF`, `READ_AMP`).

---

## 4. Experiment Ledger (Live Measured on RTX 3070, `1920×1080` High `sg.*=2`, Clouds+Lumen+Shadows+Nanite ALL ON)

| Run ID | Profile / Change (ALL UE5 Features ON) | Mean FPS (`ms`) | p50 / p95 (`ms`) | 1% Low FPS | Hitches (`>25ms`) | GT / RT / RHI / GPU (`ms`) | Local VRAM / Spill (`MiB`) | WS / Priv (`MB`) | Status / Notes |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| `2026-12-09` Phase 3D A | Stock High (`85%` TSR, `ASA_CLIENT_HOOKS=0`) | `46.01` (`21.73`) | `21.74 / 23.51` | `38.78` | `14` | `9.46 / 4.57 / 3.18 / 20.65` | `5,910 / 301` | — | Paired baseline |
| `2026-12-09` Phase 3D B | 4 hooks + 32 CVars (`66.7%` TSR — DLSS broken `0xBAD00002`) | `53.11` (`18.83`) | `18.74 / 21.78` | `39.34` | `15` | `11.81 / 6.50 / 3.87 / 17.19` | `5,725 / 290` | — | Superseded by Phase 4A |
| `2026-12-09` Phase 3D vucas | Same + `$0` SteamPipe CDN (`1.93 GB`, `89.4%` hit, `0` err) | `52.83` (`18.93`) | `19.03 / 21.07` | `36.09` | `3` | `12.99 / 6.07 / 4.28 / 17.28` | `5,074 / 306` | — | Live thin-client proof |
| `2026-12-09` Phase 4A Stock | Paired stock (`bench-stock-hooks0`, `85%` TSR `0/1646` DLSS) | `46.73` (`21.40`) | `21.38 / 22.87` | `41.66` | `2` | `7.62 / 4.05 / 2.81 / 20.42` | `5,927 / 301` | `5,177 / 10,814` | Paired A/B baseline (`perf.ts`) |
| `2026-12-09` Phase 4A Hooks | **17-export `VERSION.dll` fixing Tensor DLSS (`2,299/0`!)** + 15 `mem_fixes` (`bench-native-hooks1`) | **`57.19` (`+22.4%`)** | **`17.53 / 18.93`** | **`48.26` (`+15.8%`)** | **`0` (`-100%`)** | `8.15 / 4.05 / 3.32 /` **`16.26` (`-20.4%`)** | **`5,677 / 274`** | **`4,771 / 10,380`** | Kept (`0` crashes, zero downgrade) |
| `2026-12-09` Live `4cf4bf8` | Live `thin_mp-remote` (active play, `100%` DLSS `945/0`, `tex=3200`, `mesh=-1`, `mem_patches=0`, `vucas=134.5–151.5 MB/s` / `40.2×` amp) | `45.4–47.2` (`20.7–22.5`) | `20.7 / 26.6` | `27.6–29.4` | `100` *(4 win)* | `11.2 / 8.1 / 5.6 / 17.3` | `5,913 / 471` (`89.9%`!) | `6,391 / 11,307` | **Active `$speed` baseline** — flagged `THRASH`, `READ_AMP`, `VRAM_PRESSURE`, `MEM_PATCHES_OFF` |
| `2026-12-10` Wave 9 Hidden A/B | Hidden `ArkHiddenBench` (`35/35` checks, `0` Default windows, `0` L2 traps; Stock DLSS vs Tier-0+T1 Patched, `HZBAsync=0`, Bindless GC `600->60`, ReservedHeap `16->4 MB`; see [`docs/SPEED_WAVE9_PROOF.md`](../docs/SPEED_WAVE9_PROOF.md)) | `38.74 -> 32.59` (`B1: 37.00`) | `25.38/31.10 -> 31.16/33.88` | `28.72 -> 27.41` | — | `9.41/6.21/5.27/22.30 -> 9.63/6.00/5.21/27.86` | `5,879/348 -> 6,512/302` (`-45 MB` spill) | `7,194 -> 6,891` (`-303 MB` WS) | **Root-cause exposed:** `AdjustTexturePoolSizeBasedOnBudget=0` hit `93.7%` WDDM VRAM cliff (`+634 MB`); CPU `-14.4%`, RT `-3.4%`, WS `-303 MB`, L3 8×8 tile diff PASS (`0/32400`) |
| `2026-12-10` Wave 10 VRAM Hysteresis A/B | Hidden `ArkHiddenBench` (`35/35` checks, `0` Default windows, `0` L2 traps, `0` strays, `VERSION.dll` removed; `aad425a` hysteresis controller, `4c2bfc0` grind; see [`docs/SPEED_WAVE10_PROOF.md`](../docs/SPEED_WAVE10_PROOF.md)) | **`37.35 -> 40.14` (`+7.5%`)** | `26.20/33.01 -> 24.88/27.26` | **`26.74 -> 33.24` (`+24.3%`)** | `711 -> 534` | `10.65/6.16/5.21/23.28 -> 10.55/5.94/5.02/` **`20.62` (`-2.66`)** | `5,674/354 -> 6,235/302` (`79.6% -> 88.3%` mean, **`90.2%` peak**) | `6,726 -> 5,862` (`-864 MB` WS) | **Speed + L3 PASS, VRAM gate FAIL (`90.2% > 88%`):** controller removes stock tex sawtooth (`382–1,756 MB`) but pins at `min_pool_mb=1200` floor after 1 shrink; remaining pressure is non-texture-pool VRAM. Clouds pass `+4.12 ms` despite frame GPU `-2.66 ms` (open) |

---

## 5. Ranked Next Engineering Waves (Ready to Execute)

1. **Wave 1 — Kill `135–151 MB/s` (`40.2×` Amp) Streaming Thrash + In-Process `mmap` CAS:** Revert `r.Streaming.FramesForFullUpdate` `1 -> 5` (`0x0DDB2290`), apply `s.IoDispatcherCacheSizeMB=128` at boot, map CAS read-only in-process (`634 -> <6 µs`). **Est: `-130–150 MB/s` I/O, `-2.5–4.0 ms` RT/GT, `+8–12 FPS` live.**
2. **Wave 2 — Exact Per-Pass D3D12 GPU Timestamp Profiler:** 256-slot `D3D12_QUERY_HEAP_TYPE_TIMESTAMP` ring at `FRDGBuilder::Execute` (`0x038CECD0`) / `D3D12Submission` (`0x0497EFF0`). **Est: splits the remaining `8–14 ms` GPU black box at `<0.05 ms` overhead.**
3. **Wave 3 — Pre-Boot `mem_fixes` in Loader + Demand-Page `866 MB` `FShaderCodeLibrary` (`0x03934F30`) + Hysteresis Mip Eviction:** Restores `mem_patches=15` on hot-reload + 10 s behind-camera mip hysteresis. **Est: `-1.2–1.6 GiB` VRAM, `-200 MiB` spill, `-1.2–1.6 GB` WS.**
4. **Wave 4 — Zero-Downgrade Volumetric Cloud `FurthestHZB` Tile Early-Out:** Exact 8×8 depth early-out in `FRenderVolumetricCloudRenderViewCS` (`0x04212F90`) at full `Mode=1` resolution. **Est: `-1.5–2.3 ms` GPU, `0` artifacts.**
5. **Wave 5 — Shadow Static Far-Cascade Caching & `<0.5 px` WPO Invalidation Fix:** `r.Shadow.Virtual.Clipmap.WPODisableDistance` (`0x0DDD3D68`) + 3-frame dirty-sun far-cascade caching. **Est: `-1.5–2.5 ms` GPU, `-80–120 MiB` VRAM.**
6. **Wave 6 — Lumen `ScreenProbeGather` (`0x03D32EC0`/`0x03D34BF0`) Amortization + RHI Batching + Optional FSR 3.1 FG (`0x0DDDA4A8`):** Pushes real frames to **`100–125 FPS` (DLSS Q)** / **`125–155 FPS` (Bal/P)**, and (with Jon's call on FSR 3.1 FG + Reflex) **`200–240 FPS` displayed (`4.2–5.0 ms`)**.
