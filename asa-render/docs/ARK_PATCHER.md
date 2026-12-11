# `OpenARK.exe` (`crates/ark-patcher`) — Self-Contained Companion App for ASA & ASE

`OpenARK.exe` is the single-file native Windows distribution for OpenARK (`432×312` logical px, DPI-scaled Win32 + GDI/GDI+, zero Electron/WebView/Node/GPU dependencies). Players download ONE file — `OpenARK.exe` from GitHub Releases (`github.com/Noisemaker111/OpenARK`) — double-click it, pick **ASA** or **ASE**, and install, update, or remove everything with one click. No ZIP archives and no manual DLL copying.

All ASA and ASE payloads are compressed and embedded directly inside `OpenARK.exe` at release build time and verified by SHA-256 (plus strict Ed25519 signature verification for ASE payloads against `ark-render/crates/ark-loader/signing-pubkey.txt`) before any file is written.

## Self-Update & Automatic Payload Refresh

- Every release stamps its version from the GitHub Release tag (`OPENARK_VERSION=X.Y.Z`).
- On launch, `OpenARK.exe` checks `https://api.github.com/repos/Noisemaker111/OpenARK/releases/latest`.
- If a newer version exists, it downloads `OpenARK.exe` and `OpenARK.exe.sha256` over HTTPS, verifies SHA-256 and the PE header (failing closed and keeping the current exe on any mismatch), renames the running exe aside (`OpenARK.exe.old`), moves the new exe into place, and relaunches.
- When `OpenARK.exe` launches at a newer version than an installed receipt, it refreshes any already-installed ASA/ASE modules automatically without modifying uninstalled modules or user saves.

## Independent Modules & Separate-Directory Guarantee

| Module | Product | Install Location | ASA (`AppID 2399830`) | ASE (`AppID 346110`) |
| --- | --- | --- | --- | --- |
| **Performance & Bug Fixes** | `client-perf` | Existing Steam install (`ShooterGame\Binaries\Win64\`) | Embedded `VERSION.dll` + `asa_client_prof.dll` + `ark-perf.json`, Steam flags `-NoBattlEye -NOSPLASH` | Embedded `d3d11.dll` (`ark-loader`) + Ed25519-signed `ark-payload/payload-vN.{dll,manifest.json}` & `state.json` + `ark-perf.json`, Steam flags `-NoBattlEye` |
| **Tiny Install** | `live-stream` | **Own separate folder** (default `<SteamLibrary>\steamapps\common\ARK Survival Ascended (Stream)` / `ARK (Stream)`, or custom via `Change` / `--stream-dir`) | Hydrated `~0.64 GiB` minimal core + embedded `VERSION.dll` + `asa-client-stream.exe` + `ark-stream.json` + `ark-stream-manifest.json` + `Launch ARK (Stream).cmd` | Hydrated `~0.37 GiB` minimal core + embedded `d3d11.dll` + Ed25519-signed `ark-payload/` + `ark_symbols.bin` (~23 KB replacing 336 MB PDB) + `ark-stream.json` + `ark-stream-manifest.json` + `Launch ARK (Stream).cmd` |

- **Zero mutation of existing Steam installs by Tiny Install (`StreamBootstrap`):** Installing or removing **Tiny Install** NEVER writes to, shrinks, moves, or deletes any file inside an existing full Steam ARK directory, and NEVER touches Steam `localconfig.vdf`. Fail-closed path guards reject pointing `--stream-dir` at an existing full ARK folder, any Steam library/common root, or any directory containing existing ARK executables or `.pak`/`.ucas`/`.utoc` files.
- **Safe manifest-tracked removal:**
  - **Performance & Bug Fixes** tracks every Win64 file in `.ark-patcher-state.json` (with SHA-256 + `.ark-patcher.bak` backups for preexisting DLLs) and restores exact original Steam `LaunchOptions` on uninstall.
  - **Tiny Install** tracks every hydrated core file and staged runtime file in `<stream_dir>\.ark-patcher-stream.json`. Clicking **Remove** deletes ONLY manifest-tracked files and removes `<stream_dir>` itself only when strictly empty — leaving `0` leftovers on a clean remove while preserving any player saves or personal files outside our manifest.
- **Steam `localconfig.vdf` integration (`client-perf` only):** Auto-detects Steam via `HKCU\Software\Valve\Steam` (or `--steam-root <dir>`), scans `steamapps\libraryfolders.vdf` + `appmanifest_<appid>.acf`, creates a once-only `localconfig.vdf.ark-patcher.bak` on first touch, preserves unrelated apps and preexisting user launch flags verbatim, warns when `steam.exe` is running, and restores exact original `LaunchOptions` on uninstall.

## Build, Test & Release

Releases are cut only from a clean `main` commit matching `origin/main` via `.github/workflows/release.yml` (publishes `OpenARK.exe` and `OpenARK.exe.sha256` only):

```bash
# Cut a GitHub Release from clean main matching origin/main (one button)
bun tools/openark.ts release --bump minor   # or --bump patch

# Offline test suite (isolated temp Steam trees — never touches live Steam)
cargo test --manifest-path asa-render/crates/ark-patcher/Cargo.toml

# Local self-contained build + empty-folder isolated Steam E2E proof
bun tools/openark.ts patcher --build-payloads
```

## CLI Usage (Shares 100% of GUI Engine)

```bash
OpenARK.exe --version
OpenARK.exe status    --game asa [--steam-root <dir>] [--game-dir <dir>] [--stream-dir <dir>] [--json]
OpenARK.exe install   --game asa --perf [--stream] [--stream-dir <dir>] [--steam-root <dir>]
OpenARK.exe uninstall --game asa --stream [--stream-dir <dir>] [--steam-root <dir>]
OpenARK.exe uninstall --game asa --all    [--steam-root <dir>]
OpenARK.exe update    [--steam-root <dir>] [--json]
```

For GUI visual verification on an isolated Steam tree without touching real Steam:

```bash
OpenARK.exe --game asa --steam-root <temp_steam> --no-update --screenshot preview.png
```
