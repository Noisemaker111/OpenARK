# asa-render State

## Current Phase
- **Phase 1 Complete:** Repo bootstrapped, ASA Dedicated Server (AppID `2430930`, BuildID `27074209`, ARK `98.28`, UE `5.8.3`) downloaded to `C:\Users\Jk101\asa-server\server`, deep PE64/engine recon documented (`docs/findings.md`), and real `TheIsland_WP` cold baseline measured and analyzed (`docs/PERF.md`).
- **Next Phase (Phase 2):**
  1. Build `crates/asa-loader` (`VERSION.dll` 6-export proxy + hot-swappable `asa_payload.dll` framework).
  2. Add ETW / stack-walk sampling to `asatool` to pinpoint the exact function causing the **clockwork 7.0-second `460 ms` GameThread stall** and the **106-second Phase 3 boot bottleneck**.
  3. Prototype Attack #1 (lazy WorldPartition / deferred wild dino hydration) & #2 (7s stall + idle stasis tick skip) with apples-to-apples `bun tools/bench.ts` before/after proofs.

## Baseline Snapshot (`TheIsland_WP`, 0 players, BuildID `27074209`)
- **Cold Boot (`log_open` -> `advertising for join`):** `135.52 s` (`Full Startup: 29.34 s` + `106.0 s` Phase 3 population)
- **RAM:** `9.98 GB` WorkingSet (`10.46 GB` Peak) / `10.22 GB` PrivateBytes (`131,732` `MEM_PRIVATE` regions; `8.21 GB` in `123,305` 64K–1M blocks) for `54.21 MB` of SQLite save state (`60,405` rows)
- **CPU (steady state, 0 players):** `35.73%` of 1 core (`GameThread` `33.91%` = `94.9%` of total CPU; 106 threads)
- **Tick Pacing:** `25.71 FPS` mean (`38.90 ms/tick`), `p50 = 36.10 ms`, `p95 = 60.88 ms`, `max = 60.94 ms` (clockwork 7.0 s `~460 ms` stall)
- **SaveWorld:** `387.1 ms` log / `437.7 ms` RCON (`62.57 MB` SQLite3 `.ark`)

## Paths & Constraints
- Repo: `C:\Users\Jk101\Projects\asa-render`
- Server install (local, untracked): `C:\Users\Jk101\asa-server\server`
- Local Windows PC only (never put ASA binaries on VPS; check `compute status --fast` before launches; zero stray `ArkAscendedServer.exe` processes).
