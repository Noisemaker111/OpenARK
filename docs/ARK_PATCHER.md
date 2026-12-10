# `ark-patcher` — Single-Binary Companion Patcher for ASA & ASE

`ark-patcher.exe` is a compact, pocket-sized (`432×312` logical px, DPI-scaled) zero-runtime native Windows utility (Win32 + GDI/GDI+, `<1 MB` release LTO binary, zero Electron/WebView/Node/GPU dependencies) modeled after T7 Patch. Players pick **ASA** or **ASE**, click **Install** or **Remove** on either independent patch, and launch ARK normally from Steam.

## Independent Modules (5-Product Architecture)

Both modules install and uninstall independently and share a reference-counted proxy loader DLL so neither forces the other:

| Module | Product | ASA (`AppID 2399830`) | ASE (`AppID 346110`) |
| --- | --- | --- | --- |
| **Performance & Bug Fixes** | `client-perf` | `VERSION.dll` (shared) + `asa_client_prof.dll` + `ark-perf.json`, Steam flags `-NoBattlEye -NOSPLASH` | `d3d11.dll` (shared `ark-loader`) + Ed25519-signed `ark-payload/payload-vN.{dll,manifest.json}` & `state.json` (shared, or HTTPS-fetched) + `ark-perf.json`, Steam flags `-NoBattlEye` (`ark-stream.json` absent -> `PerfOnly` zero streaming overhead) |
| **Tiny Install** | `live-stream` | `VERSION.dll` (shared) + `asa-client-stream.exe` + `ark-stream.json`, Steam flags `-NoBattlEye -NoHangDetection -arkstream` (`25 GB vs 212 GB`) | `d3d11.dll` (shared `ark-loader`) + Ed25519-signed `ark-payload/payload-vN.{dll,manifest.json}` & `state.json` (shared) + `ark_symbols.bin` (~23 KB replacing 336 MB PDB) + `ark-stream.json` (`perf_hooks_enabled: false` standalone, `true` with Perf), Steam flags `-NoBattlEye -arkstream=http://127.0.0.1:8088` (`<1 GB vs 338 GB`) |

- **Receipt tracking (`.ark-patcher-state.json`):** Written inside `ShooterGame\Binaries\Win64\` with SHA-256 hashes and per-file module ownership. Uninstalling removes ONLY files whose owner count drops to zero, prunes empty managed subdirectories (e.g., `ark-payload/`), restores any preexisting user DLL backed up as `*.ark-patcher.bak`, and deletes the receipt itself when no modules remain.
- **Steam `localconfig.vdf` integration:** Auto-detects Steam via `HKCU\Software\Valve\Steam` (or `--steam-root <dir>`), scans `steamapps\libraryfolders.vdf` + `appmanifest_<appid>.acf`, creates a once-only `localconfig.vdf.ark-patcher.bak` on first touch, merges ONLY the active module flags while preserving unrelated apps and preexisting user launch flags verbatim, warns when `steam.exe` is running, and restores exact original `LaunchOptions` on full uninstall.

## Build, Test & Package Commands

```bash
# Offline test suite (isolated temp Steam trees — never touches live Steam)
CARGO_TARGET_DIR=crates/ark-patcher/target cargo test --manifest-path crates/ark-patcher/Cargo.toml

# Release binary (<5 MB LTO single exe)
CARGO_TARGET_DIR=crates/ark-patcher/target cargo build --release --manifest-path crates/ark-patcher/Cargo.toml

# Bundle ark-patcher.exe + real built ASA/ASE payloads + SHA256SUMS.txt and run E2E isolated proof
bun tools/pack-patcher.ts
```

## CLI Usage (Shares 100% of GUI Engine)

```bash
ark-patcher.exe status    --game asa [--steam-root <dir>] [--game-dir <dir>] [--json]
ark-patcher.exe install   --game asa --perf [--stream] [--payload-dir <dir>] [--steam-root <dir>]
ark-patcher.exe uninstall --game asa --perf [--steam-root <dir>]
ark-patcher.exe uninstall --game asa --all  [--steam-root <dir>]
```

For GUI visual verification on an isolated Steam tree without touching real Steam:

```bash
ark-patcher.exe --game asa --steam-root <temp_steam> --payload-dir dist/ark-patcher/payloads --screenshot before.png
```
