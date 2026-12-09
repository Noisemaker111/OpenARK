# ASA `[normal-game] -> [streamed-game]` Streaming Pipeline & 50× Faster Dev Loop

This document defines the exact end-to-end architecture that turns stock `212.47 GiB` ARK: Survival Ascended (`ArkAscended.exe`, UE `5.8.3`, BuildID `26821536`) into a **`25.55 GiB` thin live-streaming client (`+ 2–4 GiB` bounded persistent LRU)** connected to a CPU-only Wave 9 dedicated server (`ArkAscendedServer.exe`, BuildID `27074209`), with **zero visual downgrades** and **sub-second static contract gates** before any live launch.

---

## 1. The 4-Stage Pipeline: `Extract -> Contract-Lint -> Live Hot-Push -> Runtime Invariant Trap`

```
[Stage 1: Extract]                  [Stage 2: Contract-Lint]           [Stage 3: Live Hot-Push]             [Stage 4: Runtime Invariant Trap]
------------------                  ------------------------           ------------------------             ---------------------------------
ArkAscended{,Server}.exe  ──┐       asatool lint cvar (<15 ms)         gcp-node/asa-server.ts               asa_client_prof.dll + asa_payload.dll
  -> .asaindex (mmap, 0.3s) ├───>     CVAR_NOT_FOUND / RVA_MISMATCH      --deploy-only (<5 s swap)    ───>    1 Hz CVar/DLSS/VRAM/vucas JSONL
  -> sdk-server.json (30MB) │         CVAR_EXPERIMENTAL (UE5 help!)                                           VEH crash logger -> asatool crash
Depot 2399831 manifest      │         CVAR_VISUAL_DOWNGRADE            tools/play.ts (1-command)              tools/issues.ts scan-logs
  + pakchunk0/99 .utoc v8   ├───>     CVAR_NIAGARA_DYNAMIC_CULL          INI visual guard (--fix-ini)         Zero-downgrade parity invariants
  + header-overlay.{json,bin}         CVAR_TYPE_MISMATCH                 Lock-free RCON ghost kick            0 vucas_errors, 100% Tensor DLSS
                                    asatool lint stream (<150 ms)        Visible-desktop guard
  -> manifest.json (<1 s)             100% block coverage (0 holes)      on-demand-cdn.ts ($0 SteamPipe)
                                      0 dup/corrupt FIoChunkIds          asa-client-stream (0.85-1.52ms LRU)
                                      All 5 critical asset families >0
```

### Stage 1 — Extract (Once per Steam Build, `<1 s` Warm Manifest)
- **PE64 Binary Indexes (`target/asatool-index/*.asaindex`):** Zero-copy mmap tables of every `.pdata` function, ASCII/UTF-16LE string, call graph edge, and UE5 CVar (`722,575` client fns / `8,109` client CVars; `637,016` server fns). Built lazily in `~0.3 s`, queried in `<50 ms`.
- **Runtime Reflection SDK (`target/asatool-index/sdk-server.json`):** `12,345` UClasses, `9,173` UScriptStructs, `170,886` FProperties, `36,455` UFunctions dumped once via `ASA_DUMP_SDK=1`.
- **IoStore Split (`[normal-game] -> [streamed-game]`):**
  - `pakchunk0-Windows.utoc` (`100,489` chunks / `728,212` blocks, `22.75 GiB` local core) holds essential shaders, core materials, landscape, UI, `FluidSimulation`, `FoliageInteraction`, `SpeedTreeWind`, `SimpleGrassWind`, and `TheIsland_WP`.
  - `pakchunk99-Windows.utoc` (`27,570` chunks / `1,991,003` blocks, `54.98 GiB` virtual) maps **`1,990,992` blocks** directly to Depot `2399831` `1 MiB` SteamPipe CDN chunks (`$0` GCP egress) and **`11` synthetic `FIoContainerHeader` blocks** to the read-only `gcp-node/.tmp/slim-meta/header-overlay.{json,bin}` overlay.
- **Single-File Snapshot (`bun tools/manifest.ts`):** Refreshes both `.asaindex` caches, validates `sdk-server.json`, runs both linters, reads the live GCP server IP cache, and atomically emits **`target/asatool-index/manifest.json`** in `<1 s` warm.

### Stage 2 — Static Contract-Lint (Fails in `<200 ms` Before Launching Anything)
Every bad CVar, RVA drift, type mismatch, experimental flag, visual downgrade, or missing asset closure is caught **statically at check time** — never discovered visually in live screenshots:

1. **`asatool lint cvar [client] [--table client/crates/asa-client-prof/src/hooks.rs] [--json]` (`~6–12 ms`):**
   - Parses every `VerifiedClientCvar` row from `CLIENT_CVAR_TABLE` and disassembles its actual UE 5.8.3 constructor in `ArkAscended.exe` (`TAutoConsoleVariable<T>::ctor` and `FAutoConsoleVariableRef::ctor`).
   - Extracts UE5's full help string, compiled binary default, `int32`/`float`/`bool`/`FString` registration type, and optional stock `DefaultEngine.ini` / `DefaultScalability.ini` defaults.
   - Hard-fails (exit code `1`) on 5 typed contract violations:
     - `CVAR_NOT_FOUND` / `CVAR_RVA_MISMATCH`: missing CVar or drifted `ctor_rva` / `wrapper_rva`.
     - `CVAR_EXPERIMENTAL`: UE5's own help string contains `EXPERIMENTAL` and the table overrides it away from stock (catches `r.VolumetricCloud.EmptySpaceSkipping=1`).
     - `CVAR_VISUAL_DOWNGRADE`: lowers cloud/render-target/shadow/foliage quality or resolution vs Wildcard stock (catches `r.VolumetricRenderTarget.Mode=0` quarter-res 4×4 cloud tile regression vs stock `Mode=1` half-res).
     - `CVAR_NIAGARA_DYNAMIC_CULL`: enables `fx.Niagara.Scalability.VisibilityCulling` or `fx.Niagara.AllowVisibilityCullingForDynamicBounds` (freezes ASA foliage/fluid interaction Niagara sims).
     - `CVAR_TYPE_MISMATCH`: writing `CvarValue::Int` to a `float` CVar or `CvarValue::Float` to an `int32`/`bool` CVar.
2. **`asatool lint stream [--json]` (`~130 ms`):**
   - Inspects `pakchunk0-Windows.utoc`, `pakchunk99-Windows.utoc`, original Depot `2399831` `pakchunk0-Windows.utoc`, `header-overlay.{json,bin}`, and optional `cold-blocks.jsonl[.gz]` read-only.
   - Proves **100.00% block coverage** (`1,990,992` SteamPipe CDN + `11` header overlay = `1,991,003 / 1,991,003`, **`0` unmapped holes**), **`0` duplicate or corrupt `FIoChunkId`s**, and `>0` chunks for all 5 critical gameplay/visual asset families (`FluidSimulation`, `FoliageInteraction`, `SpeedTreeWind`, `SimpleGrassWind`, `TheIsland_WP`).

### Stage 3 — Live Hot-Push & Zero-Friction Play
- **Server Payload Hot-Deploy (`<5 s`):** `bun gcp-node/asa-server.ts up --deploy-only` pushes updated `asa_loader.dll` / `asa_payload.dll` to the persistent Spot `e2-standard-4` VM (`ark-asa-server`, `us-east4-a`) without recreating the VM or disk.
- **Lock-Free Direct RCON (`<200 ms`):** `bun tools/rcon.ts ListPlayers` auto-reads `ark-asa-server`'s IP from `~/.compute-fleet/gcp-status.json` and speaks direct TCP Source RCON with zero `.runs/` file locks.
- **One-Command Safe Play (`bun tools/play.ts`):** Audits `GameUserSettings.ini` for accidentally disabled visual settings (`bEnableFluidInteraction=False`, `FoliageInteractionDistance < 0.5`; auto-repairs with `--fix-ini`), checks RCON `ListPlayers` and kicks any stale ghost session for Jon's PlayerId before connecting, verifies `GetThreadDesktop() == "Default"` so launches never disappear onto a hidden sandbox desktop, and delegates to `client-seed/launch-mp-thin.ts --mode mp-remote --virtual-ucas`.

### Stage 4 — Runtime Invariant Trap
- Client profiler (`asa_client_prof.dll`) and server payload (`asa_payload.dll`) emit structured telemetry JSONL proving: `0` crashes, `0` `vucas_errors`, `100%` real hardware Tensor DLSS (`dlss_passes > 0`, `tsr_passes == 0`), rock-solid terrain `Z`, and steady `30.0 FPS` server ticks.
- Any non-zero exit, crash RVA, or runtime error is auto-logged to `.runs/issues.jsonl` and enriched via `asatool crash <target> <rva>` (`bun tools/issues.ts scan-logs`).

---

## 2. Durable Command Reference (The 50× Faster Dev Loop)

| Command | Purpose | Typical Wall Time |
| --- | --- | ---: |
| `bun tools/manifest.ts` | Build/verify `.asaindex` (server+client), `sdk-server.json`, `lint stream`, `lint cvar` -> `target/asatool-index/manifest.json` | `<1 s` warm |
| `asatool lint cvar` | Static UE5 CVar contract check (ABI, type, `EXPERIMENTAL`, visual downgrade, Niagara cull) | `6–12 ms` |
| `asatool lint stream` | Verify 100% `pakchunk99` block coverage, `0` holes, `0` corrupt/dup IDs, 5 critical asset families | `125–145 ms` |
| `bun tools/check.ts [--allow-running]` | Full offline verification gate (`cargo test --workspace`, `asatool verify`, `asatool lint cvar/stream`, all Bun tests) | `~5–10 s` |
| `bun tools/rcon.ts <cmd...>` | Lock-free direct Source RCON (auto-reads GCP VM IP cache; never blocked by `asa-server.ts`) | `60–150 ms` |
| `bun tools/play.ts [--fix-ini] [--dry-run]` | Safe visible-desktop play wrapper (INI visual guard + RCON stale-session auto-kick + `launch-mp-thin.ts`) | `<200 ms` preflight |
| `bun tools/pulse.ts [--json]` | Lead health snapshot: repos, slim client/ACF, bench, procs, compute, open issues | `<1.5 s` |
| `bun tools/issues.ts list \| scan-logs` | Auto-populated failure & crash ledger (`.runs/issues.jsonl`) with `asatool crash` RVA enrichment | `<200 ms` |
| `bun gcp-node/asa-server.ts up --deploy-only` | Hot-push Wave 9 server DLLs + restart `asa-wave9-server.service` on GCP | `<5 s` |

---

## 3. Top Friction Killers Eliminated

| Failure Mode Seen Live | Root Cause | Permanent Automated Fix |
| --- | --- | --- |
| **4×4 blocky blue cloud tiles around palm trees** | `r.VolumetricCloud.EmptySpaceSkipping=1` (UE5 help literally says `EXPERIMENTAL`) + `r.VolumetricRenderTarget.Mode=0` (quarter-res downgrade vs Wildcard's `Mode=1`) | `asatool lint cvar` hard-fails on `CVAR_EXPERIMENTAL` & `CVAR_VISUAL_DOWNGRADE` in `6–12 ms` inside `bun tools/check.ts` |
| **Still / frozen plants & broken fluid interaction** | `fx.Niagara.Scalability.VisibilityCulling=1`, `fx.Niagara.AllowVisibilityCullingForDynamicBounds=1`, plus `GameUserSettings.ini` `bEnableFluidInteraction=False` & `FoliageInteractionDistance=0.01` | `asatool lint cvar` hard-fails on `CVAR_NIAGARA_DYNAMIC_CULL`; `tools/play.ts` audits & repairs `GameUserSettings.ini` (`--fix-ini`) |
| **`'PlayerId is already logged in.'` on reconnect** | Stale ghost player session lingered on `ark-asa-server` after an abrupt client exit | `tools/play.ts` queries lock-free RCON `ListPlayers` and auto-runs `KickPlayer <id>` when no local client is running |
| **RCON blocked by `asa-server.ts` `.runs/` lock** | Running `asa-server.ts rcon` acquired `.runs/gcp-asa-server/pid` and paid gcloud startup latency | `tools/rcon.ts` reads `~/.compute-fleet/gcp-status.json` directly and opens a lock-free TCP Source RCON socket (`<200 ms`) |
| **Invisible `ArkAscended.exe` launched on hidden desktop** | Launching from a sandboxed session (`exebox-...`) created windows on a non-`Default` Win32 desktop | `tools/play.ts` checks `GetThreadDesktop()` via Win32 FFI (`<1 ms`) and refuses hidden launches unless `--allow-hidden` |
| **15 repeated discovery commands per agent turn** | Checking indexes, SDK, stream coverage, CVar lint, and VM IP required separate manual commands | `bun tools/manifest.ts` writes one atomic `target/asatool-index/manifest.json` in `<1 s` warm |
