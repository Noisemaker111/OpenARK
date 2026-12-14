# OpenARK

## Play ARK: Survival Evolved on Windows

Visit [openark.noisemakerjon.com](https://openark.noisemakerjon.com/) and choose **Download for Windows** to get [OpenARK.exe](https://openark.noisemakerjon.com/OpenARK.exe). Version v0.1.0 has passed isolated installation and removal checks. Windows may show an unknown publisher warning. Gameplay verification is pending.

In the current checkout, choose **Home → Tiny Install → Install** (or **Servers → Join**). Tiny's files come from Steam itself, unlocked by your own Steam account: no sign-in in OpenARK and no game files hosted by OpenARK. If full ARK is installed, Tiny copies its startup files, settings and keybinds into a separate folder and then offers (never forces) to uninstall the full game. If ARK was never downloaded, the launcher walks you through starting ARK's install in Steam, tells you when to stop it, then downloads only the startup files from Steam's servers. Turning Tiny off keeps saved files.

For the regular Steam install, close ARK and Steam, then choose **Install OpenARK**. Use **Home** to install or uninstall OpenARK and manage automatic app updates. **Servers** searches your recent servers and the configured cluster by map or name. **Mods** searches the Steam Workshop. Select a mod for details or use its Steam button to manage subscriptions. Launches require BattlEye off.

Tiny starts with a measured 324 MB starter. The new client keeps downloaded assets across restarts and ignores old cache limits. Saving pauses near 1 GiB free. A changed catalog or damaged index can require downloading assets again.

Run `bun run bench` for a read-only Steam scan and all 13 maps in `target/tiny-bench/simulation.html` and JSON. Use `--sample` without Steam or `--list` for tab-separated metric names and values. Each cold scenario models menu, spawn, nearby play, flight and one pass through the attributed files. The replay estimates assume a restart with the same assets and show how read order affects reuse. The [download simulator](https://openark.noisemakerjon.com/simulation) uses a bundled inventory. Starter network bytes, shared assets beyond startup, mods, saves and logs are outside the model.

Run `bun run bench --route PATH` with a local map file such as `A1_Near.umap` (at least 8 MiB, Rust required) for a scripted local return trip. It reads a sample into temporary storage, saves the downloaded blocks, restarts the streaming client and checks every returned byte. See `target/tiny-bench/return-trip.html` and its JSON for actual asset transfers in this test. Gameplay and internet speeds are outside this test.

For recorded runs use `bun run bench --diag PATH` with the client's `ark-render-diag.jsonl` for compressed payload and catalog deltas through menu, spawn and exit. For a separate per-second graph use `--trace PATH` with one JSON object per line such as `{"map":"TheIsland","stage":"flight","second":0,"downloadBytes":500000,"diskBytes":458356240}`. Include idle seconds, consecutive from zero, with incremental download bytes and current folder size. The client milestone log alone cannot supply these samples.

One small Win32 app (`OpenARK.exe`, `installer/`) for **ARK: Survival Evolved (ASE, UE 4.5)** only:

- **Client performance, menu/browser/join fixes:** signed `d3d11.dll` proxy loader + hot-swappable `ark_payload.dll` (`ark-render/crates/ark-render`), installed reversibly into `ShooterGame/Binaries/Win64/`.
- **Custom in-game UI:** HUD, map/minimap, pings, and join overlay shipped in the same payload (`hud/`, `map/`, `pings.rs`, `join_overlay.rs`).
- **Low-RAM bare-metal dedicated servers:** `147.135.6.166`, 6 ASE maps, driven by `ark-render/tools/vps.ts` plus the server crates below.
- **ASE Tiny Streaming (small separate-folder install; everything streamed stays on disk; never modifies a Steam install):** `ark-stream` (Zstd content-addressed chunk server + local cache + UE4 virtual file adapter) with `ark-texwire` (Texture2D extraction/BCn transcode/wire codec).

## What OpenARK does

One row per job, client and server. `openark` is `bun tools/openark.ts`. `openark vps` runs `ark-render/tools/vps.ts` from this PC over SSH. `ark` is the server's own command on `147.135.6.166` (reach it with `openark vps sh --cmd "ark ..."`; `promote`, `release`, `staging`, `rollback`, `gate`, `testmap`, `wait` and `run` also forward as `openark vps <sub>`). `OpenARK.exe` commands also run as MCP tools (`OpenARK.exe mcp`). The website is the panel `ark serve` runs. "Not proven live" means tests pass but no real run is recorded. `openark hygiene-check` fails if a path or command here stops existing.

| Side | Task | How | Code |
|---|---|---|---|
| Client | Install, check or remove the patch on a Steam install | App **Home → Install OpenARK**; `OpenARK.exe install`, `OpenARK.exe verify`, `OpenARK.exe repair`, `OpenARK.exe uninstall` | `installer/src/api/install.rs`, `installer/src/patcher` |
| Client | Tiny install in a separate folder from Steam's CDN (clean-machine test pending) | App **Home → Tiny Install**; `OpenARK.exe tiny status`, `OpenARK.exe tiny install` | `installer/src/api/tiny.rs`, `helpers/steam-content`, `ark-render/crates/ark-stream/src/steam_origin.rs` |
| Client | Tiny streaming, saved blocks and download stats | Automatic in Tiny; `OpenARK.exe stream-stats`; model: `bun run bench` | `ark-render/crates/ark-stream/src/cache.rs`, `ark-render/crates/ark-render/src/loadfix/stream_file.rs`, `installer/src/api/logs.rs`, `tools/tiny-bench.ts` |
| Client | Find and join a server, with password (admission not proven live) | App **Servers → Join**; `OpenARK.exe servers`, `OpenARK.exe join` | `installer/src/api/servers.rs`, `installer/src/api/launch.rs`, `ark-render/crates/ark-render/src/bench/autojoin.rs`, `ark-render/crates/ark-render/src/join_overlay.rs` |
| Client | Get the server's Workshop mods before joining | Automatic on Join; `OpenARK.exe mods status`, `OpenARK.exe mods install` | `installer/src/api/mods.rs`, `installer/src/workshop_install.rs`, `helpers/steam-content/src/steamcmd.rs`, `ark-render/crates/ark-render/src/modsync.rs`, `ark-render/crates/ark-render/src/mod_panel.rs` |
| Client | See what a running game is doing and why it closed | App message line; `OpenARK.exe game status`, `OpenARK.exe logs` | `installer/src/game_watch.rs`, `installer/src/api/logs.rs`, `ark-render/crates/ark-render/src/diag/mod.rs` |
| Client | Drive the game from a script or agent (end-to-end run pending) | `OpenARK.exe game state`, `OpenARK.exe game join`, `OpenARK.exe game console`, `OpenARK.exe game settings`; `openark agent-e2e` | `ark-render/crates/ark-render/src/agent.rs`, `installer/src/api/game_agent.rs`, `helpers/ark-contracts/src/agent.rs`, `tools/agent-e2e.ts` |
| Both | Put the current source live everywhere it runs, without a restart; ends with a target, version, state (live, pending, restart-needed, skipped, failed), time and reason table (live on Tiny and one empty map: Tiny 4.1 s, map 10.8 s, a new server build 22.4 s through the gate) | `openark dev` (Tiny); `--full` adds the Steam install (Jon's go); `--server <maps>` adds server maps (build, staging gate, hot-swap; with players on too; a change a hot swap can't apply goes through the seamless handover, Stage 44) | `tools/dev.ts`, `ark-render/crates/ark-loader/src/local_swap.rs`, `ark-render/tools/vps/live.ts`, `ark-render/crates/arkfix/src/hotswap.rs` |
| Client | Name a UE4 crash (Saved/Logs crashstack + dump, frames from the PDB) | `OpenARK.exe game crash`; `OpenARK.exe game status` shows Crashed | `installer/src/api/game.rs`, `installer/src/game_watch.rs` |
| Both | Look up game, server and payload symbols from the PDBs (names, RVAs, struct fields) | `openark pdb where`, `openark pdb client sym <rva>`, `openark pdb payload sym <rva>`, `openark pdb server search <name>` | `tools/openark-pdb.ts`, `games/evolved/arkpdb/src/bin/pdbscan.rs` |
| Both | Show the file-size and doc rules and record a justified size raise | `openark hygiene-check --rules`, `openark hygiene-check --raise --why "<reason>"` | `tools/openark-hygiene-rules.ts` |
| Client | Roll back a payload that crashes at boot | Automatic | `ark-render/crates/ark-loader/src/lifecycle.rs`, `ark-render/crates/ark-loader/src/verify.rs` |
| Client | Performance, load and menu fixes; turn one off | Automatic; `ARK_OPT_DISABLE` names fixes to skip | `ark-render/crates/ark-render/src/opt_registry.rs`, `ark-render/crates/ark-render/src/cpufix`, `ark-render/crates/ark-render/src/loadfix`, `ark-render/crates/ark-render/src/browserfix` |
| Client | HUD, map, pings and the in-game mod download panel | Automatic; panel toggle in App **Home** | `ark-render/crates/ark-render/src/hud`, `ark-render/crates/ark-render/src/map`, `ark-render/crates/ark-render/src/pings.rs`, `ark-render/crates/ark-render/src/mod_panel.rs` |
| Client | Radial wheels (on by default; `ARK_OPT_DISABLE=wheel` turns them off): hold middle mouse for the YOU side (ping, map, light, name tags) and the DINOS side (follow, stay, move here, stances), every slice with ARK's icon; aiming at your own tame shows its stock commands; hold R to switch ammo and keep the weapon in hand | Automatic; `OpenARK.exe game action wheel:ammo:1` (also `wheel:commands`, `wheel:tame`, `wheel:status`); server proofs `openark sim run tame-orders --testmap <name> --json` and `openark sim run wheel-ammo ...` | `ark-render/crates/ark-render/src/wheel`, `tools/sim/scenarios/tame-orders.ts`, `tools/sim/scenarios/wheel-ammo.ts` |
| Both | Crafting uses both sides of an open inventory: a station also takes the crafter's resources, and a craft in your own inventory also takes the open container's (box, vault, dino, station); counts show combined, refused crafts give back exactly what moved | Automatic on our servers; proof `openark sim run craft-two-way --testmap <name> --json` | `ark-render/crates/livemods/src/crafting`, `ark-render/crates/ark-render/src/crafting`, `tools/sim/scenarios/craft-two-way.ts` |
| Client | Update the app | Prompt at launch; `OpenARK.exe update check`, `OpenARK.exe update install`; a running ARK swaps the new payload in live (`OpenARK.exe update live`) | `installer/src/releases.rs`, `installer/src/api/update.rs`, `installer/src/payload_release.rs` |
| Both | Release: payload-only (~40 s, no exe/site, app Update swaps it into a running game) when no exe input changed, else a full app release. Both stop first unless every real-use scenario passed on these files | `openark land`, then `openark app-release` (Jon's go) | `tools/land.ts`, `tools/app-release.ts`, `tools/accept/gate.ts`, `.github/workflows/release.yml` |
| Client | Prove a change in real use before it ships: an agent-owned ARK (own folder, own settings, hidden desktop, safe while Jon plays) boots, clicks and joins an empty map; each scenario passes only on the game's own log and events | `accept status`, `accept run [<id>]`; the rig: `bun tools/accept/rig.ts status` (also `prepare`, `install`, `up`, `down`) | `accept.json`, `tools/accept/rig.ts`, `tools/accept/scenarios.ts`, `installer/src/api/process.rs` |
| Both | Add or remove a Workshop mod while maps run; players get it without a restart or leaving the game (cluster-wide by design; Tiny downloads it via anonymous SteamCMD), and the map then hands over by itself to a server that boots with it, so the mod's world init runs too (e.g. Shiny's `ShinyCCA` world singleton, which only a boot spawns) | Website Mods → Save (`PUT /api/settings`): stages it, installs it, writes `maps/<map>/live-mods.txt`, the map mounts it and sends clients `arkmods`; `ark serve` then hands the map over (players move, nothing lost); `ark boot-mods [<map>]` shows each map's boot mods against its live ones. Gate by hand: `openark vps stage mod <id> --map <Map>`, then `openark vps promote mod <id>`. Proof: `openark sim run live-mod-add --testmap <name> --json` | `ark-render/crates/panel/src/routes/settings.rs`, `ark-render/crates/panel/src/modinstall.rs`, `ark-render/crates/panel/src/handover/boot_mods.rs`, `ark-render/crates/livemods/src/plan.rs`, `ark-render/crates/livemods/src/sync.rs`, `ark-render/crates/livemods/src/post_mount.rs`, `ark-render/crates/ark-render/src/livemods.rs`, `ark-render/crates/ark-render/src/mod_disable.rs`, `tools/sim/scenarios/live-mod-add.ts` |
| Both | Hit registration players can see | Automatic | `ark-render/crates/ark-render/src/hitreg.rs`, `ark-render/crates/livemods/src/hitreg` |
| Server | Change server settings live | Website Settings → Save (`PUT /api/settings`): writes the ini files and `live-settings.kv`, sends `ForceUpdateDynamicConfig`, waits for the map's receipt | `ark-render/crates/panel/src/routes/settings.rs`, `ark-render/crates/panel/src/server.rs`, `ark-render/crates/livemods/src/live_settings/mod.rs` |
| Server | Do anything an owner can (maps, players, settings per map or cluster, mods, logs, backups, test maps, stage/promote) from one command table: HTTP `/api/v1`, `ark` CLI and MCP are generated from it (panel deploy pending) | `openark server settings set`, `openark server token-sync`, `ark players` | `ark-render/crates/panel/src/api`, `tools/server-mcp.ts` |
| Server | Cluster status, start, stop, players, chat | `ark`, `ark start <map>`, `ark stop <map>`, `ark restart <map>`, `ark players`, `ark say <message>`, `ark logs <map>` | `ark-render/crates/panel/src/api/cli.rs`, `ark-render/crates/panel/src/server.rs` |
| Server | Run an admin command with its output | `openark vps run <map> <command>` | `ark-render/crates/arkrcon/src/lib.rs`, `ark-render/crates/panel/src/api/cmds/cluster.rs` |
| Server | Ship server libraries: staging copy, empty-map canary, then every map | `openark vps ship`, `openark vps stage all --map <Map>`, `openark vps promote all`, `openark vps gate status` | `ark-render/tools/vps/ship.ts`, `ark-render/tools/vps/stage.ts`, `ark-render/crates/panel/src/gate/stage.rs`, `ark-render/crates/panel/src/gate/promote.rs`, `ark-render/crates/arkfix/src/hotswap.rs` |
| Server | One release of panel, 6 maps and client payload | `openark vps release prepare`, `openark vps release status` | `ark-render/crates/panel/src/gate/release.rs` |
| Server | Roll back | `openark vps ship rollback`, `openark vps rollback <map>`, `ark restore-map <map>` | `ark-render/tools/vps/ship.ts`, `ark-render/crates/panel/src/gate/rollback.rs` |
| Server | Back up and restore worlds | `ark backup`, `ark backups`, `ark restore-map <map>` | `ark-render/crates/panel/src/server.rs` |
| Both | Every player ends up on the current client: the panel keeps its payload feed on the latest GitHub release (every 10 min), maps tell a client on an older payload `payload v<N>`, the client swaps to it live (old loaders fetch it; OpenARK's payload stages it for the loader's local swap when the game folder has ShooterGame.pdb), and a client still behind 45 s later gets one HUD line saying what to click; `ark players` shows each player's client version (owners also see its game folder) | Automatic; `ark client-feed` moves the feed now; proof `openark sim run client-skew --testmap <name> --json` | `ark-render/crates/panel/src/client_feed.rs`, `ark-render/crates/livemods/src/sync.rs`, `ark-render/crates/ark-render/src/self_update.rs`, `ark-render/crates/ark-loader/src/updater.rs`, `ark-render/crates/panel/src/routes/client.rs`, `tools/sim/scenarios/client-skew.ts` |
| Server | Server performance fixes, swapped into running maps | Automatic in `libarkfix.so`; ship with `openark vps stage arkfix <so> --map <Map>`; this checkout's arkfix + livemods live on running maps, players on, with `openark vps live --maps <Map>` or `openark dev --server <Map>`; a map whose host cannot hot-swap goes through the seamless handover instead (`openark vps live handover <Map>`: new server in the background, players moved over, nothing lost) | `ark-render/crates/arkfix/src/lib.rs`, `ark-render/crates/arkhook/src/lib.rs`, `ark-render/crates/ark-net-fast`, `ark-render/crates/livemods/src/handover.rs`, `ark-render/crates/panel/src/handover/switch.rs` |
| Server | Isolated test servers | `openark vps testmap up <name>`, `openark vps wait <name> ready`, `openark vps testmap down <name>` | `ark-render/crates/panel/src/testmap`, `ark-render/crates/modharness` |
| Client | Agents read every ARK screen/dialog, click and fill it, and follow game events (screens, dialogs, connect, death, crash) | `OpenARK.exe game ui`, `OpenARK.exe game events` | `installer/src/api/game_agent/events.rs`, `installer/src/game_watch/events.rs`, `ark-render/crates/ark-render/src/agent` |
| Client | OpenARK chat: ARK look, sticks to bottom, colors and markdown (opt `chat`, off by default, not proven live) | Automatic once enabled | `ark-render/crates/ark-render/src/chat` |
| Both | Opt-in diagnostics (off by default): scrubbed crash/join/hitch reports to the panel (ingest staged, not deployed) | App Home switch "Send diagnostics" | `installer/src/diagnostics`, `tools/diag-reports.ts` |
| Server | Benchmarks and RAM | `openark vps bench-testmap --map <name>`, `openark grind`, `openark ram` | `ark-render/tools/vps/bench-testmap.ts`, `ark-render/crates/arkswarm`, `ark-render/tools/ram-audit.ts` |
| Server | Tiny origin (loopback synthetic fixture only; no public origin) | `openark vps stream-service status`, `openark vps stream-origin status` | `ark-render/tools/vps/stream-service.ts`, `ark-render/tools/vps/stream-origin.ts`, `ark-render/crates/ark-stream/src/http_serve.rs`, `ark-render/crates/livemods/src/stream_origin.rs` |
| Server | Anti-cheat (read-only) | `ark vigil status` | `ark-render/crates/livemods/src/vigil.rs` |
| Server | Update the server files | `ark update` | `ark-render/crates/panel/src/server.rs` |

## Architecture

| Path | Responsibility |
|---|---|
| `ark-render/crates/ark-render` | ASE client payload (`ark_payload.dll`): perf/menu/browser/join fixes, HUD/map/pings, streaming client config (`stream_config.rs`) |
| `ark-render/crates/ark-loader`, `ark-loader-abi` | `d3d11.dll` proxy loader and signed hot-reload ABI (`LoaderHostV1`) |
| `ark-render/crates/ark-stream` | Tiny Streaming server/cache/VFS for ASE |
| `ark-render/crates/ark-texwire` | Texture2D extraction, BCn transcoding, wire codec for streaming |
| `ark-render/crates/{arkfix,arkhook,offpc,ark-net-fast,livemods,modharness}` | Server-side fixes, hooks, off-PC tooling, fast UDP, live Workshop mods + mod test harness |
| `ark-render/crates/{arkrcon,arkswarm,panel}` | RCON, swarm/bench helpers, private server panel |
| `ark-render/crates/dxbc` | DXBC→SPIR-V translation for the payload's Vulkan path |
| `ark-render/tools/` | ASE ops: `vps.ts` (cluster ship/ops), `bench/`, `mod/`, `livemod/`, asset/SDK/map tooling |
| `games/evolved/` | ASE ground truth: `arkpdb` (`ShooterGame.pdb` queries, compact symbols, Linux map index) + `ark-server-abi` (Linux `ShooterGameServer` offsets/ABI) |
| `helpers/ark-contracts` | Shared typed contracts across crates |
| `helpers/ark-metrics` | Typed metric catalog, flags, and logging sink |
| `helpers/game-toolkit` | Typed game-memory rails (`GamePtr`, hooks, `fix!`) — raw pointer work belongs here or in `games/` |
| `installer/` | Standalone Win32 companion app (`OpenARK.exe`, `ark-patcher`): reversible patcher + Tiny Streaming install |
| `tools/` | Root CLI (`openark.ts`, hygiene/ops): commands, `hygiene-check`, release, worktree pruning; `check.ts` + `gate/` is the one test gate |

## Commands

```sh
bun tools/openark.ts commands       # List all CLI commands
bun tools/openark.ts hygiene-check  # Verify 3-file root docs & <=1,000-line modules
bun tools/openark.ts dev            # Live-swap the payload into the running Tiny ARK (--server <maps>: also hot-swap server maps)
bun run check                       # The one test gate: every *.test.ts, every Rust test binary, tsc, lints (CI runs it on Linux)
bun tools/offsite-backup.ts install # Put the 3-hourly world copy to Google Cloud Storage on the server host (run, list, restore on the host)
```

See [STATE.md](STATE.md) for current status and open items, and [AGENTS.md](AGENTS.md) for contributor/agent rules.
