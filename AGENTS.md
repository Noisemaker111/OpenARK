# Working in OpenARK

Read [README.md](README.md) and [STATE.md](STATE.md) before acting — **NEVER violate the `200+ FPS` (`<= 5.0 ms` GPU, `<= 3.7 GiB` VRAM) physics floor.** Any path running UE5's 250–400 RDG passes (`ark-vk-pipeline`, `ark-dxil-vk`) is offline research/reference ONLY. Build and perfect our custom 6-pass Rust Vulkan 3D renderer (`ark-vk-renderer` + `ark-renderer-host` + `ark-ue-bridge` + `ark-material-bridge` + `ark-swapchain-interop` + `cutover.rs`), verified via `render-dev.ts once` (`~2 s` offline snapshot loop) and `ark-render-lint` (`E001–E010`).

**Code Is Context — 3-File Docs & Cohesive Domain Modules (Enforced by `bun tools/openark.ts hygiene-check`):**
- Keep **only 3 markdown files** in the entire repo: `README.md`, `AGENTS.md`, and `STATE.md`. Never create a `docs/` folder, `NORTH_STAR.md`, or nested `AGENTS.md`/`README.md`/`STATE.md` files — put durable technical truth directly in typed code, comments next to the code, or tests.
- Organize code by clear domain responsibility (`nanite/`, `landscape/`, `cache_tex/`, etc.) so everything is easy to search and change in one place — never pile unrelated subsystems into 4k–9k monolith files (`<= 1,000` lines per module in clean domain dirs, enforced by `openark hygiene-check`).
- Match native visuals with our custom Vulkan 3D renderer before optimizing, preserve unmodified native Slate HUD/menus/mods (`DirectBackbufferBeforeSlate`), keep optional `<0.65 GiB` Tiny Streaming separate from Steam, and share renderer/patcher/streaming contracts across ASA (`asa-render/`) and ASE (`ark-render/`).

**Parallel `Stage N.1 / N.2 / N.3` Execution & Ephemeral Handoffs:**
- For non-trivial subagent briefs, write an ephemeral handoff doc under `%TEMP%/opencode/openark-handoffs/<slug>.md` (never tracked in Git) with explicit `OWNED FILES` / `DO NOT EDIT` boundaries, pass only the path + 1-sentence goal, and delete it on merge.
- Flagship Lead (`Neon`) owns architecture, root-cause diagnosis (`what's wrong -> exact fix spec`), and visual review; `$0` `ember-router/muse-ember-1.1` (high) executes focused disjoint-file tracks (`3–10 min`, up to 4 parallel worktrees). On each merge, prune the worktree (`bun tools/openark.ts prune-worktrees --branch <branch> --apply`) and update `STATE.md`.

**Zero-TDR GPU Safety, Zero Local Builds While Gaming & Fast Cargo Discipline (Non-Negotiable):**
- Never run local `cargo`, `rustc`, `rust-lld`, or live `ArkAscended.exe` while any game is running on Jon's PC (verify via `Get-Process` + `nvidia-smi`, not only `compute status`). Route builds & tests off-PC via `compute --cloud -- <cmd>`.
- Hardware Vulkan execution must enable `robustBufferAccess` + `robustImageAccess`, guard DXGI VRAM headroom (`<512 MiB` free -> fail closed), and never execute shaders with dummy/zeroed scratch buffers. Cap live visual-clarity runs at `-FPS=60`, never retry a live crash twice without reading `crash-breadcrumb.txt` and fixing offline first, and always clean up test `VERSION.dll` / `d3d11.dll` on exit.
- Cargo: workspace `[lints.rust] warnings = "deny"` (never toggle `RUSTFLAGS="-D warnings"`), default to `cargo test --lib` and `--profile fast`, reserve `--release` for live DLLs/shipping.

**Engine Truth, Releases & Zero-Pothole Habits:**
- **ASA (`asa-render/`):** Server `AppID 2430930` / ARK `98.28`, Client ARK `98.15` (UE `5.8.3`, no PDBs — query RVAs/CVars/classes via `asa-render/target/release/asatool.exe`; use generated `asa-sdk` / `asa-client-sdk`). Proxy hook: `VERSION.dll`. Build all 5 live cutover binaries with `bun tools/openark.ts build-live-dlls --cutover` (never `--target`). Run `prove-renderer.ts` in foreground with generous timeout (`360000`–`600000` ms). Offline snapshot loop: `bun asa-render/client/crates/asa-client-prof/render-dev.ts once` (`C:\Users\Jk101\.cache\openark\island-snapshot.arkvksp2`).
- **ASE (`ark-render/`):** UE `4.5`, proxy hook `d3d11.dll` (never touch Jon's playable Steam install without Go). Use isolated saves (`AltSaveDirectoryName=AsaBench` / `ArkGrind`).
- **Public Repo & Releases:** Commit directly to `main` (fast CI on push). Keep game binaries, assets, dumps, saves, and secrets (`~/.openark/secrets/`) out of Git. Cut public releases only on Jon's Go via `bun tools/openark.ts release --bump minor` (`.github/workflows/release.yml` publishes `OpenARK.exe` + `OpenARK.exe.sha256`).
