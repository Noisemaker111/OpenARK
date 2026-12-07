# Working in ark-render

The goal is ARK: Survival Evolved that runs fast on the client and cheap on the dedicated
server, on the owner's own install. The README says where things stand; `docs/` holds
what we know and why. Read this file before changing anything.

## What the game is, and where facts come from

ARK is a closed fork of Unreal Engine 4.x, but Wildcard ships full PDBs next to both
exes (`ShooterGame.pdb`, `ShooterGameServer.pdb`). Every class layout, vtable slot,
function address and file format this project depends on is read from those files and
the shipped exes, never guessed from a stock Unreal version: ARK's fork mixes versions
(4.5-era core with 4.1x/4.2x backports), so stock source is a hint at most.

- `pdbscan <pdb|client|server>` (`target/release/pdbscan.exe`, auto-indexed under `target/pdbscan-index/`)
  answers questions in <1s: `field <Class::Field>`, `calls`/`callers`/`cg <fn>`, `ini <key>`,
  `summary <fn>`, `linux <fn|0xaddr> [--disasm]`, `find`, `class`, `enum`, `vtable`, `xref`, `disasm`.
- Layouts the DLL needs at runtime are generated from the PDB at build time
  (`crates/arkpdb/src/bindings.rs`), or looked up by name at load time. A game patch
  then changes nothing by hand.
- The client and the server are different builds with different layouts. Anything
  generated from `ShooterGame.pdb` is only valid in the client; the server code paths
  resolve what they need from `ShooterGameServer.pdb` at load time.

## Rules that keep this working

- **Nothing from the game is committed:** no exes, PDBs, shaders, assets or dumps.
  `.gitignore` covers the usual files; check `git status` before committing.
- **The PC is the owner's gaming machine.** Builds and in-game proofs run on the VPS:
  `bun tools/vps.ts build dll`, and `bun tools/vps.ts warm up --map <Map>` once followed by
  `bun tools/vps.ts prove <arkfix|livemods|mod>` (~3–5 s hot-swap against the warm pair;
  `warm down` when done; docs/server.md, "Changing a live map"). Only GPU work and speed
  numbers need the PC, and never while a game runs (`run.ts` refuses on its own).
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
- **Fix by removing work**, not by caching or rationing it: fewer draws, cheaper ticks,
  less memory per object. No caps, queues or timers standing in for a faster design.
- **Live maps only take changes through `ark stage` then `ark promote`.** People play
  on the VPS cluster (`ssh game-server`, home `/srv/ark`, box rules in `/srv/README.md`), so
  experiments go on `ark testmap` copies; the tools refuse everything else
  (docs/server.md, "Changing a live map"). `git push ark` deploys the website from the
  pushed commit only. Long runs go in `systemd-run --user` jobs, not a held SSH session.
- **One goal, one PR.** Write the approach and the numbers in the PR description and
  keep it current.

## Build and checks

```
cargo build --release                                   # the DLL and all tools
cargo run --release -p ark-render --example benchcheck -- "<ARK dir>" tools/bench/*.txt
cargo run --release -p ark-render --example samplercheck
cargo run --release -p ark-render --example enginecheck -- "<ARK dir>"
cargo run --release -p difftest -- --sample 20 "<ARK dir>/ShooterGame/Content"   # GPU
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

- `crates/ark-render/src/lib.rs`: DLL entry, which exe we're in, PDB loading, D3D11 forwarding.
- `hooks.rs`: timing wrappers on every renderer method, frame stats, `ark-render-profile.txt`.
- `vulkan.rs`: turns on the engine's Vulkan renderer and feeds it translated shaders.
- `bench.rs`, `bench_script.rs`: the `-arkbench` script player; `rcon.rs` for server commands.
- `sampler.rs`: the in-process sampling profiler. `headless.rs`: `-arkheadless`, the client on the null renderer.
- `crates/dxbc/src/spirv.rs`: the translator; `unreal.rs`: Unreal's shader code formats.
- `docs/findings.md`: what the binaries say about performance, with how each was found.
- `docs/server.md`: the server plan. `docs/benchmark.md`: scripts and result fields.
  `docs/PERF.md`: performance ledger and physics floors.
- `crates/panel`: the server website; `docs/panel.md` for roles, buttons and the box layout;
  `docs/analytics.md` for the player analytics (server taps, client timeline, the page).
  The Linux server build is stripped: PDB-based tools don't apply to it (docs/server.md).
