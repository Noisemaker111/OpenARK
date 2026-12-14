# OpenARK State — ASE-Only

Updated: 2026-12-14
Scope: **ARK: Survival Evolved (ASE, UE 4.5) only.** ASA code was removed (`387a5e6`). What each part does and the command for it: README "What OpenARK does".

## Now (Dec 13)

- Joining is the main pain: Join -> in-world takes 4.5-6.5 min on the rig (Stage 65). A warm TheIsland load freezes the game thread ~216 s; reading the 12.3 GiB read set is ~7 s of that (Stage 63), the rest is ARK's own package work (~37k assets, ~5.6 ms each). The server drops a pending connection at 300 s (`InitialConnectTimeout`), which is the "Host Pending Connection Timeout". Stage 67 (`openark load-profile`, load-gated sampler) is cutting the biggest stage with identical world.
- In progress: Stage 67 load cut, Stage 68 in-world proofs (wheels, map tames, craft-from-inventory, reload; TheIsland A2S stuck at 1 player), Stage 55.1 parity gate live runs (answers "does 3 Hz empty change the world"), Stage 69 taming speed.
- VPS (Dec 13): root is a 2-disk RAID0, 790 GB (was a 400 GB mirror). Maps restart on boot (units enabled, polkit/sudoers for the ark user), map slice MemoryLow 24 GiB, builds run in compute's idle slice. Offsite world backup every 3 h to `gs://noisemaker-ark-backups` (14 days); full `ark backup` now includes every SavedArks world.
- Presence: `presence ark --exclude-path openark-accept` is the only "is Jon playing" signal (the accept rig's ARK is not Jon's).
- Stage 61 mod studio: design in the 61 handoff; 61.1 landed (`helpers/ark-modkit`, survivor-only handle). Next 61.2 `openark studio check`.
- Stage 38 (planned): one client and one server pipeline (see below).
- Stage 38 (planned, Jon Dec 13): one client pipeline and one server pipeline; Tiny/full become a folder + stream switch, not separate paths. 38.1 one install resolver + one launch/join (after the join-port fix lands), 38.2 one payload "behind?" rule, 38.3 one mod engine in `helpers/` (unpacker, A2S, steamcmd) for client and server, plus a check that fails on new copies.
- Next public release: Jon's go only.

## Stages landed Dec 12-14 (newest first)

- Stage 88 (Dec 14, partial): where the ASE server's CPU goes, and the first piece of a 1:1 native Rust server. `openark vps profile --sides stock,default` samples the game thread on the parity route and splits it by subsystem (default, TheIsland, 120 s route, 20.0 CPU-s: PhysX simulate 5.3, parity probe 3.0 (parity runs only), tick dispatch 2.9, timers 2.7 of which 2.2 is Blueprint callbacks; tiny accessors stalling on first touch hold 3.0). Past PhysX the profile is flat. `openark vps coverage` counts the exe functions a server runs (boot to first tick: 55,725 of 190,120, 18.9 of 58.2 MB), and `pdbscan client modules --size --funcs` sizes every module (188,283 functions, 63.6 MB). `games/evolved/ark-save` (`arksave roundtrip|stats|diff`) reads and writes .ark v9 byte for byte: the live TheIsland save (39.4 MB, 60,307 objects) comes back identical, read 180 ms, write 72 ms. First win: BIT_PREFETCH (arkfix `prefetch.rs`) prefetches tick targets and the due timers' objects (same work, same order). Same parity run, defaults with vs without it: route CPU 14.9% -> 14.6% of a core, RSS 567 -> 570 MB, both PASS against stock (31.6%, 3,984 MB). Profile A/B: weak-pointer lookups -60%, actor tick entry -73%, game thread -1.8%. Found: both default sides spent ~25% of a core in the empty phase (stock 5.1%) on post-boot ram/cold paging while the box's first swapfile was full.
- Stage 93 (Dec 14): every player ends up on the current client. Cause of Sismeel's missing wheel: the box's client payload feed (`/srv/ark/client/payload-latest.json`) stayed on the legacy JonsPatch v18 since Dec 9 (releases moved to GitHub), so maps advertised v18, his v18 payload counted as current, and his old loader kept finding v18. The panel now mirrors the latest release into the feed (`client_feed.rs`, `ark client-feed`); a client behind is told `payload v<N>` and swaps live (old loaders fetch from the panel; OpenARK payloads stage it for the loader's local swap where ShooterGame.pdb exists); still behind after 45 s it gets one HUD line; `ark players` shows client versions. Sim proof `openark sim run client-skew` (7/7). modharness no longer aborts when a sim call re-enters livemods. Panel deploy pending (Lead/Jon go).
- Stage 89 (Dec 14): a mod added live ends up as if the server had booted with it. A live mount loads a mod's content, but only a boot runs its world init (Shiny's `ShinyCCA`, listed in `ServerExtraWorldSingletonActorClasses`, which its tracker reads; why Jon's tracker found nothing on TheIsland). `ark serve` now checks every supervised map and testmap every 10 s (`panel/src/handover/boot_mods.rs`): once a live add or removal is done and has held 20 s, the map hands over by itself to a server whose ActiveMods carry it (testmaps: `url.txt`), at most 3 tries 10 min apart, never repeating one that did not fix the boot; `ark boot-mods` shows the same per map. The post-mount item conversion now waits for a client whose mount failed to catch up or leave instead of giving up for good. Proof `openark sim run live-mod-add --testmap livemodc --json`: ShinyCCA 0 before, 0 after the live mount, 1 after the automatic handover, new ActiveMods=GameModIds=2016338122, 0 kicks, nothing lost. On the first `vps panel` with this, Ragnarok, Aberration_P, Extinction, Genesis and Gen2 (Shiny live, not booted) hand over one at a time.
- Stage 86 (Dec 14): a payload hot swap at the main menu no longer crashes ARK. Cause (Dump-991477520, frames livemods::tick -> livemods::answer -> AShooterPlayerController::ServerGlobalCommand -> UObject::ProcessEvent+0x1df): a listen host keeps `?listen` on its command line after it leaves for the menu, so the bench `controller()` handed the menu's controller to livemods, and the fresh payload's `hello` went through an RPC stub whose class lookup returned null. `controller()` now wants a listen-server world when hosting, and `ue::rpc::Rpc` hands out a stub only when the object's class has the function. Proof: `bun tools/accept/swap-soak.ts --where menu|world --swaps 20` on rig-1: unfixed payload at the menu crashed on swap 1; fixed build 20/20 in world and 20/20 at the menu, 0 crashes.
- Stage 84 (Dec 14, partial): engrams tab at 5-9 fps in Jon's joined game (GT 118-209 ms; the diag `GPU` number counts idle frame time, so it only mirrors the slow game thread). Not reproduced on the rig (8 mods, 694 learned engrams, full inventory: 47-66 fps, same as the world view). The payload now profiles itself: `OpenARK.exe game console "arkprofile start <name> <secs>"`, and any 2 s under 20 fps in a world writes a 10 s `slow:<screen>` table (`openark load-profile --map slow:`); `game action inventory` opens the hub. Next: read Jon's `slow:engrams` table once this payload reaches his game.
- Stage 82 (Dec 14): updates reach a running game. An app update installed while ARK runs sends the new exe's payload (and its `ark_symbols.bin`, recorded in the receipt) to the game for a live swap: `update install` runs the new exe's `update live`, and the GUI does the same at startup after the Update button relaunches it. The six Steam join accept scenarios are gone (four retired in accept.json; each bug has an offline test, listed in `tools/accept/scenarios.ts`), with the join-window watcher (`watch.ts`, `jon.ts`), so `app-release` no longer waits on Jon's game.
- Dec 13 evening (PRs #72-#89): Bronto crash fix + same-bug siblings; S+-only engrams; craft from inventory; tames on the map; radial wheels (opt `wheel`, off until proven); reload desync fix (client prediction + server hold); live-added mods reachable same session; mod cache keyed by Workshop GUID (repeat join 0 MB); loaded stream files kept unpacked (#83) + lock-free packed reads (#87); seamless handover with players on (#79, ~6.5 s client back, save 1.7-4.6 s; ~1 s target not met); game CLI screen model + `game goto` (Stage 56); merge driver + `openark ready` (Stage 57); maps survive reboot (Stage 58); behavior shortcuts off by default (#66).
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
- Ship: `openark land` (the one gate: check + Linux crates on the box + accept + stale parity cases at once, then push plain commits to main), then `openark app-release [--bump patch|minor]`. Payload-only when no `EXE_INPUTS` changed since the last v-tag. Stage times are in `target/app-release-runs.jsonl` and `target/land-runs.jsonl`.
- One version everywhere: tag `vX.Y.Z` = site = GitHub release = payload code `X*1_000_000 + Y*1_000 + Z` (`helpers/ark-contracts/src/release.rs`).
- One build folder: repo-root `target/` for every workspace (`.cargo/config.toml`).

## Open items

- [ ] Public release v0.1.14 (Jon's go): v0.1.13 still has the zero-GUID Mod Version Mismatch for everyone not on a dev payload.
- [ ] Handover to ~1 s: cut the save (fork write) and the new server's ~18 s world load; client map reload (~6.5 s) sets the floor today.
- [ ] Ammo wheel switch unequips the crossbow (auto re-equip follow-up).
- [ ] The private synthetic stream origin runs on VPS loopback only (127.0.0.1:18792; `vps stream-service status`). Tiny's real origin is Steam's CDN.
- [ ] Live promotions to `147.135.6.166` and the public stream port need Jon's go.
- [ ] Never stage test DLLs in Jon's playable Steam ASE install without his go. Bench servers use isolated saves (`AltSaveDirectoryName=ArkBench`).
