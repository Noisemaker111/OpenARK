# OpenARK

See [README.md](README.md) for what OpenARK covers and its full capability map.

Jon sets the product direction (non-technical partner). Agents own implementation, verification, keeping `rust-loop plan` truthful, and pushing verified trunk commits so new chats never start behind. Pause only for money, real-data loss, live-cluster swaps, shipping to players (`openark train`), or genuine product trade-offs.

## Commands

- `bun tools/openark.ts commands` — list all CLI commands and usage.
- `bun tools/openark.ts rust-loop plan` — live Rust server score and next offline batch (replaces any status doc).
- `bun tools/openark.ts hygiene-check` — root docs (`README.md`, `AGENTS.md`, `docs/`), drift, rails, FString and raw-offset gate.
- `bun run check` — full test gate (CI runs the same file on Linux). On this PC it always runs through compute: the Linux part on a Linux box, the PC part (payload, installer, PDB lints) queued for a PC slot. `openark ready` and `openark land` do the same.
- Never manage the PC's load yourself: no waits, polling, raised timeouts, reruns or "is anyone else running" checks around `ready`/`land`/`check`. Compute queues and places the gate's work; a gate that fails is a real failure to read, not load to retry.

## Trying a change in the game: hot reload

Jon plays on his own Tiny ARK and his own cluster; in-game changes reach them by hot reload. Never boot a second ARK or restart his game or a map for a change hot reload can carry.

- Landing is the end-of-work event that puts a change into Jon's game: after the push, `openark land` starts `openark reload`, which builds the landed code, hot-swaps it into Jon's Tiny and the maps once, shows him what changed, and records live / deferred / used per commit (`openark reload status <sha>`). Jon's game being closed never blocks a land: the build is staged for his next launch (`deferred`).

- Client payload (`ark-render/crates/ark-render`, `helpers/`, Tiny and full-install mods): `bun tools/openark.ts dev` builds on this PC, signs, and swaps the payload into Jon's running Tiny between frames (~2 min). `--full` also stages Jon's Steam install, only when he asks.
- C++ server mods (`arkfix`, `livemods`): `openark dev --server <map>` builds them, gates them on a staging copy of that map's save, then hot-swaps them on the running map with players on. Run `openark server players` first: if anyone besides Jon is on that map, stop and ask Jon.
- Both at once: `openark dev --server <map>`. Its table says `live`, `pending`, `restart-needed` or `failed` per target.
- Hot reload cannot carry the `d3d11.dll` loader, the `OpenARK.exe` installer or startup-only hooks (`openark dev` says `restart-needed`). Only those take a fresh process: ask Jon to restart his game, or the accept rig (`accept run`, a second ARK beside his) proves them. `openark land` runs the rig only for those files, and `app-release` runs it once before shipping to players, because players cold boot.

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
