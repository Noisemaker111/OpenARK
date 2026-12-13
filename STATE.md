# OpenARK State — ASE-Only

Updated: 2026-12-12
Scope: **ARK: Survival Evolved (ASE, UE 4.5) only.** All ASA code, its UE5 custom renderer, and ASA proof tools were completely removed from the repo (`387a5e6`); only ASE remains.

## Shipped / Kept Components

- Stage 22 → 22.1 selectable server rows, highlighted Join buttons, real password input box (paste, Ctrl+A/Backspace, show/hide, blank allowed, preserved on launch failure, Steam favorites), and un-trimmed/cleared in-game password handoff (`autojoin.rs`, `bench/mod.rs`) → 22.2 versioned downloads (`OpenARK-vX.Y.Z.exe` + `version.json` in `site/build.ts` and `release.yml`), startup update prompt across GitHub Releases + `version.json`, `Auto-update app` self-replace + relaunch, and installed payload sync → 22.3 pending live Windows screenshot + release/relaunch verification once `ShooterGame.exe` exits.

- Stage 21 → 21.1 Home launch and slider controls → 21.2 server and Workshop tables with live data → 21.3 Windows screenshots via `--screenshot PATH --screenshot-tab home|servers|mods`. Workshop search and paging tested against Steam. Steam manages subscriptions. No release.

- Stage 20 → 20.1 Home settings and Tiny opt-in → 20.2 automatic server discovery, verification, installation and join → 20.3 pending live owner sign-in and game join. Server must advertise a usable HTTPS source via ARKSTREAM_s. No bundled public origin.
- Stage 20.4 (Dec 12): Home Tiny row gains an Install/Start button next to the toggle, so Tiny can be prepared without picking a server first. It scans the known cluster then recent servers, uses the first origin that passes the same verification as Join, and reports "No server offers Tiny downloads yet" when none advertises one. Installing never auto-launches; Start opens the installed Tiny folder at the menu. The existing Uninstall Tiny button and Join flow are unchanged.

- Stage 19 → 19.1 share simultaneous reads → 19.2 keep every downloaded block, ignore historical limits and remove storage controls → 19.3 pending live Tiny verification. A scripted Island replay via `bun run bench --route PATH` restored 128/128 blocks and fetched zero asset bytes after restart. Storage grows on demand until about 1 GiB free. Catalog changes and invalid indexes still invalidate saved data. This supersedes the Stage 18 cache choices.

- Stage 17 → 17.1 skip resident blocks on repeated TCP spatial hints → 17.2 borrow HTTP payloads directly → 17.3 stream ordered pack runs. The isolated Linux fast-profile `pack_memory_bench` (four workers, 1 GiB repeated raw input, same 65,536-byte shard) measured process peak 1,054,976 → 7,448 KiB and pack wall time 987 → 477 ms. This isolates staging, not real map compression or WAN savings. Reproduce from ark-render with `cargo test --profile fast -p ark-stream --lib pack_memory_bench -- --ignored --nocapture`. The single-pass download model cannot credit repeat-hint savings. Live client/server rollout and replay remain pending.

- Stage 16 → 16.1 cold-map stage estimates and connection budgets → 16.2 recorded diagnostic and per-second imports → 16.3 pending real Tiny gameplay capture on a permitted origin. Use `bun run bench`. The 100% scenario is one pass through attributed files, not a gameplay ceiling.

- [x] **`OpenARK.exe` (`installer/`):** standalone Win32 patcher (`ark-patcher`) — reversible install of the ASE `d3d11.dll` proxy loader + signed `ark_payload.dll` bundle and optional Tiny Streaming layout into a separate folder. Only Tiny mode leaves the Steam copy untouched.
- [x] **ASE client payload (`ark-render/crates/ark-render`, loaded by `ark-render/crates/ark-loader`):** perf hooks (`cpufix`, `mallocfix`, `tickfix`, `loadfix`, `focusfix`, `hitreg`, `dino_collision`), menu/browser/join fixes (`browserfix`, `join_overlay`, `quietwindow`), custom HUD/map/pings (`hud/`, `map/`, `pings.rs`, `hud_toast.rs`), streaming config (`stream_config.rs`), opt registry (`opt_registry.rs`), and mod loading/sync (`livemods.rs`, `modsync.rs`, `mod_disable.rs`).
- [x] **Server-side crates (`ark-render/crates/`):** `arkfix` (automatic server fixes), `arkhook` (hooks into `ShooterGameServer`), `offpc` (off-PC/offline tooling), `ark-net-fast` (fast UDP), `livemods` + `modharness` (live Workshop mods + test harness), `arkrcon`, `arkswarm`, and the private `panel`.
- [x] **ASE Tiny Streaming (`<0.65 GiB`, separate folder):** `ark-stream` (Zstd content-addressed chunk server, bounded local cache, UE4 virtual file adapter) + `ark-texwire` (`Texture2D` extraction, BCn transcode, wire codec).
- [x] **`games/evolved/`:** `arkpdb` (`ShooterGame.pdb`/`ShooterGameServer.pdb` queries, compact `ark_symbols.bin`, Linux map index) and `ark-server-abi` (verified Linux server offsets/ABI). Root workspace members: `games/evolved/*` + `helpers/{ark-contracts,ark-metrics,game-toolkit}`.
- [x] **Root tooling (`tools/`):** one Bun CLI (`openark.ts`): `commands`, `hygiene-check` (3-file docs + `<= 1,000`-line gate), `check` (`bun run check`), `release`, `prune-worktrees`, ASE ops (`vps`, `ship`, `grind`, `bench`, `thin`, `patcher`, `publish-dll`, `seed`, `assets`, `sdk`, `maps`, `pdb`).

## Live Infrastructure

- **Bare-metal host `147.135.6.166`:** 6 ASE maps running low-RAM (Xeon E3-1270 v6, `62 GiB` RAM), operated via `ark-render/tools/vps.ts` (`bun tools/openark.ts vps`).

## Open Items

- Stage 15 → 15.1 native Windows launcher and signed client → 15.2 private server and 13-map simulation → 15.3 pending authenticated clean Steam download, in-game streaming and gameplay. No hosting checkout URL is configured.
- The private synthetic origin runs on VPS loopback only (127.0.0.1:18792). Check with `bun tools/openark.ts vps stream-service status`. No public ASE asset catalog exists. The live server plugin still needs advertising support, a permitted asset source, storage and HTTPS before using `vps stream-origin advertise --url <origin> --apply`. Use `advertise --off --apply` to withdraw the global setting.
- The launcher reads exact cluster names from ARK's last-joined categories and ASE-tagged Steam history. It launches the game with BattlEye off. Password joins use the existing short-lived Win64 handoff file, never launch arguments or saved history. Windows fixture clicks verified launch arguments, settings, recent join, cluster picker and password handoff. Real gameplay and server admission remain unverified.

- **Released v0.1.0 (payload v17), Dec 12 2026:** [GitHub release](https://github.com/Noisemaker111/OpenARK/releases/tag/v0.1.0) and [openark.noisemakerjon.com](https://openark.noisemakerjon.com/) serve the same OpenARK.exe (sha256 `c053fc35…`). The app checks for updates at launch, on click, and when its window is reactivated at most every 15 min. No timer polling.
- **Ship an app update:** `bun tools/openark.ts land` (local main -> squash PR -> check -> merge -> resync; GitHub main is PR-only), then `bun tools/openark.ts app-release [--bump patch|minor] [--dry-run]`. It reuses the signed payload bundle when payload sources are unchanged (inputs hash in the `payload-vN` prerelease notes). Otherwise it builds, signs and uploads `payload-vN+1` and repoints `OPENARK_BUNDLE_URL`/`_SHA256`. Then it runs release.yml, verifies the published exe's checksum and `--version`, and deploys the site from that exe. Stage times go to `target/app-release-runs.jsonl` and `target/land-runs.jsonl`.
- **One version everywhere (Dec 12 2026):** app tag `vX.Y.Z` = site = GitHub release = signed payload. The payload manifest `version` is `code = X*1_000_000 + Y*1_000 + Z` (`version_code`/`version_label` in `helpers/ark-contracts/src/release.rs`, TS mirror `tools/release-version.ts`), so `v0.1.1` signs as code 1001 — above the legacy `payload-v17` floor, so installed loaders accept it as an upgrade. Bundle prereleases are named `payload-vX.Y.Z`; files on disk keep the code (`payload-v1001.dll`). `app-release` re-signs the previous DLL bytes when payload sources are unchanged (no rebuild) and rebuilds only on source changes; `release.yml` asserts bundle manifest version == code(next_tag). Next release is `v0.1.1` (code 1001), pending Jon's go.
- **Measured (Dec 12):** land 28.5 s (check 19 s, of which CI 10 s). app-release dry run 2.2 s. Release CI 84 s (exe build 47 s). Payload release build 89 s and only runs when payload sources change. Installer tests 2.7 s warm via `bun tools/installer-test.ts`. Before these commands, the same release took about 12 manual steps.
- Installer unit tests never touch the real Steam/ARK install (fake absent paths plus a cfg(test) launch guard). Use `bun tools/installer-test.ts` for a live log, heartbeat, timeout and game-launch guard.

- [ ] **Live promotions (needs Jon's Go):** ship staged ASE payload/server updates to `147.135.6.166` and open the public stream port when called.
- [ ] **Steam installs untouched without Go:** never stage test `d3d11.dll`/`ark_payload.dll` in Jon's playable ASE install without explicit approval; bench/test servers keep isolated saves (`AltSaveDirectoryName=ArkBench` etc.).

See [README.md](README.md) for architecture/commands and [AGENTS.md](AGENTS.md) for contributor/agent rules.
