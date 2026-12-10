# Working in asa-render

The goal is ARK: Survival Ascended (ASA) server & client performance, memory, boot time, and stability — bringing order-of-magnitude cuts (10x CPU/RAM/boot) on the owner's own install. `STATE.md` holds live status and constraints; `docs/PERF.md` holds measured baselines, physics floors, and experiments; `docs/findings.md` holds verified binary facts.

## Binary & Engine Truth

- ASA Dedicated Server (`Steam AppID 2430930`, BuildID `27074209`, ARK `98.28`) runs **Unreal Engine `5.8.3`** (`5.8.3-843717+++ARK1+Rel-1.97`), **Chaos Physics**, **WorldPartition**, and **SQLite3** `.ark` saves.
- **No PDBs ship** with `ArkAscendedServer.exe` (`205.62 MB`, `637,016` `.pdata` functions, MSVC RTTI disabled) or `ArkAscended.exe` (`233.74 MB`, `722,575` `.pdata` functions). All RVAs, xrefs, call graphs, CVars, and crash sites are queried in `<50 ms` via `target/release/asatool.exe` backed by persistent mmap indexes in `target/asatool-index/` (keyed by PE `TimeDateStamp`; auto-built lazily in `~0.3 s`).
- Cleanest proxy DLL loader hook: **`VERSION.dll`** (6 static imports); **`tbbmalloc.dll`** (4 static imports) is shipped side-by-side in `Win64\`.

## Rules

- **Nothing from the game is committed:** no exes, DLLs, PDBs, `.pak`/`.ucas`/`.utoc` files, saves, or dumps. Check `git status` before committing.
- **Keep ASA binaries local only (`C:\Users\Jk101\asa-server\`).** Do NOT put ASA binaries on the VPS (runs live 6-map ASE cluster).
- **Respect Jon's PC:** Check `compute status --fast` before launching `ArkAscendedServer.exe` or heavy builds. Never run while Jon is gaming, and always shut down `ArkAscendedServer.exe` cleanly when done.
- **Isolated saves only:** Benchmarks always use `AltSaveDirectoryName=AsaBench` (with `ServerAdminPassword=` placed LAST in the URL because ARK parses it greedily!).
- **Typed durable tools only:** Write tools/scanners/runners in Bun + TypeScript (`lib/run.ts`) or Rust (`crates/asatool`). Never bash or Python glue. Never use blind sleeps or wall-clock timeouts; use `watch-run` and real OS events. Failures in `lib/run.ts` (`step`/`exec`/`need`/`verify`/`waitFor`) auto-log into `.runs/issues.jsonl` (opt-out via `ASA_NO_ISSUE_LOG=1` for negative tests).
- **Measure before fixing, prove in code first:** Every claim has a real measured number from `ArkAscendedServer.exe` or a reproducible scanner/unit test.

## Commands

Check: `bun tools/check.ts` (runs `cargo test --workspace`, `asatool verify server`, Bun unit tests, and stray process check).

```
bun tools/check.ts [--allow-running]                       # Full repeatable offline check (cargo test, asatool verify, bun tests)
bun tools/pulse.ts [--json] [--vps]                        # One-command (<1.5 s) Lead snapshot: repos, slim client/ACF, bench, procs, compute, open issues
bun tools/issues.ts list [--all] [--json]                  # Auto-populated issue ledger (.runs/issues.jsonl) — open or all issues
bun tools/issues.ts show <id>                              # Full where/how/why + copy-pasteable repro & fix guidance
bun tools/issues.ts log --kind <k> --where <w> --how <h> --why <y>
bun tools/issues.ts fix <id> [--commit <sha>] [--note "..."]
bun tools/issues.ts scan-logs [<dir>]                      # Scan .runs/ crash/error logs + non-zero last.json (enriches RVAs via asatool crash)
bun tools/issues.ts check-html <file.html> [--widths 728,390] # Zero-image headless DOM/layout UI verifier (unshown UI, overflow, truncation, console errors)
bun tools/setup-server.ts [--dir <path>] [--no-validate]   # Download/update ASA dedicated server (AppID 2430930)
bun tools/recon.ts [--exe <path>]                          # PE64 recon, imports, UE5 version, allocators, globals, paks
bun tools/bench.ts [--map TheIsland_WP] [--sample-sec 30]  # Cold boot, VM/RAM, thread CPU, tick pacing & SaveWorld profile
bun tools/grind.ts report|seed-ledger|server|client [--diff] [--tier idle|load|heavy|all] [--dry-run] # 6-cell Client/Server perf matrix ledger & runner
bun tools/inspect-save.ts [<path-to-.ark>]                 # Inspect ASA SQLite3 .ark save tables & row/blob sizes
```

### Indexed Binary Queries (`target/release/asatool.exe`, target = `server` | `client` | `<exe>`)

`server` resolves to `ArkAscendedServer.exe` (`ASA_SERVER_EXE`) and `client` resolves to `ArkAscended.exe` (`ASA_CLIENT_EXE`). All indexed queries run in `<50 ms` warm and auto-build `target/asatool-index/<stem>-<timestamp>.asaindex` if missing or stale:

```
asatool index <target> [--force]                           # Build/refresh persistent mmap index (~0.3 s per 234 MB exe)
asatool find <target> <pattern...> [--limit N]             # Substring search (ASCII+UTF-16LE) + referencing function RVAs
asatool fn <target> <rva_hex> [--disasm [N]]               # Function bounds, strings, direct calls, callers, optional disasm
asatool crash <target> <rva_hex>                           # One-shot crash triage: fn, strings, callers, 30 centered insns (>>>)
asatool calls <target> <rva_hex> [--depth 1|2]             # Direct CALL + tail-call JMP callee graph traversal
asatool callers <target> <rva_hex> [--depth 1|2]           # Reverse caller graph traversal with string hints
asatool cvar <target> <pattern> [--limit N]                # UE5 CVar lookup -> registering fns + .data global RVA candidates
asatool abi-match <src> <dst> <src_rva_hex> [--top N]      # Cross-binary function matcher (strings + 1-hop call-graph shape)
asatool utoc <server|client|path> [summary|find <pat>]     # Instant (<100 ms) UE 5.8.3 .utoc v8 summary & directory path search
asatool class <server|client|path> <pat> [--limit N]       # Instant (<20 ms) UE 5.8.3 UClass/UScriptStruct layout (from ASA_DUMP_SDK=1 JSON)
asatool field <server|client|path> <Class::Field|pat>      # Instant (<20 ms) FProperty offset/size/type/bitmask lookup (walks SuperStruct chain)
asatool ufunc <server|client|path> <Class::Func|pat>       # Instant (<20 ms) UFunction native RVA/flags/parms lookup (walks SuperStruct chain)
asatool verify <target>                                    # Verify all asa-abi prologue/patch specs offline
asatool globals <target> | recon <target> | strings <target> <pat...>
```
