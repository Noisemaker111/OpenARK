# Renderer Agent Playbook — zero-guesswork handbook

For every agent working on the `200+ FPS` (`<= 5.0 ms` GPU) custom Rust Vulkan
3D renderer (`ark-vk-renderer` + `ark-renderer-host` + `cutover.rs`). Read
`../NORTH_STAR.md` and `../STATE.md` first; this page is the fast-tool index.
Every command below was verified against the tree — no hallucinated flags.

## The fast loop (in order)

```bash
# 1. North Star contract lint (workspace members + render-dev.ts), fail-closed
bun tools/openark.ts north-star-check            # add --json for machine output

# 2. Offline parity scorecard from captured proof files (ZERO GPU / cargo)
bun asa-render/tools/parity-gate.ts \
  --lint-file <run-dir>/parity-lint.json \
  --regions-file <run-dir>/replay-regions.json \
  --gpu-ms <n> --vram-gb <n> \
  --out <scorecard.json>

# 3. Turn failures into a file-mapped Fix Plan with parallel slots
bun asa-render/tools/visual-diff-explorer.ts \
  --run-dir "<run-dir>" \
  --out "<action-map.json>"

# 4. Build live DLLs off-PC (never local cargo while gaming; see AGENTS.md)
bun tools/openark.ts build-live-dlls --cutover   # or --real-shader; --dry-run previews

# 5. 84 ms hot-reload regional-parity watch loop (WGSL edit -> ~70-84 ms recheck)
bun asa-render/client/crates/asa-client-prof/render-dev.ts watch

# 6. Full live proof: capture, lint (ark-render-lint check --strict), receipts
bun asa-render/client/crates/asa-client-prof/prove-renderer.ts --cutover
#    --real-shader-cutover / --shadow-verify / --dry-run (plan only) also exist
```

From inside `asa-render/`, the same tools usually run as
`bun client/crates/asa-client-prof/render-dev.ts watch` and
`bun tools/parity-gate.ts ...` (paths are cwd-relative).

## Tool index

| Tool | Command | What it proves |
|---|---|---|
| North-star lint | `bun tools/openark.ts north-star-check` | `200+ FPS` contract still intact (workspace members + `render-dev.ts`). |
| Live DLL build | `bun tools/openark.ts build-live-dlls --cutover` | Builds all cutover (or `--real-shader`) DLLs+exe in one command; fail-closed on missing outputs. Never pass `--target`. |
| Watch loop | `bun asa-render/client/crates/asa-client-prof/render-dev.ts watch` | Persistent Vulkan daemon re-checks regional parity (~84 ms, zero respawn) on each shader edit. Modes: `replay\|watch\|check\|live`; flags `--gate --bench-hot --save-baseline --png --frames <N> --scene <bin> --wgsl <wgsl> --ref <png> --diff-out <png> --json-out <json> --no-diff --json`. |
| Live proof | `bun asa-render/client/crates/asa-client-prof/prove-renderer.ts --cutover` | Renderer proof run: DXIL capture + pixel gate + receipts. Modes: `--real-shader-cutover`, `--capture-d3d12`, `--native-baseline`, `--cutover`. Useful flags: `--shadow-verify --pass-ladder --pass-allowlist <spec> --out <path> --dry-run --uncapped`. `--cutover` (like real-shader/baseline clarity runs) defaults to `-FPS=60` so Jon's GPU stays quiet while per-pass `gpu_ms` is still measured; pass `--uncapped` only for speed benchmarks. |
| Frame profiler | `bun asa-render/tools/frame-profiler.ts --run-dir <run-dir> --out <profile.json>` | Zero-GPU whole-game profiler (pure JSON parsing of a preserved proof run dir; sub-0.1 ms per its header): CPU extract/cull/upload/submit, GPU Pass 1..6 (`uninstrumented` when absent), `200+ FPS` bottleneck math, top-10 triangle + VRAM offenders. Atomically writes the full profile to `--out`. |
| Parity gate | `bun asa-render/tools/parity-gate.ts --lint-file <parity-lint.json> --regions-file <replay-regions.json> --out <scorecard.json>` | The scorecard every agent reads: E001–E010 status + 8-region parity + hard budget (`gpu_ms <= 5.0`, `vram_gb <= 3.7`, `fps >= 200`). `--pair <nativePng> <vulkanPng>` runs replay directly; `--dry-run` never spawns a binary. |
| Visual-diff explorer | `bun asa-render/tools/visual-diff-explorer.ts --run-dir <proofDir> --out <action-map.json>` | Reads `parity-lint.json` + `replay-regions.json/.txt` + `parity-audit.json` and emits the prioritized Fix Plan: every diagnostic/region → owning files, fast test command, impact weight, plus disjoint `parallel_slots[]`. |
| Lint (direct) | `ark-render-lint check ... --strict --out <lint.json>` (via `parity-gate.ts --lint-file` by default) | Strict pixel/8×8 worst-tile gate, `E001`–`E010` + `W001`–`W006`. `ark-render-lint explain <code>` prints a rule's contract. |

GPU timing also comes from `asa-render/tools/frame-profiler.ts` (see Tool
index): point it at a preserved proof run dir (`--run-dir`) to attribute
CPU/GPU/engine cost per pass and against the ≤5.0 ms budget, then feed
`gpu_ms` to `parity-gate.ts` via `--gpu-ms` for the scorecard verdict.

## Subsystem ownership map (who owns what)

| Area | Owns (paths from repo root) | Diagnostics |
|---|---|---|
| Nanite geometry | `asa-render/crates/ark-ue-bridge/src/live_mesh/nanite.rs`, `asa-render/crates/ark-renderer-host/src/live/cache_mesh.rs` | `E001`, `W001` |
| Materials & textures | `asa-render/crates/ark-renderer-host/src/live/cache_tex.rs`, `asa-render/crates/ark-material-bridge/src/lib.rs` | `E002`, `E003`, `W002`, `W003` |
| Landscape & clutter | `asa-render/crates/ark-ue-bridge/src/live_mesh/landscape.rs`, `asa-render/crates/ark-renderer-host/src/live/mod.rs`, `asa-render/crates/ark-renderer-host/src/live/cull_ism.rs` | `E004`, `E005`, `W004` |
| Lighting, shaders, pixels | `asa-render/crates/ark-vk-renderer/src/live.wgsl`, `asa-render/crates/ark-vk-renderer/src/live/volumetric_clouds.wgsl`, `asa-render/crates/ark-vk-renderer/src/live/clouds.rs` | `E006`, `E008`, `E010`, `W005`, `W006` |
| Slate cutover | `asa-render/client/crates/asa-client-prof/src/cutover.rs` | `E007` |
| Evidence/lint rules | `asa-render/crates/ark-render-lint/src/rules.rs`, `asa-render/crates/ark-render-lint/src/audit.rs` | `E009` |

Regions map the same way: `rocks_L`/`obelisk` → Nanite files,
`trees_R`/`beach_shadow` → Landscape/Clutter, `water`/`sky_clouds` → Vulkan
lighting/cloud files, `hands_1p` → Slate cutover + Vulkan, `all` → aggregate.
`visual-diff-explorer.ts` encodes the full map in `DIAGNOSTIC_OWNERSHIP` /
`REGION_NAME_OWNERSHIP` / `DIAGNOSIS_OWNERSHIP` — single source of truth, in code.

## Splitting parallel work (Stage N.1 / N.2 / N.3)

1. Run `visual-diff-explorer.ts` on the latest proof dir; dispatch one agent
   per `parallel_slots[]` entry — slots are disjoint by owned file, so agents
   in `N.1`/`N.2`/`N.3` cannot merge-conflict.
2. Briefs must label the slot explicitly (`Stage N` -> `N.1`, `N.2`, …), name
   owned files, forbid everything else, and cap scope (3–10 min, exact spec).
3. Every agent proves offline first (`bun test <tool>.test.ts`,
   `cargo test -p <crate> --lib` off-PC, `parity-gate.ts` on captured files),
   only then a live `prove-renderer.ts` run. Never a second live GPU attempt
   without reading the crash breadcrumb and fixing offline.
4. On merge: check off `STATE.md`, delete the handoff doc, prune the worktree,
   dispatch the next ready stage. Commit directly to `main` (this repo is
   public; no PR ceremony).

## Safety floor (non-negotiable)

- Never run local `cargo`/`rustc` while a game is running on Jon's PC — route
  builds/tests off-PC (`compute --cloud` / `dev-box` / fleet node).
- Never execute a game shader with dummy/zeroed buffers on real hardware:
  `robustBufferAccess` + `robustImageAccess` on, VRAM headroom guarded, fail
  closed **before** `vkQueueSubmit` unless 100% of bindings are real imports.
- Prove shader/pass changes on captured real UE5 data + CPU Lavapipe first;
  cap live visual-clarity runs at `-FPS=60`.
- Never disable Clouds/Lumen/VSM/Nanite to fake FPS — zero visual downgrades.
