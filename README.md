# OpenARK

OpenARK improves **ARK: Survival Evolved (ASE, UE 4.5)** with a reversible Windows app (`OpenARK.exe`, `installer/`), signed `d3d11.dll` proxy + hot-swappable `ark_payload.dll` (`ark-render/crates/ark-render`), **Tiny Streaming** (`ark-stream` + `ark-texwire`, separate folder, never edits Steam), low-RAM bare-metal game servers, and an offline pure-Rust server prototype (`games/evolved/ark-server`).

Download: [openark.noisemakerjon.com](https://openark.noisemakerjon.com/). Use **Home → Tiny Install** (324 MB starter) or **Home → Install OpenARK** (BattlEye off).

## What OpenARK does

`openark` is `bun tools/openark.ts`; `openark vps` forwards to `ark-render/tools/vps.ts`; `ark` runs on the game server (`openark vps sh --cmd "ark ..."`). `OpenARK.exe` also exposes MCP (`OpenARK.exe mcp`). `openark hygiene-check` verifies every path and command below exists.

| Side | Task | How | Code |
|---|---|---|---|
| Client | Install, verify, repair, uninstall patch on Steam install | `OpenARK.exe install`, `verify`, `repair`, `uninstall` | `installer/src/api/install.rs`, `installer/src/patcher` |
| Client | Tiny install in separate folder (clean-machine test pending) | `OpenARK.exe tiny status`, `tiny install` | `installer/src/api/tiny.rs`, `helpers/steam-content`, `ark-render/crates/ark-stream/src/steam_origin.rs` |
| Client | Tiny streaming cache and model | `OpenARK.exe stream-stats`; `bun run bench` | `ark-render/crates/ark-stream/src/cache.rs`, `ark-render/crates/ark-render/src/loadfix/stream_file.rs`, `installer/src/api/logs.rs`, `tools/tiny-bench.ts` |
| Client | Browse and join servers (admission not proven live) | `OpenARK.exe servers`, `join` | `installer/src/api/servers.rs`, `installer/src/api/launch.rs`, `ark-render/crates/ark-render/src/bench/autojoin.rs`, `ark-render/crates/ark-render/src/join_overlay.rs` |
| Client | Download server Workshop mods before join | `OpenARK.exe mods status`, `mods install` | `installer/src/api/mods.rs`, `installer/src/workshop_install.rs`, `helpers/steam-content/src/steamcmd.rs`, `ark-render/crates/ark-render/src/modsync.rs`, `ark-render/crates/ark-render/src/mod_panel.rs` |
| Client | Game status, logs, and crash report decoding | `OpenARK.exe game status`, `logs`, `game log`, `game crash` | `installer/src/game_watch.rs`, `installer/src/api/logs.rs`, `installer/src/api/game_log.rs`, `installer/src/api/game.rs`, `ark-render/crates/ark-render/src/diag/mod.rs` |
| Client | Script/agent game control (e2e run pending) | `OpenARK.exe game state`, `ui`, `events`, `join`, `console`, `settings`; `openark agent-e2e` | `ark-render/crates/ark-render/src/agent.rs`, `installer/src/api/game_agent.rs`, `installer/src/api/game_agent/events.rs`, `installer/src/game_watch/events.rs`, `helpers/ark-contracts/src/agent.rs`, `tools/agent-e2e.ts` |
| Both | Find what already exists before building (CLIs, crates, scripts, overlaps, unlanded branches, sibling repos) | `openark have`, `openark have --domains`, `openark have --audit`, `openark have --check` | `tools/have.ts`, `tools/have-map.json` |
| Both | Build a mod offline: UI rendered to PNG, client-UI and server-logic tests, cooked `.uasset`/`.mod` packager, no game launch | `openark mod ui [scene]`, `openark mod check [filter]`, `openark mod pack` | `tools/mod.ts`, `ark-render/tools/mod/mod.ts`, `ark-render/crates/ark-ui`, `ark-render/crates/ui-raster` |
| Both | Live-swap current source into Tiny / Steam / server maps | `openark dev` (`--full`, `--server <maps>`) | `tools/dev.ts`, `ark-render/crates/ark-loader/src/local_swap.rs`, `ark-render/tools/vps/live.ts`, `ark-render/tools/vps/offbox.ts`, `ark-render/crates/arkfix/src/hotswap.rs` |
| Both | Symbol/layout queries (Windows PDB + stripped Linux server) | `openark pdb where`, `client sym/xrefs/vtable`, `server callers/src/prologue`, `server-linux sym/fields/prologue` | `tools/openark-pdb.ts`, `games/evolved/arkpdb/src/bin/pdbscan.rs`, `games/evolved/arkpdb/src/query/xrefs.rs` |
| Both | Hygiene and pattern rules check | `openark hygiene-check --rules` | `tools/openark-hygiene-rules.ts` |
| Client | Boot-crash payload rollback | Automatic | `ark-render/crates/ark-loader/src/lifecycle.rs`, `ark-render/crates/ark-loader/src/verify.rs` |
| Client | Perf/load/menu/HUD/map/pings/chat fixes | Automatic (`ARK_OPT_DISABLE=...`) | `ark-render/crates/ark-render/src/opt_registry.rs`, `ark-render/crates/ark-render/src/cpufix`, `ark-render/crates/ark-render/src/loadfix`, `ark-render/crates/ark-render/src/browserfix`, `ark-render/crates/ark-render/src/hud`, `ark-render/crates/ark-render/src/map`, `ark-render/crates/ark-render/src/pings.rs`, `ark-render/crates/ark-render/src/chat` |
| Client | Radial wheels (commands, tame orders, ammo swap) | `OpenARK.exe game action wheel:ammo:1`; `openark sim run tame-orders`, `wheel-ammo` | `ark-render/crates/ark-render/src/wheel`, `tools/sim/scenarios/tame-orders.ts`, `tools/sim/scenarios/wheel-ammo.ts` |
| Both | Tame phone (Up arrow) and map right-click teleport, gated by a powered tracker (Generator 100 m, Tek Transmitter unlimited) with a 2-minute cooldown | `openark sim run tools/sim/scenarios/tame-phone.ts --testmap <name>`; `OpenARK.exe game action phone:open` | `ark-render/crates/ark-render/src/phone`, `ark-render/crates/livemods/src/map_social/tames.rs`, `tools/sim/scenarios/tame-phone.ts` |
| Both | Two-way crafting across open inventory/station | `openark sim run craft-two-way` | `ark-render/crates/livemods/src/crafting`, `ark-render/crates/ark-render/src/crafting`, `tools/sim/scenarios/craft-two-way.ts` |
| Both | Shrink Gate: a Metal Dinosaur Gate engram (level 75) whose gate makes anyone walking through it 10x smaller, and normal again walking back | `openark sim run shrink-gate --testmap <name>` | `helpers/ark-contracts/src/shrink_gate.rs`, `ark-render/crates/livemods/src/shrink_gate.rs`, `ark-render/crates/ark-render/src/shrink_gate.rs`, `tools/sim/scenarios/shrink-gate.ts` |
| Server | Stack identical work structures (`x2`..`x10`) | `openark sim run structure-stack` | `ark-render/crates/livemods/src/stacking`, `tools/sim/scenarios/structure-stack.ts` |
| Client | App & live payload auto-updates | `OpenARK.exe update check`, `install`, `live`, `auto`; `bun tools/accept/live-update.ts`, `swap-soak.ts` | `installer/src/releases.rs`, `installer/src/api/update.rs`, `installer/src/payload_release.rs`, `ark-render/crates/ark-render/src/self_update/auto.rs`, `ark-render/crates/ark-render/src/self_update/release.rs`, `ark-render/crates/ark-loader/src/host_abi.rs`, `helpers/ark-contracts/src/client_options.rs` |
| Both | Land (`main` FF only, one check) and release train | `door`, `openark train status`, `openark train --rehearse`, `openark train` | `door.json`, `tools/check.ts`, `tools/train.ts`, `tools/ship-inputs.ts`, `tools/app-release.ts`, `tools/accept/gate.ts`, `.github/workflows/release.yml` |
| Both | Release proof: `train` and `app-release` refuse a sha without it; no separate ARK test machine (ask 75 + lighter gate + room-based rule). Non-smoke probes run as code/simulation/replays (`openark ingame code`); only `client-join` runs once per candidate in an isolated slot on Jon's PC whenever CPU/RAM/GPU room holds (no idle wait; hidden desktop, muted, Goldberg identity; `server-reload` dropped: covered by canary hot-swap). Score: 1/9 real-game smoke, 0/9 test host | `openark ingame score`, `plan`, `run`, `code`, `pc-smoke`, `verify`, `show`, `host`; `openark reload swaps` | `tools/ingame/probes.json`, `tools/ingame/ingame.ts`, `tools/ingame/proof.ts`, `tools/ingame/code-step.ts`, `tools/ingame/pc-smoke.ts`, `tools/swap-readout.ts` |
| Client | Isolated rig (second ARK on Jon's PC), retired for releases Dec 21 (its scenarios are in-game probes); kept only for what hot reload cannot carry when Jon asks | `accept status`, `accept run`; `bun tools/accept/rig.ts` | `accept.json`, `tools/accept/rig.ts`, `tools/accept/scenarios.ts`, `installer/src/api/process.rs` |
| Both | Live Workshop mod add/remove with automatic handover | `ark boot-mods`; `openark vps stage mod`, `promote mod`; `openark sim run live-mod-add` | `ark-render/crates/panel/src/routes/settings.rs`, `ark-render/crates/panel/src/modinstall.rs`, `ark-render/crates/panel/src/handover/boot_mods.rs`, `ark-render/crates/livemods/src/plan.rs`, `ark-render/crates/livemods/src/sync.rs`, `ark-render/crates/livemods/src/post_mount.rs`, `ark-render/crates/ark-render/src/livemods.rs`, `ark-render/crates/ark-render/src/mod_disable.rs`, `tools/sim/scenarios/live-mod-add.ts` |
| Both | Visible hit registration | Automatic | `ark-render/crates/ark-render/src/hitreg.rs`, `ark-render/crates/livemods/src/hitreg` |
| Server | Live server settings and owner API/MCP | `openark server settings set`, `token-sync` | `ark-render/crates/panel/src/api`, `ark-render/crates/panel/src/server.rs`, `ark-render/crates/livemods/src/live_settings/mod.rs`, `tools/server-mcp.ts` |
| Server | In-game chat control (`ai <request>`): live setting changes in seconds with undo, mod ideas built and checked | `openark chat watch`, `openark chat ask` | `tools/chat-agent.ts`, `ark-render/crates/livemods/src/chat_requests.rs` |
| Server | Cluster lifecycle, RCON, backups, events, dino history | `ark start`, `ark stop`, `ark restart`, `ark players`, `ark say`, `ark logs`, `ark backup`, `ark restore-map`; `openark vps run`, `events`, `dino` | `ark-render/crates/panel/src/api/cli.rs`, `ark-render/crates/arkrcon/src/lib.rs`, `ark-render/crates/panel/src/api/cmds/cluster.rs`, `ark-render/tools/vps/events.ts`, `games/evolved/ark-save/src/dinos.rs` |
| Both | Typed ASE facts (maps, offsets, sockets, structures) | Read files; `openark pdb server-linux fields <Class>` | `games/evolved/ark-server-abi/src/maps.rs`, `games/evolved/ark-server-abi/src/offsets.rs`, `games/evolved/ark-server-abi/src/sockets.rs`, `games/evolved/ark-server-abi/src/structures.rs`, `ark-render/tools/vps/help.ts` |
| Server | Server library stage/promote/rollback/release | `openark vps ship`, `stage all`, `promote all`, `gate status`, `rollback`, `release prepare/status` | `ark-render/tools/vps/ship.ts`, `ark-render/tools/vps/stage.ts`, `ark-render/crates/panel/src/gate/stage.rs`, `ark-render/crates/panel/src/gate/promote.rs`, `ark-render/crates/panel/src/gate/release.rs`, `ark-render/crates/panel/src/gate/rollback.rs` |
| Both | Client version feed & live skew nudge | `ark client-feed`; `openark sim run client-skew` | `ark-render/crates/panel/src/client_feed.rs`, `ark-render/crates/ark-render/src/self_update/mod.rs`, `ark-render/crates/ark-loader/src/updater.rs`, `ark-render/crates/panel/src/routes/client.rs`, `tools/sim/scenarios/client-skew.ts` |
| Server | Server perf hooks, hot-swap, seamless handover | `openark vps stage arkfix`, `live --maps`, `live handover` | `ark-render/crates/arkfix/src/lib.rs`, `ark-render/crates/arkhook/src/lib.rs`, `ark-render/crates/ark-net-fast`, `ark-render/crates/livemods/src/handover.rs`, `ark-render/crates/panel/src/handover/switch.rs` |
| Server | Isolated test servers & benchmarks | `openark vps testmap up/down`, `wait`, `bench-testmap`, `grind`, `ram` | `ark-render/crates/panel/src/testmap`, `ark-render/crates/modharness`, `ark-render/tools/vps/bench-testmap.ts`, `ark-render/crates/arkswarm`, `ark-render/tools/ram-audit.ts` |
| Server | Game-thread CPU profiling (off-box) | `openark vps profile`, `profile fns`, `profile live` | `ark-render/tools/vps/profile.ts`, `ark-render/tools/vps/profile-classify.ts`, `ark-render/crates/arkfix/src/bootprof.rs` |
| Both | Opt-in scrubbed diagnostics (ingest not deployed) | App Home switch "Send diagnostics" | `installer/src/diagnostics`, `tools/diag-reports.ts` |
| Server | Rust server: PDB map & Linux offset check | `openark map gen`, `linux`, `check`, `where` | `tools/map.ts`, `tools/map-check.ts`, `games/evolved/arkpdb/src/map.rs`, `games/evolved/arkpdb/src/linux_layout.rs`, `games/evolved/ark-server-abi/src/typelayout.rs` |
| Both | Rust server: Ghidra pseudo-C decompile | `openark decompile gen server`, `resume/audit/retry client`; `openark pdb server src` | `tools/decompile.ts`, `tools/decompile/run.sh`, `tools/decompile/ExportDecompiled.java`, `tools/decompile/DecompileOne.java` |
| Server | Rust server: offline parity, effects, inventory, movement, world | `openark stock-compare pin/loop/offline/world/effects/inventory/movement/projectile/transfer/recheck/fixture/review` | `tools/survivor-loop.ts`, `tools/offline-restored-weapons.ts`, `tools/offline-suite.ts`, `tools/offline-world.ts`, `tools/offline-effects.ts`, `tools/offline-inventory.ts`, `tools/offline-movement.ts`, `tools/offline-projectile.ts`, `tools/offline-transfer.ts`, `tools/offline-recheck.ts`, `tools/stock-compare.ts`, `games/evolved/ark-server/examples/offline_effects.rs`, `games/evolved/ark-server/examples/offline_effects/world.rs`, `games/evolved/ark-server/examples/offline_effects/inventory.rs`, `games/evolved/ark-server/examples/offline_effects/movement.rs`, `games/evolved/ark-server-net/src/wire_proxy.rs` |
| Server | Rust server: parity score, quick wire check, Blueprint RPCs | `openark rust-loop plan`, `score`, `quick --api` | `tools/rust-plan.ts`, `tools/rust-score.ts`, `tools/rust-score-run.ts`, `tools/rust-quick.ts`, `tools/wire-indices.ts`, `games/evolved/ark-server/examples/wire_api.rs`, `games/evolved/ark-server-net/examples/cooked_rpcs.rs` |
| Server | Rust server: 1:1 port translator, function difftest, RAM floor | `bun.exe tools/port-factory/translate.ts`; `openark difftest`; `openark floor ram/report` | `tools/port-factory/translate.ts`, `games/evolved/arkpdb/examples/verify_ports.rs`, `tools/difftest.ts`, `ark-render/crates/arkfix/src/difftest.rs`, `ark-render/crates/arkfix/src/bin/difftest_replay.rs`, `ark-render/crates/arkhook/src/around.rs`, `helpers/ark-contracts/src/difftest.rs`, `games/evolved/arkpdb/src/prologue.rs`, `tools/floor.ts` |
| Server | Rust server (`ark-server`, isolated prototype until verified) | `openark vps build ark-server`; `openark server-ledger` | `games/evolved/ark-server`, `games/evolved/ark-server-net`, `games/evolved/ark-world`, `games/evolved/ark-physics`, `games/evolved/ark-movement`, `games/evolved/ark-ai`, `games/evolved/ark-gameplay`, `games/evolved/ark-bpvm`, `games/evolved/ark-bp-thunks`, `games/evolved/ark-mods-runtime`, `games/evolved/ark-handover`, `games/evolved/ark-native-diag`, `tools/parity/rust-engine.ts`, `ark-render/tools/vps/rust-engine.ts`, `tools/server-ledger.ts`, `tools/play-proof.ts` |
| Server | Rust server: net packet recording & package roundtrip | `openark net record/pull`; `openark pkg roundtrip/props/fields/show/defaults` | `tools/net.ts`, `games/evolved/ark-net`, `ark-render/crates/arkfix/src/netrec.rs`, `games/evolved/ark-server-abi/src/netlayout.rs`, `games/evolved/ark-package`, `games/evolved/ue-archive`, `tools/pkg.ts`, `games/evolved/ark-server-abi/src/defaults.rs`, `ark-render/crates/arkfix/src/class_defaults.rs` |
| Server | Tiny origin (loopback fixture only), vigil, server update | `openark vps stream-service status`, `stream-origin status`; `ark vigil status`, `update` | `ark-render/tools/vps/stream-service.ts`, `ark-render/tools/vps/stream-origin.ts`, `ark-render/crates/ark-stream/src/http_serve.rs`, `ark-render/crates/livemods/src/stream_origin.rs`, `ark-render/crates/livemods/src/vigil.rs` |

## Client rewrites: on, off, archived, dropped

Players run ARK's own D3D11 renderer with our patches in it. No replacement renderer ships. The switchboard is `ark-render/crates/ark-render/src/opt_registry.rs`; its log line in `ark-render.log` names everything that is off. Start-up rewrites are tried in the hidden rig with `bun tools/perf-loop.ts record --launch "-arkriskyfixes"`.

**On by default**

| What | What it does | Code |
|---|---|---|
| `visfix`, `vis_oracle` | Faster "is it in view" test, repaired hidden-object lookup; the camera snapshot now only orders texture downloads | `ark-render/crates/ark-render/src/visfix`, `ark-render/crates/ark-render/src/vis_oracle` |
| `cpufix`, `cpufix.gc_incremental_purge` | Name, engram, fog-map and weak-pointer lookups; object clean-up spread over frames | `ark-render/crates/ark-render/src/cpufix` |
| `loadfix`, `loadfix.stream_file` | Faster loading, Tiny Streaming | `ark-render/crates/ark-render/src/loadfix` |
| `loadfix.missing_movie` | Fixes a start-up crash. ARK loops its start-up movie; Tiny ships no movie file, so ARK opened and closed an empty Windows video session about 30 times a second until the map was in. Now it does so once. Hidden rig, straight into The Island, Dec 22 2026: 15 of 40 starts crashed without it, 0 of 39 with it, 0 of 40 with the whole client (`openark perf-loop starts`) | `ark-render/crates/ark-render/src/loadfix/missing_movie.rs` |
| `shaderfix.terrain_shadow` | ARK's mountain-shadow shader, rewritten: card time 1.5-1.8 to 0.3-0.6 ms a frame, the same bits in nine recorded scenes | `ark-render/crates/ark-render/src/shaderfix` |
| `cpufix.hud_view` | Name tags stop rebuilding the whole view's picture settings for every tag: beside 200 tames the main thread went from 30.4 to 26.7 ms and FPS from 32 to 37 (hidden rig, one run of four flips); no change where no tags show. 80,001 tag views, 0 different | `ark-render/crates/ark-render/src/cpufix/hud_view.rs` |
| `visfix.shadow_gather` | Working out which objects throw a shadow in which of the sun's shadow maps: ARK's walk in ARK's order, with memory fetched ahead and the cheap tests run on four maps at once. Drawing thread 9.7 to 8.7 ms and FPS 72.6 to 78.6 with a 3,000-piece base in view; 0.5 to 1 ms less on that thread at a base, in the jungle and beside 200 tames, where it gives no FPS (hidden rig, Dec 22 2026, four flips each). 19,500 frames checked against ARK, flying and with 200 tames among them: nothing left out, the same objects in the same order | `ark-render/crates/ark-render/src/visfix/shadow_gather.rs` |
| `browserfix`, `graphics`, `hitreg`, `dino_collision`, `buildfix`, `wheel` | Server list, settings fixes, hits, collision, building, radial wheels | `ark-render/crates/ark-render/src` |

**Built but OFF**

| What | Measured | Why it is off, and what is left |
|---|---|---|
| `boot.tickfix`: rewrite of the game's tick list | The whole `-arkriskyfixes` bundle (these four rows plus the gates under Dropped), Dec 22 2026, at 1024x768 by mistake (to be redone at 1080p), median of three launches each way: main thread 8.4 to 7.1 ms at a base, 9.3 to 7.3 in the jungle, 10.5 to 8.5 near creatures; FPS 100 to 110, 85 to 91, 84 to 83 (the card was the limit). Alone: next row. Keeping the list costs ARK about 0.9 of 10.3 ms a frame at the base (call stacks, Dec 22 2026); the rest of its `StartFrame` is real ticks | **Redesign, don't repair.** Every bug below comes from keeping its own copy of the list. Keep none: walk ARK's list each frame and hand the scheduler a few jobs that each run many ticks in ARK's order. The Dec 7 2026 safety audit found freed tick entries read again (crash) and ticks run twice or late. Left: refresh the level list every frame, check that prerequisites are alive, skip ticks the engine already queued |
| `boot.tickfix` alone | At 1080p, Dec 22 2026, two launches each way: main thread 7.4 to 6.6 ms at a base, 8.1 to 7.0 in the jungle, 11.5 to 10.9 beside 3,000 metal pieces buried in the sand; FPS 116 to 119, 87 to 88, 78 to 80 | It helps only where the main thread is the limit. The Dec 7 2026 audit's faults must be fixed first |
| `boot.mallocfix`: lock-free memory allocator | Alone at 1080p, Dec 22 2026, two launches each way: main thread 7.4 to 6.9 ms at a base, 8.1 to 7.3 in the jungle, 11.5 to 11.5 beside 3,000 metal pieces buried in the sand; FPS 116 to 119, 87 to 85, 78 to 81 | Two races can corrupt memory. A second design without them, flipped live: 116 to 115 FPS at a base, 79 to 80 in the jungle, 68 to 72 beside the buried pieces, 39 to 37 beside 200 tames. Not worth finishing for that |
| `boot.chunkmerge`: joins base walls into 32 m pieces | 3,000-piece base, no graphics card: 2,201 to 1,414 draws | One certain crash, destroyed walls stay visible, stutter while a base loads. Left: rebuild how pieces are tracked, then compare pictures |
| Terrain-light copy, dino bounds, interface and function lookups in `cpufix` | Only as part of the bundle | Behind `-arkriskyfixes`. Each needs a small guard (is the cached thing still alive?), then its own switch and timing |
| `cpufix.gc_walk` | Two clean-up passes 33 to 7.6 ms and 26 to 4.4 ms, offline model | Not timed in the real client |
| `cpufix.stream_fetch_ahead` | Loop 2.4-3.8x faster, offline model; about 4% of the main thread | Not timed in the real client |
| `cullfix.hidden_draws`: plants and ground behind hills are no longer sent to be drawn | No gain: 108.7 to 108.6 FPS at a base, 84.7 to 85.3 in the jungle, 81.7 to 82.1 near creatures (hidden rig, Dec 22 2026). It drops a fifth to a half of the main pass' triangles, but the card was not waiting for them, and finding them costs 0.13-0.15 ms | 90 picture checks, 0 wrong pixels. Worth another look only if the depth and shadow passes can use the same list |
| `visfix.near_box` | No clear gain in the rig | Pictures not compared; low value |
| `keep_world`: keep the world through a server handover | Back in 3.0 s on a test map, no map load | Needs repeated handovers on test maps |
| `chat`: our chat box | - | Enter opened no input on Dec 13 2026; the fix landed, nobody has confirmed it in play |
| `-vulkan`: ARK's own Vulkan renderer fed our translated shaders (`ark-render/crates/dxbc`) | All 271,200 shaders translate; FPS never measured | Tried Dec 22 2026: stops about a second after start, every time ("More than 64 resources in one descriptor set"). It also has no sky, because ARK's sky plug-in is D3D11 only. Both must be solved before it can match the picture |

**Archived** (in git, not in the product)

| What | Where | State |
|---|---|---|
| Replacement Vulkan renderer: own materials, landscape, skinned creatures | tags `archive/ark-render/rust-renderer` (ARK side, its note `ASE_REAL_SHADER_BRIDGE.md`) and `archive/asa-render/main` (renderer) | 4.1-4.3 ms on an RTX 3070, but it guessed materials by name and never matched ARK's picture (similarity 0.43 of 1 in its last recorded score, on ARK Ascended). **Dead end for "same picture"**; the shader translator lives on in `ark-render/crates/dxbc` |
| Real-shader bridge: ARK's own shaders on our Vulkan runner | same tags | Designed, frame hand-off tested, never drew ARK's scene. Restarting it means finishing a renderer |
| `t3/client-resources-first-principles` | unmerged branch, see `docs/unlanded-work.md` | Scene measuring is replaced by `openark perf-loop`. Worth porting: the second allocator and the smaller streaming index. The shared-shader and terrain-lookup pieces are offline prototypes with no in-game gain shown |

**Dropped: don't rebuild**

| What | Exact reason |
|---|---|
| `vis_oracle` skipping unseen creatures' animation, position and updates | +26.5% FPS, but distant dinos looked frozen until you got close |
| Skipping or slowing game work: stasis timer parking, `FindFloor` cache, point-of-interest, tribe-structure and HUD overlap gates | Changes what the game does; ruled out with the row above. The code still sits behind `-arkriskyfixes` and should go |
| Menu (Slate) shortcuts, `-arkslatefix` | Clicks and Esc became sluggish in real menus |
| Running ARK one step above normal priority | Dec 22 2026, game and eight busy programs on eight processor threads: 68.6 and 69.5 FPS at a base, 57.9 and 58.2 in the jungle. Crowding does cost FPS (115 and 86 without it), but by sharing cores and memory, not by waiting in line |
| Reordering mesh triangles so the card reuses more corners | Dec 22 2026, recorded frames (`frame-replay --try reorder`): ARK's meshes are already near the best order (19.1 M corners worked out in the jungle, 17.5 M at the least); card time 11.89 to 11.96 ms there, 8.66 to 8.58 at a base |
| Faster physics searches: points of interest without walls and floors, a creature's search without the ground, the search for a mate without creatures that can't be one | Dec 22 2026, hidden rig. All gave the same answers (8,000, 371,578 and 94,418 compared) and none gave FPS. Points of interest: 153 to 67 us a frame, but 111.6 to 111.3 FPS at a base, 75.0 to 75.3 at a big base, 37.3 to 37.1 beside 200 tames. Mates: 19.9 us each either way |
| Moving the sky plug-in's drawing off the drawing thread | Dec 22 2026, hidden rig (`perf-loop record --ab limit`, its `no-sky` run). Leaving the sky out altogether, the most it could give: 12.76 to 12.67 ms at a big base and nothing beside 200 tames. At a base, in the jungle and near creatures 0.8 to 1.1 ms, but the card is the limit there, so most of that is probably the sky's own card work |
| Smaller plant clumps (`foliage.MinInstancesPerOcclusionQuery`, `foliage.OcclusionMaxDepth`) | Dec 22 2026: hidden plants drawn stayed the same (720 and 716 of about 870 in the jungle) |

## Architecture

| Path | Responsibility |
|---|---|
| `ark-render/crates/ark-render` | Client payload (`ark_payload.dll`): perf/menu/browser/HUD/map/wheel/crafting |
| `ark-render/crates/ark-loader`, `ark-loader-abi` | `d3d11.dll` proxy loader & signed hot-reload ABI |
| `ark-render/crates/ark-stream`, `ark-texwire` | Tiny Streaming cache/VFS & BCn texture transcoding |
| `ark-render/crates/{arkfix,arkhook,offpc,ark-net-fast,livemods,modharness}` | Server hooks, hot-swap, fast UDP, live mods & test harness |
| `ark-render/crates/{arkrcon,arkswarm,panel}` | RCON, swarm benchmarks, private server panel |
| `ark-render/crates/dxbc` | DXBC→SPIR-V translator |
| `ark-render/tools/` | Cluster ops (`vps.ts`), benches, mod/asset tooling |
| `games/evolved/` | Ground truth (`arkpdb`, `ark-server-abi`) & pure-Rust `ark-server` crates |
| `helpers/{ark-contracts,ark-metrics,game-toolkit}` | Shared contracts, metrics, typed memory rails |
| `installer/` | Standalone Win32 app (`OpenARK.exe`, `ark-patcher`) |
| `tools/` | Root CLI (`openark.ts`), `check.ts` after-land suite, release & hygiene |

## Commands

```sh
bun tools/openark.ts have <words>  # What already exists (CLIs, crates, overlaps, branches)
bun tools/openark.ts commands       # List all CLI commands
bun tools/openark.ts rust-loop plan # Rust server parity score & next offline batch
bun tools/openark.ts hygiene-check  # Docs, drift, rails, FString & raw-offset gate
bun tools/openark.ts dev            # Live-swap payload into Tiny ARK
door                                # The one check: lands your committed slice on main
bun run check                       # Full suite (runs after landing; by hand too)
bun tools/command-perf.ts           # Slowest recorded commands, builds & gates
bun tools/offsite-backup.ts install # 3-hourly world backup to GCS
```

See [AGENTS.md](AGENTS.md) for hard boundaries and workflow.
