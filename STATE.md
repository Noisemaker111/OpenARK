# OpenARK State — ASE-Only

Updated: 2026-12-12
Scope: **ARK: Survival Evolved (ASE, UE 4.5) only.** The Ascended tree (`asa-render/`, `client/`, `games/ascended/`, `proof/`, `helpers/{ark-simd,iostore}`) was completely removed from the repo (`387a5e6` + Wave 1/2); nothing under those paths is live code anymore.

## Shipped / Kept Components

- [x] **`OpenARK.exe` (`installer/`):** standalone Win32 patcher (`ark-patcher`) — reversible install of the ASE `d3d11.dll` proxy loader + signed `ark_payload.dll` bundle and optional Tiny Streaming layout into a separate folder; never modifies a Steam install.
- [x] **ASE client payload (`ark-render/crates/ark-render`, loaded by `ark-render/crates/ark-loader`):** perf hooks (`cpufix`, `mallocfix`, `tickfix`, `loadfix`, `focusfix`, `hitreg`, `dino_collision`), menu/browser/join fixes (`browserfix`, `join_overlay`, `quietwindow`), custom HUD/map/pings (`hud/`, `map/`, `pings.rs`, `hud_toast.rs`), streaming config (`stream_config.rs`), opt registry (`opt_registry.rs`), and mod loading/sync (`livemods.rs`, `modsync.rs`, `mod_disable.rs`).
- [x] **Server-side crates (`ark-render/crates/`):** `arkfix` (automatic server fixes), `arkhook` (hooks into `ShooterGameServer`), `offpc` (off-PC/offline tooling), `ark-net-fast` (fast UDP), `livemods` + `modharness` (live Workshop mods + test harness), `arkrcon`, `arkswarm`, and the private `panel`.
- [x] **ASE Tiny Streaming (`<0.65 GiB`, separate folder):** `ark-stream` (Zstd content-addressed chunk server, bounded local cache, UE4 virtual file adapter) + `ark-texwire` (`Texture2D` extraction, BCn transcode, wire codec).
- [x] **`games/evolved/`:** `arkpdb` (`ShooterGame.pdb`/`ShooterGameServer.pdb` queries, compact `ark_symbols.bin`, Linux map index) and `ark-server-abi` (verified Linux server offsets/ABI). Root workspace members: `games/evolved/*` + `helpers/{ark-contracts,ark-metrics,game-toolkit}`.
- [x] **Root tooling (`tools/`):** one Bun CLI (`openark.ts`): `commands`, `hygiene-check` (3-file docs + `<= 1,000`-line gate), `check` (`bun run check`), `release`, `prune-worktrees`, ASE ops (`vps`, `ship`, `grind`, `bench`, `thin`, `patcher`, `publish-dll`, `seed`, `assets`, `sdk`, `maps`, `pdb`).

## Live Infrastructure

- **Bare-metal host `147.135.6.166`:** 6 ASE maps running low-RAM (Xeon E3-1270 v6, `62 GiB` RAM), operated via `ark-render/tools/vps.ts` (`bun tools/openark.ts vps`).

## Open Items

- [ ] **Public release (needs Jon's Go):** push `main` (fast CI green), then `bun tools/openark.ts release --bump minor` to publish `OpenARK.exe` + `OpenARK.exe.sha256` via `.github/workflows/release.yml`.
- [ ] **Live promotions (needs Jon's Go):** ship staged ASE payload/server updates to `147.135.6.166` and open the public stream port when called.
- [ ] **Steam installs untouched without Go:** never stage test `d3d11.dll`/`ark_payload.dll` in Jon's playable ASE install without explicit approval; bench/test servers keep isolated saves (`AltSaveDirectoryName=ArkBench` etc.).
- [ ] **Hygiene baselines cleanup (outside docs scope):** post-removal stale entries in `tools/hygiene-oversize-baseline.json` / `tools/hygiene-rails-baseline.json` still fail `hygiene-check` (`ratchet:stale-baseline`, `ratchet:stale-rails-baseline`); doc checks (`root-docs-only`, `doc-drift:*`) pass. Fix via `bun tools/openark.ts hygiene-check --tighten` in its own track.

See [README.md](README.md) for architecture/commands and [AGENTS.md](AGENTS.md) for contributor/agent rules.
