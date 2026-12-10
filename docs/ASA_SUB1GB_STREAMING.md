# ASA Sub-1 GiB Multi-Container Virtual Streaming

> **Goal:** Shrink ARK: Survival Ascended's on-disk footprint from **`25.593 GiB`** (`212.5 GiB` full Steam install) down to **`0.64–0.76 GiB`** (`2.264 GiB` with `.ucas` virtualization alone, **`0.755 GiB`** with `pakchunk0-Windows.pak` virtualized, **`0.642 GiB`** clean core — matching ASE's `0.37–0.6 GB` core!) using `$0` Valve SteamPipe CDN (`Depot 2399831`, Manifest `2361110110825778296`) and zero visual downgrades.

---

## 1. Exact Byte-by-Byte Disk Audit of Current `25.593 GiB` Slim ASA Install

Measured read-only against `C:\Program Files (x86)\Steam\steamapps\common\ARK Survival Ascended` (`383` files, `27,480,141,590` bytes = **`25.5929 GiB`**) via `bun client-seed/build-pakchunk0-sidecar.ts audit`:

### Every File >= 10 MiB

| Size (Bytes) | Size (MiB) | Share | Relative Path | Virtualization Status |
| ---: | ---: | ---: | --- | --- |
| `24,430,478,336` | `23,298.72` | `88.90%` | `ShooterGame\Content\Paks\pakchunk0-Windows.ucas` | **Virtualizable** (`728,124/728,212` blocks in Depot `2399831` + `5.48 MiB` header sidecar) |
| `1,619,996,098` | `1,544.95` | `5.90%` | `ShooterGame\Content\Paks\pakchunk0-Windows.pak` | **Virtualizable** (`1,587` Depot `2399831` chunks, verbatim 1:1, `0 B` sidecar) |
| `595,539,472` | `567.95` | `2.17%` | `ShooterGame\Content\Paks\pakchunk0optional-Windows.ucas` | **Virtualizable** (`23,811/23,811` blocks, `605` Depot `2399831` chunks, `0 B` sidecar) |
| `245,095,528` | `233.74` | `0.89%` | `ShooterGame\Binaries\Win64\ArkAscended.exe` | Local binary core |
| `85,724,940` | `81.75` | `0.31%` | `ShooterGame\Saved\Cache\Movies\ModSpot99.bk2` | Runtime mod-spotlight cache (not needed for fresh install) |
| `58,830,448` | `56.11` | `0.21%` | `Engine\Plugins\Runtime\Nvidia\DLSS\...\nvngx_dlss.dll` | Local GPU runtime DLL |
| `40,085,776` | `38.23` | `0.15%` | `Engine\Plugins\Runtime\AMD\FSR\...\amd_fidelityfx_framegeneration_dx12.dll` | Local GPU runtime DLL |
| `35,748,577` | `34.09` | `0.13%` | `Manifest_UFSFiles_Win64.txt` | Build file list (not read by game runtime) |
| `28,836,416` | `27.50` | `0.10%` | `ShooterGame\Content\Paks\pakchunk98-Windows.ucas` | **Virtualizable** (`1,238/1,239` blocks in Depot `2399831` + `34.8 KiB` header sidecar) |
| `28,761,864` | `27.43` | `0.10%` | `Engine\Plugins\Runtime\AMD\FSR\...\amd_fidelityfx_upscaler_dx12.dll` | Local GPU runtime DLL |
| `28,593,776` | `27.27` | `0.10%` | `Engine\Plugins\Runtime\Nvidia\DLSS\...\nvngx_dlssd.dll` | Local GPU runtime DLL |
| `26,621,244` | `25.39` | `0.10%` | `ShooterGame\Content\Paks\pakchunk99-Windows.utoc` | Local `.utoc` TOC index |
| `25,915,496` | `24.71` | `0.09%` | `Engine\Binaries\Win64\CrashReportClient.exe` | Optional crash reporter |
| `20,276,904` | `19.34` | `0.07%` | `ShooterGame\Binaries\Win64\BattlEye\BEService_x64.exe` | Optional on `-NoBattlEye` |
| `18,527,776` | `17.67` | `0.07%` | `ShooterGame\Binaries\Win64\DML\x64\DirectML.dll` | Local Win64 DLL |
| `18,434,418` | `17.58` | `0.07%` | `ShooterGame\Content\Paks\pakchunk0-Windows.utoc` | Local `.utoc` TOC index |
| `18,107,368` | `17.27` | `0.07%` | `ShooterGame\Binaries\Win64\RedpointEOS\EOSSDK-Win64-Shipping.dll` | Local Win64 DLL |
| `17,328,672` | `16.53` | `0.06%` | `Engine\Plugins\NNE\NNERuntimeORT\...\onnxruntime.dll` | Local Engine plugin DLL |

### Category Breakdown & Physical Floor

| Category | Files | Bytes | MiB | GiB |
| --- | ---: | ---: | ---: | ---: |
| `pakchunk0-Windows.ucas` | 1 | `24,430,478,336` | `23,298.72` | `22.7527` |
| `pakchunk0-Windows.pak` | 1 | `1,619,996,098` | `1,544.95` | `1.5087` |
| `pakchunk0optional-Windows.ucas` | 1 | `595,539,472` | `567.95` | `0.5546` |
| `pakchunk98-Windows.ucas` | 1 | `28,836,416` | `27.50` | `0.0269` |
| `ArkAscended.exe` | 1 | `245,095,528` | `233.74` | `0.2283` |
| `Engine-Plugins-DLLs` (DLSS/FSR/ORT) | 14 | `187,345,920` | `178.67` | `0.1745` |
| `Saved-Cache-Movies` (`ModSpot99.bk2`) | 1 | `85,724,940` | `81.75` | `0.0798` |
| `Other-Config-Content` | 87 | `53,093,869` | `50.63` | `0.0494` |
| `ShooterGame-Win64-DLLs` (EOS/DML/etc.) | 43 | `52,398,848` | `49.97` | `0.0488` |
| `paks-utoc-global-sidecars` (`.utoc`s + `global.ucas` + `pakchunk99` sidecar) | 11 | `51,013,892` | `48.65` | `0.0475` |
| `Steam-Manifest-Txt` | 3 | `35,766,259` | `34.11` | `0.0333` |
| `CrashReportClient` | 162 | `34,342,176` | `32.75` | `0.0320` |
| `BattlEye` | 40 | `31,118,552` | `29.68` | `0.0290` |
| `Engine-Core` | 17 | `29,391,284` | `28.03` | `0.0274` |
| **Total Current Slim Install** | **383** | **`27,480,141,590`** | **`26,207.11`** | **`25.5929`** |

### Resulting On-Disk Footprints

| Tier | What Is Virtualized | New Sidecars Added | On-Disk Size | Reduction vs `25.59 GiB` | Reduction vs `212.5 GiB` |
| --- | --- | ---: | ---: | ---: | ---: |
| **Baseline (Today)** | `pakchunk99-Windows.ucas` (`54.99 GiB`) only | `700.3 KiB` (existing) | **`25.593 GiB`** (`27,480,141,590 B`) | `1.00×` | `8.3×` |
| **Tier A: All `.ucas` Virtual** | `pakchunk0`, `pakchunk0optional`, `pakchunk98`, `pakchunk99` (`78.33 GiB` total virtual) | `5.54 MiB` (`5,810,533 B`) | **`2.264 GiB`** (`2,431,097,899 B`) | **`11.30×`** | **`93.9×`** |
| **Tier B: All `.ucas` + `pakchunk0.pak` Virtual** | Tier A + `pakchunk0-Windows.pak` (`1.509 GiB`, Depot `2399831` `1,587` chunks) | `0 B` extra | **`0.755 GiB`** (`811,101,801 B`) | **`33.88×`** | **`281.3×`** |
| **Tier C: Clean Sub-1 GiB Core** | Tier B without runtime `ModSpot99.bk2` (`81.75 MiB`) & `Manifest_UFSFiles_Win64.txt` (`34.11 MiB`) | `0 B` extra | **`0.642 GiB`** (`689,610,602 B`) | **`39.85×`** | **`330.9×`** |

> The irreducible runtime binary + TOC + DLL physical floor (excluding optional `CrashReportClient` `32.75 MiB` and `BattlEye` `29.68 MiB` on `-NoBattlEye`) is **`0.581 GiB` (`595 MiB`)**, matching ASE's `~0.6 GiB` core with zero visual downgrades.

---

## 2. Multi-Container Architecture (`client-seed/` + `client-stream/`)

### Container-by-Container Mapping Against Depot `2399831`

| Container / File | Virtual Size | Blocks | Depot `2399831` Backing File | Mapped Blocks | Synthetic Sidecar Blocks | Sidecar Size (`.bin` + `.json`) |
| --- | ---: | ---: | --- | ---: | ---: | ---: |
| `pakchunk0-Windows.ucas` | `24,430,478,336 B` (`22.753 GiB`) | `728,212` | `pakchunk0-Windows.ucas` (`202,950` chunks) | `728,124` (`99.988%`) | `88` (`FIoContainerHeader`, `chunkType=6`) | `5,745,872 B` + `28,463 B` (`5.51 MiB`) |
| `pakchunk0optional-Windows.ucas` | `595,539,472 B` (`567.95 MiB`) | `23,811` | `pakchunk0optional-Windows.ucas` (`605` chunks) | `23,811` (`100.000%`, identity) | `0` | `0 B` |
| `pakchunk98-Windows.ucas` | `28,836,416 B` (`27.50 MiB`) | `1,239` | `pakchunk0-Windows.ucas` (`202,950` chunks) | `1,238` (`99.919%`) | `1` (`FIoContainerHeader`, `chunkType=6`) | `35,656 B` + `542 B` (`35.4 KiB`) |
| `pakchunk99-Windows.ucas` | `59,049,790,432 B` (`54.994 GiB`) | `1,991,003` | `pakchunk0-Windows.ucas` (`202,950` chunks) | `1,990,992` (`99.999%`) | `11` (`FIoContainerHeader`, `chunkType=6`) | `717,128 B` + `2,399 B` (`702.7 KiB`) |
| `pakchunk0-Windows.pak` | `1,619,996,098 B` (`1.509 GiB`) | raw file | `pakchunk0-Windows.pak` (`1,587` chunks) | `100.000%` (verbatim) | `0` | `0 B` |
| `global.ucas` | `4,861,232 B` (`4.64 MiB`) | `75` | Kept local on disk | — | — | `0 B` |

### Key Engineering Fixes Shipped

1. **`FIoHash` BLAKE3-160 isolation in `VirtualContainerIndex` (`client-seed/on-demand-cdn.ts`):**
   - Slim `pakchunk0-Windows` reuses the exact same `FIoChunkId` (`47e495953ddde48100000006`) for its patched `FIoContainerHeader` (`88` blocks = `5,745,872 B`), whose first `87` uncompressed blocks have the exact same `65,536 B` `compressedSize` as original Depot `2399831`.
   - `VirtualContainerIndex` now checks `chunkMetas[i].ioHashHex === origUtoc.chunkMetas[origIdx].ioHashHex`, exact entry block count, `uncompressedSize`, and `compressionMethodIndex` before mapping any block to Depot `2399831` — cleanly isolating all `88` modified header blocks into `pakchunk0-Windows.header-blocks.{json,bin}`.
2. **Identity-mapped verbatim Depot files (`pakchunk0optional-Windows.ucas`, `pakchunk0-Windows.pak`):**
   - `parseSteamManifestAllFiles()` (`client-seed/fetch-native-patch.ts`) parses all `.ucas` and `.pak` files in a single pass over Depot `2399831`'s manifest.
   - Identity-mapped containers serve exact byte ranges `[start, end]` directly from their Depot `2399831` Steam chunks, preserving even non-zero inter-block alignment bytes bit-for-bit.
3. **First-class multi-container proxy + verified RAM sidecars in `client-stream/` (`asa-client-stream.exe`):**
   - `client-stream/src/sidecar.rs`: loads and FIPS 180-4 SHA-256 verifies `<container>.header-blocks.{json,bin}` into RAM per container, serving boot-critical `FIoContainerHeader` blocks with `0` upstream round trips and `0` L2 cache pressure.
   - `client-stream/src/config.rs`: adds plural `virtual_containers` + `sidecar_dir` + repeatable `--utoc` / `--virtual-container` + `ASA_STREAM_VIRTUAL_CONTAINERS` / `ASA_STREAM_SIDECAR_DIR` (100% backwards-compatible with singular `virtual_container`).
   - `client-stream/src/server.rs` & `origin.rs`: adds `HEAD /ucas/<container>`, `HEAD /file/<name>`, `GET /file/<name>` (and `/ucas/<raw_file>` fallback with 256 KiB L2 disk LRU paging for `pakchunk0-Windows.pak`), `GET /containers`, per-container `/stats` (`by_container` + `sidecar_hits`), case-insensitive & optional `.ucas`-suffix container lookup, and selective per-container virtualization (keeping `global.ucas` local on disk).
   - `client-stream/src/readahead.rs`: isolates `last_stream_by_container` per container index so interleaved reads across `pakchunk0-Windows` and `pakchunk99-Windows` never cancel each other's sequential run hazard.
4. **Offline sidecar generator & verifier (`client-seed/build-pakchunk0-sidecar.ts`):**
   - `audit`: read-only byte-by-byte footprint audit.
   - `build --out-dir <dir>`: generates & SHA-256-verifies `.header-blocks.{json,bin}` sidecars (refuses writing inside the Steam ASA folder unless `--allow-steam-write` is explicitly passed).
   - `prove-live --out-dir <dir> --cdn-samples 10`: starts `on-demand-cdn.ts` with **zero local `.ucas` fallback** (sidecars + `$0` SteamPipe CDN only) and verifies `HEAD` size + SHA-256 byte-for-byte parity against read-only disk files.

---

## 3. Measured Byte-Exact Live SteamPipe CDN Range-Parity Proof

Executed strictly read-only against Jon's slim Steam ASA install via `bun client-seed/build-pakchunk0-sidecar.ts prove-live --out-dir %TEMP%\asa_sub1gb_proof_sidecars --cdn-samples 10` (exit `0`, `$0` GCP):

| Target | Virtual Size | `HEAD` Size Match | Sidecar Blocks Verified vs Disk | Live Header Probes | Live SteamPipe CDN Probes | Bytes Verified | Result |
| --- | ---: | :---: | ---: | ---: | ---: | ---: | :---: |
| `pakchunk0-Windows.ucas` | `24,430,478,336 B` | Exact | `88 / 88` (`5,745,872 B`) | `4 / 4` (`0.35–1.07 ms`) | `10 / 10` (offset 0, 1 MiB straddle, 8 `.ubulk`) | `1,654,566 B` | **14 / 14 BIT-EXACT** |
| `pakchunk98-Windows.ucas` | `28,836,416 B` | Exact | `1 / 1` (`35,656 B`) | `1 / 1` (`0.30 ms`) | `4 / 4` (offset 0, 1 MiB straddle, random) | `259,166 B` | **5 / 5 BIT-EXACT** |
| `pakchunk0optional-Windows.ucas` | `595,539,472 B` | Exact | `0 / 0` (identity) | `0 / 0` | `4 / 4` (offset 0, 1 MiB straddle, 2 `.ubulk`) | `721,540 B` | **4 / 4 BIT-EXACT** |
| `pakchunk0-Windows.pak` | `1,619,996,098 B` | Exact | `0 / 0` (verbatim) | `0 / 0` | `4 / 4` (offset 0, 1 MiB straddle, mid, `FPakInfo` tail) | `204,609 B` | **4 / 4 BIT-EXACT** |
| **Total** | **`26.67 GiB` on-disk virtualized** | **4 / 4** | **`89 / 89` (`5.51 MiB`)** | **`5 / 5`** | **`22 / 22`** | **`2,839,881 B`** | **27 / 27 (100% SHA-256)** |

Offline & loopback test suites:
- **`client-stream/` (`cargo test`):** `33 passed, 0 failed, 0 warnings` (`27` unit + `6` integration tests).
- **`client-seed/` (`bun test`):** `24 passed, 0 failed` (`215` assertions across `seed.test.ts`, `on-demand-cdn.test.ts`, `launch-mp-thin.test.ts`).

---

## 4. Exact 1-Step Client Hookup Contract (Ready After Phase 2D Releases `client/`)

`client-stream` (`asa-client-stream.exe`) and `client-seed/on-demand-cdn.ts` already expose the complete multi-container HTTP/1.1 & shared L2 `blocks.cas` + `lru_index.bin` (`ASACAS01`, which ALREADY stores a multi-container string table!) contract.

Right now, the Win32 IAT hook lives in `client/crates/asa-client-loader/src/{vucas_bridge.rs,local_cas.rs}` and `client/crates/asa-client-prof/src/virtual_ucas.rs` (note: `client/crates/asa-iostore` is the offline `.utoc`/`.pak` inspector/stripper and needs **0** runtime hook changes — only an optional CLI helper if we later want `asa-iostore` to emit `.header-blocks.{json,bin}` in Rust).

### Multi-Container HTTP & CAS Contract Served Today by `asa-client-stream.exe`

- **Base URL:** `http://127.0.0.1:18791` (or configured `listen_addr`, e.g. `127.0.0.1:8088`).
- **Container / File URL Mapping:**
  - Any virtual `.ucas` file `<filename>` (e.g. `pakchunk0-Windows.ucas`, `pakchunk0optional-Windows.ucas`, `pakchunk98-Windows.ucas`, `pakchunk99-Windows.ucas`):
    - `HEAD /ucas/<filename>` -> `200 OK`, `Content-Length: <virtual_ucas_size>`, `Accept-Ranges: bytes`
    - `GET /ucas/<filename>` with `Range: bytes=start-end` -> `206 Partial Content` (sidecar RAM -> L2 CAS -> origin)
  - Optional raw `.pak` file (`pakchunk0-Windows.pak`):
    - `HEAD /file/pakchunk0-Windows.pak` (or `HEAD /ucas/pakchunk0-Windows.pak`) -> `200 OK`, `Content-Length: 1619996098`
    - `GET /file/pakchunk0-Windows.pak` (or `GET /ucas/pakchunk0-Windows.pak`) with `Range: bytes=start-end` -> `206 Partial Content` (256 KiB L2 CAS pages -> origin)
- **Catalog Discovery:** `GET /containers` returns all loaded `.utoc` containers, `effective_ucas_size`, `virtualized`, and `sidecar_blocks`.
- **Shared Zero-IPC L2 CAS (`lru_index.bin`, `ASACAS01`):** already encodes multi-container `(container_id, block_idx, size_bytes, disk_offset)` entries keyed by container stem (`pakchunk0-Windows`, `pakchunk0optional-Windows`, `pakchunk98-Windows`, `pakchunk99-Windows`) inside one shared `blocks.cas`.

### Minimal 1-Step Hookup Diff Needed in `client/` Once Phase 2D Completes

1. **`client/crates/asa-client-loader/src/vucas_bridge.rs` (`PersistentVucasBridge`) & `client/crates/asa-client-prof/src/virtual_ucas.rs` (`VirtualUcasEngine`):**
   - Replace single `target_filename: String` + single `cached_size: AtomicU64` + single `local_cas: Option<Arc<LocalCasReader>>` with a small `Vec<VirtualFileTarget>` (or `HashMap<String, VirtualFileTarget>` keyed by lowercase basename):
     ```rust
     struct VirtualFileTarget {
         filename: String,          // e.g. "pakchunk0-Windows.ucas"
         http_path: String,         // e.g. "/ucas/pakchunk0-Windows" (or "/file/pakchunk0-Windows.pak")
         cached_size: AtomicU64,    // resolved via HEAD /ucas/<filename> or sibling .utoc
         local_cas: Option<Arc<LocalCasReader>>, // opened from Paks/<stem>.utoc + shared cache_dir
     }
     ```
   - Store `target_idx: u8` on each `HandleSlot` (keeps the existing `0x5655_4341` tagged pseudo-handle layout unchanged!).
   - Parse `ASA_VIRTUAL_UCAS_FILES` (comma-separated, e.g. `pakchunk0-Windows.ucas,pakchunk0optional-Windows.ucas,pakchunk98-Windows.ucas,pakchunk99-Windows.ucas,pakchunk0-Windows.pak`) OR auto-read sibling `ark-stream.json`'s `virtual_containers` list, keeping `ASA_VIRTUAL_UCAS_FILE` as single-container fallback!
   - For `HttpRangeClient`: accept base URL `http://127.0.0.1:8088` and pass `target.http_path` per request instead of a single fixed `endpoint.path` (reusing the exact same keep-alive socket pool!).
   - In `PersistentVucasBridge::init_local_cas_from_env()`: loop over every `.ucas` target, calling existing `LocalCasReader::open(cache_dir, paks_dir.join(format!("{stem}.utoc")), Some(stem), 0)` — `LocalCasReader` ALREADY filters `lru_index.bin` by `container_name`!
2. **Live Cutover Sequence (after `client/` hookup passes live join proof):**
   1. Run `bun client-seed/build-pakchunk0-sidecar.ts build --out-dir "<PaksDir>" --allow-steam-write` (writes `5.54 MiB` of SHA-256 verified sidecars next to `pakchunk0-Windows.utoc` and `pakchunk98-Windows.utoc`).
   2. Update `ark-stream.json` `virtual_containers` to `["pakchunk0-Windows.ucas", "pakchunk0optional-Windows.ucas", "pakchunk98-Windows.ucas", "pakchunk99-Windows.ucas"]` (plus `"pakchunk0-Windows.pak"` for Tier B `0.755 GiB`).
   3. Start `on-demand-cdn.ts` + `asa-client-stream.exe`, boot & join the streamed ASA server with the virtualized containers active (`--force-origin` / `virtual_containers`) BEFORE deleting any `.ucas` file.
   4. Only after a clean live join with `0` `vucas_error`s, remove `pakchunk0-Windows.ucas`, `pakchunk0optional-Windows.ucas`, `pakchunk98-Windows.ucas` (and optionally `pakchunk0-Windows.pak`), then refresh `appmanifest_2399830.acf` via `bun client-seed/steam-manifest.ts`.
