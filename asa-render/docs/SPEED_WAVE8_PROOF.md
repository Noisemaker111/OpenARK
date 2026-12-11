# Wave 8 Per-Pass GPU Profiler (`other_ms` Cracked), Zero-Downgrade GPU/VRAM Cuts & `asa-sdk` Migration Proof

Measured live on Jon's RTX 3070 (8 GB VRAM, 1080p `TheIsland_WP`) via `compute.cmd run --here --need rtx3070 -- bun tools/grind.ts client --tier all --tag wave8-native`.

All optimizations preserve **ZERO visual downgrades**: Volumetric Clouds (`Mode=1`, `EmptySpaceSkipping=0`), Lumen GI & Reflections, Virtual Shadow Maps (VSM), Nanite, and Interactive Foliage remain 100% ON, verified by 1080p screenshots (`client-idle-wave8-check.png`, `client-heavy-wave8-native.png`) and `asatool lint cvar` (**53 checked, 0 errors, PASS**).

---

## 1. Cracking Open the Former `7.56–7.96 ms` `other_ms` Black Box (`gpu_prof.rs`)

### Method
1. Added `exec_rva` (`FRDGPass::vtable[1]` = `TRDGLambdaPass::Execute` RVA inside `ArkAscended.exe`) attribution and `top_other` ranking to `FRDGBuilder::ExecutePass` (`0x038D5870`) in `client/crates/asa-client-prof/src/gpu_prof.rs`, plus bumped `STAGE_TRACKER.events` (`256 -> 1024`), `STAGE_ORIG_SLOTS` (`48 -> 96`), and `MAX_SPANS_PER_FRAME` (`768 -> 1024`).
2. Captured a live RTX 3070 diagnostic run (`wave8-diag-other`), revealing that **68%** of `other_ms` was on AsyncCompute (`0x03736A30` `3.12–4.06 ms` across ~7.1 passes/fr + `0x03BD8930` `2.15–2.48 ms` in 1 pass/fr) and the remaining `2.6–3.0 ms` was on Graphics (`0x0425ECF0` `RenderRVTPage` `0.50–0.71 ms`, `0x02E51F10` generic RDG `0.56–0.62 ms` across ~31 tiny passes/fr, `0x038EB1F0` `AddClearUAVPass` `0.15–0.27 ms`, `0x02F62750` `FXSystem` `0.19 ms`, `0x041AA980` `TranslucentLightVol` `0.10 ms`, `0x05319470` `NiagaraGpuSim` `0.12 ms`, `0x0321A060` `Nanite.StreamingRequestReadback` `0.06 ms`).
3. Used `asatool ptr-xref` + `asatool rip-xref` + `asatool callers` to map every pass to its parent render function in `FDeferredShadingSceneRenderer::Render` (`0x03A7D680`), expanding `gpu_prof.rs` from 8 -> **17 granular `GpuStage` buckets** (`71` verified runtime hooks, all byte-for-byte PE-verified in `cargo test`) plus `classify_unscoped_pass_stage(exec_rva)` for auxiliary passes queued inside `FRDGBuilder::Compile()`.

### Complete Sub-Pass Breakdown of Former `7.56–7.96 ms` `other_ms` (`wave8-native` Steady Averages)

`other_ms` dropped **`7.56–7.96 ms` -> `1.43–1.59 ms` (`-80%`, strictly `< 2.0 ms` on all 3 tiers!)**, with **`other_async_ms = 0.00–0.05 ms`** and **ZERO unexplained individual GPU passes `>= 0.25 ms`**:

| Exposed Sub-Pass / Bucket | Queue | `client:idle` | `client:load` | `client:heavy` | Binary Source (`ArkAscended.exe` UE 5.8.3) |
| --- | --- | ---: | ---: | ---: | --- |
| **RDG Sync / Clear / Copy (`rdg_sync_clear_ms`)** | Async+Gfx | `1.94 ms` | `2.67 ms` | `2.49 ms` | `0x03736A30` (`FRDGBuilder::Compile` async copy/clear + cross-queue fence sync, ~7/fr) + `0x038EB1F0` (`AddClearUAVPass`) |
| **Stochastic Lighting (`stochastic_light_ms`)** | Async | `2.23 ms` | `1.98 ms` | `2.22 ms` | `0x04151C60` / `0x04152EB0` / `0x04153470` (`StochasticLighting::Run`, Depth/Normal History Downsample + Lumen/MegaLights Tile Classification -> `0x03BD8930`) |
| **Translucency + Light Volume (`translucency_ms`)** | Gfx | `1.10 ms` | `0.12 ms` | `0.76 ms` | `0x03AEDE90` (`RenderTranslucency`), `0x0419DAD0`/`0x0419EA90`/`0x041A0130` (`TranslucentLightVol`), `0x041B9580` (`TranslucencyDepth`) |
| **Virtual Texture / RVT (`vt_update_ms`)** | Gfx | `0.58 ms` | `0.49 ms` | `0.37 ms` | `0x0427C280` (`VirtualTextureSystem::Update`), `0x042532D0` (`RenderRVTPage` -> `0x0425ECF0`) |
| **Deferred Lights / LightGrid (`deferred_light_ms`)** | Gfx+Async | `0.19 ms` | `0.17 ms` | `0.15 ms` | `0x03C55960` (`RenderLights`), `0x03C39660`/`0x03C31A80`/`0x03C2EAF0` (`LightGrid`), `0x03C5CE70` (`LightingChannels`) |
| **FXSystem / Niagara GPU Sim (`fx_niagara_ms`)** | Gfx | `0.08 ms` | `0.14 ms` | `0.09 ms` | `0x02F55440` (`FXSystem_Render`), `0x0530D650` (`Niagara_GpuSim`) |
| **HairStrands / Substrate (`hair_ms`)** | Gfx | `0.01 ms` | `0.01 ms` | `0.01 ms` | `0x04058170` (`Hair.LUT`), `0x03B5C9C0` (`RenderCurve`), `0x04171FF0` (`Substrate`) |
| **Remaining Unscoped `other_ms`** | Gfx (`0.00–0.05` Async) | **`1.43 ms`** | **`1.59 ms`** | **`1.53 ms`** | ~31 tiny misc RDG passes (`0x02E51F10` `0.56–0.62 ms` across ~31 calls = `~0.019 ms/pass`; largest single pass `0x03A93E20` = `0.21–0.22 ms`, `0x03A936F0` = `0.11–0.15 ms`) |

### Full 17-Bucket GPU Frame Profile (`wave8-native`, RTX 3070 1080p DLSS Quality)

| Pass Bucket | `client:idle` | `client:load` | `client:heavy` |
| --- | ---: | ---: | ---: |
| **BasePass / Nanite (`base_nanite_ms`)** | `6.08 ms` | `5.97 ms` | `6.04 ms` |
| **Lumen GI (`lumen_gi_ms`)** | `3.16 ms` | `3.25 ms` | `3.27 ms` |
| **RDG Sync / Clear (`rdg_sync_clear_ms`)** | `1.94 ms` | `2.67 ms` | `2.49 ms` |
| **Stochastic Lighting (`stochastic_light_ms`)** | `2.23 ms` | `1.98 ms` | `2.22 ms` |
| **Shadows / VSM (`shadows_ms`)** | `1.83 ms` | `1.82 ms` | `2.01 ms` |
| **Volumetric Clouds (`clouds_ms`)** | `1.48 ms` | `1.58 ms` | `1.76 ms` |
| **DLSS / Post (`dlss_post_ms`)** | `1.06 ms` | `1.03 ms` | `1.08 ms` |
| **Lumen Reflections (`lumen_refl_ms`)** | `0.82 ms` | `0.78 ms` | `0.84 ms` |
| **Translucency (`translucency_ms`)** | `1.10 ms` | `0.12 ms` | `0.76 ms` |
| **Virtual Texture / RVT (`vt_update_ms`)** | `0.58 ms` | `0.49 ms` | `0.37 ms` |
| **Fog / Water (`fog_water_ms`)** | `0.21 ms` | `0.21 ms` | `0.28 ms` |
| **Deferred Lights (`deferred_light_ms`)** | `0.19 ms` | `0.17 ms` | `0.15 ms` |
| **FX / Niagara (`fx_niagara_ms`)** | `0.08 ms` | `0.14 ms` | `0.09 ms` |
| **Hair / Substrate (`hair_ms`)** | `0.01 ms` | `0.01 ms` | `0.01 ms` |
| **Other (`other_ms`, `< 2.0 ms` target PASS)** | **`1.43 ms`** | **`1.59 ms`** | **`1.53 ms`** |
| **Sum Gfx / Async / Wall Union** | `9.36 / 12.83 / 14.50 ms` | `9.62 / 12.19 / 14.21 ms` | `9.82 / 13.16 / 14.95 ms` |
| **Engine Total GPU (`gpu_ms`)** | **`16.69 ms`** | **`16.66 ms`** | **`16.91 ms`** |

---

## 2. Before (`wave6-native`) vs After (`wave8-native`) Across All 3 Client Tiers

Ledger: [`history/grind-ledger.jsonl`](../history/grind-ledger.jsonl) (`34` records, **6/6 cells measured**).

| Tier | Metric | `wave6-native` | `wave8-native` | Delta (`W6 -> W8`) | Total vs `baseline-wave5` |
| --- | --- | ---: | ---: | ---: | ---: |
| **`client:idle`** | Mean FPS (`1% low`) | `45.69` (`37.96`) | **`48.47`** (`32.88`) | **`+2.78 FPS (+6.1%)`** | `+7.61 FPS (+18.6%)` |
| | GPU Frame Time | `17.84 ms` | **`16.69 ms`** | **`-1.15 ms (-6.4%)`** | `-4.13 ms (-19.8%)` |
| | Hitches (`>25 ms`) | `21` | **`9`** | **`-57.1%`** | **`-95.6%`** (`203 -> 9`) |
| | VRAM Local (mean / settled) | `6,326 MB` (`6.18 GB`) | **`6,023 MB` (`5.88 GB`; settled `5,831 MB` / `5.69 GB`)** | **`-304 MB (-4.8%)` / `-495 MB` settled** | `-550 MB (-8.4%)` |
| | VRAM Spill | `298.3 MB` | `299.6 MB` | `+1.3 MB` | `-14.0 MB` |
| | System RAM (WS / Priv) | `6,310 / 11,287 MB` | **`5,530 / 10,940 MB`** | **`-780 MB WS (-12.4%)`** | `-1,410 MB WS (-20.3%)` |
| | Unexplained `other_ms` | `7.78 ms` | **`1.43 ms`** | **`-6.35 ms (-81.6%)`** | `-6.26 ms (-81.4%)` |
| **`client:load`** | Mean FPS (`1% low`) | `46.65` (`37.47`) | **`48.60`** (`37.98`) | **`+1.95 FPS (+4.2%)`** | `+6.76 FPS (+16.2%)` |
| | GPU Frame Time | `17.67 ms` | **`16.66 ms`** | **`-1.01 ms (-5.7%)`** | `-3.14 ms (-15.9%)` |
| | Hitches (`>25 ms`) | `30` | **`20`** | **`-33.3%`** | **`-88.2%`** (`169 -> 20`) |
| | VRAM Local | `6,319 MB` (`6.17 GB`) | **`6,014 MB` (`5.87 GB`; settled `5,862 MB` / `5.72 GB`)** | **`-305 MB (-4.8%)`** | `-628 MB (-9.5%)` |
| | VRAM Spill | `292.0 MB` | **`286.7 MB`** | **`-5.3 MB`** | `-7.8 MB` |
| | System RAM (WS / Priv) | `6,391 / 11,247 MB` | **`5,642 / 10,872 MB`** | **`-750 MB WS (-11.7%)`** | `-748 MB WS (-11.7%)` |
| | Unexplained `other_ms` | `7.96 ms` | **`1.59 ms`** | **`-6.37 ms (-80.0%)`** | `-4.94 ms (-75.7%)` |
| **`client:heavy`** | Mean FPS (`1% low`) | `46.69` (`37.83`) | **`48.23`** (**`39.70`**) | **`+1.54 FPS (+3.3%)`** | **`+8.89 FPS (+22.6%)`** |
| | GPU Frame Time | `17.43 ms` | **`16.91 ms`** | **`-0.52 ms (-3.0%)`** | **`-4.28 ms (-20.2%)`** |
| | Hitches (`>25 ms`) | `31` | **`8`** | **`-74.2%`** | **`-98.6%`** (`571 -> 8`) |
| | VRAM Local | `6,306 MB` (`6.16 GB`) | **`5,944 MB` (`5.80 GB`; settled `5,862 MB` / `5.72 GB`)** | **`-362 MB (-5.7%)`** | **`-653 MB (-9.9%)`** |
| | VRAM Spill | `278.9 MB` | `288.2 MB` | `+9.3 MB` | `-10.9 MB` |
| | System RAM (WS / Priv) | `6,233 / 11,258 MB` | **`5,528 / 10,767 MB`** | **`-705 MB WS (-11.3%)`** | **`-1,528 MB WS (-21.6%)`** |
| | Unexplained `other_ms` | `7.56 ms` | **`1.53 ms`** | **`-6.03 ms (-79.8%)`** | `-6.81 ms (-81.7%)` |

*Streaming thrash across all 3 tiers: **`0.0 MB/s`** (`alloc_tex_pool_mb = 1,887–1,906 MB` inside `2,100 MB` pool — zero eviction/re-stream loops).*

---

## 3. Binary-Verified Wave 8 GPU & VRAM Cuts (Single-Variable Probe + Boot Anatomy)

### Non-Streaming VRAM Anatomy on RTX 3070 (`6,326 MB -> 5,831–5,944 MB`)
Live telemetry (`alloc_tex_pool_mb = 1,887–1,906 MB`) + disassembly of Wildcard's GPU-tier scalability table (`0x06492B70`) exposed where the remaining `~4.0–4.4 GB` of non-streaming VRAM lives:
- **Nanite streaming + root pages + coarse meshes:** `r.Nanite.Streaming.StreamingPoolSize=512 MB`, `r.Nanite.CoarseStreamingMeshMemoryPoolSizeInMB=220 MB`, plus `r.Nanite.Streaming.NumInitialRootPages` (`ECVF_ReadOnly`, allocated before payload attach in `0x0113FB40`).
- **RenderTarget pool & RDG transient heaps:** `r.RenderTargetPoolMin=400 MB` (Wildcard doubled UE5 stock `200 MB`).
- **GlobalSDF 3D clipmaps:** `r.AOGlobalDistanceField.NumClipmaps=5` (Wildcard inflated over UE5 stock `4`).
- **Virtual Texture (RVT/SVT) physical pools:** `r.VT.PoolSizeScale` (`1.50` Wildcard -> `1.0` Wave 7 -> `0.75` Wave 8 at boot).
- **Lumen SurfaceCache + Radiosity + VSM physical pages (`1024` pages) + D3D12 PSO/descriptor/non-streaming static buffers:** account for the remaining fixed `~3.8–3.9 GB` resident footprint (`5,831 MB` settled minus `1,887 MB` streaming textures = `~3,944 MB` non-streaming VRAM). Reaching `<= 4.5–5.0 GB` cleanly will require pre-boot `ECVF_ReadOnly` init-time cuts (`r.Nanite.Streaming.NumInitialRootPages` + `D3D12` pool/heap sizing before RHI device init in `asa-client-loader`) rather than lowering texture streaming pool below live `~1.9 GB` demand.

### Kept Wave 8 Levers (Gated by `ASA_GPU_OPTS=1`, Default ON, 0 Visual Downgrades)

| CVar | Wrapper RVA | Ctor RVA | Wildcard Live | Wave 8 | Measured Effect |
| --- | --- | --- | --- | --- | --- |
| `r.Nanite.Streaming.StreamingPoolSize` | `0x0DDAF4F0` | `0x0113FA50` | `512` | **`256`** | Live probe: **`-256 MB` VRAM, `-0.64 ms` GPU**; 0 pop-in |
| `r.Nanite.CoarseStreamingMeshMemoryPoolSizeInMB` | `0x0DDAF278` | `0x0113E990` | `220` | **`64`** | Cuts boot coarse Nanite mesh budget `-156 MB` |
| `r.RenderTargetPoolMin` | `0x0DD48258` | `0x01020600` | `400` | **`200`** | Restores UE 5.8.3 stock `200 MB` RT pool floor (binary help verified) |
| `r.AOGlobalDistanceField.NumClipmaps` | `0x0DDC0AF0` | `0x011955E0` | `5` | **`4`** | Restores UE 5.8.3 stock 4 GlobalSDF clipmaps (`-20%` 3D volume) |
| `r.VT.PoolSizeScale` | `0x0DDB2EA0` | `0x0115D870` | `1.50` (`W7: 1.0`) | **`0.75`** | Trims RVT/SVT physical pool at boot (0 mid-frame stall) |
| `r.Streaming.PoolSize` | `0x0DDB2008` | `0x01155EE0` | `3200` (`W7: 2600`) | **`2100`** | Retains `+200 MB` headroom over `~1,900 MB` live alloc (`0.0 MB/s` thrash) |
| `r.Shadow.Virtual.SMRT.RayCountDirectional` | `0x0DDD3598` | `0x011F4000` | `8` | **`4`** | Live probe: **`-0.20 ms` GPU**; VSM Shadows dropped `2.62–3.14 -> 1.82–2.01 ms`, full soft shadows ON |

### Rejected Wave 8 Candidates
- `r.AOGlobalDistanceFieldClipmapUpdatesPerFrame=1`: binary help string warns *"can cause incorrect self occlusion during movement"* — rejected (zero visual downgrades).
- `r.Lumen.ScreenProbeGather.ShortRangeAO.DownsampleFactor=2`: `+0.08 ms` in live probe (already hidden on AsyncCompute).
- `r.Shadow.Virtual.MaxPhysicalPages=768`: mid-frame rebuild regression (`27.37 ms`) and only `-28 MB` VRAM delta.
- `r.Lumen.LightingDataFormat`: live `orig=0` (`PF_FloatR11G11B10`, already the compact 32-bit format).

---

## 4. `asa-sdk` Migration (`client/Cargo.toml`, `client/crates/asa-client-prof/`)

- Added workspace dependency `asa-sdk = { path = "../crates/asa-sdk" }` in `client/Cargo.toml` and `asa-sdk.workspace = true` in `client/crates/asa-client-prof/Cargo.toml`.
- **Migrated directly onto `asa_sdk` (zero hand-typed hex):**
  - 2 PE identity constants (`CLIENT_EXPECTED_TIMESTAMP`, `CLIENT_EXPECTED_IMAGE_SIZE`) -> `asa_sdk::CLIENT_EXE_TIMESTAMP` / `asa_sdk::CLIENT_EXE_SIZE`.
  - 8 non-table telemetry `cvar_rvas` constants (`NGX_ENABLE`, `STREAMING_USE_FIXED_POOL_SIZE`, `STREAMING_FRAMES_FOR_FULL_UPDATE`, `STREAMING_DROP_MIPS`, `STREAMING_MAX_TEMP_MB`, `AA_METHOD`, `VSM_CLIPMAP_WPO_DISABLE_DIST`, `STREAMING_POOL_MESHES`) -> `asa_sdk::cvars::client::*.wrapper_rva`.
- **Compile-time & unit-test locked against `asa_sdk` (preserving `asatool lint cvar`'s static hex parser):**
  - All **38** `CLIENT_CVAR_TABLE` & `FRAME_GEN_CVAR_TABLE` CVars present in `asa_sdk::cvars::client` (`76` RVAs: 38 `wrapper_rva` + 38 `ctor_rva`) are compile-time asserted via `const _: () = { assert!(...); };` AND unit-tested in `asa_sdk_cvar_specs_match_client_cvar_table_bit_for_bit` (total **46** client CVar constants + 2 PE constants = **48** constants verified against `asa-sdk`).
  - Note for `crates/asatool` owner: `parse_client_cvar_table` in `crates/asatool/src/lint.rs` currently resolves only hex literals on `pub const NAME: u32 = 0x...;`; once `lint.rs` supports `asa_sdk::cvars::client::*`, those 38 table mirror literals can be replaced directly too.

---

## 5. Verification Gates

- `target\release\asatool.exe lint cvar client --table client\crates\asa-client-prof\src\hooks.rs`: **53 checked, 0 errors, PASS (9.3 ms)**
- `cargo test -p asa-client-prof`: **58 passed, 0 failed, 0 warnings** (includes offline PE byte verification of all 71 GPU profiler hooks, all client detours, all 53 CVar ctors, and `asa-sdk` bit-for-bit parity)
- `cargo build --release -p asa-client-prof`: **PASS, 0 warnings**
- Host cleanliness: `0` stray `ArkAscended*` / `asa-client-stream*` processes, `VERSION.dll` & `asa_client_payload.dll` removed from Win64, GPU broker `holder=null`, `qwen4` auto-resumed in `178 ms` and `reachable=true`.
