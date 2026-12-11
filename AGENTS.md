# Working in ark-render

The goal is ARK: Survival Evolved that runs fast on the client and cheap on the dedicated
server, on the owner's own install. `STATE.md` holds live cluster status, active tracks,
and constraints; `docs/PRODUCTS.md` maps our 4 independent products across ASE & ASA;
README says where things stand; `docs/` holds what we know and why. Read `STATE.md` and
this file before changing anything.

## 4 Independent Products (Aligned with `../asa-render`)

All ASE and ASA work ships as 4 independently runnable & testable products (`docs/PRODUCTS.md`, canonical spec in `../asa-render/docs/PRODUCTS.md`), delivered via the compact T7-style Win32 companion app `../asa-render/crates/ark-patcher` (`432×312` px, covers both ASA & ASE):

1. **Full Custom Rust Vulkan Renderer & Client Performance (`client-perf`):** `crates/ark-loader` + `crates/ark-render` + `crates/dxbc`/`vkrhi` + shared `ark_renderer_host.dll` — runs on a full Steam install with zero streaming (`-arkstream` unset = `0` overhead).
2. **Thin-Client Live Streaming (`live-stream`):** `crates/ark-stream` + `crates/ark-texwire` + `ark_symbols.bin` (`338.5 -> 0.37–0.54 GB`, persistent L2 ring, TCP/HTTP/R2 origin) — runs standalone or layered onto Product 1. **Always installs fresh into a separate `<Game> (Stream)` directory — never mutates or deletes files in an existing Steam install.**
3. **Dedicated Server (`dedicated-server`):** `crates/arkfix` + `crates/livemods` + `crates/ark-server-abi` + `crates/panel` — runs standalone on the 6-map VPS cluster for both stock and thin clients.
4. **Shared Platform, SDK & Dev Tooling (`ark-platform`):** `crates/arkpdb` (`pdbscan`), `crates/ark-contracts`, `crates/ark-metrics`, `tools/vps.ts`, `tools/bench/run.ts` — pairs with ASA's `ark-sdk-gen`/`asa-sdk`/`asatool`/`ark-render-lint` (`manifest -> lint -> ship -> grind`).

## Locked Renderer, Parity & Packaging Rules (Jon 2026-12-10 — Non-Negotiable)

- **Full custom Vulkan renderer replacement (both ASE & ASA):** Build our own scalable custom Vulkan renderer executing the engine's **real compiled shader bytecode** (`DXBC -> SPIR-V` via `crates/dxbc` for ASE; `DXIL -> SPIR-V` via `ark-dxil-vk` for ASA) with real GPU buffers, mips, samplers, and unmodified native Slate rendered on top (`DirectD3d11BeforeSlate` / `DirectBackbufferBeforeSlate`). Cut over pass-by-pass only when pixel-exact against native (`../asa-render/docs/HACK_AUDIT_SOL.md`).
- **Zero premature FPS/VRAM bragging:** Performance and VRAM savings ONLY count and ONLY get pitched once visuals match native UE4/UE5 1:1 with zero missing features or fallback look.
- **Zero hacks, name-guessing, or fake-PASS lint:** Never guess materials from texture names, never pretend an observer-only present counter is a live cutover (emit explicit `ObserverOnly` vs `DirectD3d11BeforeSlate` frame receipts), and gate visual parity on strict same-frame pixel differentials.
- **`ark-patcher` separate-dir Tiny Install rule:** Performance & Bug Fixes patches the existing Steam install reversibly; Tiny Install (Streaming) ALWAYS installs fresh into its own separate `<Game> (Stream)` directory — never shrink, mutate, or delete existing Steam files.
- **Cohesive colocation, zero bloat, DRY (no line-count caps):** Colocate cohesive domain logic with clear ownership boundaries so parallel worktree agents don't collide, cut repetition and dead bloat, and **never** enforce arbitrary line-count thresholds (no `<1,200`-line rules or file-splitting churn).

## What the game is, and where facts come from

ARK is a closed fork of Unreal Engine 4.x, but Wildcard ships full PDBs next to both
exes (`ShooterGame.pdb`, `ShooterGameServer.pdb`). Every class layout, vtable slot,
function address and file format this project depends on is read from those files and
the shipped exes, never guessed from a stock Unreal version: ARK's fork mixes versions
(4.5-era core with 4.1x/4.2x backports), so stock source is a hint at most.

- `pdbscan <pdb|client|server>` (`target/release/pdbscan.exe`, auto-indexed under `target/pdbscan-index/` via `.winidx` + `.sdkidx`)
  answers questions in <1s: `find <text>`, `class <Name>`, `vtable <Class>`, `disasm <fn|0xRVA>`, `xref <text>` (all support built-in `--lines <N|a:b>`, `--match <pat>`, `--context N` — no PowerShell wrapper needed), `sdk <dump|diff|search-field>`, `field <Class::Field>`, `calls`/`callers`/`cg <fn>`, `ini <key>`, `summary <fn>`, `linux <fn|0xaddr> [--disasm] [--annotate]`, `enum`, `parity-cvar` (Layer-1A 6-class CVar provenance classifier -> `target/pdbscan-index/ase-cvar-provenance.json`), `atlas` (Layer-1B offline World Atlas across `Content/Maps/`, DLC `Mods/`, & `WorldSettingsOverrides/` -> `target/pdbscan-index/ase-world-atlas.json`). Fresh T3 worktrees run `bun tools/worktree-setup.ts` (`runOnWorktreeCreate`) to link `pdbscan.exe`, `target/pdbscan-index/`, `crates/panel/web/node_modules`, and verify `kache` in <1s.
- Layouts the DLL needs at runtime are generated from the PDB at build time
  (`crates/arkpdb/src/bindings.rs`), or looked up by name at load time. A game patch
  then changes nothing by hand.
- The client and the server are different builds with different layouts. Anything
  generated from `ShooterGame.pdb` is only valid in the client; the server code paths
  resolve what they need from `ShooterGameServer.pdb` at load time.

## Rules that keep this working

- **Nothing from the game is committed:** no exes, PDBs, shaders, assets or dumps.
  `.gitignore` covers the usual files; check `git status` before committing.
- **Cloud-first compute routing (`compute <cmd>` / VPS); never pause by time of day or throttle with `BELOW_NORMAL`.** Route heavy builds, tests, Linux `.so` server builds, and live server proofs off Jon's PC via cloud-first `compute <cmd>` or the VPS (`bun tools/vps.ts test`, `bun tools/vps.ts test dll`, `bun tools/vps.ts build dll`). Run local Windows-only proofs only while no game is running, and never apply time-of-day bans or `BELOW_NORMAL` priority throttling. Use `watch-run` (on PATH on `ssh game-server`)
  instead of `tail -f`, `pgrep`, or sleep poll loops. For live proofs and rollouts:
  `bun tools/vps.ts warm up --map <Map>`, `bun tools/vps.ts prove <arkfix|livemods|mod>`, and
  `bun tools/vps.ts ship` (`docs/server.md`). Hold on touching `d3d11.dll` in Jon's live playable
  Steam ARK folder until Jon approves.
- **Launching ARK or its server is for proof, through `bun tools/bench/run.ts`,** which
  installs the DLL, runs a script, and removes the DLL. Never leave the DLL in the game
  folder. The server run uses its own save folder (`-AltSaveDirectoryName=ArkBench`);
  never point a test at a real server's save.
- **Fix and prove in code first — not by "seeing is believing."** The code made the bug
  possible: read the code or disassembly, isolate the logic into pure functions, and prove
  both the original bug and the fix in millisecond offline tests (`cargo test` / `bun test`)
  BEFORE launching ARK or a server. Never iterate on bugs through multi-minute live runs.
- **Optimize and time the test loop before running passes.** Check and budget every script's
  duration before starting it; keep live sanity checks under 60 seconds (`warm-exec.ts`
  enforces a 60 s default budget and prints per-phase timings).
- **Every claim has proof at the smallest real scope**, and the PR says which:
  | Change | Proof |
  | --- | --- |
  | Shader translation | `difftest` (same GPU, D3D11 vs ours, value by value), `vkcheck`, `ueconvert` |
  | Converted shader format | `enginecheck` (the exe's own reader functions take it back) |
  | Benchmark hooks, slots, scripts | `benchcheck` (both exes, offline) |
  | Sampler | `samplercheck` |
  | Anything about speed | a `run.ts` result in game, before and after (client CPU changes: `--renderer headless`) |
  Unit tests are not proof of a speed change; a benchmark run is.
- **Measure before fixing.** The frame (or server tick) is limited by one thing at a
  time; the benchmark says which (game thread, render thread, GPU, and the hottest
  functions). A change that doesn't move the limiting thread doesn't help.
- **Fix by removing work — unified `[!CanSee] -> Zero Work`, zero visual downgrades:** never add one-off symptom patches for unseen clouds/foliage/dinos and never cut visible graphics or features (`r.VolumetricCloud=0`, disabling Lumen/VSM) to buy fake FPS. Feed one visibility oracle into data, position, computations, graphics, and animations; fewer draws, cheaper ticks, less memory per object. No caps, queues or timers standing in for a faster design.
- **Ship to live maps with `bun tools/vps.ts ship`** (detects changes, parallel-builds server
  & client, runs `ark stage all` then `ark promote all`, and signs/publishes `ark_payload.dll`
  for ~1–5 s in-game client hot-reload). People play on the VPS cluster (`ssh game-server`, `/srv/ark`,
  box rules in `/srv/README.md`), so experiments go on `ark testmap` copies and live maps refuse
  un-staged changes (docs/server.md). Low-level escape hatches: `ark stage`, `ark promote`,
  `ark rollback`, `ark gate`, `bun tools/publish-client-dll.ts`, `git push ark`. Long runs go in
  `systemd-run --user` jobs, not a held SSH session.
- **One goal, one PR.** Write the approach and the numbers in the PR description and
  keep it current.

## Build and checks

The one offline check for `tools/` is `bun tools/check.ts` (~2 s): every `tools/**/*.test.ts` in its own
parallel `bun test` process (so the Win32 FFI suite stays isolated), TypeScript 7 `tsc` over `tools/`
(root `package.json`; a fresh worktree gets one cached `bun install`), and `repo-check`. Run it before
committing any `tools/` change; `--json` for machines, `--list` for the plan.

```
bun tools/check.ts [--json] [--list]                    # all tools/ tests + tsc + repo-check in parallel, ~2 s
bun tools/vps.ts test [<crate|dll>...]                  # Linux crates or Windows crates via Wine (auto-discovered from Cargo.toml)
bun tools/vps.ts check dll                              # ~5 s fast Windows type-check without linking
bun tools/vps.ts build dll [--release]                  # fast inner-loop DLL build (--release adds LTO/shrink for publish/ship)
bun tools/vps.ts web check                              # worktree-safe web tsc + UI check (0 ms NTFS node_modules junction)
bun tools/vps.ts bench-testmap --map <Map> [--testmap <alias>] [--cpu] [--ram] [--perf] [--dwell 15] [--json] # watch-run ssh testmap benchmark
bun tools/worktree-setup.ts [--check] [--json]          # <1s worktree bootstrap: pdbscan.exe + pdbscan-index + web deps + kache check
bun tools/vps.ts sh [--dll] | sync | pull | prune       # CRLF-safe remote shell, delta sync, binary pull, stale-worktree prune
bun tools/grind.ts regimes --dry-run                    # Layer-1/3 extreme-regime covering set from ase-world-atlas.json
bun tools/vps.ts ship [--dry-run]                       # unified build, stage, promote & client publish
```

`ARK_DIR` overrides the default Steam path for the build script.

## Things that bit before

- `AShooterPlayerController`'s primary vtable symbol is `??_7AShooterPlayerController@@6BAActor@@@`
  (named after its first base), not `...@@6B@`. Multiple inheritance names tables by base.
- The server's vtables differ from the client's; find slots by matching the function
  address in the table (as `bench.rs` does for `UGameEngine::Tick`) when code must run in both.
- `GetThreadContext` needs a 16-byte aligned `CONTEXT`; windows-sys doesn't align it.
- `Sleep(1)` sleeps 15.6 ms unless the process raised the timer resolution; use a
  high-resolution waitable timer for anything periodic.
- The DLL's setup runs in `DllMain` under the loader lock: read files and the PDB, patch
  memory, but load no other DLLs and start no waits on other threads there.
- Don't allocate while another thread is suspended (it may hold the heap lock).
- The engine's D3D11 renderer already runs a separate RHI thread with parallel execute;
  Vulkan's gain is driver cost per draw, not more threads.
- `-useallavailablecores` and `-high` do nothing in either exe. Check a switch against
  `docs/findings.md` (the full lists of switches each exe reads) before recommending it.

## Where things are

- `crates/ark-loader`: one-time signed-update `d3d11.dll` loader, D3D11 proxy, atomic hook registry.
- `crates/ark-render/src/lib.rs`: hot-swappable `ark_payload.dll` (`hooks.rs`, `vulkan.rs`,
  `cpufix.rs`, `visfix.rs`, `chunkmerge.rs`, `browserfix.rs`, `modsync.rs`, `hitreg.rs`,
  `bench.rs`, `bench_script.rs`, `sampler.rs`, `headless.rs`). `crates/arkrcon`: RCON client.
- `crates/dxbc/src/spirv/mod.rs`: DXBC-to-SPIR-V translator; `crates/dxbc/src/unreal.rs`: Unreal shader formats.
- `crates/ark-contracts` & `crates/ark-server-abi`: single compiler-checked source of truth for Gate/IPC contracts and verified Linux `ShooterGameServer` addresses/offsets.
- `crates/arkfix`: Linux server hot-swappable perf/adaptive-tick/rejoin patches (`libarkfix.so`).
- `crates/livemods`: live mod mounting, high-rate sync/animated hitboxes, hit judge, payload broadcast (`liblivemods.so`).
- `crates/panel`: cluster website & `ark` CLI (`docs/panel.md`); `docs/analytics.md`: player analytics.
- `docs/findings.md` (binary facts), `docs/server.md` (server & rollout), `docs/architecture.md`,
  `docs/benchmark.md`, `docs/PERF.md` (ledger & floors). Linux server is stripped: no PDBs.
