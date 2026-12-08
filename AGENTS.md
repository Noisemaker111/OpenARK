# Working in asa-render

The goal is ARK: Survival Ascended (ASA) server & client performance, memory, boot time, and stability — bringing order-of-magnitude cuts (10x CPU/RAM/boot) on the owner's own install. `STATE.md` holds live status and constraints; `docs/PERF.md` holds measured baselines, physics floors, and experiments; `docs/findings.md` holds verified binary facts.

## Binary & Engine Truth

- ASA Dedicated Server (`Steam AppID 2430930`, BuildID `27074209`, ARK `98.28`) runs **Unreal Engine `5.8.3`** (`5.8.3-843717+++ARK1+Rel-1.97`), **Chaos Physics**, **WorldPartition**, and **SQLite3** `.ark` saves.
- **No PDBs ship** with `ArkAscendedServer.exe` (`205.62 MB`, `637,016` `.pdata` functions, MSVC RTTI disabled). All RVAs and globals are discovered reproducibly via `target/release/asatool.exe` (`bun tools/recon.ts` / `asatool globals`).
- Cleanest proxy DLL loader hook: **`VERSION.dll`** (6 static imports); **`tbbmalloc.dll`** (4 static imports) is shipped side-by-side in `Win64\`.

## Rules

- **Nothing from the game is committed:** no exes, DLLs, PDBs, `.pak`/`.ucas`/`.utoc` files, saves, or dumps. Check `git status` before committing.
- **Keep ASA binaries local only (`C:\Users\Jk101\asa-server\`).** Do NOT put ASA binaries on the VPS (runs live 6-map ASE cluster).
- **Respect Jon's PC:** Check `compute status --fast` before launching `ArkAscendedServer.exe` or heavy builds. Never run while Jon is gaming, and always shut down `ArkAscendedServer.exe` cleanly when done.
- **Isolated saves only:** Benchmarks always use `AltSaveDirectoryName=AsaBench` (with `ServerAdminPassword=` placed LAST in the URL because ARK parses it greedily!).
- **Typed durable tools only:** Write tools/scanners/runners in Bun + TypeScript (`lib/run.ts`) or Rust (`crates/asatool`). Never bash or Python glue. Never use blind sleeps or wall-clock timeouts; use `watch-run` and real OS events.
- **Measure before fixing, prove in code first:** Every claim has a real measured number from `ArkAscendedServer.exe` or a reproducible scanner/unit test.

## Commands

```
bun tools/setup-server.ts [--dir <path>] [--no-validate]   # Download/update ASA dedicated server (AppID 2430930)
bun tools/recon.ts [--exe <path>]                          # PE64 recon, imports, UE5 version, allocators, globals, paks
bun tools/bench.ts [--map TheIsland_WP] [--sample-sec 30]  # Cold boot, VM/RAM, thread CPU, tick pacing & SaveWorld profile
bun tools/inspect-save.ts [<path-to-.ark>]                 # Inspect ASA SQLite3 .ark save tables & row/blob sizes
target/release/asatool.exe globals <exe>                   # Find UE5.8.3 engine globals & entry points via RIP-rel xrefs
target/release/asatool.exe strings <exe> <pat...>          # Fast UTF-16LE/ASCII string RVA search in ArkAscendedServer.exe
```
