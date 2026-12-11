# ASA Phase 3D — Live RTX 3070 Native DLSS/`[!CanSee]` A/B Proof & Virtual `.ucas` `$0` Steam-CDN Streaming Proof

**Date:** 2026-12-09  
**Host Hardware:** Jon's PC — NVIDIA GeForce RTX 3070 8 GB (`8,018 MiB` dedicated, `7,250 MiB` DXGI local budget), AMD Ryzen 9 3900X (12C/24T), 64 GB RAM, `1920×1080`  
**Game Build:** `ArkAscended.exe` (ARK `98.15`, UE `5.8.3`, Steam BuildID `26821536`, PE `TS=0x8B49AECB`, `SizeOfImage=0x0EE81000`, `EP=0x0A6E388C`)  
**GCP Spend:** `$0.00` (100% local RTX 3070 via GPU Tenant Broker + Valve SteamPipe CDN)

---

## 1. Compute RTX 3070 GPU Tenant Broker Integration (`http://127.0.0.1:3778`)

Wired the live Compute RTX 3070 GPU Tenant Broker directly into [`client-seed/launch-mp-thin.ts`](../client-seed/launch-mp-thin.ts) with full offline unit coverage in [`client-seed/launch-mp-thin.test.ts`](../client-seed/launch-mp-thin.test.ts) (`10/10` passing):

- **Broker-First Lease Strategy (`evaluateGpuAccess`):**
  1. Queries `GET http://127.0.0.1:3778/status` (`COMPUTE_GPU_BROKER_URL`).
  2. Respects Tier 0 (`jonGame != null` -> immediately blocks so Jon's gaming is never interrupted).
  3. Detects inherited leases (`holder.id === process.env.COMPUTE_JOB_ID` -> `broker-inherited`, avoids nested `compute run` 409 conflict).
  4. When card is free (`holder === null`), wraps `ArkAscended.exe` launch via `compute run --need rtx3070 -- <exe> <args...>` (`compute-run-rtx3070`), cleanly yielding resident Qwen4 (`strata-poly`) and auto-resuming it on exit.
  5. Falls back to `nvidia-smi` free-VRAM gate (`>= 5,000 MiB`) **only** if the broker is unreachable (`direct-vram-fallback`).
- **Live Broker Verification:**
  - Yield-to-grant latency measured during Phase 3D runs: **`120 ms`** (warm broker, `qwen4` freed VRAM in **`0.03 s`** to `414 MiB` used / `7.6 GB` free) up to `2.0–4.7 s` when Qwen4 was unloading from active state.
  - Exit-to-resume trigger latency: **`84 ms`** (`qwen4-09-obl-iq4-poly-q8ple` reloaded cleanly to `"state": "loaded"` in `7.72 s`, `error: null`).
  - Verified post-run broker state (`compute gpu status`): `card free`, `tenant qwen4 6.5 GB: loaded`, `0` stray processes, Jon's `pakchunk99-Windows.ucas` (`59,049,790,432 B`) completely untouched on disk.

---

## 2. Live RTX 3070 Zero-Downgrade A/B Benchmark (`TheIsland_WP`, `1920×1080` High `sg.*=2`)

**Zero-Downgrade Invariant:** Volumetric Clouds, Volumetric Fog, Lumen GI, Lumen Reflections, Virtual Shadow Maps (VSM), and Nanite stayed **100% ON** in every run (`validate_client_cvar_table()` enforced at compile/test and runtime).

**Methodology:** Back-to-back paired runs in one continuous RTX 3070 broker lease (`0.4/8.0 GB` VRAM at start, `t.MaxFPS=0`, `r.VSync=0`, `sg.*=2` High, `ScreenPercentage=1.000000`, `FrameGenerationMethod=0`, `SuperResolutionSystem=0` so zero fake interpolated frames or FSR3 auto-downscale distorted real rendered FPS), event-driven character spawn onto South Zone 1 beach, `28 s` post-spawn streaming & DX12 PSO settle, then `7` steady 5-second windows (`35 s`). Read-only CVar telemetry (`hooks::refresh_readonly_cvar_snapshot`) enabled live CVar verification even in the zero-patch `ASA_CLIENT_HOOKS=0` baseline.

| Metric (`TheIsland_WP` Beach, `1920×1080` High, All UE5 Features ON) | **A: Stock (`ASA_CLIENT_HOOKS=0`)** | **B: Native Hooks + DLSS Q (`ASA_CLIENT_HOOKS=1`)** | Delta (B vs A) |
| --- | ---: | ---: | ---: |
| **Steady Windows / Total Frames** | `7` / `1,612` | `7` / `1,876` | `+264` frames |
| **Mean FPS** | `46.01` | **`53.11`** | **`+15.4%`** |
| **Mean Frame Time** | `21.73 ms` | **`18.83 ms`** | **`-2.90 ms` (`-13.3%`)** |
| **p50 / p95 Frame Time** | `21.74 / 23.51 ms` | **`18.74 / 21.78 ms`** | **`-13.8%` p50 / `-7.4%` p95** |
| **1% Low FPS** | `38.78` | **`39.34`** | `+1.4%` |
| **Hitches (`>25 ms`)** | `14` | `15` | `+1` (`0` crashes) |
| **GT / RT / RHI / GPU (`ms`)** | `9.46 / 4.57 / 3.18 / 20.65` | `11.81 / 6.50 / 3.87 /` **`17.19`** | **`-3.46 ms` GPU (`-16.8%`)** |
| **Local VRAM / Budget (`MiB`)** | `5,910.1 / 7,052.5` | **`5,724.9 / 7,057.6`** | **`-185.2 MiB` VRAM** |
| **NonLocal PCIe Spill (`MiB`)** | `293.3` | `289.3` | `-4.0 MiB` |
| **Live `r.ScreenPercentage`** | `85.0%` (`1.0 × 85.0` stock cap) | **`66.7%`** (locked DLSS Quality) | Stuck (`0` post-spawn reset) |
| **Live `r.NGX.DLSS.Enable` (`dlss_sup`)** | `0` (`true`) | **`1`** (`true`) | Stuck (`dlss_blocks=1`) |
| **Live `fsr_en` / `fsr_fi` / `aa_method`** | `0` / `0` / `4` | `0` / `0` / `4` | Zero FSR/FI conflict |
| **Live `[!CanSee]` CVars (`hzb` / `cloud_ess` / `cloud_async` / `lumen_refl_async` / `lumen_cull_ug` / `anim_budget` / `mesh_pool_mb`)** | `0 / 0 / 0 / 0 / 0 / 0 / -1` | **`1 / 1 / 1 / 1 / 1 / 1 / 768`** | **All 32 stuck (`ce=65`, zero drift)** |
| **Hook Counters (`installed` / `apply` / `res_ovr` / `dlss_blk` / `enforces`)** | `0 / 0 / 0 / 0 / 0` | **`4 / 1 / 3 / 1 / 65`** | Zero drift after initial enforce |
| **Crashes / Visual Downgrades** | `0` / `0` | **`0` / `0`** | Verified via 1080p screenshots |

### Key Forensic Findings from Live A/B Profiling
1. **Why Earlier Stock Runs Reported `64–70 FPS` Before Live CVar Readback Existed:** Adding read-only CVar telemetry to `ASA_CLIENT_HOOKS=0` revealed that Jon's saved `GameUserSettings.ini` had `ScreenPercentage=0.500000` (`0.5 × 85.0 = 42.5%`, i.e., `816×459` blurry TSR/FSR) and `FrameGenerationMethod=-1` (FSR3 2× Frame Interpolation). With Jon's untouched INI, `ASA_CLIENT_HOOKS=0` rendered at `42.5%` (`52.02` real FPS / `87` Steam FG FPS, `105` hitches), whereas `ASA_CLIENT_HOOKS=1` locked **`66.7%` (`2.46×` higher internal pixel count!)** and still delivered **`55.38` real FPS / `115` Steam FG FPS** with dramatically sharper foliage and clouds.
2. **Never Fight `r.FidelityFX.FI.Enabled` at 1 Hz:** Testing `r.FidelityFX.FI.Enabled=0` inside the 1 Hz GameThread watchdog caused `cvar_enforces` to climb `+1/sec` (`69 -> 102`) and induced 35 ms DX12 swapchain flushes (`200+` hitches). Keeping `fsr_en`/`fsr_fi` as read-only telemetry in `hooks.rs` eliminated all drift (`ce=65` flat) and restored smooth frame pacing.
3. **100% GPU-Bound on RTX 3070 (`17.19 ms` GPU vs `11.81 ms` GT):** `.pdata` 40 Hz GameThread sampling confirms `32.0%` leaf time in Streamline/Reflex GPU pacing (`0x04C2772F`) + `7.0%` in `FEventWin::Wait` (`0x0174F796`). Reaching `85–120+ FPS` with all UE5 features ON requires Phase 4 GPU pass hooks (`FurthestHZB` volumetric cloud tile early-out + native C++ `VisibilityOracle` culling of unseen Lumen/VSM passes).

---

## 3. Live In-Game Virtual `.ucas` `$0` Steam-CDN Streaming Proof (`virtual_ucas.rs`)

Ran `ArkAscended.exe TheIsland_WP -NoBattlEye -NoHangDetection` via `compute run --need rtx3070` with:
- Upstream `$0`-GCP Valve SteamPipe CDN origin: `client-seed/on-demand-cdn.ts` on `127.0.0.1:8089` (`202,950` Depot 2399831 chunks)
- Persistent bounded disk+RAM LRU proxy: `asa-client-stream.exe proxy` on `127.0.0.1:8088` (`3 GiB` disk CAS + `128 MiB` RAM LRU, `--force-origin`)
- Client IAT Range bridge: `VERSION.dll` (`asa_client_prof.dll`) with `ASA_VIRTUAL_UCAS_URL=http://127.0.0.1:8088/ucas/pakchunk99-Windows`, `ASA_VIRTUAL_UCAS_SIZE=59049790432`, `ASA_VIRTUAL_UCAS_OVERLAY_PATH=.runs/client-proof/pakchunk99-Windows.hdr`, `ASA_VIRTUAL_UCAS_OVERLAY_OFFSET=59049073296`.

### Two Real-World UE 5.8.3 Edge Cases Diagnosed, Fixed & Proven Offline + Live
1. **Synthetic Repacked `FIoContainerHeader` Tail (`11 / 1,991,003` blocks = `717,136 B`):** Read #1 succeeded over Valve SteamPipe CDN (`65,536 B`), then Read #2 requested `EIoChunkType::ContainerHeader` (`entry=21880`, blocks `1,990,992..1,991,002` at offset `59,049,073,296`) which was synthetically rebuilt for the slim container and does not exist in Depot 2399831. Added lazy in-memory `ASA_VIRTUAL_UCAS_OVERLAY_PATH`/`OFFSET` support (handling full-overlay and straddling HTTP+overlay reads cleanly, zero I/O inside `DllMain` loader lock) in [`virtual_ucas.rs`](../client/crates/asa-client-prof/src/virtual_ucas.rs) and proved it offline in `synthetic_overlay_serves_repacked_container_header_and_straddles_cleanly`.
2. **UE 5.8.3 `gc.MaxTimeForFinishDestroyGC = 10.0 s` (`0x0185847E`) During Cold WAN Streaming:** Bit-exact parity verification of all `22,336` cached blocks (`276,431,408 B`) against `pakchunk99-Windows.ucas` confirmed **`0` byte mismatches**. Disassembly of crash RVA `0x0185847E` (`IncrementalPurgeGarbage` called from `0x063CF230` `"Attempted GC & Defrag"`) proved UE 5.8.3 deliberately null-derefs if in-flight async streaming during `LoadMap` exceeds `gc.MaxTimeForFinishDestroyGC` (`0x0D9E79D8`, default `10.0 s`). Setting `gc.MaxTimeForFinishDestroyGC=120` + `-NoHangDetection` eliminated the crash completely.

### Final Live 3D `TheIsland_WP` Beach Streaming Proof Results (`summary-virtual-ucas.json`)

| Metric | Live Measured Value |
| --- | --- |
| **Spawn Status** | **Full live 3D `TheIsland_WP` South Zone 1 beach** (`1920×1080` High, `52.83 FPS`, `17.28 ms` GPU, `5,074.4 MiB` local VRAM) |
| **Visual Integrity** | **`0` crashes, `0` rainbow textures, `0` missing textures/fonts** (verified on `theisland_virtual_ucas.png`) |
| **`vucas_active` / `vucas_hooks`** | **`true` / `10`** (`KERNEL32.dll` IAT slots) |
| **`vucas_reads`** | **`7,378`** (`7,376` HTTP Range requests to proxy + `2` in-memory `FIoContainerHeader` overlay reads) |
| **`vucas_bytes`** | **`1,931,735,376 B` (`1.80 GiB` / `1.93 GB`)** (`1,933,377,536 B` proxy wire bytes) |
| **`vucas_p50_us` / `vucas_p95_us`** | **`1,220 µs` (`1.22 ms`; `435–627 µs` during LRU bursts) / `95,014 µs` (`95.0 ms` on cold Valve CDN)** |
| **`vucas_errors`** | **`0`** |
| **Proxy Persistent LRU Hits / Misses** | **`96,528` hits** (`24,032` RAM + `72,496` disk = `1.84 GB`) vs **`11,415` live Valve SteamPipe CDN misses** (`1,546` coalesced fetches, **`419.12 MB`** live Valve CDN) |
| **LRU Hit Rate** | **`89.42%`** (`56,983` resident blocks = `1.37 GB` / `3.22 GB` CAS cap, `0` evictions, `0` corrupt rejects) |
| **Concurrent Native Hooks (`hooks_installed=4`)** | `screen_pct=66.7%`, `dlss_en=1`, `hzb=1`, `cloud_ess=1`, `cloud_async=1`, `lumen_refl_async=1`, `lumen_cull_ug=1`, `anim_budget=1`, `mesh_pool_mb=768` |

---

## 4. Verification & Test Suite

- `cargo test --manifest-path client/Cargo.toml`: **38/38 passed** (`30/30` `asa-client-prof` including PE64 prologue/ctor/IAT verification + synthetic overlay straddle test + DXGI RTX 3070 query; `8/8` `asa-iostore`).
- `bun test client-seed/launch-mp-thin.test.ts`: **10/10 passed** (`78` assertions covering CLI args, GPU Tenant Broker lease/inherit/Jon-gaming/fallback paths, VRAM gate, INI apply/restore, and virtual `.ucas` + overlay env wiring).
