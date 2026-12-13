# OpenARK State — ASE-Only

Updated: 2026-12-13
Scope: **ARK: Survival Evolved (ASE, UE 4.5) only.** ASA code was removed (`387a5e6`). What each part does and the command for it: README "What OpenARK does".

## Now (Dec 13)

- Jon plays on the Island server through Tiny with dev payload v1014, which was swapped in live. Disk to get there: stream cache 7.5 GB, install 0.52 GB, mods 0.03 GB.
- Stage 32 (done): Tiny downloads a mod added live via anonymous SteamCMD (`mods install --id` too). Servers advertise every live mod in A2S (PR #62/#68); 5 maps live, The Island promoting with Jon on (Stage 42.2).
- Stage 44 (next, Jon Dec 13): seamless server handover — new server in the background from a ~1 s save, players moved over with nothing lost; every change (code, mods, settings) applies with players on.
- Stage 33 (in progress, sub-thread `2026-12-13-live-sync-everywhere`): live sync and hot swap for Tiny, the full Steam install (`dev --full`, Jon's go) and the server (livemods + `.so` reload), checked by one command.
- Stage 38 (planned, Jon Dec 13): one client pipeline and one server pipeline; Tiny/full become a folder + stream switch, not separate paths. 38.1 one install resolver + one launch/join (after the join-port fix lands), 38.2 one payload "behind?" rule, 38.3 one mod engine in `helpers/` (unpacker, A2S, steamcmd) for client and server, plus a check that fails on new copies.
- Next public release: Jon's go only.

## Stages landed Dec 12-13 (newest first)

- Stage 31: README "What OpenARK does" map. `hygiene-check` fails when a path or command in it does not exist.
- Stage 29: the Tiny join strip shows what is loading, how much is left, and where it comes from.
- Stage 28: `bun run check` fails on hand-built FStrings (`ue::OwnedFString`) and on hook prologues that differ from the shipping exe (79 hooks checked).
- Stage 27: UE4 crash detection (`OpenARK.exe game crash`, status Crashed). `game join` and `openark dev` wait on game events, not timers.
- Stage 26: payload-only releases (~40 s, no exe, no site). The app's Update swaps the payload into a running ARK (`installer/src/payload_release.rs`). A full release took 5-7 min; payload-only builds a signed bundle in 25.9 s warm.
- Stage 25: `openark dev` live hot-swap, proven on Tiny (~25 s build + 1.3 s swap, then a 15 s crash watch with rollback). The loader watcher is `ark-loader/src/local_swap.rs`.
- Stage 24.12: Tiny joins the modded server. `modsync/modinfo.rs` fills FModInfo (GUID) from the local `.mod` when Steam UGC returns nothing, which fixed ModMisMatch. The mod panel crash came from a static FString freed by UE4.
- Stage 24.10: Tiny gets the full fixes (perf hooks on, loadfix CPU fixes on, no file-index prewarm while streaming).
- Stage 24 → 24.1-24.9: in-game agent channel on `\\.\pipe\openark-agent-<pid>`. `OpenARK.exe game <verb>` and MCP drive settings, console, server browser (unofficial + password servers), join, spawn, actions and screenshots.
- Stage 23.x: Tiny reads ASE files from Steam's CDN (23.1-23.3). In-game loading panel (23.5), OpenARK API CLI + MCP (23.7), mod download panel (23.8), Tiny Workshop mods via anonymous steamcmd (23.9/23.11), live Launch/Join status (23.10).
- Stage 22.x / 21: app Home, server and Workshop browsers (progressive fill, one scrolling list, password box), versioned downloads and auto-update.
- Stage 19: the stream cache keeps every block and grows until about 1 GiB of disk is free. Stages 15-17 cover the streaming bench and pack memory work (`bun run bench`).

## Components

- [x] `OpenARK.exe` (`installer/`): reversible install of the `d3d11.dll` proxy loader and the signed payload, Tiny in a separate folder (the Steam copy is untouched), app UI, CLI and MCP.
- [x] Client payload (`ark-render/crates/ark-render`): perf hooks, browser/join fixes, HUD/map/pings, streaming config, opt registry, mod sync, agent channel.
- [x] Server crates: `arkfix`, `arkhook`, `livemods` + `modharness`, `ark-net-fast`, `arkrcon`, `arkswarm`, private `panel`.
- [x] Tiny Streaming: `ark-stream` + `ark-texwire`.
- [x] `games/evolved/`: `arkpdb`, `ark-server-abi`. `helpers/`: `ark-contracts`, `ark-metrics`, `game-toolkit`, `steam-content`.
- [x] `tools/openark.ts`: one Bun CLI (`openark commands` lists them all).

## Live infrastructure and shipping

- Bare-metal host `147.135.6.166`: 6 ASE maps, low RAM (Xeon E3-1270 v6, 62 GiB). Operated with `bun tools/openark.ts vps`. Mods are cluster-wide (Jon, Dec 7).
- Ship: `openark land` (local main → squash PR → `check` → merge → resync), then `openark app-release [--bump patch|minor]`. Payload-only when no `EXE_INPUTS` changed since the last v-tag. Stage times are in `target/app-release-runs.jsonl` and `target/land-runs.jsonl`.
- One version everywhere: tag `vX.Y.Z` = site = GitHub release = payload code `X*1_000_000 + Y*1_000 + Z` (`helpers/ark-contracts/src/release.rs`).
- One build folder: repo-root `target/` for every workspace (`.cargo/config.toml`).

## Open items

- [ ] Stage 32 and Stage 33 (above).
- [ ] The private synthetic stream origin runs on VPS loopback only (127.0.0.1:18792; `vps stream-service status`). Tiny's real origin is Steam's CDN.
- [ ] Live promotions to `147.135.6.166` and the public stream port need Jon's go.
- [ ] Never stage test DLLs in Jon's playable Steam ASE install without his go. Bench servers use isolated saves (`AltSaveDirectoryName=ArkBench`).
