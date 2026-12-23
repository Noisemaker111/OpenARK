# Live Truth & 30-Second Sweep Audit (Historical Archive — 2026-12-22, Ask 104)

> **Archived audit:** Captures the 2026-12-22 rollout audit of the frozen live stock-server shims (`arkfix`, `livemods`, `ark-loader`) and legacy Rust cluster panel/installer. Active panel and desktop app development now lives in `blood/panel/` and `openark-blood-ui/`.

Measured from tonight's real rollouts (2026-12-22 UTC: Ask 94, Ask 31, and the `openark train` / `openark reload` logs) and direct read-back from the 6 running cluster maps, panel host, Cloudflare site, GitHub Releases, and local Tiny client.

## 1. Where the ~9 minutes actually went

The actual in-process swap across all 6 maps is already **~8 seconds** (0.8 s canary + 7.2 s remaining 5 maps). Everything else was ceremony, redundant builds, cold staging, and fixed manual sleeps.

### Ask 94 (`a633afe34`, `liblivemods.so` only) — 469 s (7 m 49 s) Go → All 6 Maps Live

| Step | UTC Window | Duration | Share | What happened |
|---|---|---:|---:|---|
| Pre-checks & discovering live state | `03:18:41` → `03:19:27` | **46 s** | 9.8% | Checked issue #16, `vps info`, `server status`, `settings get`, `mods status`; only then discovered Workshop `Auto Engrams!` (`1428596566`) was already active on all 6 maps. |
| Full world backup (`tar -czf` 6 saves) | `03:19:27` → `03:19:37` | **10 s** | 2.1% | Compressed all 6 `.ark` saves (22 MB) synchronously before starting. |
| Release build at rollout time | `03:19:37` → `03:20:07` | **30 s** | 6.4% | Ran `vps build livemods --release` *after* tests passed instead of shipping the already-built binary. |
| Ad-hoc remote scripts & path hunting | `03:20:07` → `03:21:16` | **69 s** | 14.7% | 11 hand-written SSH probes looking for built `.so`, copying into `backups/`, locating a newer `ark` binary. |
| Cold staging (`stage-theisland` + 2 bots) | `03:21:16` → `03:22:43` | **87 s** | 18.6% | Actual `livemods` load was **0.59 s** + **1.0 s** soak; ~85 s was cold-booting/refreshing `stage-theisland`. |
| Canary swap (`Aberration_P`) | `03:22:43` → `03:22:55` | **12 s** | 2.6% | Actual in-process swap: **0.84 s** (`promote` wrapper 4.2 s). |
| Fixed manual 3-minute canary sleep | `03:22:55` → `03:26:31` | **216 s** | **46.1%** | `schedule 180s` + agent wakeup/inspection turnaround. |
| Remaining 5 maps (`Extinction..TheIsland`) | `03:26:31` → `03:26:38` | **7.2 s** | 1.5% | `TheIsland` saved world (1 player, 1.55 s) + swapped (0.90 s); 4 empty maps swapped in parallel (~1.7 s). |
| **Total (Go → All 6 Maps Live)** | `03:18:41` → `03:26:38` | **469 s** | **100%** | Plus ~114 s post-swap readback & comparison (`03:28:32`). Client side did not ship at all. |

### Ask 31 (`bca487c7d`, `libarkfix.so` + `liblivemods.so`) — 557 s (9 m 17 s) Go → Readback Complete

| Step | UTC Window | Duration | Share | What happened |
|---|---|---:|---:|---|
| Teardown, ad-hoc unit tests, backup + tar verify | `02:44:50` → `02:46:23` | **93 s** | 16.7% | Rehearsal teardown, manual `cargo test` reruns, 22 MB tar.gz backup + `tar -tzf` check. |
| Canary `vps live --libs ... --maps TheIsland` | `02:46:23` → `02:49:01` | **158 s** | 28.4% | Rebuilt `ark` + `arkswarm` off-box on compute even with `--libs`, staged (load 0.64 s + 1 s soak), saved world (0.82 s), swapped `TheIsland` (0.08 s). |
| Fixed manual 3-minute canary sleep | `02:49:01` → `02:52:23` | **202 s** | **36.3%** | `schedule 180s` + manual telemetry checks. |
| Remaining 5 maps `vps live --libs ...` | `02:52:23` → `02:53:50` | **87 s** | 15.6% | **Rebuilt `ark` + `arkswarm` on compute a second time (~80 s)** just to execute a **7.1 s** promote. |
| Post-swap readback | `02:53:50` → `02:54:07` | **17 s** | 3.1% | Manual players/receipt/telemetry verification across all 6 maps. |
| **Total** | `02:44:50` → `02:54:07` | **557 s** | **100%** | Actual in-process swaps across all 6 maps: **~8 s**. |

### Latest `openark train` (`7ce799ad`, `2026-12-22T01:15:29Z`) — 200.2 s (and client failed)

- `server` (`vps live`): **101.2 s**
- `panel` (`vps panel --bin`): **1.3 s**
- `health`: **0.2 s**
- `client` (`app-release`): **197.4 s** (failed at exit 1 waiting on GitHub Actions / release pipeline)

---

## 2. Every place that claims to know about live (Real Count: 27)

Audited on 2026-12-22 03:32 UTC before reconciling. **14 of 27 disagreed with running reality right now.**

| # | Source | Location | Who writes it | Who reads it | Disagreement right now (2026-12-22 03:32Z) | Target fate |
|---:|---|---|---|---|---|---|
| 1 | Map live `arkfix` receipt | `/srv/ark/maps/<m>/arkfix-loaded.json` | Running `ShooterGameServer` (`arkfix`) | `ark env`, `promote`, `live-truth` | **Ground truth** (`6665c7b7886b`, gen 3 on all 6 maps) | **Canonical actual** |
| 2 | Map live `livemods` receipt | `/srv/ark/maps/<m>/livemods-loaded.json` | Running `ShooterGameServer` (`livemods`) | `ark env`, `promote`, `live-truth` | **Ground truth** (`215ebcf88d8d`, gen 5 on all 6 maps) | **Canonical actual** |
| 3 | Map live mounted mods & players | `/srv/ark/maps/<m>/live-mods.json` | Running `ShooterGameServer` (`livemods`) | Panel, `openark server mods status`, `players` | **Ground truth** (9 mods mounted, Jon `v1021` on `TheIsland`) | **Canonical actual** |
| 4 | Map live auto-engrams telemetry | `/srv/ark/maps/<m>/auto-engrams.json` | Running `ShooterGameServer` (`livemods`) | `live-truth`, operators | **Ground truth** (`mode=off`, `workshop_mod_active=true`, 1188 entries) | **Canonical actual** |
| 5 | Map live tick/world telemetry | `/srv/ark/maps/<m>/telemetry-latest.json` | Running `ShooterGameServer` (`arkfix`) | Panel, `live-truth`, canary watcher | **Ground truth** (~108–119 Hz, actor/player counts) | **Canonical actual** |
| 6 | Running server process cmdline | `/proc/<pid>/cmdline` | `ark supervise` at boot | `live-truth`, `boot-mods` | Matches 9 mods on boot (`GameModIds=...`) | **Canonical actual** |
| 7 | Running panel executable | `/proc/<panel_pid>/exe` | `systemctl restart ark-panel` | `vps panel`, `live-truth` | **Ground truth** (`ca0f7cca0cad`, running since `01:17Z`) | **Canonical actual** |
| 8 | Cluster mutable config | `/srv/ark/panel.json` | Panel UI / `server settings` / `mods` | `ark serve`, `ark supervise`, `modinstall` | **No repo copy existed** — HQ didn't know `1428596566` was in `mods`! | **Generated/reconciled from `cluster/wanted.json`** |
| 9 | Map live settings KV | `/srv/ark/maps/<m>/live-settings.kv` | Panel (`settings` / `config`) | Running `livemods` | 313 lines (includes hidden engrams); no drift check vs repo | **Generated from `cluster/wanted.json`** |
| 10 | Map live mods trigger | `/srv/ark/maps/<m>/live-mods.txt` | Panel `modinstall` | Running `livemods` | 9 mods; separate copy from `panel.json`, `run-server.sh`, INI | **Generated from `cluster/wanted.json`** |
| 11 | Map launch scripts | `/srv/ark/maps/<m>/run-server.sh` | Panel `config` | `ark supervise` | 9 mods in `GameModIds=`; can diverge from `live-mods.txt` after live add | **Generated from `cluster/wanted.json`** |
| 12 | Shared UE4 INI configs | `/srv/ark/server/.../GameUserSettings.ini` & `Game.ini` | Panel / UE4 server | UE4 boot | **DISAGREES**: `GameUserSettings.ini` contains `ActiveMods=True` (corrupt boolean string); `Game.ini` omits `bAutoUnlockAllEngrams` | **Generated / audited** |
| 13 | Default boot libraries | `/srv/ark/bin/libarkfix.so` & `liblivemods.so` | Legacy `ark release` only | New map starts / cold restarts | **DISAGREES**: `f14a04717b0d` / `a626d8d28971` (from Dec 9!) while all 6 running maps run `6665c7b7886b` / `215ebcf88d8d`! | **Updated atomically by every sweep** |
| 14 | Map on-disk libraries | `/srv/ark/maps/<m>/lib{arkfix,livemods}.so` | `ark promote` | Running process reload / restart | Matches live (`6665c7b7886b` / `215ebcf88d8d`) | **Written by sweep** |
| 15 | Gate known-good snapshots | `/srv/ark/gate/good/<m>/lib*.so` | `ark promote` | `ark rollback` | **DISAGREES**: `Aberration_P` has `215ebcf88d8d` while the other 5 maps still hold `20c14618350b` (from Ask 31) + `pending_change: true` on 5 maps | **Managed by sweep & post-sweep settle** |
| 16 | Gate staging binaries | `/srv/ark/gate/staging/lib*.so` | `ark stage` | `ark env`, default `ark promote all` | **DISAGREES**: stale `832200419d1e` / `6ec10b02a462` (neither live nor Ask 31) | **Synced by sweep** |
| 17 | Panel release pointer | `/srv/ark/releases/current.json` | Legacy `ark release` only | `ark env` (`panel_sha`), `gate state` | **DISAGREES**: claims panel is `1a5eb24` (`7b11f4810c1d`, **Dec 9**), while running panel is `ca0f7cca0cad` (deployed `01:17Z` by `vps panel`)! | **Updated atomically by sweep/panel** |
| 18 | Full release pointer | `/srv/ark/releases/live.json` | Legacy `ark release` only | `ark release status` / `rollback` | **DISAGREES**: claims `1a5eb24`, `arkfix f14a0471`, `livemods a626d8d2`, `client_version 18` (**13 days stale**) | **Updated atomically by sweep** |
| 19 | VPS client payload feed | `/srv/ark/client/payload-latest.json` | `client_feed.rs` / `ark release` | `livemods` (`ARKPAYLOAD_i`), panel `/api/client/info` | **DISAGREES**: serves `v1020` (`70569743e3e6`, `7ce799ad`), while Jon's running client is `v1021` (`8453942f8e32`, **older** commit `a7dc7f33`!) | **Canonical client feed written by sweep** |
| 20 | Panel client status reports | `/srv/ark/client-status/*.json` | `ark-loader` POST `/api/client/status` | Panel `/api/client/info` | **DISAGREES**: `<machine>.json` says `payload_version: 14`, `20261212-225854` (**10 days stale**; Tiny has no `ark-telemetry.json`) | **Updated by live client + `live-mods.json`** |
| 21 | Public site version view | `openark.noisemakerjon.com/version.json` | `openark app-release` | Installer / players | Serves `v0.1.20` (`OpenARK-v0.1.20.exe`), missing `payload_code` / `payload_tag` fields | **Generated by client publish** |
| 22 | GitHub Releases | `Noisemaker111/OpenARK` Releases | `app-release` / CI `release.yml` | `client_feed.rs`, `ark-loader` updater | `v0.1.20` latest + `payload-v0.1.20` prerelease (`01:18Z`); lags behind `origin/main` | **Public player release channel** |
| 23 | Local Tiny loader state | `<Tiny>/Win64/ark-payload/state.json` & manifests | `ark-loader` + `openark dev`/`reload` | `ark-loader`, `live-truth` | **DISAGREES (version trap!)**: `active_version: 1021` (`a7dc7f33`, Dec 21 18:51Z) > newer public `v1020` (`7ce799ad`, Dec 22 01:16Z), blocking upgrades <= 1021 | **Canonical local client state (unified monotonic version)** |
| 24 | Local Tiny stream metadata | `<Tiny>/Win64/ark-stream.json` | `OpenARK.exe` installer | `openark dev`, installer | **DISAGREES**: claims `"version": "v0.1.20"` while `state.json` runs `1021` | **Read as installer baseline only** |
| 25 | Local reload ledger | `<main>/target/reload-state.json`, `reload-queue.json`, `reload-events.jsonl` | `openark reload` | `openark reload --plan` / `status` | **DISAGREES**: claims server & client live at `a7dc7f33` (Dec 21 18:51Z); missed `7ce799ad`, `bca487c7`, `a633afe3`! | **Derived from live truth, not trusted as truth** |
| 26 | Local train ledger | `<main>/target/train.jsonl` | `openark train` | `openark train status` | **DISAGREES**: claims server last shipped `7ce799ad`; unaware of Ask 31 (`bca487c7`) & Ask 94 (`a633afe3`) | **Audit log only; status reads live truth** |
| 27 | HQ prose ledgers & handoffs | `hq/ASKS.md`, `hq/handoffs/*.md`, inbox | Workers writing prose sentences | HQ, planning agents | **DISAGREES**: asks 17 & 19 recorded `closed`/live while broken in Jon's game (ask 99); HQ planned Ask 94 assuming auto-engrams was off | **Never used as live truth; agents read `openark live --brief`** |

**Root cause:** "Live" was recorded as side-effect prose or per-tool local files (`reload-state.json`, `train.jsonl`, `releases/current.json`, `ASKS.md`), and five separate deploy paths (`vps live`, `vps panel`, `openark reload`, `openark train`, manual SSH) each updated only their own corner while leaving the rest stale.

---

## 3. Live-swap capability matrix & remaining gaps (biggest first)

| Change kind | Swaps live today? | Typical sweep time | Gap / why not / what it takes |
|---|---|---:|---|
| Server settings (`Game.ini` / `GameUserSettings.ini` / `live-settings.kv`) | **Yes** | **~1–2 s** | Live settings via `live-settings.kv` apply in < 500 ms across all 6 maps; boot-only UE4 INI keys (e.g. map-level worldgen flags) require seamless handover (~20–35 s). |
| Server libraries (`libarkfix.so`, `liblivemods.so`) | **Yes** | **~10–16 s** | Pre-built + warm stage + 4 s canary + parallel 5 maps + `/srv/ark/bin/*.so` sync. |
| Server panel (`ark`, web UI, API) | **Yes** | **~2–3 s** | `systemctl restart ark-panel` leaves all 6 `ark-map@*` units running untouched; updates `releases/current.json`. |
| Client payload (`ark_payload.dll` — UI, HUD, wheel, phone, pings, hooks) | **Yes** | **~4–8 s** | Signed `.dll` + `.dll.gz` published to panel feed → `livemods` inotify pushes `payload v<N>` → connected clients fetch gzipped DLL & swap between frames (~50 ms) → report back via `arkmods` + `/api/client/status`. Closed clients mark `pending` until next launch. |
| Workshop mod add (existing `.uasset` mod) | **Yes** | **~4–8 s** | Cooperative loading fiber (`bca487c7`) mounts S+ in 3.85 s / 110 ms freeze; clients download & mount live. |
| **GAP 1 (Biggest): Client loader (`d3d11.dll`) & startup-only client hooks** | **No** (restart needed) | N/A | `d3d11.dll` is loaded by Windows before `WinMain` and cannot be unloaded while `ShooterGame.exe` holds DXGI/D3D11 vtables; startup-only hooks (`ark_payload` boot-only patches) skip on hot-swap. **What it takes:** move remaining startup-only hooks to runtime-detachable hooks in `ark-render`, keep `d3d11.dll` a frozen thin ABI shim (`LOADER_ABI_V1`), and auto-stage `d3d11.dll` for next launch (marked `pending-restart`). |
| **GAP 2: Workshop mod removal / cooked content unload** | **Partial** | N/A | `mod_disable` hides/disables live, but UE4's `EngramBlueprintEntries` and loaded `.uasset` package graph cannot safely free all UObjects in-place without risking dangling refs. **What it takes:** seamless background server handover (`ark handover`) that boots a fresh map process without the mod and migrates players (~25–45 s, zero progress loss). |
| **GAP 3: Installer executable (`OpenARK.exe`)** | **No** (next launch) | N/A | Self-updating Windows `.exe` cannot overwrite its running image in-place without rename-on-exit; built cleanly on GitHub Actions (`release.yml`). **What it takes:** payload-only sweeps cover >95% of player changes without touching `OpenARK.exe`; exe updates remain async background download + apply on next launcher open. |
| **GAP 4: New cooked `.uasset` data mod authoring (custom items/engrams)** | **Partial** | N/A | Adding a new `.uasset` requires cooking + pushing to both server `Content/Mods` and client download/stream origin before mounting. **What it takes:** content-addressed `.uasset` delta push via `ark-stream` CDN + live mount trigger. |
