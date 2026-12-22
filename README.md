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
