# ASA Cloud Seed & Slim Steam Install Report

**Date:** 2026-12-08 (11:54 PM EST)  
**Target:** ARK: Survival Ascended (`Steam AppID 2399830`, Depot `2399831`, Manifest `2361110110825778296`, BuildID `26821536`, ARK `98.15`, UE `5.8.3-841608+++ARK1+Rel-1.97`)  
**Install Path:** `C:\Program Files (x86)\Steam\steamapps\common\ARK Survival Ascended\`  
**Steam Manifest:** `C:\Program Files (x86)\Steam\steamapps\appmanifest_2399830.acf` (`StateFlags="4"`, `buildid="26821536"`, `AutoUpdateBehavior="1"`)

---

## 1. Installed Breakdown on `C:` vs `212.47 GiB` Stock

**Total Installed on `C:`:** **`25.442 GiB` (`27.318 GB`)** vs **`212.47 GiB` (`228.13 GB`)** stock (**`8.35×` smaller — `187.03 GiB` saved on Jon's SSD**, never touching `212 GiB` locally!).

| Component | Source | Files | Size on `C:` | Notes |
| --- | --- | ---: | ---: | --- |
| `ArkAscended.exe` + Win64/Engine DLLs + `Engine/` | Direct Steam (`$0` GCP, 33.7s) | 112 | `0.625 GiB` (`0.671 GB`) | Real PE64 `ArkAscended.exe` (`233.74 MiB`, `722,575` `.pdata` fns, `VERSION.dll` imported, UE `5.8.3` `OnDemandIoStore` compiled in) |
| `pakchunk0-Windows.pak` + `global.{utoc,ucas}` | Direct Steam (`$0` GCP) | 3 | `1.513 GiB` (`1.625 GB`) | SHA-1 verified against Steam manifest (`04fbd842...`) |
| `pakchunk0optional-Windows.{pak,utoc,ucas}` | Direct Steam (`$0` GCP) | 3 | `0.555 GiB` (`0.596 GB`) | SHA-1 verified against Steam manifest |
| `pakchunk0-Windows.{utoc,ucas}` (Slim Island, Native Oodle) | GCP Spot Cloud Seed (`asa-seed-repack`) | 2 | **`22.775 GiB` (`24.455 GB`)** | `100,489 / 235,511` chunks, `728,293` 16-byte-aligned native Oodle Kraken blocks; `100,489/100,489` O(1) perfect-hash hits (`0` overflow); `500/500` `asa-iostore` BLAKE3-160 verified |
| `pakchunk0-Windows.cold-blocks.jsonl.gz` (moved to `ShooterGame/Content/`) | GCP Spot Cloud Seed | 1 | `0.010 GiB` (`0.010 GB`) | Inventory of `135,022` dropped chunks (`8,981` high-res texture `.ubulk` + `126,041` non-Island DLC chunks) for on-demand streaming |
| `VERSION.dll` (`asa_client_prof.dll`) + `steam_appid.txt` | Local build (`client/target/release`) | 2 | `< 0.001 GiB` (`129 KB`) | `-NoBattlEye`-gated proxy (`BEClient_x64.dll` absent) |
| **Skipped (`0` bytes on `C:`)** | Excluded before download | 65 movies + `135,022` chunks | **`-187.03 GiB`** | 65 `.bk2` movies (`20.55 GiB`) + non-Island DLCs (`126.33 GB` comp) + `8,981` >512 KiB 2K/4K/8K texture `.ubulk` (`37.84 GB` comp) |

### Exact Contents of Slim `pakchunk0-Windows.ucas` (`22.758 GiB` / `24.436 GB`)
- `ExportBundleData` (`79,453` chunks, `9.512 GB`): 100% of `TheIsland`, `PrimalEarth`, `ASA`, `MainMenu`, `EndGame`, `WeatherSystem`, `Effects`, and `Engine` `.uasset`/`.umap` packages (blueprints, shaders, collision, animations, UI, and inline resident mips).
- `StaticMesh` + `SkeletalMesh` `BulkData` (`3,438` chunks, `7.247 GB`): 100% of Island Nanite & skeletal mesh geometry.
- `TheIslandSubMaps` `BulkData` (`52` chunks, `5.298 GB`): 100% of WorldPartition cells including `VT_Landscape_SVT.ubulk` (`3.716 GB`).
- `Audio` `BulkData` (`6,937` chunks, `1.330 GB`): 100% of Island SFX, music, and creature audio.
- `UI` / `Engine` / `MainMenu` / `CoreMaterials` `BulkData` (`3,291` chunks, `0.714 GB`).
- Small/medium textures `<= 512 KiB` (`7,317` chunks, `0.317 GB`).
- `ContainerHeader` (`1` chunk, `0.011 GB`).

---

## 2. GCP Cost & Hygiene Verification (`noisemaker-compute`)

- **Hard Budget Cap:** `<= $4.00` MAX.
- **Actual GCP Spend:**
  - Run 1 (SSH key metadata fix, 3m, 0 GB egress): `$0.010` (`gcp-asa-client-seed-1796789116809`).
  - Run 2 (Full cloud seed: `e2-standard-8` Spot, `us-central1-a`, `280 GB` pd-balanced, `STANDARD` network tier `$0.085/GB`, `27.3 min`, `24.459 GB` exact egress):
    - **Actual `STANDARD` Tier Cost:** **`$2.172`** (`$0.076` VM + `$0.017` disk + `$2.079` egress) + `$0.010` Run 1 = **`$2.18` actual**.
    - **Conservative `compute gcp record` Accounting (`$0.12/GB` Premium rate):** **`$3.03`** (`$0.096` VM/disk + `$2.935` egress; `id: gcp-asa-client-seed-1796790827747`; credit remaining: `$149.89` of `$152.92`, burning `$0.00/h`).
  - Both actual (`$2.18`) and conservative (`$3.04`) totals are **strictly under `$4.00`**.
- **VM Pipeline Timings:**
  - Steam download inside GCP (`189.18 GiB`, 32 streams): `916 s` (`221.8 MB/s`).
  - Zero-decompress native Oodle repack (`189.18 GiB -> 24.430 GB` sequential read): `126.6 s` (`195 MB/s`, `41 ms` perfect-hash build, `0` overflow).
  - 8-stream Bearer-authenticated HTTP Range transfer to Jon's PC (`24.459 GB`, SHA-256 verified): `347.1 s` (`70.4 MB/s`).
- **Security & Orphan Hygiene:**
  - Steam token (`account.config`) wiped immediately upon DepotDownloader exit via bash `EXIT` trap (`TOKEN_WIPED_CHECK` confirmed `0` files left in `$HOME` / `/tmp` / `/work/raw/.DepotDownloader`).
  - Temporary VM `asa-client-seed` and firewall rule `asa-client-seed-http` deleted cleanly; verified `gcloud compute instances list --project=noisemaker-compute` = **`Listed 0 items.`**

---

## 3. Root-Cause Engine Finding & Live `ArkAscended.exe -NoBattlEye` Proof

### Critical UE 5.8.3 `.ucas` Format Finding (Proven in Code First)
- Initial mount failed in `FFileIoStore::Mount` because UE 5.8.3 aligns every compressed block read to `FAES::AESBlockSize = 16` (`Align(offset + compressed_size, 16)`). Without 16-byte block alignment AND trailing 16-byte zero padding at `.ucas` EOF, reading `ContainerHeader` at EOF (`size % 16 == 8`) returned a short read and aborted mounting both `pakchunk0-Windows.utoc` and `pakchunk0-Windows.pak`.
- Fixed in `client-seed/repacker/src/main.rs` (16-byte per-block + EOF padding) and re-aligned the local `24.436 GB` `.ucas` on `C:` at `$0.00` GCP cost (`100,489/100,489` perfect-hash hits, `500/500` `asa-iostore` Oodle Kraken + BLAKE3-160 verified).

### Live `ArkAscended.exe -NoBattlEye` Verification (`verify-launch.ts`)
- **PC Idle Gate:** Verified `compute status --fast` = `idle` (`RTX 3070 4% GPU, 41C, 43.7 GB RAM free`) before launch.
- **Proven Live Results:**
  - `VERSION.dll` (`asa_client_prof.dll`) loaded cleanly into `ArkAscended.exe` (`BEClient_x64.dll` absent).
  - `pakchunk0-Windows.pak`, `global.utoc`, and slim `pakchunk0-Windows.utoc/.ucas` mounted cleanly in UE `5.8.3`.
  - D3D12 RHI initialized on `NVIDIA GeForce RTX 3070`, `steam_api64.dll` and `EOSSDK-Win64-Shipping.dll` loaded cleanly.
  - Game booted all the way into **`Map: MainMenu` at `60.00 FPS`** (`2,029 MB` RAM) and ran cleanly for **`27.64 s` (`39.9 s` total wall)**.
- **Remaining Step for Full Playable 1080p Join (Diagnosed to Exact Instruction):**
  - At `27.64 s` in `MainMenu`, background `FAsyncLoadingThread` crashed (`EXCEPTION_ACCESS_VIOLATION` at `ArkAscended.exe+0x17ffc38` inside property deserialization) when `MainMenu` background-preloaded a stripped DLC package whose `PackageId` is still advertised in the unmodified `11.06 MB` `ContainerHeader` (`162,998` entries vs `79,453` local `ExportBundleData` packages).
  - **Next engineering step (0 GCP egress needed):**
    1. Filter `FIoContainerHeader` v5 (`ContainerHeader` chunk) in `asa-seed-repack` to drop stripped DLC `PackageId` entries (or keep any `MainMenu`-referenced package), AND
    2. Wire `OnDemandIoStore` (`ias.HttpPrimaryEndpoint`) / `VERSION.dll` `ColdBlockRouter` to stream the `8,981` high-res texture `.ubulk` chunks (`pakchunk0-Windows.cold-blocks.jsonl.gz`) on demand for full 1080p textures during `TheIsland_WP` join.
- **Clean Shutdown:** Verified `0` `ArkAscended.exe` processes remaining after proof.
