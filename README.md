# OpenARK

**ARK: Survival Evolved (ASE, UE 4.5)** server, client and public desktop app in **Blood**, built from the real game's files. The Blood server is meant to run Jon's live maps. The repository also holds the live cluster panel and frozen compatibility shims for stock `ShooterGame.exe` and `ShooterGameServer`.

Download: [openark.noisemakerjon.com](https://openark.noisemakerjon.com/)

Everything for OpenARK is in this one repository, [Noisemaker111/OpenARK](https://github.com/Noisemaker111/OpenARK).

## Goals

- **A Blood server.** Stock ARK players join and play normally, mods included, far lighter than stock, eventually good enough for Jon's live maps.
- **A Blood client.** Identical to stock at the same settings, with big real FPS gains.
- **The public desktop app,** with Mod Studio as a slice of that same client.

And for all of it:

- Copied from the real game's files, never invented.
- Goal: 100% Blood, with no hidden C or Rust. Active C/Rust shims (`wgpu_shim.c`, `arkfix`, `livemods`, `panel`, `ark-render`) remain while they are still being replaced.
- Speed only counts when the comparison is fair.

## Score

A score is how much of everything the real game has, listed by a program from its own code, gives the answer the game's own function gives. The replayed recordings are only an alarm that a merge broke something: they cover a small part of the game, so a full one never means finished. Builders' own tests and notes are not a score.

- Trunk's newest scores, server and client: the [`score` branch](https://github.com/Noisemaker111/OpenARK/tree/score). Trunk CI writes them; nobody types a number here.
- What each score plays, what the lists of everything ARK does count, and how to ask either about one feature: [docs/scores.md](docs/scores.md).

What a player can download today is [release v0.1.20](https://github.com/Noisemaker111/OpenARK/releases/latest), `OpenARK.exe` for stock ARK. Its Blood replacement in `openark-blood-ui/` is not published, and the Blood server does not run the live maps. Known gaps (builders' notes, not checked): [server](docs/blood-ark-server-gaps.md), [client](docs/blood-ark-client-roadmap.md#what-is-still-missing). The client's renderer and DXBC→WGSL transpiler are now 100% Blood (`0` custom C renderer/transpiler lines left across `blood-ark-client/c/` after Waves 1–9 deleted all 20 custom C files / 11,712 lines, leaving only the WebGPU header and 742 lines of thin OS/audio/opaque-`u64` FFI bridges), though the repository still holds paused/compatibility Rust, so "all Blood" is not yet met repo-wide.

## Active Stack (Blood `v0.0.19`)

All new product, tooling, and engine development lives in Blood. Read the paused Rust trees only as reverse-engineered UE 4.5 format/protocol references.

| Directory | Role | What it holds |
|---|---|---|
| `blood-ark-client/` | **Client:** the Blood ARK client (`wgpu-native`) | Cooked mesh, texture, landscape, UMG UI and `UFont` rendering over a SoA world. The map's post-process volumes blend at the camera (biome colour grading, exposure, bloom). The inventory survivor is lit by its own preview world (directional light and ambient cubemap), not by the map. Sun shadows split the view into stock's cascades, and ground cover casts into them. The sun goes through the island's caustics light function, which dims it with water depth. Indirect diffuse comes from the island's reflection captures and ARK's baked cubemaps for them, with the sky light only where no capture reaches. See [docs/blood-ark-client-roadmap.md](docs/blood-ark-client-roadmap.md). |
| `client-answers/` | **Client:** what ARK's own client functions answered, to compare ours with | `bash tools/client-answers.sh`; [docs/client-answers.md](docs/client-answers.md). |
| `ark-client-list/` | **Client:** the list of everything ARK's own client does, and which of it ours has | Made from the stock client's program by a program; `blood run ark-client-list -- match`. |
| `openark-blood-ui/` | **Public desktop app** (`pkg/ui`, native D3D12 → `OpenARK.exe`) | Not published. Server browser with streaming pings, direct IP/invite, Steam Workshop browser (search, sort, item details, one-click mod download and install, also before a join), built-in Mod Studio world-slice tab with cooked `.uasset` browser, asset placement/weapon/inventory controls, one-click render viewer, built-in UE4 Workshop mod validator & multi-mod conflict auditor, and host-preset bridge (single `blood-ark-client.exe` renderer), game-fix install/repair/uninstall, Tiny Install, BattlEye warning, local Blood server hosting + RCON, launching Steam ARK or `blood-ark-client.exe`. |
| `blood-ark-server/` | **Server:** the Blood dedicated server, meant to run the live maps | `.ark` v9 + `.arkprofile`/`.arktribe` saves, stock wire protocol, cooked collision. See [docs/blood-ark-server-roadmap.md](docs/blood-ark-server-roadmap.md). |
| `stock-answers/` | **Server** native method generator and offline comparisons | [Build the generated server methods and check their effects](docs/stock-answers.md#reading-those-functions-as-blood) against ARK’s functions. [Bind native script writes to actor channels](docs/stock-answers.md#native-values-written-by-scripts). [Find settings read through calls](docs/stock-answers.md#ranking-setting-reads-before-translation). [Record new direct and helper setting trials](docs/stock-answers.md#settings-in-methods-with-calls-and-writes) separately. |
| `ark-server-list/` | **Server:** the list of everything ARK's own server does, and which of it ours has | Made from the stock server's code by a program; `blood run ark-server-list -- match`. |
| `blood-ark-bpvm/` | **Server:** UE 4.5 Kismet Blueprint VM & AOT | Opcode codec, component reflection, native thunks, AOT compiler. See [docs/blood-ark-bpvm.md](docs/blood-ark-bpvm.md). |
| `blood/panel/` | Private cluster web panel (`openark-panel`) | **Live in production (`gameservers.noisemakerjon.com`).** Serves the website, full `/api/v1` command table, SQLite WAL (`pkg/bsqlite`), Google OAuth2/PKCE, Source RCON, Linux `HostOps`, INI/live-settings apply, mods/backups, client feed/SSE, and `migrate`/`follow`/`put-on` CLI. The Rust `ark` binary (`ark-render/crates/panel/`) remains only for server-side process verbs (`init`, `supervise`, `handover`, `split-save`, `unpack-mod`, `mcp`). |
| `openark-blood-studio/` | Mod Studio + Mod Packer (`blood-ark-core` + `wgpu-native`) | A slice of the same Blood client and public desktop app, not a separate tool; its code is still its own package. Loads and renders real cooked ARK meshes, textures, UMG widgets, `UFont` atlases and `.uasset` files. |
| `blood-ark-core/` | UE 4.5 `.uasset` codec + zero-alloc SoA movement kernel | **Active foundation.** Shared library imported by `openark-blood-studio/` via root `workspace.blood`. |
| `openark-mod-check/` | Mod check: what a mod's action loses, changes or copies without saying so | **Active (Blood).** Runs the mod's own library on a small real world with no ARK and compares everything before and after. `docs/mod-check.md`. |
| `blood/cli/` | Native developer CLI (`openark-cli`) | **Active dev tool.** `hygiene-check`, `status`, `maps-check`, `offset-lint`, `dev-check`, `symbols`, `files`, `search`, `lookup`, `have`, `pdb`, `vps`, `mod`, `server`, `setup-worktree`, `mod-pack`, `asset dump`. `openark hygiene-check` and other read-only checks use it when installed; `openark asset` needs it. Inside a Linux InstaBox (`.t3box`) worker checkout, `bun tools/openark.ts` never runs a stale pre-installed `openark-cli`; it atomically builds and caches the workspace-current binary under `~/.cache/openark/openark-cli/<key>/` (keyed by compiler identity, `workspace.blood`, `package.lock`, `blood/cli/`, and `blood-ark-core/`, ignoring `*_tests.blood` and unrelated edits), skips compiling for `--help` and non-native commands, never builds on OVH or PCs, fails loudly on build errors, and honors `OPENARK_CLI_BIN`, `OPENARK_CLI_RUNTIME=bun`, and `OPENARK_USE_BUN=1`. `tools/openark-native.test.ts` runs in `bun tools/check.ts --no-rust` with no Blood compiler needed (including missing-compiler diagnostics); `tools/openark-native.integration.ts` runs in `.github/workflows/trunk.yml` with Blood installed whenever `tools/openark.ts`, `tools/openark-native*.ts`, `blood/cli/`, `blood-ark-core/`, `workspace.blood`, `package.lock`, or `trunk.yml` changes (without triggering heavy Blood server suites for CLI TS-only changes). `pdb … src` caches decompiles, candidate lists, and missing-symbol results under `~/.cache/openark/pdb-src`; `pdb … symbols|search|struct|fields|disasm` caches raw results (sharing unfiltered `struct` and `--class` entries) under `~/.cache/openark/pdb-query`; both use bounded hashed filenames and invalidate automatically when the exe, PDB, or decompiler changes. Build and test from the repo root (`blood test blood/cli`). |

**Frozen / minimal live in-game shims (stock `ShooterGame.exe` / `ShooterGameServer` compatibility only):**
- `ark-render/crates/ark-loader` (`d3d11.dll` proxy) and `ark-render/crates/ark-render` (`ark_payload.dll` hot-swappable client patches), plus `ark-stream` (Tiny Streaming).
- `ark-render/crates/{arkfix,arkhook,ark-net-fast,livemods,modharness}` (Linux stock-server hooks and live mods).
- `openark-blood-ui/` builds `OpenARK.exe` (the legacy Rust installer crate has been removed), with the legacy command API, its `mcp` stdio server and a few flags of its own (`OpenARK.exe --help`); releases build only the Blood app. The app pins Blood `0.0.21` (`toolchain` in its `package.blood`), the first pinned version with a Windows download for the release runner.

**Reference-only / paused Rust (do NOT build new features here):**
- `games/evolved/` (save, package and wire readers the recorded score builds, plus offline `arkpdb` / `ark-server-abi` reference). The paused Rust server rewrite is deleted; read it from git history.
- `ark-render/crates/{ark-mesh-preview,ark-ui,ui-raster,dxbc}` and archived renderer tags. Read them for reverse-engineered UE 4.5 binary layouts, PDB offsets, and protocol facts when porting into Blood.

## Build & Real-Asset Verification

### 1. Blood (`v0.0.19`)

In a T3 box, Blood is at `/srv/t3/.blood/bin/blood`:

```sh
export PATH="/srv/t3/.blood/bin:$PATH"
cd <workspace-or-package>     # blood/, blood-ark-core/, blood-ark-server/, blood-ark-client/, blood-ark-bpvm/, or repo root for workspace.blood
blood test                    # the edit loop
blood build
```

Only for memory, FFI or unsafe changes and releases, run `blood check --all-errors`, `blood lint <files>` (explicit files skip transitive dependency noise) and `BLOOD_RT_SCRUB=1 blood test --release`.

Run the offline server suite from `blood-ark-server/` with `BLOOD_TEST_PROFILE=1 blood test --skip-tag game-files .` to separate the cost of compiling regenerated methods from running the tests. The [trunk verifier](.github/workflows/trunk.yml) allows 150 seconds for the suite and also starts the Blood server for five ticks.

After regenerating the server, check [first-use names and calls through the receiver](docs/stock-answers.md#first-use-names-and-receiver-arguments) against ARK’s original calls and writes.

What the server does today is in [docs/blood-ark-server.md](docs/blood-ark-server.md), what it still misses, ranked, in the [gap list](docs/blood-ark-server-gaps.md).

### 2. Windows native Blood build (`openark-blood-ui/`, Windows studio/client targets)

Deep worktree paths plus Blood store object paths hit Windows `MAX_PATH` (260 chars). Build from a short directory or junction (such as `C:\b\ui` or `%TEMP%\openark-ui`) using:

- Compiler: `%LOCALAPPDATA%\Programs\Blood\bin\blood.exe`
- Clang / LLD: `%LOCALAPPDATA%\Programs\LLVM\bin` (`clang.exe`, `lld-link.exe`)
- Read-only Windows CRT & SDK sysroot: `%USERPROFILE%\.xwin\splat-desktop` (`crt\include`, `sdk\include\{ucrt,um,shared}`, `crt\lib\x86_64`, `sdk\lib\{ucrt,um}\x86_64`)

Hard boundaries:
- Never modify `%USERPROFILE%\.xwin\splat` (use `splat-desktop` read-only).
- Never modify the Steam ARK install (`<ARK_DIR>`) or drop unsigned `ark_payload.dll` into it.
- Tests, checks, releases and deploys never start `ShooterGame.exe` or `ShooterGameServer`. Only the two locked recorders do.

### 3. Real-asset verification (no synthetic placeholders)

Synthetic self-written fixtures are only for unit-level codec regression tests. Visual, studio, server, and asset checks must verify against **real read-only cooked ARK `.uasset`, `.umap`, and `.ark` files** from `<ARK_DIR>\ShooterGame\Content\...` or saved worlds:

- `.uasset` round-trip check: `blood-ark-core inspect-uasset <ARK_DIR>/.../Asset.uasset`
- Studio 3D & asset preview: `openark-blood-studio inspect-uasset <file.uasset>` and `openark-blood-studio render3d <out_dir> --asset <file.uasset>`
- Standalone client asset decode: `blood-ark-client inspect <file.uasset>` (scene renders: `blood-ark-client island <out.png>` or `showcase <out.png>`)
- The [native reader](docs/client-answers.md) automatically fetches and caches its Blood input scanner (`native-inputs`) and control-flow/reference library (`native-flow`) from [`Noisemaker111/blood-re`](https://github.com/Noisemaker111/blood-re) (pinned at `BLOOD_RE_REV` in `stock-answers/ark_image.py`) and decodes client functions directly via Capstone's `cs_disasm_iter` into one reused C buffer (zero-copy `bytes` backing, exact-string interned mnemonics read per instruction, deduplicated block discovery, and ABI-checked direct struct unpacking) without holding full decoder buffers. It computes `reader.meaning()` across 4 dynamically scheduled forked workers with frozen GC before replaying `Function()`/`bind()` in original order.
- Blueprint VM opcode census on cooked mods/maps: `blood-ark-bpvm census <file.uasset>`
- [Script comparisons](docs/script-answers.md) use the compiled Blueprint reader to find dependencies in batches automatically, reuse its reader cache across VM/thunk edits, and build `--dev` for targeted class filters (`--release` for full and batch runs).
- Real `.ark` v9 world save parity: `blood-ark-server inspect-save <save.ark>`
- Desktop app headless verification (no game launch): `openark-blood-ui --version`, `--status`, `--dry-run-launch`, `--dry-run-slice`, `--verify-fixes`, `--tiny-status`, `--screenshot-all <out_dir>`; `--tiny-install --tiny-dir <folder>` builds a real Tiny Install there without changing which ARK you play
- Drive the desktop app like a user, no window: `OpenARK.exe --drive tree|state|act <click:<label|#id>|key:<name>|type:<text>|tree|state>... [--page p] [--live]` (nothing is launched or written; work it would have started comes back as `effects`)

## Frozen Stock-Client Shims (`ark-render`): On, Off, Archived, Dropped

This section applies only to the frozen D3D11 shim inside stock `ShooterGame.exe` (`ark-render/crates/ark-render/src/opt_registry.rs`). Standalone client work lives in `blood-ark-client/`.

- **On by default:** `visfix` / `vis_oracle` (repaired visibility & texture ordering), `visfix.shadow_gather`, `cpufix` (`gc_incremental_purge`, `hud_view`), `loadfix` (`stream_file`, `missing_movie`), `shaderfix.terrain_shadow`, `browserfix`, `graphics`, `hitreg`, `dino_collision`, `buildfix`, `wheel`.
- **Built but OFF (`-arkriskyfixes` / opt-in):** `boot.tickfix` (needs listless redesign; Dec 7 audit found use-after-free), `boot.mallocfix` (memory races; safe version had negligible FPS gain), `boot.chunkmerge` (crash/stale destroyed walls), `cpufix.gc_walk` & `cpufix.stream_fetch_ahead` (unmeasured in-game), `cullfix.hidden_draws` (0 FPS gain), `visfix.near_box`, `keep_world`, `chat` (unconfirmed live), `-vulkan` (descriptor-set cap + missing D3D11 sky plug-in).
- **Archived (git tags, not in product):** `archive/ark-render/rust-renderer` and `archive/asa-render/main` (guessed materials by name, 0.43 visual similarity — dead end for matching ARK's picture; DXBC translator remains in `ark-render/crates/dxbc`).
- **Dropped (do not rebuild):** `vis_oracle` skipping unseen creature updates (froze distant dinos), stasis/FindFloor/POI/HUD skip gates (altered gameplay), `-arkslatefix` (sluggish menus), process-priority boosts, triangle reordering, faster physics POI/mate searches (0 FPS gain), moving sky off the render thread, smaller foliage occlusion clumps.

## Docs

- **Active Blood stack:** [docs/blood-ark-server-roadmap.md](docs/blood-ark-server-roadmap.md), [docs/blood-ark-bpvm.md](docs/blood-ark-bpvm.md), [docs/blood-ark-client-roadmap.md](docs/blood-ark-client-roadmap.md), [docs/blood-ark-client.md](docs/blood-ark-client.md)
- **Frozen live-mod shims:** [docs/dino-books.md](docs/dino-books.md), [docs/dino-books-motion.md](docs/dino-books-motion.md), [docs/live-mod-add-speed.md](docs/live-mod-add-speed.md)

## Commands

`openark` is `bun tools/openark.ts`; `openark vps` forwards to `ark-render/tools/vps.ts`; `ark` runs on the game server (`openark vps sh --cmd "ark ..."`). `openark commands` lists every command with what it is for, `openark have <words>` finds the code.

```sh
bun tools/openark.ts have <words>  # Find existing CLIs, packages, crates, overlaps, branches
bun tools/openark.ts commands      # List all CLI commands
bun tools/openark.ts hygiene-check # Docs, drift, rails, FString & raw-offset gate
bun tools/openark.ts dev-check     # Fast off-PC cross-platform verification
bun tools/openark.ts plan          # What the running server does not have as server.json says
bun run check                      # Every test, by hand
```

Commit locally and run `land` to push directly to `main` (never open PRs or poll CI); `.github/workflows/trunk.yml` verifies every push and auto-reverts on failure. See [AGENTS.md](AGENTS.md) for hard boundaries and workflow.
