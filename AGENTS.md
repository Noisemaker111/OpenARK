# Working in OpenARK

Read the [roadmap](STATE.md) before acting. Use its phase and track in briefs and proof. Start or resume a track with `bun tools/openark.ts handoff <phase> <track>` from this root. Use the [root CLI](docs/CLI.md) for shared workflows.

**Ephemeral Handoff Docs (All OpenARK Handoffs):** For any subagent brief, child-to-lead report, or thread handoff with non-trivial context, write a temporary markdown file under `.git/openark/handoffs/<slug>.md` (or `%TEMP%/opencode/openark-handoffs/<slug>.md`, never tracked in Git), pass only the absolute file path and a 1-sentence goal in the prompt, and **delete the handoff file** once consumed/merged. Subagents own the full implement → build → prove → fix loop for their track; the Lead only merges, checks off `STATE.md`, and dispatches the next track.

Match native visuals with the real-shader Vulkan path before optimizing. Keep the legacy renderer frozen until its removal track. Use the shared E010 gate for cutovers, preserve native Slate, and keep the optional streaming install separate from Steam. Keep engine adapters thin and share renderer contracts, streaming, patcher code and proofs across editions. Colocate by responsibility and keep file length out of design decisions.

**Zero-TDR GPU Safety (Non-Negotiable):** Never execute a game shader with dummy, placeholder, or zeroed scratch buffers on a real hardware GPU. Hardware Vulkan execution must enable `robustBufferAccess` + `robustImageAccess` and fail closed BEFORE `vkQueueSubmit` unless 100% of the shader's bindings are backed by real imported GPU resources; always prove shader execution on CPU Vulkan (`Lavapipe`) off-PC first.

The [ASA instructions](asa-render/AGENTS.md) and [ASE instructions](ark-render/AGENTS.md) cover engine-specific work. Use the existing isolated game and server proof paths. Keep game binaries, assets, dumps and saves out of Git.

This repository is public. Commit directly to `main` (no PR ceremony) with fast CI running on every push. Players only ever get OpenARK through a release, and only [docs/RELEASES.md](docs/RELEASES.md) says how one is cut. Live passwords and keys stay in `~/.openark/secrets/` or Actions secrets, never in code, tests or docs.
