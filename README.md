# OpenARK

One small Win32 app (`OpenARK.exe`, `432×312` px) covering **ARK: Survival Ascended (ASA)** and **ARK: Survival Evolved (ASE)**, built around our custom 6-pass Rust Vulkan 3D renderer (`ark-vk-renderer` + `ark-renderer-host` + `cutover.rs`): `200+ FPS` target (`<= 5.0 ms` GPU, `<= 3.7 GiB` VRAM; measured `3.20 ms` / `108–129 FPS` on RTX 3070) with unmodified native Slate HUD on top, optional `<0.65 GiB` separate-folder streaming (never touches a Steam install), and low-RAM bare-metal dedicated servers. The contract is [NORTH_STAR.md](NORTH_STAR.md) — any path replaying UE5's 250–400 RDG passes is disqualified by its 16–20 ms floor.

Both editions share one [roadmap](STATE.md), [architecture map](docs/ARCHITECTURE.md), and [CLI](docs/CLI.md). The [ASE adapter](ark-render/README.md) and [ASA renderer workspace](asa-render/README.md) retain their Cargo workspaces inside this repository. Open this directory as the T3 project root.

```sh
bun tools/openark.ts commands
bun tools/openark.ts handoff 2 2
bun tools/openark.ts verify ark-render-lint --dry-run
bun tools/openark.ts hygiene-check
bun tools/openark.ts check
```

`hygiene-check` fails closed on doc drift (banned stale phrases in the living AGENTS/README docs) and on any `.rs`/`.ts` file over `1,000` lines inside enforced module directories and tool files. The root check covers the CLI and worktree setup. Use `openark check --engine=asa` or `openark check --engine=ase` for an engine's checks.
