# OpenARK

An alternative Rust Vulkan renderer, reversible performance fixes, optional separate-folder streaming, and dedicated server tooling for ARK: Survival Evolved and ARK: Survival Ascended.

Both editions share one [roadmap](STATE.md) and [CLI](asa-render/docs/OPENARK_CLI.md). The [ASE adapter](ark-render/README.md) and [ASA and shared renderer](asa-render/README.md) retain their Cargo workspaces inside this repository. Open this directory as the T3 project root.

```sh
bun tools/openark.ts --help
bun tools/openark.ts handoff 2 2
bun tools/openark.ts verify ark-render-lint --dry-run
bun tools/check.ts
```

The next renderer milestone is the first live ASA pass-by-pass Vulkan proof, tracked in the roadmap.

The root check covers the CLI and worktree setup. The engine check commands remain available as `openark check --repo=asa` and `openark check --repo=ark`.
