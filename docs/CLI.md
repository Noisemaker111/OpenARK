# OpenARK CLI

Run `bun tools/openark.ts` from the OpenARK root, or `bun link` there to use
`openark` directly. `openark commands` lists commands from the live registry,
and `openark commands --json` includes their targets. The two Cargo workspaces
remain responsible for their engine-specific operations.

| I want to | Command |
|---|---|
| Resume Phase 2 · Track 2 | `openark handoff 2 2` |
| Bootstrap a fresh worktree (both engines' `node_modules`, ASA SDK index, `pdbscan`) | `openark setup-worktree` |
| Locate an engine crate, its public symbols and artifacts | `openark pack dxbc --engine=ase` |
| Run the shared offline check | `openark check` from the root |
| Run an edition's checks | `openark check --engine=asa` or `openark check --engine=ase` |
| Preview a crate test before sending it to compute | `openark verify ark-render-lint --dry-run --json` |
| Run a guarded ASA capture | `openark prove --capture-d3d12 --rt-readback` |
| Check a saved parity audit with E010 | `openark parity audit.json --native-png native.png --vulkan-png vulkan.png --json` |
| Preview a shipping invocation without running it | `openark ship --engine=ase --dry-run` |
| See repeated agent tool use | `openark usage --since 6h` |
| See where agent wall time went | `openark timeacct --since 24h` |

## Flags and targets

- `--help` and `-h` describe a command without starting it. `openark help <command>` is equivalent.
- `--engine=asa|ase` selects an engine. With no selection, a delegated command uses the current engine directory when possible, then its first available implementation. An explicit unsupported selection fails. `--repo=asa|ark` remains a compatibility alias.
- `--dry-run` previews the working directory and argument array for a delegated command without starting its process. For `verify` and `handoff`, it previews the test or checkpoint operation.
- `--json` is supported by shared reports and dry-run plans. For a delegated run, JSON output depends on the engine tool.
- `--since today|<N>h|<ISO>` is the one time-window dialect for transcript reports (`usage`, `timeacct`). A bad value fails with exit 2.
- Use `--` to pass remaining arguments directly to an engine tool. It bypasses OpenARK's flag interpretation for those arguments. Use the engine tool's runbook for its flags and any native previews.

Delegated commands run in the selected engine directory. Use absolute paths
for input files unless the runbook specifies otherwise. The shared
`parity` command reads paths from your current directory and calls a built
`ark-render-lint` with strict checking from either engine directory.

## Start or resume a track

Run `openark handoff 2 2` before briefing or resuming Phase 2 · Track 2. Use
the board entry and owning source pointers in the brief. Add
`openark pack <crate>` for current code or artifact facts.

Save a short Markdown checkpoint with `openark handoff 2 2 --save notes.md`.
Include decisions with their owning files, evidence with commit or receipt
references, dead ends worth avoiding, and the next action. A save replaces
the previous checkpoint for that track. Keep secrets and game data out of notes.

The checkpoint belongs to the worktree. The command flags a changed track
row or HEAD. When switching machines or worktrees, carry the brief with
links to committed work and proof.

Keep common workflows here and engine-specific flags in their owning runbooks.
New public commands should be discoverable in the registry. The
[usage audit](research/2026-12-10-openark-usage.md) records what led to the suite.

## Fast Cargo habits

- Add `--lib` to crate test/check runs: it skips building the `cdylib` and bins
  a second time (e.g. `cargo test --manifest-path asa-render/crates/ark-dxil-vk/Cargo.toml --lib`).
- Use `--profile fast` for local dev DLLs (`opt-level = 2`, no LTO, 16 codegen
  units, incremental) instead of the release profile; it is defined in
  `ark-dxil-vk` and `ark-render`.
- Never toggle `RUSTFLAGS="-D warnings"` between runs: it changes every
  dependency's fingerprint and forces a full rebuild (measured 69x). Workspaces
  that are warning-clean carry `warnings = "deny"` in `[lints.rust]` instead.
- `ark-swapchain-interop`'s `ash` dependency sits behind the default `vulkan`
  feature. D3D12-only consumers opt out with `default-features = false` and
  skip compiling `ash` (~17s cold) entirely; Vulkan consumers keep the default
  and see no API change.
