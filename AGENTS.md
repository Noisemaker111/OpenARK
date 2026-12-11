# Working in OpenARK

Read the [roadmap](STATE.md) before acting. Use its phase and track in briefs and proof. Start or resume a track with `bun tools/openark.ts handoff <phase> <track>` from this root. Use the [root CLI](docs/CLI.md) for shared workflows.

Match native visuals with the real-shader Vulkan path before optimizing. Keep the legacy renderer frozen until its removal track. Use the shared E010 gate for cutovers, preserve native Slate, and keep the optional streaming install separate from Steam. Keep engine adapters thin and share renderer contracts, streaming, patcher code and proofs across editions. Colocate by responsibility and keep file length out of design decisions.

The [ASA instructions](asa-render/AGENTS.md) and [ASE instructions](ark-render/AGENTS.md) cover engine-specific work. Use the existing isolated game and server proof paths. Keep game binaries, assets, dumps and saves out of Git.
