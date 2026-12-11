# ASA 6-Cell Performance Grind Workflow

Permanent engineering loop for grinding ASA **Client** (`ArkAscended.exe`, RTX 3070) and **Server** (`ArkAscendedServer.exe`, Wave 9) across all **6 cells** (`idle`, `load`, `heavy` × `client`, `server`) and **5 core metrics** (`GPU`, `RAM`, `CPU`, `FPS/Tick`, `Latency`), backed by `history/grind-ledger.jsonl`.

## 6-Cell Matrix & Targets

| Cell | Scenario | Target Bar |
| --- | --- | --- |
| `client:idle` | Stationary beach/horizon view, 20 s steady | `>= 100/200 FPS`, `<= 4.0 GB` VRAM, `<= 4.0 GB` RAM, `0` hitches >25 ms |
| `client:load` | Active movement + 360° look + foliage/dinos + live `--virtual-ucas`, 25 s steady | `>= 100/200 FPS`, `<= 4.0 GB` VRAM, `<= 4.0 GB` RAM, `<= 100 µs` stream p50, `<= 20 MB/s` steady |
| `client:heavy` | Dense jungle/redwoods/water flyover (`fly` + waypoints + 60 dinos in view + `--virtual-ucas`), 25 s steady | `>= 100 FPS`, `<= 4.0 GB` VRAM, `<= 4.0 GB` RAM, `<= 5` hitches >25 ms |
| `server:idle` | 0 players, ~15k hibernated wild dinos, 15 s steady + `SaveWorld` | `>= 30 FPS`, `0` stalls, `<= 1.5 GB` RAM, `<= 5%` CPU, `<= 20 ms` SaveWorld |
| `server:load` | 30 active ticking dinos / active player zone + `SaveWorld`, 15 s steady | `>= 30 FPS`, `0` stalls, `<= 2.5 GB` RAM, `<= 15%` CPU, `<= 50 ms` SaveWorld |
| `server:heavy` | 120 active ticking dinos across 4 sectors + combat/streaming + concurrent `SaveWorld`, 15 s steady | `>= 30 FPS`, `0` stalls, `<= 2.5 GB` RAM, `<= 35%` CPU, `<= 100 ms` SaveWorld |

## The Grind Loop

```
grind report --diff -> pick #1 worst cell -> attack biggest gap -> build & unit-test -> grind <side> --tier <tier> -> verify --diff -> commit
```

1. **Inspect current matrix & biggest gap (`<1 s`, read-only):**
   ```bash
   bun tools/grind.ts report --diff
   ```
   - Prints all 6 cells (`PASS`, `GAP(n)`, or `PENDING` — unmeasured cells are never fabricated).
   - Shows per-pass `gpu_passes` when recorded, exact deltas vs baseline and previous entry, and ranks the `#1` worst measured cell by normalized gap score.
   - Pass `--json` for machine-readable output.

2. **Seed / refresh ledger from existing measured artifacts (idempotent):**
   ```bash
   bun tools/grind.ts seed-ledger
   ```
   - Ingests real measured files from `.runs/bench/*/summary.json` (fallback `bench-history.jsonl`), `.runs/client-proof/*.jsonl`, `.runs/remote-proof-result.json`, and `ShooterGame/Saved/Logs/asa_client_prof.jsonl` with exact commit SHAs and source paths.

3. **Run repeatable server tiers (isolated `-AltSaveDirectoryName=ArkGrind`, never live saves):**
   ```bash
   bun tools/grind.ts server --tier all --dry-run
   bun tools/grind.ts server --tier idle|load|heavy|all [--save-dir ArkGrind] [--sample-sec 15] [--tag <tag>]
   ```
   - Checks `compute status --fast` (idle PC gate), verifies no stray `ArkAscendedServer.exe`, installs Wave 9 `VERSION.dll` + `asa_payload.dll`, drives deterministic RCON tier scenarios (`0 / 30 / 120` dinos), runs `asatool profile` + 1 Hz RCON probes + `SaveWorld`, cleans up `Win64` on exit, appends `GrindRecord` entries to `history/grind-ledger.jsonl`, and prints `report --diff`.

4. **Run repeatable client tiers (Compute RTX 3070 GPU broker gated):**
   ```bash
   bun tools/grind.ts client --tier all --dry-run
   bun tools/grind.ts client --tier idle|load|heavy|all [--host <ip:7777>] [--virtual-ucas] [--tag <tag>]
   ```
   - Queries the RTX 3070 GPU broker (`http://127.0.0.1:3778/status`), **aborts immediately if Jon is playing**, wraps launch via `compute run --here --need rtx3070`, installs `asa_client_loader.dll` + `asa_client_prof.dll` with `ASA_GPU_PROF=1`, cleans up `VERSION.dll` / `asa_client_payload*.dll` / `Engine.ini` / proxy on exit, appends `GrindRecord` entries to `history/grind-ledger.jsonl`, and prints `report --diff`.

5. **Commit the ledger update with the wave commit:**
   - Never fabricate or hand-edit numbers in `history/grind-ledger.jsonl`.
   - Every wave commit carries the real before/after entries proving the gain across GPU, RAM, CPU, FPS/Tick, and Latency.

## Rules That Protect the Signal

- **Zero visual downgrades:** Never turn off Volumetric Clouds, Lumen GI/Reflections, VSM, or Nanite to fake FPS.
- **No blind sleeps:** All live waits use `lib/run.ts` (`watch-run`) event triggers; cleanup runs in `onCleanup()`.
- **Offline proof first:** Prove logic changes in `cargo test` / `bun test` before spending RTX 3070 or server boot time.
