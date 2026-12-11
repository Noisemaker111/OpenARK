# The benchmark

A run of the game is one command and needs nobody at the keyboard:

```
bun tools/bench/run.ts <script> [--renderer both|d3d11|vulkan|headless] [--server] [--join]
    [--connect "host:7777?Password=x" --query-port 27015] [--extra "<switches>"] [--map TheIsland]
```

`run.ts` refuses to start while another game or ARK is running, or while the PC's
compute picker (`~/4thwall/tools/compute.mjs pick local-gpu`) reports another session's
GPU job (`--force` overrides), builds the DLL (`--no-build` skips), copies it and the
script (`tools/bench/<script>.txt`, or any path) next to the exe as `d3d11.dll` and
`ark-bench.txt`, and starts:

- client: `ShooterGame.exe <Map>?listen -arkbench -nosplash [-vulkan -savevulkanpsocacheonexit] <extra>`,
  once per renderer;
- client joining a running server (`--connect`): the same but from the main menu, with
  `join <address>` put before the script (so a join password never sits in a script file)
  and `-arkqport=<query port>`, which the DLL asks for the server's mods and Steam id;
- server (`--server`): `ShooterGameServer.exe <Map>?listen?SessionName=...?ServerPassword=<random>?ServerAdminPassword=<random>?RCONEnabled=True?RCONPort=32330 -server -log -NoBattlEye -AltSaveDirectoryName=ArkBench -arkbench <extra>`.

While it runs, it follows `ark-render-diag.jsonl` as the game writes it and prints each
step live: what the game shows, loads, mod downloads, the join, failures. The DLL also
writes, from its own thread every 5 s, `alive` while the game ticks or `busy` with where
the game thread is and how many MB the process has read while it doesn't, so a 2-minute
map load shows as progress. The only "hung" verdict is silence: no event for
`--quiet-after` seconds (default 60). There is no wall-clock limit. When the script quits, fails, or the game exits, the
events, logs, the engine's own log and `summary.json` (milestone times: menu, mods ready,
join sent, in game, in a body) go to `target\bench\<time>-<script>\<run>\`, everything
the DLL made is removed from the game folder (also on Ctrl+C), and a table of results is printed.

One run at a time holds the game folder through `Win64\ark-bench.lock` (created atomically,
holding the runner's pid). A second run refuses while that pid lives, or with `--wait` queues
behind it; a lock whose run is gone is taken over, and leftover cleanup only runs under the
lock. Two threads that both waited on the same ARK exit otherwise launch together and read
each other's events. Waiting runs take turns in arrival order (a ticket each in
`Win64\ark-bench.queue`); without it, threads looping runs kept winning the lock and one run
waited 40 min. `--dll <path>` runs another build of the DLL (a before/after).

`--crash-rejoin` (with `--connect`, script `rejoin`) kills the game the moment it is in a body, so the server
is never told, then runs the script again under the same lock; `--rejoin-after <s>` starts
that rejoin s seconds after the crash. `summary.json` of the rejoin has `crash_to_body`.

`--udp-probe` sends, once a second, a request from a fresh UDP socket to 8.8.8.8 DNS and
to the server's query port, and one from a kept socket, for the whole run; lost replies
print live and go in `summary.json` (`udp_probe`). A new UDP route that loses replies
while an old one doesn't means the PC's router is flooded (the stock server list pinged
every ARK server on the internet and broke new routes, website rejoins included).

`--renderer headless` runs the client on Unreal's own null renderer (`-arkheadless`, see
`src/headless.rs`): the whole game, animation and every draw the renderer issues still
run, but no GPU call reaches a GPU (0% GPU, 0 MB VRAM). It launches hidden with
`-nosound -unattended`, runs at `Idle` priority pinned to the top 4 logical cores, and
does not block on other games or a busy GPU (it still refuses if ARK is already running).
It reports per-thread CPU clock cycles (`gt_mcycles`, `rt_mcycles` via
`QueryThreadCycleTime`, which pause during OS preemption and stay invariant to GPU load),
OS thread CPU time (`gt_cpu_ms`, `rt_cpu_ms`), `cpu_fps`, and deterministic renderer work
counters (`draws`, `queries`, `rhi_calls`). GPU time and driver cost per draw still need
a real D3D11 or Vulkan run.

`--join` measures the client as a player on a server runs it: `run.ts` first starts a
dedicated server from the same install (random name, idle priority; no join password, since the client's `open` passes none, and `-UseOldAuthenticaionTiming`, the exe's own spelling, since `open` sends no Steam login ticket either and the server otherwise refuses with "Invalid authentication token"), waits until its RCON answers, then starts the client with no
map (the client reads no server address from its command line, so it starts in the
main menu) and puts `join 127.0.0.1:7777` and `cmd EnableCheats ...` before
the script, so the client joins and the script's cheats run on that server as admin. A hosting client also runs the
server's game (wild creature spawning, structure decay tagging, AI), which a client on
the VPS never does; compare client changes with `-Join`. On a joining client every step
waits for the controller of the joined game, not the main menu's.

A Windows dedicated server saves into `Saved\SavedArks` and writes its settings to
`Saved\Config\WindowsServer` whatever `-AltSaveDirectoryName` says, so `--join` and
`--server` refuse to start when either exists (a real server's) and remove both after.

For a before/after, `tools\bench\ab.ps1 <script> -B "<switches>" [-A "<switches>"]
[-Renderer headless|d3d11|vulkan] [-Rounds 2] [-Join]` alternates the two sets of launch
options (A, B, A, B) through `run.ts`, then runs `tools\bench\compare.ps1` on them:
every run's row, each side's mean, and per recording the game-thread functions whose
ms per frame moved most (share of the thread x `gt_cpu_ms`, only functions in both
sides' top 30). `compare.ps1 -A <dirs> -B <dirs>` does the same for any runs already in
`target\bench`. Runs differ by about 0.3 ms per frame in character movement alone (wild
creatures wander), so compare means over rounds, not single runs.

A run never sits in a dead state. The log says what the game shows each time it changes
(`bench: the game shows TheIsland, joined to a server, in a body`), and the run stops
itself with `failed <reason>` in the results, which `run.ts` prints in red and exits 1
on (and `ab.ps1` stops on), when:
- the game reports a failed connection or map change (the engine's own
  `HandleNetworkFailure` / `HandleTravelFailure`, with their reason text), or
- a step that waits on the game (`spawn`, `join`, `wait-pawn`, ...) sees nothing change
  for 2 minutes and 600 engine ticks while the game ticks; time the game thread is
  frozen (a blocking load, a handshake) or loading doesn't count, or
- the game goes silent (no event for `--quiet-after` seconds).

A fresh single-player save stops at character creation; the client scripts start with
`spawn`, which presses the creation screen's Spawn (a default character) when there is
no character yet. The first Vulkan run builds the engine's pipeline cache; compare the
second.

## Off the PC

The owner games on the PC, so in-game proofs run on the VPS instead, with nothing
started on the PC but `ssh`:

```
bun tools/vps.ts build dll                 # the DLL, cross-built on the VPS, copied back to target/vps/
bun tools/vps.ts client <script> [--testmap <name>] [--keep] [--no-build] [--extra "<switches>"]
```

`build dll` cross-compiles for `x86_64-pc-windows-msvc` with `rust-lld` and the MSVC
libraries from `xwin splat` in `/srv/ark/xwin`; its build script reads the client PDB
from `/srv/ark/winclient/game` (`ARK_DIR`). `client` builds the DLL, puts
`tools/bench/winclient.ts` (with `winclient.sh` as a 3-line `exec bun` shim) and the script on the VPS, starts testmap `offpc` (The Island,
no mods) unless `--testmap` names a running one, and runs `bun /srv/ark/winclient/winclient.ts run`: the
Windows client under Wine (`/srv/ark/winclient/prefix`, Wine's null display and sound
drivers, so no X server) in a `systemd-run --user` job with 5 GB of RAM and no swap (it
peaks at 3.4 GB in a modded The Island), so a runaway client is killed instead of pushing
the live maps into swap. Up to 4 clients run at once, one per testmap, each in its own slot
(`/srv/ark/winclient/slots/<n>`: its own Wine prefix and game folder). The script is joined to the testmap (`join` and `cmd EnableCheats` are put
before it, and its `{admin-password}` is filled in), the steps print as they happen, and the results come back to
`target/bench/<time>-<script>/offpc/`. A run that goes 90 s without an event is a hang.

What makes it work without a second copy of the game:
- The game files are the server install's (`/srv/ark/server`), which are the client's
  minus mesh, texture and sound data; `bun /srv/ark/winclient/winclient.ts setup` links them into
  `/srv/ark/winclient/game` and adds the client exe, PDB, config folders and global
  shader caches, copied once from the PC by `bun tools/vps.ts client-sync` (470 MB).
- `-arkoffpc` (see `src/headless.rs`) makes the client live with those files: no
  seek-free loading (`GAllowSeekFreeLoading`; else it quits on the client-only
  `SeekFreeContent` packages), no scene components, mesh GPU buffers, scene captures or
  canvas tiles, no streamed sounds, no Workshop subscription walk. `-arknosample` turns
  off the 1 ms sampler, which doubles a load under Wine.
- Steam is the Goldberg emulator (`steam_api64.dll` in the client's folder only), so
  Jon's Steam login is never used. Its mods are the server's Workshop downloads, listed as
  subscribed in `steam_settings/mods/<id>`; the game installs them into the client's own
  `Content/Mods` (all 4 in 6 s). Steam rejects the emulator's ticket, so a testmap only
  keeps that client when made with `ark testmap up <name> --offpc-client`, which preloads
  `bin/liboffpc.so` (crates/offpc, never on a live map): it empties the failed-ticket list
  before `AShooterGameSession::Tick` closes those connections, and waits 30 minutes for a
  first join (the client sends nothing during its 6-minute load).
- Prefer `bun tools/vps.ts warm up --map <Map>` (or `--pc` on an idle PC) + `bun tools/vps.ts prove <arkfix|livemods|mod>` over cold `vps.ts stage`: both server (`arkfix`/`livemods`/mods) and client stay warm in the world so each edit proves in ~3–5 s instead of reloading. `warm-up` defaults to `-onethread` under Wine so cold loads avoid `wineserver` contention.

Its timings are Wine's on a shared 12-core VPS, not the PC's (a modded The Island takes
6 minutes to load, against 64 s for the server): use it to prove behaviour
(joins, hits, rejoin, staging), and the PC's `run.ts` for speed numbers.

## Scripts

| Script | What it measures |
| --- | --- |
| `quick` | All-in-one fast client check (one map load, 10 s windows): `empty`, `base-3000` (3,000 metal pieces), and `tames-300` (240 dodos + 60 rexes). Designed for `--renderer headless` while gaming. |
| `spawn-point` | 60 s where the player stands, at noon; logs the position (`where`) for pinning later scripts. |
| `base` | Fps as a base grows: 0, 500, 1,500, 3,000 metal floors and walls spawned 30 m ahead. Cleans up. |
| `tames` | Fps as tamed creatures pile up: 0, 50, 150, 300 dodos and rexes. Cleans up. |
| `server-idle` | An empty dedicated server for 120 s. |
| `server-save` | A world save on the dedicated server, sent over RCON. |
| `server-list` | The in-game server list (Join ARK) from the main menu: time until our server is listed (`ours_listed`, `server_found` milestones), then, 10 s later, scrolling to 400 rows (`browser_scrolled`; `list_paused`/`list_more` log lines say when Steam was asked), and its game-thread cost (`browser_stream` lines in the log). Run with `--menu --while-gaming --udp-probe`. |
| `attack-melee`, `attack-bow` | Hit registration on a server: 20 punches (or bow shots from 6 m) at a wild level-30 Triceratops held still by `LeaveMeAlone`, and how many the server applied. Join a test map with `--connect`, `--query-port` and `--admin-password` (the script's `{admin-password}`); the result line is `result name=attack attempts= applied= damage=`. |
| `attack-wild` | The same 20 punches at whatever wild creature the map itself spawned or loaded from its save, nearest first: run it on a testmap made `--from-save` a live map. |
| `crossbow-reload` | Kiting shoot+reload reliability against a wild Bronto: 50 crossbow + tranq arrow cycles, 20 longneck + tranq dart cycles, and 20 bow + tranq arrow cycles; measures stuck episodes (`clip=0`, `Idle`, reload refused for `>=1 s`) and how long the client stays locked. |
| `fight` | Bow hits as players hunt, on open ground inland, in under 60 s: three wild Raptors that run at the player and bite, 20 s at their heads up close; three wild Parasaurs that graze and flee once hit, 25 s from 15-40 m. Every arrow the client saw strike it is logged with the body part and distance and whether the server applied it; the result line is `result name=fight ... struck= struck_applied= head_struck= head_applied=`. Same runner line as `attack-melee`. |

Format (parsed by `crates/ark-render/src/bench_script.rs`; `benchcheck` parses every
script offline):

| Step | Meaning |
| --- | --- |
| `wait-world` | Until a map is loaded and ticking. Client and server. |
| `wait-controller`, `wait-pawn` | Until the local player exists / is in the world. Client only (skipped on the server). |
| `spawn` | `wait-pawn`, but with no character yet it presses character creation's Spawn (`ServerRequestRespawnAtPoint`, default character, first region). Client only. |
| `wait-menu`, `open-browser`, `find-server <name>`, `scroll-list <rows>` | Until the main menu shows; open the server list; until a server whose name contains `<name>` is listed; scroll the list to its end, as a player dragging the scrollbar, until `<rows>` rows are on it. Client only. |
| `wait <s>` | Real seconds. |
| `cmd <command>` | A console command: typed by the local player on the client, sent over the server's own RCON as admin on the server. Every cheat and admin command works. |
| `look <pitch> <yaw>`, `where` | Set the camera; log position and view. Client only. |
| `use-slot <0-9>` | Press hotbar key 1..0 (`AShooterPlayerController::OnUseItemSlot<N>`): equips what is there. Client only. |
| `equip <name>` | Use the newest inventory item whose name contains `name` (`ServerRequestInventoryUseItem`) until the held weapon matches (`item:weapon` matches item and spawned weapon separately); `equip Fists` puts the held weapon away. Client only. |
| `attach-ammo <ammo> <weapon>` | Drag the newest inventory item matching `ammo` onto `weapon` (`ServerRequestInventoryUseItemWithItem`). Client only. |
| `drop-all` | Drop all items from the player's inventory (`ServerRequestDropAllItems`) so weight never accumulates across runs. Client only. |
| `reload`, `weapon-state` | Press Reload on the local pawn (`AShooterCharacter::OnReload`); log the held weapon's clip, reserve ammo, state and reload flags. Client only. |
| `shoot-reload <n> <range cm> [hold s] [delay s] [name] [kite]` | `n` rapid shoot+reload cycles against the nearest living wild creature matching `name` (`delay < 0` tests auto-reload; optional `kite` turns, sprints forward via `SetRunning`/`MoveForward`, stops, and shoots right past the client's 0.25 s sprint cooldown). Logs every `shoot_reload_round`, `weapon_stuck` (`>=1 s` empty & reload refused), and `shoot_reload_result`; unsticks hard-stuck weapons after 6 s via weapon swap so later rounds run independently. Client only. |
| `attack <n> <range cm> [hold s] [name]` | `n` rounds: `cheat SetPlayerPos` next to the nearest living wild creature whose name contains `name` (range from its capsule), face it, hold fire for `hold s` (default 0.15; a bow needs ~1), read its health as replicated 1.6 s later. Each round is an `attack_round` event with how far the target was at the press and how far it moved by the read (a punch reaches about 1.1 m from the player's centre); the step ends with `attack_result` and a `result name=attack` line. Fails if the teleport never lands (cheats off). Client only. |
| `fight <secs> <reach cm> [hold s] [name] [head] [from=<cm>]` | A fight as a player has it for `secs`: face the nearest living wild creature named `name` (its head bone with `head`) every frame, lead it by its speed and aim above it by the drop the arrows' own flights measured, and fire whenever it is within `reach` (and at least `from` away, stepping back when it comes closer). Each own arrow that struck it waits up to 2 s for the replicated health to drop; the step logs what the arrows struck, the applied share by body part and range, and a `result name=fight` line. An empty bow is reloaded as R does. `equip` skips broken items, so a saved character's worn-out bows are never picked. Client only. |
| `measure <name> <s>` | Record for that long. Same as `begin <name>`, `wait <s>`, `end`. |
| `begin <name>` ... `end` | Record everything between, so commands can run inside a recording. |
| `quit` | Close the game or server. |

## What a recording holds

Appended to `ark-bench-results.txt`, one block per recording, ending in a `result` line
of `key=value` pairs that `run.ts` turns into the table.

| Field | Meaning |
| --- | --- |
| `exe` | `client` or `server`. |
| `tick_hz` | Engine ticks per second. |
| `tick_ms_mean`, `tick_ms_p50`, `tick_ms_p99`, `tick_ms_max` | Work per tick: time inside `UGameEngine::Tick` (the engine's frame-rate sleep is outside it). On the server this is the simulation cost. |
| `cpu_cores` | CPU time of the whole process (all threads) per second of wall time. |
| `gt_cpu_ms`, `rt_cpu_ms` | CPU time the game thread and the render thread used per engine tick (from the OS, so priority and other load don't change it). |
| `gt_mcycles`, `rt_mcycles` | Exact CPU clock cycles (millions) executed by the game thread and render thread per tick (`QueryThreadCycleTime`; pauses during preemption and stays invariant under heavy GPU or background CPU load). |
| `hosting` | `false` when the client joined a server (`-Join`), so no server work is in its numbers. |
| `cpu_fps` | `1000 / max(gt_cpu_ms, rt_cpu_ms)`: the frame rate the CPU allows. With `--renderer headless` this is the number to compare. |
| `ram_mb`, `private_mb` | Working set and committed private memory at the end. |
| `renderer` | `d3d11`, `vulkan` or `null` (headless) (client only, as are the fields below). |
| `fps_median`, `ms_p50`, `ms_p95`, `ms_p99` | Frame time from frame to frame at the renderer. |
| `game_ms`, `render_ms`, `gpu_ms` | The engine's own `stat unit` numbers, averaged; the block also says how often each was the slowest. |
| `draws`, `queries`, `rhi_calls` | Deterministic renderer work per frame: draw calls, hardware occlusion query reads (`RHIGetRenderQueryResult`), and total RHI calls. |
| `mergeable` | Draws per frame whose only change since the previous draw was per-object constants: the ceiling for instancing. |
| `rhi_ms` | Time inside the renderer's methods per frame. |

After the result fields the block lists the 30 hottest functions on the game thread
(and the render thread on the client), inclusive and exclusive, from a 1 kHz sampling
profiler (`src/sampler.rs`) named through the PDB, then the call tree: each function's
share of the thread, and under it what it calls directly, down to 1%. Chains with one
child are shown on one line (`A > B > C`). A function called from several places is
expanded once, under the first, with its total from all of them. Names come from the
PDB's public symbols, so a static function shows as the public one before it (`+0x..`).

A recording also lists our game-thread replacements (`cpufix.rs`): calls, how many ran
the game's original code, and how many of those the replacement should have answered.
