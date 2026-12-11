# OpenARK CLI — one suite for the whole project

`openark` is the single command surface for both repos (`ark-render` ASE +
`asa-render` ASA). Canonical implementation: `tools/openark.ts` in asa-render;
ark-render ships a thin shim at the same path. Run it as `bun tools/openark.ts …`,
or put it on PATH once (`bun link` in a repo root) and call `openark …`.

## Standard flags (everywhere)

| Flag | Meaning |
|---|---|
| `--json` | Machine-readable output (internal commands; delegated tools keep their own `--json` where they have one) |
| `--dry-run` | Print the would-run command / plan, change nothing |
| `--repo=asa\|ark` | Pick which repo a dual-repo command resolves to (default: repo containing cwd, else asa) |
| `--help` / `-h` | Suite help, or pass through to the delegated tool's own usage |

Delegated commands pass all other arguments through untouched and inherit
stdout/stderr/exit code. Internal commands always print capped summaries.

## Internal commands (implemented in `tools/openark.ts`)

| Command | What it replaces |
|---|---|
| `openark pack <crate\|path>` | git status/log + pub symbol map + built artifacts in one screen (née `dev.ts ctx`) |
| `openark handoff <phase> <track>` | Current scope from the master board and worktree checkpoint |
| `openark symbols <path...>` | read/grep symbol hunts — `file:line pub kind name` lines |
| `openark files <path>` | per-file line-count probes |
| `openark artifacts <stem> [--all]` | directory-listing "where is the DLL" hunts (+ sha256, newest per kind) |
| `openark verify <crate> [--xwin] [--local]` | hand-rolled `compute` invocations — remote cargo test, summary only |
| `openark search <pattern> [path...]` | rg / grep / Select-String fragmentation (one capped dialect) |
| `openark env [--remote]` | ssh/which/compute-status probe chains (local + GPU + build-box facts) |

## Delegated commands (registry in `tools/openark.ts`, audited 2026-12-10)

Build & check: `check` (both repos' `tools/check.ts`), `manifest` (asa).
Run & prove: `grind`, `bench`, `perf`, `parity`, `prove` (prove-renderer.ts),
`play`, `pulse`, `recon`. Server & live: `vps` (the ark-render VPS tool), `server`
(asa `tools/vps-asa.ts`), `ship` (asa `tools/ship.ts` / ark VPS ship),
`rcon`, `save`, `setup-server`, `ram`, `issues`. Package: `thin`
(install-thin / install-ase-thin), `patcher`, `live`, `publish-dll`, `seed`.
Data: `assets`, `sdk`, `maps`, `panel-data`, binaries `pdb` (pdbscan),
`tool` (asatool). Meta: `setup-worktree`, `timeacct`, `users-see`, `usage`
(transcript tool/command rankings — see below).

Dual-repo commands (`check`, `grind`, `bench`, `parity`, `ship`, `thin`)
resolve by cwd repo first; `--repo=` overrides.

## Rules for new tools

1. Every new durable script registers in `REGISTRY` (name, group, blurb,
   script-or-bin) in the same commit — no unregistered top-level tools.
2. Internalize only when a command is run constantly by agents/leads and the
   wrapper saves measurable calls/tokens (the `pack`/`verify` bar); otherwise delegate.
3. New internal commands support `--json` and capped output by default.
4. Exit codes propagate: 0 ok, 1 tool failure, 2 usage/registry errors.

Retired: the old standalone dev tool (2026-12-10) — its commands live on as
`pack` / `symbols` / `files` / `artifacts` / `verify` above.

## Start or resume a track

Run `openark handoff 2 2` before briefing or resuming Phase 2 · Track 2.
Use the current board entry and the relevant source pointers in the brief.
Add `openark pack <crate>` when the worker needs a live code or artifact lookup.

Before switching sessions, save a short Markdown checkpoint with
`openark handoff 2 2 --save notes.md`. Include decisions with their owning
files, verification with commit or receipt references, dead ends worth
avoiding, and the next action. Use `--dry-run` to preview an update. A save
replaces the previous checkpoint for that track. Keep secrets and game data
out of notes.

Run the same read command in the same worktree to resume. The checkpoint is
local to that worktree and a change to the track row or HEAD is flagged on
read. Across worktrees or machines, carry the brief with links to committed
work and proof. Record durable decisions and evidence in the owning files
or checks. See [the memory fact-check](research/2026-12-10-openark-memory.md).

## What agents actually ran (ranked audit, 2026-12-10)

`openark usage [--since today|6h|24h] [--all]` re-runs this analysis from the
OpenCode + T3 transcript stores. Full-day ARK-only snapshot at build time:
9,216 tool events, 599 failures (6.5%).

- Reads are the #1 tool (~36% of all events; `mod.rs` read 24×, `pass_router.rs` 14×) → `pack` / `symbols`.
- Shell commands fail 14–18%. The cargo-test family (~347 calls across local/remote/xwin forms) failed ~50% and burned ~3.4 hours of cumulative agent-wait → `verify` (baked-in compute syntax, remote by default).
- Search ran in 4 dialects (rg 257×, Select-String 105×, grep tool 50×, file_search 54×) → `search`.
- Environment probing (`ssh` chains, `compute status` 64×, `which` probes) → `env`. Note: there is no `build-box` SSH alias on Jon's PC — those probes always DNS-failed; the real alias is `ark`.
- Exact-duplicate waste: same Voltage page built 52×, `compute status --fast` 25×, `compute --help` 10×, one line-count probe 10×.
- Presentation overhead: Voltage builds 87×, html renders 74×, previews 20×, thread-wait polls 73× (2,918s cumulative).
- Already-covered by delegations, confirmed by volume: asatool ~416 calls (`tool`), pdbscan 41 (`pdb`), git read-only probes ~380 (`pack` covers status/log).

### Thinking audit (2026-12-10, same transcripts)

~3,100 reasoning blocks, ~2.5M chars (~626k tokens, both stores), reasoning
spans summing to ~21 agent-hours (parallel; includes turn wait). Manual
classification of the longest blocks plus topic tagging:

- ~55–65% genuinely new problem-solving (tangent-space math, VT tile
  stitching, COM/backbuffer design, binary offset derivation).
- ~15–20% re-derivation/rediscovery: the ARKV layout was designed in one
  track, re-derived as "mirror structs" in the next, then de-duplicated in
  the one after; known struct layouts/offsets re-verified instead of trusting
  generated bindings; artifact locations re-hunted per wave.
- ~10% settled/administrative re-litigation: STATE/docs alignment alone is
  6.7% of reasoning chars; file-size budgeting (44 blocks) continued after
  the 1,200-line rule was killed mid-flight at 10:13pm.
- Misdirection concentrates in whole doomed assignments: one full track
  (~141 calls, ~60k reasoning tokens, zero commits) thought carefully about
  upgrading a frozen-legacy crate; plus transport/quote flailing and
  compute-queue contemplation.

The audit observed repeated discovery and re-planning. `pack` reads current
code and artifacts. `handoff` carries source and proof pointers between sessions.
