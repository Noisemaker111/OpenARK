# Working in asa-render

The goal is ARK: Survival Ascended (ASA) running fast on the client, tiny on disk, and cheap on the dedicated server — with zero visual downgrades (`[!CanSee] -> Zero Work`). `STATE.md` holds live status and constraints; `docs/PRODUCTS.md` defines the 4 independent products & ASE+ASA unification blueprint; `docs/PERF.md` holds measured baselines and experiments; `docs/findings.md` holds verified binary facts.

## 4 Independent Products (All Runnable & Testable Standalone)

Every product must stay independently buildable, runnable, and verifiable without requiring the others (`docs/PRODUCTS.md`):

1. **Client Performance (`client-perf`):** `client/crates/{asa-client-loader,asa-client-prof}` — Tensor DLSS Quality lock, `[!CanSee]` GPU/CPU opts, 15 pre-boot RAM cuts, VRAM sawtooth fix, 2 s hot-reload, per-pass GPU profiler. Runs on a normal full Steam install (`--no-virtual-ucas`).
2. **Thin-Client Live Streaming (`live-stream`):** `client-stream/`, `client/crates/asa-iostore`, `client-seed/on-demand-cdn.ts`, `asatool lint stream` — `212.5 -> 25.6 GiB` footprint, `4.7 µs` in-process `MapViewOfFile` CAS, `$0` SteamPipe/R2 origin, static closure lint (`0` holes).
3. **Dedicated Server (`dedicated-server`):** `crates/{asa-loader,asa-payload,asa-abi}`, `gcp-node/asa-server.ts` — Wave 9 (`1.2 GB` RAM, `4.4%` CPU, `10.7 s` boot, `14 ms` SaveWorld, `15k` wild dinos, `1m 44s` cloud golden-image deploy, `<5 s` hot-reload). Serves both stock and thin clients.
4. **Shared Platform, SDK & Dev Tooling (`ark-platform`):** `crates/ark-sdk-gen`, `crates/asa-sdk`, `crates/asatool`, `tools/{manifest,check,ship,grind,perf,play,rcon,pulse,issues}.ts` — auto-generated typed Rust SDK, `<200 ms` contract linters, 6-cell grind matrix, live hot-shipper.

## Binary, SDK & Engine Truth

- ASA Dedicated Server (`Steam AppID 2430930`, BuildID `27074209`, ARK `98.28`) and Client (`BuildID 26821536`, ARK `98.15`) run **Unreal Engine `5.8.3`**, **Chaos Physics**, **WorldPartition**, and **SQLite3** `.ark` saves.
- **No PDBs ship.** All RVAs, xrefs, call graphs, CVars, and crash sites are queried in `<50 ms` via `target/release/asatool.exe` backed by persistent mmap indexes in `target/asatool-index/` (`*.asaindex`, keyed by PE `TimeDateStamp`; auto-built lazily in `~0.3 s`) plus `sdk-server.json` (`12,345` UClasses, `9,173` UScriptStructs, `170,886` FProperties, `36,455` UFunctions).
- **Zero manual hex offsets (`asa-sdk`):** Use the auto-generated typed crate `crates/asa-sdk` (`PrimalDinoCharacter::targeting_team(ptr)`, `ufuncs::PrimalDinoCharacter::ABORT_CURRENT_MOVE_TO`, `cvars::r_streaming_pool_size()`) generated in `<0.4 s` by `cargo run --release -p ark-sdk-gen` from `sdk-server.json` + `.asaindex`. Any game patch regenerates in `<1 s` and catches drift at compile time (`--check` verifies byte-identical output).
- Cleanest proxy DLL loader hook: **`VERSION.dll`** (6 static imports); **`tbbmalloc.dll`** (4 static imports) ships side-by-side in `Win64\`.

## Rules

- **Nothing from the game is committed:** no exes, DLLs, PDBs, `.pak`/`.ucas`/`.utoc` files, saves, or dumps. Check `git status` before committing.
- **Keep ASA binaries local only (`C:\Users\Jk101\asa-server\`).** Do NOT put ASA binaries on the VPS (runs live 6-map ASE cluster).
- **Respect Jon's PC:** Check `compute status --fast` before launching `ArkAscended*.exe` or heavy builds. Never run while Jon is gaming, and always shut down cleanly when done.
- **Isolated saves only:** Benchmarks and grinds always use `AltSaveDirectoryName=AsaBench` or `ArkGrind` (place `ServerAdminPassword=` LAST in the URL because ARK parses it greedily).
- **Typed durable tools only:** Write tools/scanners/runners in Bun + TypeScript (`lib/run.ts`) or Rust (`crates/asatool`, `crates/ark-sdk-gen`). Never bash or Python glue, never blind sleeps (`watch-run` + real OS events). Failures in `lib/run.ts` auto-log into `.runs/issues.jsonl` (`ASA_NO_ISSUE_LOG=1` opts out for negative tests).
- **Measure before fixing, prove in code first, zero visual downgrades:** Prove logic in offline `cargo test` / `bun test` first, verify against live metrics via `grind.ts`, and never disable Clouds, Lumen, VSM, or Nanite to fake FPS.

## Core Workflow (`manifest -> lint -> ship -> grind`)

```
bun tools/manifest.ts                                      # <1 s warm: refresh .asaindex, validate sdk-server.json, lint cvar+stream -> manifest.json
cargo run --release -p ark-sdk-gen [-- --check|--classes A,B] # <0.4 s: regenerate/verify typed crates/asa-sdk from sdk-server.json + .asaindex
bun tools/check.ts [--allow-running]                       # Full offline gate (~8 s, parallel lanes): cargo test, asatool verify/lint, bun tests, tsc --noEmit, repo-check (0 errors/dumb waits)
bun tools/ship.ts [--client] [--server] [--dry-run]        # Unified 2 s live hot-shipper for client & server payloads (zero restart)
bun tools/grind.ts report|seed-ledger|server|client [--diff] [--tier idle|load|heavy|all] [--dry-run] # 6-cell perf matrix ledger & runner
bun tools/play.ts [--host <IP:7777>] [--no-virtual-ucas] [--fix-ini] [--dry-run] # Safe play wrapper (INI guard, RCON ghost kick, visible desktop)
bun tools/rcon.ts <cmd...>                                 # <200 ms lock-free Source RCON to ark-asa-server
bun tools/perf.ts ... | bun tools/bench.ts ...             # Profiling & cold boot / RAM / tick / SaveWorld benchmarks
bun tools/pulse.ts [--json] [--vps]                        # <1.5 s Lead snapshot: repos, slim client/ACF, bench, procs, compute, open issues
bun tools/issues.ts list|show|scan-logs|fix|check-html     # Failure/crash ledger (.runs/issues.jsonl) + headless DOM/layout verifier
bun gcp-node/asa-server.ts <up|status|rcon|stop|start|down|bake-image> [--deploy-only] # Cloud Wave 9 dedicated server
```

### Indexed Binary & Contract Queries (`target/release/asatool.exe`, target = `server` | `client` | `<exe>`)

```
asatool lint cvar [client] [--table <hooks.rs>] [--json]   # ~6-12 ms static UE5 CVar contract gate (ABI, type, EXPERIMENTAL, visual downgrade)
asatool lint stream [--json]                               # ~135 ms 100% pakchunk99 block closure gate (0 holes, 5 critical asset families)
asatool verify <target>                                    # Verify all asa-abi prologue/patch specs offline
asatool index <target> [--force]                           # Build/refresh persistent mmap .asaindex (~0.3 s)
asatool find <target> <pat...> | fn <t> <rva> [--disasm] | crash <t> <rva> | calls/callers <t> <rva>
asatool cvar <target> <pat> | utoc <t> [summary|find <pat>] | abi-match <src> <dst> <rva>
asatool class|field|ufunc <server|client|path> <pat>       # <20 ms UE 5.8.3 reflection lookup (walks SuperStruct chain)
```
