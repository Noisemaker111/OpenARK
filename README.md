# OpenARK

An alternative Rust Vulkan renderer, reversible performance fixes, optional separate-folder streaming, and dedicated server tooling for ARK: Survival Evolved and ARK: Survival Ascended.

Both editions share one [roadmap](STATE.md) and [CLI](docs/CLI.md). The [ASE adapter](ark-render/README.md) and [ASA and shared renderer](asa-render/README.md) retain their Cargo workspaces inside this repository. Open this directory as the T3 project root.

```sh
bun tools/openark.ts commands
bun tools/openark.ts handoff 2 2
bun tools/openark.ts verify ark-render-lint --dry-run
bun tools/openark.ts check
```

The next renderer milestone is the first live ASA pass-by-pass Vulkan proof, tracked in the roadmap.

The root check covers the CLI and worktree setup. Use `openark check --engine=asa` or `openark check --engine=ase` for an engine's checks.
