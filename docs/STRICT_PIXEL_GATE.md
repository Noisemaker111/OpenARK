# Strict Render Parity & 8x8 Pixel Differential Gate (`E001`–`E010`)

Closes all 9 P2 fake-PASS loopholes documented in [`docs/HACK_AUDIT_SOL.md`](HACK_AUDIT_SOL.md) across `crates/ark-render-lint/` and `client/crates/asa-client-prof/prove-renderer.ts`, and adds a deterministic pure-Rust whole-frame + 8x8 tile pixel differential gate (`E010`) with optional `--baseline-png` non-regression enforcement.

---

## 1. P2 Fake-PASS Loopholes Closed (`#1`–`#9`)

| Audit Item | Previous Loophole | Enforcement in `ark-render-lint` & `prove-renderer.ts` | Rule |
| --- | --- | --- | --- |
| P2 #1 | WGSL mutated/compressed sun intensity & fog after `E006` compared uniforms | `StrictSceneLightingAudit` requires `post_shader_clamps.is_empty()` AND `post_shader_clamps_verified_none == Some(true)` | `E006` |
| P2 #2 | Visually tuned substitutes passed telemetry-only checks | `E010` compares actual `--native-png` vs `--vulkan-png` (and optional `--baseline-png`) across whole-frame + all 64 8x8 tiles | `E010` |
| P2 #3 | `Mapped` covered scalar tints/obelisk exemptions/neutral 1x1 binds; `E003` mip check only ran if producer declared `MipDegraded`; normal/ORM dims inferred from albedo or copied from decoded dims | `E002` requires `MaterialBindingProvenance::VerifiedDrawBindings` and rejects `neutral_view_substituted` / `obelisk_or_name_exemption`; `E003` runs mip ratio checks unconditionally (`src>=512 && dec<256`, `src>=2048 && dec<512`, `dec<=1`) regardless of `TextureAuditStatus` and requires `TextureDimsProvenance::VerifiedSourceAndGpuView` | `E002`, `E003` |
| P2 #4 | `RealUeWeightmap` ignored `used_fallback_weights`; `ue_foliage_instances` compared against host's own capped synthetic scatter | `E004` fails on `used_fallback_weights == Some(true)` or omitted flag, truncated layers, or missing layer textures; `E005` fails on `ClutterReferenceSource::HostSyntheticScatter`, `host_scatter_capped == Some(true)`, or unverified scatter reference | `E004`, `E005` |
| P2 #5 | 1 streamable page = `NaniteLeafPages` unconditional PASS; static triangle caps (~15k/500k) passed; tangents inferred from `size_of::<LiveVertex>()`; `detect_wgsl_normal_y_convention` accepted comments; sRGB flags hardcoded `true` | `E001` rejects single-page `NaniteLeafPages`, explicit static caps, `<10%` / `<=16,384` tri caps on `>=50k` Nanite meshes, and omitted page provenance; `E008` provides comment-stripping `verify_wgsl_normal_y_code()`, rejects `CommentOrSubstringHeuristic` / `HardcodedConstant` / omitted provenance, and requires `TangentProvenance::VerifiedPerVertexStream` | `E001`, `E008` |
| P2 #6 | `E006` overwrote unset UE cloud bottom with Vulkan fallback; 10 scalars had no presence flags; export could drain mismatched scene epoch | `E006` requires `ue_present_flags` covering `SUN \| SKY_LIGHT \| VOLUMETRIC_CLOUD \| HEIGHT_FOG \| POST_PROCESS \| WATER_LEVEL` (`0x7b`), rejects `ue_truth_overwritten_from_fallback == Some(true)`, and rejects `scene_epoch_matched == Some(false)` | `E006` |
| P2 #7 | `E007` accepted cumulative historical redirect counters or host-invented `DedicatedRgba8Redirect` without client telemetry | `E007` requires a same-frame `FrameCompositionReceipt` with `receipt.frame_index == audit.frame_index`, `from_client_telemetry == true`, `typed_slate_format` in `{R8G8B8A8Unorm, B8G8R8A8Unorm}`, `present_outcome == CompositedPresented`, and `frame_slate_draws > 0` | `E007` |
| P2 #8 | Missing JSON arrays deserialized empty and printed `PASS`; `prove-renderer.ts` ran `check` without `--strict` and never failed on lint errors or missing `parity-audit.json` | `E009` (`missing-evidence`) inspects raw JSON keys and fails on any omitted section, empty array without non-empty `EvidenceStatus::ProvenAbsent { reason }`, missing `parity-audit.json`, or `MapNameSource::DefaultFallback`; omitted pillars print `NO_EVIDENCE` (never `PASS`); `prove-renderer.ts` invokes `ark-render-lint check --strict --native-png ... --vulkan-png ...` and throws `Failure` unless opt-in `--allow-lint-fail` is passed | `E009`, `prove-renderer.ts` |
| P2 #9 | `verify-offsets` counted manually documented private fields alongside SDK-verified reflected fields | `format_sdk_verification` explicitly labels non-reflected fields as `(NOT SDK-verified, manually documented)` and states `PASS` applies to reflected fields only | `verify-offsets` |

---

## 2. `E010` (`visual-pixel-diff`) Metric Specification

Implemented in pure Rust (`#![forbid(unsafe_code)]`, `png = "0.18.1"`) inside `crates/ark-render-lint/src/pixel_diff.rs`. Decodes `--native-png`, `--vulkan-png`, and optional `--baseline-png` to normalized `RGB8` and partitions the frame into an `8 x 8` grid (`64` tiles, each reported as `tile(col, row) [x0..x1, y0..y1]`).

| Metric | Whole-Frame Threshold | Per-Tile (8x8) Threshold | Failure Mode Caught |
| --- | --- | --- | --- |
| CIELAB `deltaE_mean` | `<= 6.0` | `<= 10.0` | Global / regional color, lighting, material, and sky drift |
| CIELAB `deltaE_p95` (exact `select_nth`) | `<= 15.0` | `<= 22.0` | High-contrast localized artifacts (dinos, rocks, foliage silhouettes) |
| SSIM (8x8 luminance blocks) | `>= 0.85` | `>= 0.70` | Structural misalignment, missing geometry/clutter, water wave divergence |
| Luminance / Chroma 32-bin JSD (`[0, 1]`) | `<= 0.08` / `<= 0.08` | `<= 0.15` / `<= 0.15` | Exposure distribution shift, grey-vs-sandstone chroma collapse |
| High-Frequency Sharpness Ratio (`HFx`, 3x3 Laplacian RMS) | `0.70x..1.45x` | `0.55x..1.65x` | Blurry shadows/untextured sand (`HFx < 0.55x`) and noisy static/oversharpening (`HFx > 1.65x`) |
| Highlight Clip / Blowout Delta (`RGB >= 250` or `Y >= 245`) | `\|delta\| <= 2.0pp` | `\|delta\| <= 5.0pp` | Blown-out obelisk emissive and clipped sky/clouds |
| Mean Luminance Delta (`vulkan - native`) | `\|delta\| <= 10.0` | `\|delta\| <= 18.0` | Localized shadow crush / exposure lift |
| Optional `--baseline-png` Non-Regression | `deltaE +0.5`, `SSIM -0.01`, `JSD +0.01`, `\|ln(HFx)\| +0.08`, `\|clip\| +0.5pp` | `deltaE +2.0`, `SSIM -0.05`, `\|clip\| +2.0pp`, `\|ln(HFx)\| +0.20` | Blocks any capture that regresses relative to a prior Vulkan capture |

---

## 3. Hardened `prove-renderer.ts` Gate

`client/crates/asa-client-prof/prove-renderer.ts` now:
1. Invokes `ark-render-lint check <parity-audit.json> --strict --native-png renderer-off.png --vulkan-png renderer-cutover-on.png` (plus `--baseline-png` when passed via CLI or `ASA_RENDERER_BASELINE_PNG`).
2. Writes full structured JSON to `parity-lint.json` and persists `parityLint` + `allowLintFail` inside `result.json`.
3. Fails the run (`throw new Failure(...)`) whenever `--strict` exits non-zero, reports any error (`E001`–`E010`), or `parity-audit.json` is missing.
4. Keeps `--allow-lint-fail` (default `false`) strictly as an opt-in diagnostic capture flag.

---

## 4. Retroactive Real-Capture Proofs (`island-iMUaXo` & `island-rYESx4`)

All commands below were executed with `target/release/ark-render-lint.exe` against the saved captures under `C:\Users\Jk101\Projects\asa-render\.runs\renderer\`.

### 4.1 `island-iMUaXo` (`parity-audit.json` + own `renderer-off.png` vs `renderer-cutover-on.png`)

Command:
```text
ark-render-lint check C:\Users\Jk101\Projects\asa-render\.runs\renderer\island-iMUaXo\parity-audit.json --strict \
  --native-png C:\Users\Jk101\Projects\asa-render\.runs\renderer\island-iMUaXo\renderer-off.png \
  --vulkan-png C:\Users\Jk101\Projects\asa-render\.runs\renderer\island-iMUaXo\renderer-cutover-on.png
```

Result: **EXIT 1 — `FAIL: 9 error(s), 3 warning(s)`** (previously only 5 errors with `E004`, `E007`, `E008`, and `E010` silently passing, and 180 statically-capped Nanite rocks ignored!).

| Code | Pillar | Status | Exact Retroactive Finding |
| --- | --- | --- | --- |
| `E001` | Nanite & Geometry | `FAIL` | **269** degraded Nanite assets (up from 73): `73` LOD0 fallback + **180 static-cap/single-page `NaniteLeafPages`** (`UltimateRock_06` `15,374/500,000 = 3.1%`, `UltimateRock_04` `3.0%`, `SM_MediumRock_01` `3.1%`, `UltimateRock_05` `3.0%`) + `196` unverified page provenance (`268,219,348,871` missing instance-tris) |
| `E002` | Materials | `FAIL` | **447** materials (`802,689` instances): `MI_Shared_Rocks` (`273,090` inst) and 445 others failed `unverified_material_binding_provenance` |
| `E003` | Textures & VT | `FAIL` | **573** textures: `2` severe mip losses + `573` `missing_texture_dims_provenance` (`T_Rock_01_Albedo`/`Material`/`Normal`, `T_LinearColor_VT`) |
| `E004` | Landscape | `FAIL` | **108/108** tiles failed `used_fallback_weights=unverified(omitted)` despite claiming `RealUeWeightmap` |
| `E005` | Foliage & Clutter | `FAIL` | `0/89,144` instances drawn (`-100.0%`), `108` tiles flagged `unverified_and_suspected_host_scatter_cap(varieties=165, ref_inst=1152)` |
| `E006` | Lighting & Atmosphere | `FAIL` | `3` violations: `water_level_z` drift (`-5000.0 cm` vs `-14460.2 cm`, `9460.2 cm` delta), missing `ue_present_flags` (`0x7b`), unverified `post_shader_clamps_verified_none` |
| `E007` | Slate & Cutover | `FAIL` | Missing same-frame `FrameCompositionReceipt` (historical `slate_draws_redirected=2492` rejected) |
| `E008` | Shader Invariants | `FAIL` | `4` violations: unverified `normal_y_provenance`, `306` normal-mapped meshes (`607,054` inst) lacking `VerifiedPerVertexStream` tangents, unverified `srgb_albedo_provenance`, unverified `linear_orm_provenance` |
| `E009` | Audit Evidence | `PASS` | All 7 top-level JSON sections present and non-empty |
| `E010` | Visual Pixel Diff | `FAIL` | `1920x1080`, **64/64 tiles failed** (also catches that `island-iMUaXo/renderer-off.png` was captured from a pre-spawn cove camera before 1P spawn): `deltaE(mean=31.13, p95=66.59, max=175.75)`, `ssim=0.2828`, `luma_jsd=0.1404`, `chroma_jsd=0.1558`, `HFx=1.939x`, `luma_delta=-11.36`, `clip_delta=+2.38pp (nat=3.15%, vk=5.54%)` |
| `W001`/`W003`/`W004` | Warnings | `WARN` | `7` Nanite 10–50% meshes (`W001`), `410` >=256px mild mip caps (`W003`), `1` tile 100% proj-culled (`W004`) |

### 4.2 `island-rYESx4` (missing `parity-audit.json` + `renderer-off.png` vs `renderer-cutover-on.png`)

Command:
```text
ark-render-lint check C:\Users\Jk101\Projects\asa-render\.runs\renderer\island-rYESx4\parity-audit.json --strict \
  --native-png C:\Users\Jk101\Projects\asa-render\.runs\renderer\island-rYESx4\renderer-off.png \
  --vulkan-png C:\Users\Jk101\Projects\asa-render\.runs\renderer\island-rYESx4\renderer-cutover-on.png
```

Result: **EXIT 1 — `FAIL: 2 error(s), 1 warning(s)`**:
- `E009` (`Audit Evidence: FAIL`): `10` missing-evidence offenders (`parity-audit.json` missing on disk, all 7 sections omitted, `map_name` empty, `resolution` `0x0`). All 8 telemetry pillars explicitly report **`NO_EVIDENCE`** (never `PASS`).
- `E010` (`Visual Pixel Diff: FAIL`): `1920x1080`, **64/64 tiles failed**:
  - Whole frame: `deltaE(mean=18.40, p95=45.24, max=131.84)`, `ssim=0.4120`, `luma_jsd=0.0844`, `chroma_jsd=0.0469`, `HFx=1.525x`, `luma_delta=+0.58`, `clip_delta=-3.87pp (nat=5.27%, vk=1.40%)`.

### 4.3 Same-Camera Regression Diff: `island-rYESx4` (Baseline) -> `island-iMUaXo` (Current) vs Native UE5

Both `island-rYESx4/renderer-cutover-on.png` and `island-iMUaXo/renderer-cutover-on.png` share the exact South-1 beach 1P spawn camera of `island-rYESx4/renderer-off.png`. Running `E010` with `--baseline-png`:

```text
ark-render-lint check C:\Users\Jk101\Projects\asa-render\.runs\renderer\island-iMUaXo\parity-audit.json --strict \
  --native-png C:\Users\Jk101\Projects\asa-render\.runs\renderer\island-rYESx4\renderer-off.png \
  --vulkan-png C:\Users\Jk101\Projects\asa-render\.runs\renderer\island-iMUaXo\renderer-cutover-on.png \
  --baseline-png C:\Users\Jk101\Projects\asa-render\.runs\renderer\island-rYESx4\renderer-cutover-on.png
```

Result: **EXIT 1 — `FAIL: 9 error(s), 3 warning(s)`**, **64/64 tiles failed**, **59 baseline regressions detected**:

| Whole-Frame Metric | `island-rYESx4` (Baseline) | `island-iMUaXo` (Current) | Regression Delta |
| --- | --- | --- | --- |
| `deltaE_mean` | `18.40` | **`24.61`** | **`+6.21`** (worse) |
| `deltaE_p95` | `45.24` | **`52.23`** | **`+7.00`** (worse) |
| `deltaE_max` | `131.84` | **`159.55`** | **`+27.71`** (worse) |
| `SSIM` | `0.4120` | **`0.3619`** | **`-0.0501`** (worse) |
| `luma_hist_jsd` | `0.0844` | **`0.1253`** | **`+0.0409`** (worse) |
| `chroma_hist_jsd` | `0.0469` | **`0.0935`** | **`+0.0467`** (worse) |
| `HFx` | `1.525x` | **`1.719x`** | noisier (`+0.194x`) |
| `luma_mean_delta` | `+0.58` | **`-3.82`** | darker exposure shift |
| `highlight_clip_vulkan_pct` | `1.40%` | **`5.54%`** | **`+4.14pp`** more clipped highlights |

#### Exact 8x8 Tile Regression Verification by Scene Feature

| Visual Regression | Exact Tile Coordinates | `island-rYESx4` -> `island-iMUaXo` Metrics | Triggered `E010` Failure Reasons |
| --- | --- | --- | --- |
| **Obelisk emissive blowout** | `tile(4, 1) [960..1200, 135..270]` & `tile(3, 1) [720..960, 135..270]` | `tile(4,1)` clip `+0.17pp -> +12.77pp` (`nat=1.84%, vk=14.60%`); `tile(3,1)` `deltaE 13.82 -> 31.63 (+17.81)`, `SSIM 0.7733 -> 0.6080`, `HFx 7.121x -> 10.000x` | `highlight_blowout=+12.77pp`, `deltaE_mean`, `HFx(noisy)`, `baseline_regression` |
| **Water shading & ripples** | `tile(4, 4) [960..1200, 540..675]`, `tile(5, 4) [1200..1440, 540..675]`, `tile(6, 4) [1440..1680, 540..675]` | `tile(5,4)` `deltaE 14.76 -> 20.64`, `SSIM 0.2370`, `HFx 1.834x`, `luma_delta -7.4 -> -33.3`, `luma_jsd 0.113 -> 0.282` | `deltaE_mean`, `ssim<0.70`, `luma_jsd`, `chroma_jsd`, `HFx(noisy)`, `exposure_delta` |
| **Blurry beach shadows** | `tile(3, 5) [720..960, 675..810]`, `tile(4, 5) [960..1200, 675..810]` | `tile(3,5)` `HFx 0.659x -> 0.495x`; `tile(4,5)` `HFx 0.802x -> 0.550x`, `deltaE 18.62 -> 21.78`, `exposure_delta +21.8` | `HFx<0.55x(blurry)`, `deltaE_mean`, `ssim<0.70`, `luma_jsd`, `chroma_jsd` |
| **Rocks (left boulders)** | `tile(1, 3) [240..480, 405..540]`, `tile(0, 4) [0..240, 540..675]` | `tile(1,3)` `deltaE 18.36 -> 32.86 (+14.49)`, `SSIM 0.5878 -> 0.2078 (-0.3800)`, `HFx 0.899x -> 3.080x`; `tile(0,4)` `deltaE 38.36`, `chroma_jsd 0.831` | `HFx=3.080x(noisy)`, `chroma_jsd=0.8307`, `ssim<0.70`, `baseline_regression` |
| **Barren beach clutter** | `tile(6, 6) [1440..1680, 810..945]`, `tile(3, 7) [720..960, 945..1080]`, `tile(4, 7) [960..1200, 945..1080]` | `tile(6,6)` `deltaE 21.75 -> 28.12`, `luma_jsd 0.244 -> 0.753`, `HFx 1.336x -> 0.780x`, `luma_delta +56.3`; `tile(3,7)` `deltaE 9.57 -> 39.68 (+30.11)`, `SSIM 0.5808 -> 0.3075` | `deltaE_mean`, `ssim<0.70`, `luma_jsd`, `exposure_delta`, `baseline_regression` |
| **Dinos (red bronto in canopy)** | `tile(5, 2) [1200..1440, 270..405]`, `tile(6, 2) [1440..1680, 270..405]` | `tile(5,2)` `deltaE 24.32 -> 27.98`, `p95 67.14`, `SSIM 0.1871`, `clip -4.48pp -> +8.40pp`, `HFx 1.919x`; `tile(6,2)` `SSIM 0.0579` | `highlight_blowout=+8.40pp`, `HFx(noisy)`, `ssim<0.70`, `exposure_delta=-30.9` |
| **Sky & exposure shift** | `tile(3, 0) [720..960, 0..135]`, `tile(5, 1) [1200..1440, 135..270]`, `tile(7, 0) [1680..1920, 0..135]` | `tile(3,0)` `deltaE 23.02 -> 44.08 (+21.07)`, `luma_delta -107.5`, `luma_jsd 0.988`, `chroma_jsd 0.975`; `tile(5,1)` clip `+13.02pp -> +69.59pp`; `tile(7,0)` clip `-6.32pp -> +41.00pp` | `exposure_delta=-107.5`, `highlight_blowout`, `luma_jsd`, `chroma_jsd`, `HFx(noisy)`, `baseline_regression` |
