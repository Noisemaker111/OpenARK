# `ark-patcher` — Single-Binary Companion Patcher for ASA & ASE

`ark-patcher.exe` is a compact, pocket-sized (`432×312` logical px, DPI-scaled) zero-runtime native Windows utility (Win32 + GDI/GDI+, `<1 MB` release LTO binary, zero Electron/WebView/Node/GPU dependencies) modeled after T7 Patch. Players pick **ASA** or **ASE** and install either or both independent products with one click.

## Independent Modules & Separate-Directory Guarantee

| Module | Product | Install Location | ASA (`AppID 2399830`) | ASE (`AppID 346110`) |
| --- | --- | --- | --- | --- |
| **Performance & Bug Fixes** | `client-perf` | Existing Steam install (`ShooterGame\Binaries\Win64\`) | `VERSION.dll` + `asa_client_prof.dll` + `ark_vk_pipeline.dll` (Vulkan 1.3 real-shader stack, staged when bundled) + `ark_renderer_host.dll` (clean-sheet Rust Vulkan renderer host, staged reversibly when bundled, required only on `--cutover`) + `ark-perf.json`, Steam flags `-NoBattlEye -NOSPLASH` | `d3d11.dll` (`ark-loader`) + Ed25519-signed `ark-payload/payload-vN.{dll,manifest.json}` & `state.json` (or HTTPS-fetched) + optional `ark_vk_pipeline.dll` + `ark-perf.json`, Steam flags `-NoBattlEye` |
| **Tiny Install** | `live-stream` | **Own separate folder** (default `<SteamLibrary>\steamapps\common\ARK Survival Ascended (Stream)` / `ARK (Stream)`, or custom via `Change` / `--stream-dir`) | Hydrated `~0.64 GiB` minimal core (`ArkAscended.exe`, Win64/Engine DLLs, `global.ucas`, `.utoc`s, `.header-blocks.{json,bin}` sidecars) + `VERSION.dll` + `asa-client-stream.exe` + `ark-stream.json` (`virtual_containers`, `separate_install: true`) + `ark-stream-manifest.json` + `Launch ARK (Stream).cmd` (perf hooks off — no `asa_client_prof.dll` / `ark_vk_pipeline.dll` staged) | Hydrated `~0.37 GiB` minimal core (`ShooterGame.exe`, Win64 DLLs, `Engine/`, `Config/`, `PackageInfo.bin`, `Cookinfo.bin`, `Splash/`) + `d3d11.dll` + signed `ark-payload/` + optional `ark_vk_pipeline.dll` + `ark_symbols.bin` (~23 KB replacing 336 MB PDB) + `ark-stream.json` + `ark-stream-manifest.json` + `Launch ARK (Stream).cmd` |

- **Zero mutation of existing Steam installs by Tiny Install (`StreamBootstrap`):** Installing or removing **Tiny Install** NEVER writes to, shrinks, moves, or deletes any file inside an existing full Steam ARK directory, and NEVER touches Steam `localconfig.vdf`. When a local Steam install is detected, `StreamBootstrap` safely copies ONLY the minimal non-`.ucas`/`.pak` runtime core (`~0.64 GiB` ASA excluding multi-GiB `pakchunk*.ucas`/`*.pak`/`BattlEye`/`CrashReportClient`/`Movies`/`Saved`/`Manifest_*.txt`; `~0.37 GiB` ASE excluding `SeekFreeContent/`/`*.pdb`/`*.sm4`/`*.pak`/`Movies`/`Saved`/`BattlEye`/`ShooterGameServer.exe`) into `<Game> (Stream)` via streaming 64 KiB atomic copies with SHA-256 tracking, stages virtual manifests/sidecars/launcher (`asa-client-stream.exe --from-config`), and runs a post-install readiness check (`StreamBootstrap::verify_readiness`) verifying every required runtime file and zero container leakage before reporting Ready. Fail-closed path guards reject pointing `--stream-dir` at an existing full ARK folder, any Steam library/common root, or any directory containing existing ARK executables or `.pak`/`.ucas`/`.utoc` files. Players can test and join a streamed server first, then safely uninstall their full 212 GB / 338 GB Steam copy whenever they choose.
- **Safe manifest-tracked removal:**
  - **Performance & Bug Fixes** tracks every Win64 file in `.ark-patcher-state.json` (with SHA-256 + `.ark-patcher.bak` backups for preexisting DLLs) and restores exact original Steam `LaunchOptions` on uninstall.
  - **Tiny Install** tracks every hydrated core file and staged runtime file in `<stream_dir>\.ark-patcher-stream.json`. Clicking **Remove** deletes ONLY manifest-tracked files and removes `<stream_dir>` itself only when strictly empty — leaving `0` leftovers on a clean remove while preserving any player saves or personal files outside our manifest.
- **Real-shader Vulkan 1.3 stack (safe mode by default):** `ark_renderer_host.dll` is a first-class ASA Performance payload again — `pack-patcher.ts` bundles it for ASA Perf (candidate builds under `asa-render/target/release/` and `asa-render/crates/ark-renderer-host/target/release/`) and no longer rejects it in the release-ZIP audit (the audit still flags genuinely forbidden game files such as `.pak`/`.ucas`/`.utoc`/`.pdb`). ASA Performance & Bug Fixes stages `VERSION.dll` + `asa_client_prof.dll` + `ark_vk_pipeline.dll` + `ark_renderer_host.dll` reversibly (SHA-256-tracked receipt with ref-counted owners, backup/restore on uninstall, `0` leftovers); ASE stages `d3d11.dll` + signed `ark-payload/` + optional `ark_vk_pipeline.dll` the same way and never uses the renderer host. The live ASA cutover stays **off** unless the player opts in with `install --game asa --perf --cutover` (backwards-compatible alias `--real-shader-cutover`, or env `ARK_PATCHER_CUTOVER=1` / `ARK_PATCHER_REAL_SHADER_CUTOVER=1` / `ASA_RUST_RENDERER=1` + `ASA_RUST_RENDERER_CUTOVER=1`): that records `renderer: "ark-vk-renderer"`, `renderer_host_dll: "ark_renderer_host.dll"`, `cutover: true` (plus `ASA_RUST_RENDERER=1` / `ASA_RUST_RENDERER_CUTOVER=1` / `ASA_REAL_SHADER_CUTOVER=1`) in `ark-perf.json`, requires both bundled DLLs (fails closed when missing), and never edits Steam launch flags. ASA Tiny Install never stages `ark_renderer_host.dll` (hydration classifies it `SkipExcluded`), and ASE/Tiny misuse of the toggle fail closed before any file is written.
- **Steam `localconfig.vdf` integration (`client-perf` only):** Auto-detects Steam via `HKCU\Software\Valve\Steam` (or `--steam-root <dir>`), scans `steamapps\libraryfolders.vdf` + `appmanifest_<appid>.acf`, creates a once-only `localconfig.vdf.ark-patcher.bak` on first touch, preserves unrelated apps and preexisting user launch flags verbatim, warns when `steam.exe` is running, and restores exact original `LaunchOptions` on uninstall.

## Build, Test & Release Packaging

```bash
# Offline test suite (isolated temp Steam trees — never touches live Steam)
CARGO_TARGET_DIR=crates/ark-patcher/target cargo test --manifest-path crates/ark-patcher/Cargo.toml

# Release binary (<1 MB LTO single exe)
CARGO_TARGET_DIR=crates/ark-patcher/target cargo build --release --manifest-path crates/ark-patcher/Cargo.toml

# Bundle dist/ark-patcher/ + dist/ark-patcher-win64.zip (0 copyrighted game files verified) + isolated Steam E2E proof
bun tools/pack-patcher.ts --zip
```

## CLI Usage (Shares 100% of GUI Engine)

```bash
ark-patcher.exe status    --game asa [--steam-root <dir>] [--game-dir <dir>] [--stream-dir <dir>] [--json]
ark-patcher.exe install   --game asa --perf [--cutover | --real-shader-cutover] [--stream] [--stream-dir <dir>] [--payload-dir <dir>] [--steam-root <dir>]
ark-patcher.exe uninstall --game asa --stream [--stream-dir <dir>] [--steam-root <dir>]
ark-patcher.exe uninstall --game asa --all    [--steam-root <dir>]
```

For GUI visual verification on an isolated Steam tree without touching real Steam:

```bash
ark-patcher.exe --game asa --steam-root <temp_steam> --payload-dir dist/ark-patcher/payloads --screenshot preview.png
```

## Clean Separate-Dir Steam E2E (Real Compiled Binaries, ASA + ASE)

`tools/e2e-steam-clean.ts` proves the full player lifecycle on **isolated mock Steam trees** (`%TEMP%\opencode\openark-steam-e2e-<id>`, never a real Steam folder) for **both games** using only **real compiled PE64 binaries** — there is no synthetic payload fallback; missing or non-PE64 artifacts fail closed with the exact build command. Every staged file is verified `MZ` + `PE\0\0` + machine `0x8664` + PE32+ magic + required exports (`ark_vk_pipeline_abi_version`, `D3D11CreateDevice`, `ark_payload_activate_v1`) and SHA-256-equal to the built artifact. The ASE payload is Ed25519-signed locally (`publish-client-dll.ts --sign-local`) into the staging payload root when the PC signing key is present.

```bash
# 1. Build real binaries (paths + exact commands are also in binaryCandidates() in the runner):
#    ark-patcher.exe (crates/ark-patcher, release), asa_client_loader.dll (client, release),
#    asa_client_prof.dll (client, --profile fast), ark_vk_pipeline.dll (crates/ark-vk-pipeline,
#    release, ARK_DXIL_SPIRV_LIB_DIR=<dxil-spirv-win64-lib>), asa-client-stream.exe (client-stream, release),
#    ASE d3d11.dll + ark_payload.dll (ark-render crates, release) + ark_symbols.bin via pdbscan.
# 2. Run the proof (exit 0; structured JSON receipt path printed; temp tree removed unless --keep):
bun asa-render/tools/e2e-steam-clean.ts [--keep] [--json] [--receipt <path>]
bun test asa-render/tools/e2e-steam-clean.test.ts
asa-render/node_modules/.bin/tsc.exe --noEmit -p asa-render
```

Per game the runner snapshots SHA-256 of every original file, then: **(1)** Tiny Install hydrates `<Game> (Stream)` only (real loader/stream binaries staged, `ark_renderer_host.dll` absent — ASA Perf-only payload, never hydrated into Tiny Install, no `.pak`/`pakchunk*.ucas` leakage, launcher `.cmd` dry-validated — every `%WIN64%` ref resolved, nothing executed) with the original Steam tree and `localconfig.vdf` byte-for-byte untouched; **(2)** Performance install — ASA with `--real-shader-cutover` (records `ASA_REAL_SHADER_CUTOVER=1` in `ark-perf.json`, stages real `ark_vk_pipeline.dll` + `asa_client_prof.dll`, records the `localconfig.vdf.ark-patcher.bak` backup), ASE normal perf (the cutover flag is ASA-only today and is proven to fail closed with zero files written first); **(3)** selective uninstall — perf removed while the stream dir stays intact, then stream removed: `<Game> (Stream)` gone, `0` OpenARK leftovers in the game dir, and every original file plus `localconfig.vdf` restored byte-for-byte. First green run (2026-12-11): `28` checks, `7` real PE64 binaries (`ark-patcher.exe` 575,488 B, `VERSION.dll` 496,128 B, `asa_client_prof.dll` 1,945,088 B, `ark_vk_pipeline.dll` 4,178,432 B, `asa-client-stream.exe` 1,954,304 B, ASE `d3d11.dll` 451,584 B, signed `payload-v1.dll` 5,496,320 B) + `ark_symbols.bin` 23,379 B; `bun test` `12/12` pass.
