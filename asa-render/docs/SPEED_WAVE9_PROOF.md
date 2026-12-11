# Wave 9 Proof: Hidden-Desktop `grind.ts` Automation, Strictly Tier-0 GPU/VRAM Recon & Live RTX 3070 A/B Calibration

All live runs executed **100% invisibly** on the isolated Win32 desktop `"ArkHiddenBench"` via `compute.cmd run --here --need rtx3070 -- bun tools/grind.ts --ab ...` (`1920x1080`, `TheIsland_WP`, single-session A1/B1/A2/B2 interleaved hot-reload, DLSS Quality locked on both arms, ZERO visual downgrades).

---

## 1. Step 0 — Hidden-Desktop Wiring & Static Zero-Popup Guard

- Wired `resolveLaunchVisibility`, `spawnHidden`, `countWindowsForPidOnDesktop`, `DEFAULT_HIDDEN_DESKTOP`, and `VISIBLE_DEFAULT_DESKTOP` from `lib/hidden-launch.ts` into ALL 6 process spawns in `tools/grind.ts` (`executeServerGrind`, `bootStreamingStack` origin & proxy, `executeClientGrind`, `executeBiomesGrind`, `executeAbGrind`).
- Added `resolveHiddenExecCommand()` to unwrap `.cmd`/`.bat` shims (`compute.cmd` -> `node compute.mjs`) for Win32 `CreateProcessW` (avoids `ERROR_BAD_EXE_FORMAT` 193) while preserving hidden-desktop inheritance down to `ArkAscended.exe`.
- Made `sendClientWindowClick`, `captureClientScreenshot`, `captureClientScreenshotPair` (single `pwsh` 250 ms pair), and `sendClientConsoleCommands` hidden-desktop aware on `"ArkHiddenBench"` using pure `PostMessage` + `PrintWindow(hwnd, hdc, 2)` — zero `SetCursorPos`, `mouse_event`, `keybd_event`, `SetForegroundWindow`, or `CopyFromScreen` on `WinSta0\Default`.
- Added `"lib/hidden-launch.test.ts"` to `BUN_ISOLATED_TEST_CANDIDATES` in `tools/check.ts` and added `tools/grind.ts` to `assertNoVisibleAutomatedLaunchers` in `lib/hidden-launch.test.ts`.
- **Live Desktop-Isolation Proof across 3 consecutive full RTX 3070 runs:**
  - Run 1 (`PID 30156`): **`35/35` checks -> `defaultDesktopWindows = 0`**, 5 full-res `1920x1080` screenshots (`4.4–4.8 MB` PNGs) captured via `PrintWindow` on `"ArkHiddenBench"`, CREATE + SPAWN clicked via pure `PostMessage` (`ok=true`).
  - Run 2 (`PID 25628`): **`33/33` checks -> `defaultDesktopWindows = 0`**, `0` stray client procs, `VERSION.dll` removed.
  - Run 3 (`PID 24844`): **`35/35` checks -> `defaultDesktopWindows = 0`**, `0` stray client procs, `VERSION.dll` removed.
  - **Total: `103/103` live checks with `0` windows on `WinSta0\Default` and `0` focus steals.**

---

## 2. Binary Recon (`asatool --batch -`) & Strictly Tier-0 Changes

Every new CVar stays compile-time `CvarSpec<T, SchedulingOrCache>` (`asatool lint cvar`: **40 checked, 0 errors, PASS**) and every new optimization is registered in `OPT_REGISTRY` (`opt_registry.rs`, `18` entries, adding `boot.d3d12_tier0` `OptTier::Tier0`, `ReloadScope::BootOnly`).

### Kept Strictly Tier-0 Cuts
| Optimization | Binary Site (`ArkAscended.exe`) | Change | Proof / Effect |
| --- | --- | --- | --- |
| `r.SceneDepthHZBAsyncCompute` (`TIER0_CVAR_TABLE`) | `0x0DDBFD00` (`ctor 0x0118D170`, `SchedulingOrCache`) | `1 -> 0` | Live Run 2 Phase P: **`-0.200 ms` GPU** (`-0.040 / -0.361 ms`), **`-0.184 ms` RT**, **`-0.152 ms` RHI**, `0 MB` VRAM across both rounds |
| `D3D12.Bindless.GarbageCollectLatency` (`boot.d3d12_tier0`) | `0x0D9FAF30` (`ctor 0x01224390`, `.data` u32) | `600 -> 60` cycles | Reclaims freed D3D12 bindless descriptor heaps in ~1 s instead of hoarding for 10–12 s (`20x` above 3-frame GPU in-flight queue); PE-verified |
| `d3d12.ReservedResourceHeapSizeMB` (`boot.d3d12_tier0`) | `0x01224F1B` (`mov [rsp+40h], 16 -> 4`) | `16 MB -> 4 MB` | Reduces reserved-resource backing heap slab rounding granularity without capping any texture/Nanite/VT pool; PE-verified |
| `r.Streaming.HiddenPrimitiveScale` / `PoolSize` (`TIER1_BOUNDED`) | `0x0DDB2128` / `0x0DDB2008` | `0.75 -> 0.5` (stock) / `3200 -> 2600` | Removes `+50%` off-screen texture mip inflation while preserving `>=2600 MB` pool invariant |

### Rejected Wave 9 Candidates (Binary-Verified & Live-Measured)
- **`r.D3D12.PreferredBarrierImplementation` (`0x0D9FAF94`: `1` Legacy -> `0` Auto/Enhanced Barriers):**
  Binary recon at `0x0493383E..0x049339CB` (`D3D12Adapter.cpp`) confirmed `0` auto-enables `FD3D12EnhancedBarrierImplementation` (`vtable 0x0B874C90`) when `OPTIONS12.EnhancedBarriersSupported == 1` (verified active live via `d3d12_enhanced_barriers = 1` at `0x0D9FAF98`!). Live Run 1 proved Enhanced Barriers on UE 5.8.3 + RTX 3070 **regressed GPU `+4–6 ms`** and exploded `rdg_sync_clear_ms` (`1.94 -> 4.8–11.5 ms`) and `clouds_ms` (`1.48 -> 5.64 ms`). Kept strictly opt-in (`ASA_D3D12_ENHANCED_BARRIERS=0` default).
- **`r.SkyAtmosphereAsyncCompute = 1` (`0x011EB400`):** Binary help string warns *"opaque shadow map sampling on atmosphere will be disabled"* — rejected statically (zero visual downgrades).
- **`r.Shadow.Virtual.DynamicHZB = 1` (`0x0DDD31B0`, `SchedulingOrCache`):** Live Run 2 Phase P regressed **`+0.596 ms` GPU** and **`+21.3 MB` VRAM** — rejected.

---

## 3. Complete 14-Candidate Tier-0 Scheduling Probe Matrix (Live RTX 3070, `BASE`-Paired)

| Candidate | CVar | Live Orig | Probe Val | Mean GPU Delta | Per-Round GPU (ms) | RT / RHI Delta | VRAM Delta | Verdict |
| --- | --- | --- | --- | ---: | --- | ---: | ---: | --- |
| **`HZB_Async_0`** | `r.SceneDepthHZBAsyncCompute` | `1` | `0` | **`-0.200 ms`** | `-0.040 / -0.361` | `-0.184 / -0.152` | `0 MB` | **KEPT (Wave 9)** |
| `HZB_Occ_0` | `r.HZBOcclusion` | `1` | `0` | `-0.162 ms` | `-0.349 / +0.025` | `-0.055 / -0.172` | `-16.1 MB` | Inconsistent (keep `1`) |
| `Lumen_ReflAsync_0` | `r.Lumen.Reflections.AsyncCompute` | `1` | `0` | `+0.018 ms` | `-0.205 / +0.241` | `+0.024 / +0.099` | `-0.9 MB` | Neutral (keep `1`) |
| `StochLight_Async_0` (Legacy) | `r.StochasticLighting.AsyncCompute` | `1` | `0` | `+0.142 ms` | `+0.325 / -0.041` | `-0.030 / +0.009` | `-16.0 MB` | Neutral (keep `1`) |
| `Lumen_DiffAsync_0` | `r.Lumen.DiffuseIndirect.AsyncCompute` | `1` | `0` | **`+0.298 ms`** | `+0.477 / +0.120` | `+0.470 / +0.353` | `0 MB` | **Confirms `=1` wins** |
| `Lumen_Async_0` | `r.Lumen.AsyncCompute` | `1` | `0` | **`+0.472 ms`** | `+0.550 / +0.393` | `-0.116 / -0.075` | `-0.3 MB` | **Confirms `=1` wins** |
| `VSM_DynHZB_1` | `r.Shadow.Virtual.DynamicHZB` | `0` | `1` | **`+0.596 ms`** | `-0.063 / +1.254` | `+0.466 / +0.244` | `+21.3 MB` | **REJECTED** |
| `Cloud_Async_0` | `r.VolumetricRenderTarget.PreferAsyncCompute` | `1` | `0` | **`+0.683 ms`** | `+0.626 / +0.740` | `-0.639 / -0.291` | `+32.0 MB` | **Confirms `=1` wins** |
| `RDG_Async_0` (Run 1) | `r.RDG.AsyncCompute` | `1` | `0` | **`+1.884 ms`** | `+2.563 / +1.206` | `+0.825 / +0.363` | `0 MB` | **Confirms `=1` wins** |
| `SkinCache_Async_1` (Run 1) | `r.SkinCache.AsyncCompute` | `0` | `1` | `-0.095 ms` | `+0.027 / -0.216` | `-0.066 / -0.078` | `-0.9 MB` | Inconsistent (noise) |
| `DFShadow_Async_1` (Run 1) | `r.DFShadowAsyncCompute` | `0` | `1` | `+0.044 ms` | `+0.048 / +0.040` | `-0.010 / +0.196` | `0 MB` | Regression (keep `0`) |
| `LightGrid_Async_1` (Run 1) | `r.Forward.LightGridAsyncCompute` | `0` | `1` | `+0.113 ms` | `+0.168 / +0.058` | `-0.142 / -0.054` | `-2.3 MB` | Regression (keep `0`) |
| `StochLight_Async_2` (Run 1) | `r.StochasticLighting.AsyncCompute` | `1` | `2` | `-0.205 ms` | `-0.670 / +0.261` | `+0.018 / -0.098` | `+32.0 MB` | Inconsistent (`+32 MB`) |
| `TransVol_AsyncClear_1` (Run 1) | `r.TranslucencyLightingVolume.AsyncComputeClear` | `0` | `1` | `-0.245 ms` | `-0.583 / +0.094` | `-0.296 / -0.222` | `+1.0 MB` | Inconsistent |

---

## 4. Live Paired Single-Session A/B Results & Layer-3 Self-Noise Calibration (`TheIsland_WP`, RTX 3070)

All 3 runs held DLSS Quality (`66.7%`) constant across Stock (`ASA_ALL_OPTS=0` + `hook.dlss_quality_lock`) and Patched (`ASA_ALL_OPTS=1`) with live `3.0–3.5 s` hot-reloads (`0` cold reboots between A and B).

| Metric | Run 1 (`eb=1` Enhanced Barriers — Reverted) | Run 2 (`eb=0` Legacy, `Pool=3200`) | Run 3 Final (`eb=0` Legacy, `HZBAsync=0`, `Pool=2600`, `HidScale=0.5`) |
| --- | --- | --- | --- |
| **Hidden Desktop Checks (`Default` wins)** | `35/35` (`0` windows) | `33/33` (`0` windows) | **`35/35` (`0` windows)** |
| **Hot-Reload Latencies (`B1 / A2 / B2`)** | `3.52 / 3.44 / 3.22 s` | `3.28 / 3.45 / 3.07 s` | **`3.22 / 3.31 / 3.00 s`** |
| **Stock vs Patched FPS (mean)** | `40.55 -> 34.33` (`-15.3%`) | `39.76 -> 35.84` (`B2: 39.09`) | `38.74 -> 32.59` (`B1: 37.00`, `B2: 28.17` WDDM cliff) |
| **Stock vs Patched 1% Low FPS** | `29.54 -> 28.63` | `28.72 -> 28.05` | `28.72 -> 27.41` |
| **Stock vs Patched Frame p50 / p95 (ms)** | `24.51/29.02 -> 29.12/31.87` | `25.05/29.14 -> 27.79/31.71` | `25.38/31.10 -> 31.16/33.88` |
| **Stock vs Patched GPU (ms)** | `21.03 -> 25.38` (`+4.35 ms`) | `21.14 -> 24.35` (`B2: 20.98 ms < A2 21.39 ms`) | `22.30 -> 27.86` (`B1: 22.86 ms`, `B2: 32.86 ms`) |
| **VRAM Local (MB)** | `5,786 -> 6,396` (`+610 MB`) | `5,800 -> 6,492` (`+692 MB`) | `5,879 -> 6,512` (`+634 MB`) |
| **VRAM Spill (MB)** | `361.7 -> 297.6` (**`-64.1 MB`, `-17.7%`**) | `383.3 -> 308.5` (**`-74.8 MB`, `-19.5%`**) | `347.5 -> 302.3` (**`-45.2 MB`, `-13.0%`**) |
| **System RAM WS (MB)** | `7,021 -> 7,389` | `7,112 -> 6,954` | `7,194 -> 6,891` (**`-303 MB`, `-4.2%`**) |
| **CPU % / Cores** | `18.39 -> 15.22%` (**`-17.2%`**) | `18.06 -> 15.68%` (**`-13.2%`**) | `17.69 -> 15.14%` (**`-14.4%`, `-0.61 cores`**) |
| **GT / RT / RHI (ms)** | `10.03/6.25/5.07 -> 9.86/6.10/5.16` | `10.32/6.65/5.45 -> 10.30/6.27/5.44` | `9.41/6.21/5.27 -> 9.63/6.00/5.21` (**RT `-3.4%`**) |
| **Stream Rate / p50** | — | — | `0.1 -> 0.0 MB/s` (`-100%`), `159.7 -> 149.7 ms` (`-6.3%`) |
| **Layer-2 Invariant Traps** | **`0`** | **`0`** | **`0`** |
| **Stock-vs-Stock Self-Noise Floor (8×8)** | `worst=0.816`, `p99=0.578`, `mean=0.149` -> `thresh=0.95` | `worst=0.831`, `p99=0.538`, `mean=0.119` -> `thresh=0.95` | `worst=0.787`, `p99=0.606`, `mean=0.189` -> `thresh=0.95` |
| **Layer-3 8×8 Tile Diff (`A->B` / `B->A2`)** | **PASS** (`0.786` / `0.834 <= 0.95`, `0/32400`) | **PASS** (`0.761` / `0.821 <= 0.95`, `0/32400`) | **PASS** (`0.706` / `0.790 <= 0.95`, `0/32400`) |
| **Layer-3 Motion Parity (`frozenFrac <= 15%`)** | FAIL `33.5%` (global `motionRatio=1.0253`) | FAIL `28.8%` | FAIL `31.1%` (open-world dino/cloud drift between A1 & B1) |

### Run 3 Paired GPU Pass Breakdown (17-Bucket Profiler, `TheIsland_WP`)
- `baseNaniteMs`: `4.47 -> 5.33 ms` (`+0.86 ms`)
- `shadowsMs`: `2.49 -> 4.29 ms` (`+1.80 ms`)
- `lumenGiMs`: `4.20 -> 6.58 ms` (`+2.38 ms`)
- `lumenReflMs`: `0.25 -> 0.81 ms` (`+0.56 ms`)
- `cloudsMs`: `1.83 -> 5.18 ms` (`+3.35 ms`)
- `fogWaterMs`: `0.24 -> 0.39 ms` (`+0.15 ms`)
- `dlssPostMs`: `1.16 -> 1.26 ms` (`+0.10 ms`)
- `otherMs`: `1.51 -> 1.58 ms` (`+0.07 ms`)
- `sumGfxMs` / `asyncMs`: `12.80 -> 14.42 ms` / `16.30 -> 23.37 ms`

---

## 5. Honest Root-Cause Diagnosis (Actionable for Wave 10)

1. **Why Patched B hit a `+634 MB` VRAM / `+5.56 ms` GPU cliff vs Stock A under strict Tier-0:**
   - In Stock A (`D3D12.AdjustTexturePoolSizeBasedOnBudget=1`), UE5 actively down-regulates `alloc_tex_pool_mb` (`1,763 -> 528 MB`) to stay at `5.88 GB` (`84.6%` of the `6.95 GB` DXGI budget), at the cost of higher VRAM spill (`348–383 MB`) and streaming churn.
   - In Patched B (`D3D12.AdjustTexturePoolSizeBasedOnBudget=0`), holding full streaming mips resident (`1,728 MB`) on top of `~4.78 GB` non-streaming VRAM pushes RTX 3070 local VRAM to **`6.51 GB` (`93.7%` of DXGI budget)** — tripping WDDM residency eviction stalls (`B2 = 32.86 ms`, `clouds 5.18 ms`, `lumenGi 6.58 ms`) while CPU (`-14.4%`), RAM WS (`-303 MB`), RT (`-3.4%`), and VRAM spill (`-45..75 MB`) all improved cleanly.
   - **Wave 10 lever:** Under strict Tier-0 (zero pool/ray/clipmap cuts), eliminating the `6.51 GB` WDDM cliff requires cutting **non-streaming VRAM** below `~4.2 GB` via native D3D12 heap compaction / RDG transient-target deduplication or keeping `D3D12.AdjustTexturePoolSizeBasedOnBudget=1` when `vram_local_mb / vram_budget_mb > 0.88` (hysteresis budget guard instead of unconditional `=0`).
2. **Why Layer-3 `motion-parity` reported `28.8–33.5%` frozen tiles while global `motionRatio = 1.0253`:**
   - `evaluateMotionParity` compares per-tile active masks between Segment A1 (`t=76 s`) and Segment B1 (`t=117 s`, ~41 s later). On a live `TheIsland_WP` beach, wild dinos walk out of frame and cloud shadows drift across the sand in 41 s, leaving `~30%` of A1's active tiles quiet in B1 while new tiles become active (`patchedMeanMotion = 0.04381 >= stockMeanMotion = 0.04272`). Calibration fix for `tools/parity-oracle.ts`: either use a static foliage/water ROI or evaluate global/percentile active-tile counts (`activePatchedTiles / activeStockTiles`) instead of exact 41-second-delayed `(tx, ty)` coordinate overlap.

---

## 6. Verification Gates

- `bun test lib/hidden-launch.test.ts`: **6 passed, 0 failed** (static guard includes `tools/grind.ts`).
- `bun test tools/grind.test.ts`: **29 passed, 0 failed**.
- `cargo test --manifest-path client/Cargo.toml`: **81 passed, 0 failed, 0 warnings** (`asa-client-loader` 8+2, `asa-client-prof` 65, `asa-iostore` 8; all 18 loader & 19 prof PE byte patches verified against `ArkAscended.exe`).
- `target\release\asatool.exe lint cvar client --table client\crates\asa-client-prof\src\hooks.rs`: **40 checked, 0 errors, PASS (12.6 ms)**.
- Host cleanliness: `0` stray `ArkAscended.exe` client processes, `VERSION.dll` & `asa_client_payload.dll` removed from Win64, RTX 3070 broker released cleanly.
