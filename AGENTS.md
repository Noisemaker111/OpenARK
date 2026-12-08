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
- **The PC is the owner's gaming machine.** Builds, in-game proofs, and rollouts run on the
  VPS: `bun tools/vps.ts warm up --map <Map>` once, then `bun tools/vps.ts prove <arkfix|livemods|mod>`
  (~3–5 s hot-swap; `warm down` when done), and `bun tools/vps.ts ship` for full rollouts
  (docs/server.md, "Shipping & changing a live map"). Only GPU work and speed numbers need the
  PC, and never while a game runs (`run.ts` refuses on its own).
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

```
cargo build --release                                   # the DLL and all tools
bun tools/vps.ts test                                   # every Linux crate's tests on the VPS, one call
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

- `crates/ark-loader`: one-time signed-update `d3d11.dll` loader, D3D11 proxy, atomic hook registry.
- `crates/ark-render/src/lib.rs`: hot-swappable `ark_payload.dll` (`hooks.rs`, `vulkan.rs`,
  `cpufix.rs`, `visfix.rs`, `chunkmerge.rs`, `browserfix.rs`, `modsync.rs`, `hitreg.rs`,
  `bench.rs`, `bench_script.rs`, `sampler.rs`, `headless.rs`). `crates/arkrcon`: RCON client.
- `crates/dxbc/src/spirv.rs`: DXBC-to-SPIR-V translator; `crates/dxbc/src/unreal.rs`: Unreal shader formats.
- `crates/arkfix`: Linux server hot-swappable perf/adaptive-tick/rejoin patches (`libarkfix.so`).
- `crates/livemods`: live mod mounting, high-rate sync/animated hitboxes, hit judge, payload broadcast (`liblivemods.so`).
- `crates/panel`: cluster website & `ark` CLI (`docs/panel.md`); `docs/analytics.md`: player analytics.
- `docs/findings.md` (binary facts), `docs/server.md` (server & rollout), `docs/architecture.md`,
  `docs/benchmark.md`, `docs/PERF.md` (ledger & floors). Linux server is stripped: no PDBs.
