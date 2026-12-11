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
| `openark symbols <path...>` | read/grep symbol hunts — `file:line pub kind name` lines |
| `openark files <path>` | per-file line-count probes |
| `openark artifacts <stem> [--all]` | directory-listing "where is the DLL" hunts (+ sha256, newest per kind) |
| `openark verify <crate> [--xwin] [--local]` | hand-rolled `compute` invocations — remote cargo test, summary only |

## Delegated commands (registry in `tools/openark.ts`, audited 2026-12-10)

Build & check: `check` (both repos' `tools/check.ts`), `manifest` (asa).
Run & prove: `grind`, `bench`, `perf`, `parity`, `prove` (prove-renderer.ts),
`play`, `pulse`, `recon`. Server & live: `vps` (the ark-render VPS tool), `server`
(asa `tools/vps-asa.ts`), `ship` (asa `tools/ship.ts` / ark VPS ship),
`rcon`, `save`, `setup-server`, `ram`, `issues`. Package: `thin`
(install-thin / install-ase-thin), `patcher`, `live`, `publish-dll`, `seed`.
Data: `assets`, `sdk`, `maps`, `panel-data`, binaries `pdb` (pdbscan),
`tool` (asatool). Meta: `setup-worktree`, `timeacct`, `users-see`.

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
