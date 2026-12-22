# OpenARK

See [README.md](README.md) for what OpenARK covers and its full capability map.

Jon sets the product direction (non-technical partner). Agents own implementation, verification, keeping `rust-loop plan` truthful, and pushing verified trunk commits so new chats never start behind. Pause only for money, real-data loss, live-cluster swaps, shipping to players (`openark train`), or genuine product trade-offs.

## Commands

- `bun tools/openark.ts live --brief` — live cluster truth read directly from running maps, panel, and clients vs `cluster/wanted.json` (mods incl. Workshop replacements, builds, settings, features, drift). Always trust this over prose ledgers or handoffs.
- `bun tools/openark.ts sweep [plan|sim|status|rollback]` — one 30 s in-place sweep from tested artifacts across all maps, settings, and connected clients (zero restarts/handovers on populated maps; `sweep sim` checks player feel in <100 ms; `--audience all` requires `--approved-by-jon`).
- `bun tools/openark.ts dev-check` — **first check after any edit**: auto-detects changed files and checks game API (PDB), hygiene, Windows client (`x86_64-pc-windows-msvc` off-PC via `compute`), Linux server (`live.rs`/`arkfix` + unit tests off-PC), and TypeScript IN PARALLEL, reporting every error from every platform at once so nothing is discovered at `door`.
- `bun tools/openark.ts lookup <Class|Class::Method|field|symbol> [--match <re>] [--src]` — **first engine lookup (<350 ms)**: returns Windows client + Windows server offsets, vtable slots, `linux.rs` addresses, decompile signatures (`--src` for pseudo-C), and existing OpenARK bindings in one call.
- `bun tools/openark.ts commands` — list all CLI commands and usage.
- `bun tools/openark.ts rust-loop plan` — live Rust server score and next offline batch (replaces any status doc).
- `bun tools/openark.ts hygiene-check` — root docs (`README.md`, `AGENTS.md`, `docs/`), drift, rails, FString and raw-offset gate.
- `bun tools/openark.ts loop-budget` — fails closed if dev-loop times (`lookup`, `mod ui`, `mod check --api`) or multi-platform coverage slip back.
- `door` — the one check to land on `main`: commit your slice, then run `door` from the worktree. It rebases on origin/main, checks the diff on the Linux runner (cargo check of affected crates, unit tests of the crates the change touches, tsc, affected bun tests, and a patch-to-pass scan of port code; 60 s. Integration tests, dependents' tests, clippy and the full check run after landing; the Windows-only crates run on the PC lane while the PC is idle), scans it and fast-forwards `main`. Exit 1 is your code; exit 3 or 4 is a door bug, not your code. `door --no-land` checks without landing. After a landing, the after-land suites run on the runner: wait on them with `door status --wait` (it blocks until they pass, fail, or are replaced by a newer landing, and prints the state per runner) — never `sleep` and guess, and never ssh the runner by hand to look. Never run `openark client-compile provision` inside a feature task (slots stay pre-warmed; use `--pdb-only` only when a runner actually lacks the pinned PDB).
- `bun tools/check.ts` (`bun run check`) — the full suite. It runs after landing (door's `after`), with parity, sims and in-game checks, and a failure opens a GitHub issue; run it by hand when you want it.

## Building a mod: offline first

During work, verify offline only; never reload into Jon's game or The Island mid-work. Start engine research with `bun tools/openark.ts lookup <Class|Method|field>`. After every edit, run first `bun tools/openark.ts mod check [filter]` to check against the real game API (PDB) and unit tests, or `bun tools/openark.ts dev-check` to check all touched platforms in parallel off Jon's PC (~10–15 s warm: game API, hygiene, Windows client, Linux server `live.rs`/`arkfix`, and TS). For UI, `bun tools/openark.ts mod ui [scene]` renders to PNG over a real ARK in-game HUD backdrop with ARK's own cooked textures in ~0.3 s cached (~0.2 s `--fast`, ~2–4 s after an edit; `--backdrop none` for flat gradient). ARK is never launched for either; never launch ARK or the rig to see a menu, wheel or popup, render it. Scripted server behaviour goes to an isolated test server (`openark sim run <scenario> --testmap <map>`).

- Client UI (menu, popup, wheel, HUD): a pure `draw(&Model, &mut DrawList)` in `ark-render/crates/ark-ui` plus a `Scene` in its `preview/scenes.rs`; the payload only reads the game into the model and calls it.
- Server logic (summon, shrink, placement rules): the pure half of a `livemods` feature (`<feature>/mod.rs`) with tests; game calls stay in its `live.rs`.
- Cooked data (engram, item, data-only structure subclass): `ark-render/tools/mod/uasset.ts`, checked by `bun test ark-render/tools/mod`.
- Landing is what puts a change into Jon's game: once `door` lands it, the one end-of-work in-game reload carries it. Workers never run `openark dev` themselves mid-work.

## Trying a change in the game: hot reload

Jon plays on his own Tiny ARK and his own cluster; try in-game changes there by hot reload. Never boot a second ARK or restart his game or a map for a change hot reload can carry.

- Client payload (`ark-render/crates/ark-render`, `helpers/`, Tiny and full-install mods): `bun tools/openark.ts dev` builds on this PC, signs, and swaps the payload into Jon's running Tiny between frames (~2 min). `--full` also stages Jon's Steam install, only when he asks.
- C++ server mods (`arkfix`, `livemods`): `openark dev --server <map>` builds them, gates them on a staging copy of that map's save, then hot-swaps them on the running map with players on. Run `openark server players` first: if anyone besides Jon is on that map, stop and ask Jon.
- Both at once: `openark dev --server <map>`. Its table says `live`, `pending`, `restart-needed` or `failed` per target.
- Hot reload cannot carry the `d3d11.dll` loader, the `OpenARK.exe` installer or startup-only hooks (`openark dev` says `restart-needed`). Only those take a fresh process: ask Jon to restart his game.

## Releasing to players: the in-game proof

A player release never waits on Jon trying it. `openark train` and `app-release` refuse a sha until `openark ingame verify` passes. Every player-facing file is proven by its lane's most specific probe in `tools/ingame/probes.json`, with an assertion and a capture. `openark ingame plan` lists what a release needs, `openark ingame run` proves it, `openark ingame show` prints the captures. A new feature adds a probe whose `covers` names its files.

There is no separate ARK test machine (Jon, Dec 21, ask 75 + lighter gate + 00:57Z room-based rule). Non-smoke probes are code, simulation, or recorded server replay (`openark ingame code <id>`, zero game, zero test host). Only `client-join` runs as a real-program smoke probe — once per candidate sha on Jon's own PC (`openark ingame pc-smoke client-join`). Never wait for Jon's PC to be idle: run whenever measured CPU, RAM, and GPU room hold, on hidden desktop `openark-accept` with muted settings and Goldberg identity (never taking focus, mouse, keyboard, sound, or screen, and never modifying Jon's ARK install, Steam session, saves or settings), aborting only if RAM/VRAM drops below the safety floor, and leaving nothing running. `server-reload` is dropped: the release's own canary hot-swap covers it (one empty map first, swap logged, auto-rollback if wrong, then the rest). `openark ingame score` verifies only `client-join` uses real ARK programs and zero probes or `hosts.json` `ingame` roles point at a separate ARK test host.

Live swaps are logged (duration, from/to shas, players before/after, drops, worst lag spike, errors, fallback/rollback) and summarized by `openark reload swaps`, which compares hot-swap against full server restart with pre-committed pass limits. On the live OVH game host, this only observes real swaps — never test swaps or test work there.

## Rust server parity loop

- Movement is scored by `openark rust-loop port`: stock functions under the ServerMove RPCs copied into Rust and checked line by line (X/Y). Take work by subtree from it, not by first replay divergence. After comparing a port line by line, record it with `rust-loop port verify` (one file per function in `tools/movement-checks/`). Every ark-movement source and test file names its owner in a `//! Stock subtree: <Class::Function>` line; a subtree owner edits only its own files and lands small slices itself. A replay that still differs under a fully checked subtree is a data gap (structures, cooked values, collision), never a reason to patch code.
- What stock does: `openark pdb server src <Class::Function>` prints the whole function as pseudo-C in under a second, headed by earlier agents' portmap notes, the linked Rust ports and its checklist status. Use `disasm` only for exact offsets or bytes. Record any non-obvious stock finding with `portmap note <Class::Function> "<finding>"` (PC-only, not through `compute`). `rust-loop port verify --note` writes its note there too.
- Final gate, not the target: `openark stock-compare moves` replays movement for all 4 scored captures (~30 s), shows the change per capture and groups differing replies by cause. `moves --at <timestamp> <capture>` shows stock vs Rust side by side from that scan. `rust-loop score --refresh` (~2 min) stays the acceptance run.
- If `moves --at` can't explain a difference, the view is missing a field: add it to `tools/movement-scan.ts` in one commit, then keep going on the same bug. Never parse replay logs with throwaway `bun -e` scripts or scratch tests under `tests/`.
- Rust tests: `openark rust-loop check --crate ark-movement|ark-server|all`. `ark-movement` sits outside the root workspace, so `cargo test -p ark-movement` finds nothing.
- `openark rust-loop drift [path]` checks every gameplay number against the decompiled stock function its comment cites. Port the cited stock function; don't add tolerances, fallbacks or tuned numbers to make a replay pass. hygiene-check blocks new numbers that cite no stock function.

## Hard boundaries

- Live 6-map cluster stays Stock C++ `ShooterGameServer` until pure-Rust `ark-server` is fully verified across vanilla defaults and real mods/settings. Test `ark-server` strictly on isolated `--from-save` clones on separate ports.
- Rust server parity stays offline against saved evidence and native symbols (`openark pdb`). Launch the game or a rig only when Jon asks for runtime observation or final validation (never launch just to eyeball screens).
- Never modify Jon's playable Steam install, never stage unsigned `Win64/ark_payload.dll`, and never close/launch `ShooterGame.exe` unless `presence ark --exclude-path openark-accept` says `idle-open` with `may-close=true`.
- Heavy builds and cross-platform checks go through `compute` (`openark dev-check` checks Windows client + Linux server off-PC using cached pregen bindings). Reserve local PC builds for tiny `ui-preview` renders or release DLLs when requested.
- UE4 frees by-value `FString`s — always use `ue::OwnedFString`. Put raw pointer/offset work in `helpers/` or `games/evolved/`, never in feature crates.
- Zero-TDR GPU safety: abort under 512 MiB free VRAM, never pass zeroed scratch buffers, read `crash-breadcrumb.txt` before retrying a crash, and clean up test `d3d11.dll`.

## How we keep it clean

- Keep root markdown to `README.md` and `AGENTS.md` (no `STATE.md` diary logs at root). Put real research, design notes, and findings in `docs/`. Git log and `rust-loop score` hold history and scores.
- One slice per commit. Don't leave unrelated dirty edits stacked on `main`, and don't add new `tools/*.ts` scripts when an existing command covers the job.
- No PRs: `door` moves `main` (fast-forward only). Jon decides when to ship (`openark train`).
