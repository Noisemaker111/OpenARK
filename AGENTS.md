# OpenARK

See [README.md](README.md) for what OpenARK covers and its full capability map.

Jon sets the product direction (non-technical partner). Agents own implementation, verification, keeping `rust-loop plan` truthful, and pushing verified trunk commits so new chats never start behind. Pause only for money, real-data loss, live-cluster swaps, shipping to players (`openark train`), or genuine product trade-offs.

## Commands

- `bun tools/openark.ts commands` — list all CLI commands and usage.
- `bun tools/openark.ts rust-loop plan` — live Rust server score and next offline batch (replaces any status doc).
- `bun tools/openark.ts hygiene-check` — root docs (`README.md`, `AGENTS.md`, `docs/`), drift, rails, FString and raw-offset gate.
- `bun run check` — full test gate (CI runs the same file on Linux).

## Trying a change in the game

Jon plays on his own Tiny ARK and his own cluster. Never reload into his game or The Island while you work, never reload an uncommitted build, and never boot a second ARK or restart his game or a map to test.

- While you work, verify offline: unit tests (`cargo test --lib --profile fast`; `openark verify livemods` builds and tests the Linux server mods) and server behaviour with `openark sim run <scenario> --testmap <name>` on an isolated testmap running this checkout's server mods (setup in `tools/sim/scenarios/tame-phone.ts`).
- After you land on `main`, the change reaches Jon's game once: land queues the in-game reload. Until that pipeline exists, report "ready for in-game reload"; only if you are the only worker landing at that moment, do one final `bun tools/openark.ts dev` (client payload) or `openark dev --server <map>` (`arkfix`/`livemods`). A reload goes live with any number of players on and must be seamless for all of them (no disconnect, no noticeable freeze); a path that isn't is a bug to fix, never a reason to hold the reload.
- One agent at a time per game: `openark dev` refuses to replace another checkout's dev build staged in the last 30 min and names whose it is. Land both on `main` and stage that, wait, or pass `--take` and say in your report that you replaced it.
- Hot reload cannot carry the `d3d11.dll` loader, the `OpenARK.exe` installer or startup-only hooks (`openark dev` says `restart-needed`). Those need a fresh process: ask Jon to restart his game, or the accept rig (`accept run`, a second ARK beside his) proves them. `openark land` runs the rig only for those files, and `app-release` runs it once before shipping to players, because players cold boot.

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
- Build locally on this PC (Linux compute boxes lack `ShooterGame.pdb`). Use `cargo test --lib` and `--profile fast`; reserve `--release` for live DLLs/shipping.
- UE4 frees by-value `FString`s — always use `ue::OwnedFString`. Put raw pointer/offset work in `helpers/` or `games/evolved/`, never in feature crates.
- Zero-TDR GPU safety: abort under 512 MiB free VRAM, never pass zeroed scratch buffers, read `crash-breadcrumb.txt` before retrying a crash, and clean up test `d3d11.dll`.

## How we keep it clean

- Keep root markdown to `README.md` and `AGENTS.md` (no `STATE.md` diary logs at root). Put real research, design notes, and findings in `docs/`. Git log and `rust-loop score` hold history and scores.
- One slice per commit. Don't leave unrelated dirty edits stacked on `main`, and don't add new `tools/*.ts` scripts when an existing command covers the job.
- No PRs: `openark land --queue <sha>` moves `main` (fast-forward only). Jon decides when to ship (`openark train`).
