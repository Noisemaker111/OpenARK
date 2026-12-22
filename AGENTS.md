# OpenARK

Everything here makes Jon's ARK better for the people playing on it: mods that replace the Workshop ones, a faster client, a panel, and a server being rebuilt in Rust until it behaves exactly like stock. When it works, an update lands while people play and nobody notices. [README.md](README.md) maps what it covers.

Jon's calls here are money, losing real data, swapping the live cluster, shipping to players (`openark train`) and real product trade-offs.

## Commands

- `bun tools/openark.ts live --brief`: what's actually running (maps, panel, clients, mods and their Workshop replacements, builds, settings, features, drift) against `cluster/wanted.json`. Trust it over any ledger or handoff.
- `bun tools/openark.ts lookup <Class|Class::Method|field|symbol> [--match <re>] [--src]`: start engine research here. In under 350 ms it gives client and server offsets, vtable slots, `linux.rs` addresses, decompile signatures (`--src` for pseudo-C) and our existing bindings.
- `bun tools/openark.ts dev-check`: the first check after an edit. It sees what changed and checks the game API (PDB), hygiene, the Windows client (off-PC through `compute`), the Linux server (`live.rs`/`arkfix` and tests) and TypeScript in parallel, so every platform's errors show at once instead of at `door`.
- `bun tools/openark.ts sweep [plan|sim|status|rollback]`: one 30 s in-place update from tested artifacts across all maps, settings and connected clients, with no restarts or handovers on populated maps. `sweep sim` shows what a player would feel in under 100 ms. `--audience all` needs `--approved-by-jon`.
- `bun tools/openark.ts commands` lists everything; `rust-loop plan` shows the Rust server score and next offline batch; `hygiene-check` checks root docs, drift, rails, FString and raw offsets; `loop-budget` fails if `lookup`, `mod ui`, `mod check --api` or platform coverage get slower or thinner.
- `door` lands your commit: it rebases on `origin/main`, checks what you changed on a Linux runner (cargo check and unit tests of affected crates, tsc, bun tests, a patch-to-pass scan of port code) and fast-forwards `main`. Exit 1 is your code; 3 or 4 is a door problem. `--no-land` only checks. Integration and dependents' tests, clippy, Windows-only crate cross-checks and the full check run afterwards; `door status` checks their state without blocking, so no sleeping or ssh-ing the runner. Door slots stay warmed, so `openark client-compile provision` isn't part of feature work (`--pdb-only` only when a runner really lacks the pinned PDB).
- `bun tools/check.ts` (`bun run check`) is the full suite; door runs it after landing and files an issue if it fails.

## Building a mod: offline first

A mod is built and seen offline, so Jon's game and The Island stay undisturbed until it's ready. After an edit, `bun tools/openark.ts mod check [filter]` checks it against the real game API with its tests, or `dev-check` covers every touched platform (~10–15 s warm). `bun tools/openark.ts mod ui [scene]` renders the UI to PNG over a real in-game HUD backdrop with ARK's cooked textures (~0.3 s cached, ~0.2 s `--fast`, 2–4 s after an edit; `--backdrop none` for a flat gradient). To see a menu, wheel or popup, render it with `mod ui` instead of launching ARK or the rig. Scripted server behaviour runs on an isolated test server (`openark sim run <scenario> --testmap <map>`).

- Client UI (menu, popup, wheel, HUD): a pure `draw(&Model, &mut DrawList)` in `ark-render/crates/ark-ui` with a `Scene` in its `preview/scenes.rs`; the payload only reads the game into the model and calls it.
- Server logic (summon, shrink, placement): the pure half of a `livemods` feature (`<feature>/mod.rs`) with tests, game calls in its `live.rs`.
- Cooked data (engram, item, data-only structure subclass): `ark-render/tools/mod/uasset.ts`, checked by `bun test ark-render/tools/mod`.
- Once `door` lands it, the one end-of-work reload carries it into Jon's game, so workers leave `openark dev` alone mid-work.

## Trying a change in the game: hot reload

Jon plays on his own Tiny ARK and cluster, and a change can go straight into the running game, so there's no need to boot a second ARK or restart his.

- Client (`ark-render/crates/ark-render`, `helpers/`, Tiny and full-install mods): `bun tools/openark.ts dev` builds, signs and swaps the payload into Jon's running Tiny between frames (~2 min). `--full` also stages his Steam install, when he asks.
- C++ server mods (`arkfix`, `livemods`): `openark dev --server <map>` builds, tries them on a staging copy of that map's save, then hot-swaps with players on. Run `openark server players` first; hot-swaps land seamlessly while people play, and ask Jon before any restart while others are on that map.
- `openark dev --server <map>` does both and reports `live`, `pending`, `restart-needed` or `failed` per target.
- The `d3d11.dll` loader, the `OpenARK.exe` installer and startup-only hooks need a fresh process (`restart-needed`), so ask Jon to restart his game.

## Releasing to players

A release proves itself in the game instead of waiting for Jon to try it. `openark train` and `app-release` refuse a commit until `openark ingame verify` passes: every player-facing file is covered by a probe in `tools/ingame/probes.json` with an assertion and a capture. `openark ingame plan` lists what's needed, `run` proves it, `show` prints the captures, and a new feature adds a probe whose `covers` names its files.

There's no separate ARK test machine. Probes are code, simulation or recorded server replay (`openark ingame code <id>`), except `client-join`, the one real-program smoke: once per candidate on Jon's PC (`openark ingame pc-smoke client-join`), whenever measured CPU, RAM and GPU room hold, idle or not. It runs on the hidden desktop `openark-accept`, muted, with a Goldberg identity, never taking focus, input, sound or screen and never touching Jon's install, Steam session, saves or settings; it stops if RAM or VRAM drops under the floor and leaves nothing running. The release's own canary hot-swap covers server reload (one empty map first, logged, rolled back if wrong, then the rest). `openark ingame score` checks that only `client-join` uses real ARK.

Every live swap is logged (duration, versions, players before and after, drops, worst lag spike, errors, rollback) and `openark reload swaps` compares it with a full restart against limits set beforehand. The live game host only observes real swaps; test swaps happen elsewhere.

## Rust server parity

The Rust server is done when it does what stock does, so take work from stock's own code.

- Movement is scored by `openark rust-loop port`: the stock functions under the ServerMove RPCs, copied into Rust and checked line by line (X/Y). Take work by subtree from it rather than from the first replay difference, and record a checked function with `rust-loop port verify` (one file each in `tools/movement-checks/`). Each ark-movement source and test file names its owner in `//! Stock subtree: <Class::Function>`; a subtree owner edits its own files and lands small slices. A replay that still differs under a fully checked subtree means missing data (structures, cooked values, collision), not code to patch.
- `openark pdb server src <Class::Function>` prints a stock function as pseudo-C with earlier agents' notes, linked ports and checklist status, in under a second. `disasm` is for exact offsets and bytes. Save a non-obvious finding with `portmap note <Class::Function> "<finding>"` (runs on the PC, not `compute`); `rust-loop port verify --note` writes there too.
- `openark stock-compare moves` is the final gate: it replays all 4 scored captures (~30 s) and groups differences by cause; `moves --at <timestamp> <capture>` shows stock and Rust side by side. If it can't explain a difference, add the missing field to `tools/movement-scan.ts` rather than parsing replay logs by hand. `rust-loop score --refresh` (~2 min) is the acceptance run.
- `openark rust-loop check --crate ark-movement|ark-server|all` runs Rust tests. `ark-movement` is outside the root workspace, so `cargo test -p ark-movement` finds nothing.
- `openark rust-loop drift [path]` checks each gameplay number against the stock function its comment cites. Port that function instead of adding tolerances, fallbacks or tuned numbers; hygiene-check blocks a number that cites nothing.

## Boundaries

- The live 6-map cluster stays on stock C++ `ShooterGameServer` until `ark-server` is verified across vanilla defaults and real mods and settings. Run `ark-server` only on `--from-save` clones on separate ports.
- Parity work is offline, from saved evidence and `openark pdb`. Launch the game or a rig only when Jon asks to watch or for final validation.
- Jon's Steam install is his: no unsigned `Win64/ark_payload.dll`, no edits to what he plays, and agent checks run on the isolated hidden desktop `openark-accept` instead of closing or launching Jon's `ShooterGame.exe`.
- Heavy builds and cross-platform checks go through `compute` (`dev-check` covers Windows client and Linux server off-PC with cached bindings). Build on this PC only for small `ui-preview` renders, or release DLLs when asked.
- UE4 frees by-value `FString`s, so use `ue::OwnedFString`. Raw pointer and offset work lives in `helpers/` or `games/evolved/`, not feature crates.
- On the GPU, stop under 512 MiB free VRAM, never pass zeroed scratch buffers, read `crash-breadcrumb.txt` before retrying a crash, and remove test `d3d11.dll`s.

## Keeping the repo readable

Root markdown is `README.md` and `AGENTS.md`; research and design notes go in `docs/`, and git log with `rust-loop score` holds history and scores. One slice per commit, nothing unrelated left dirty on `main`, and use an existing command before adding a `tools/*.ts`. `door` moves `main` directly, so no PRs.
