# Mod Suite & Fast VPS Dev Loop

This repo ships two connected workflows built from the shipped ARK: Survival Evolved binaries:
1. **Fast VPS dev/test commands** (`ark wait`, `ark run`, `ark testmap`, `tools/vps.ts`) so server and mod changes are built, loaded into an already-running warm server, and verified in seconds with no sleep loops, no shell quoting layers, and no collisions between parallel work.
2. **A mod creation, packaging, and test suite** (`tools/mod/mod.ts`, `tools/mod/uasset.ts`, `tools/mod/test.ts`, `crates/modharness`) that creates cooked data-only ARK mods in ~10 ms without the ARK Dev Kit and tests mods live against a warm VPS test server in ~1.6–2.5 s. (`mod.ts cook` scripts the Dev Kit's cooker, but no Dev Kit is installed anywhere we can run it; see the routes below.)

## Which route for which mod (Dec 2026)

Everyone who plays here runs our client DLL and our server libraries, so a mod can live in four places:

- **A. Data-only `.uasset`** from `tools/mod` (no Dev Kit): changes what the game's data says.
- **B. ARK Dev Kit** (Unreal editor + cooker): anything with new art, new actors, new maps.
- **C. Server library** (`crates/livemods`, hot-reloaded on a running map): changes what the server does.
- **D. Client DLL** (`crates/ark-render`): changes what a player's game shows and sends. Loads at game start, so each change is a game restart.

C and D talk over the live-mods channel: the server sends `arkmods <text>` through
`ClientRunLocalConsoleCommand`, the DLL answers with `ServerGlobalCommand`
(`crates/livemods/src/players.rs`, `crates/ark-render/src/livemods.rs`). Any text protocol rides on it.

Measured on the VPS unless marked. "Loop" = save a change to seeing it work.

| Mod kind | Route | First version | Loop | How good it can get | Why it isn't faster |
| --- | --- | --- | --- | --- | --- |
| Stack sizes, weights, item stats, engram costs/levels, spawn tables | A | minutes | **0.5 s** (`mod.ts watch`) | Anything a class default or PrimalGameData field says | Nothing left to cut: ~200 ms of it is the engine's own `LoadGameMods` |
| Rates, auto engrams, taming/breeding/XP multipliers, spoil, decay | C (`live_settings.rs`, panel) | minutes | seconds, live on the map | Every value the server keeps in its settings objects | — |
| Map, minimap, waypoints, tribe tracking | **Workshop mod**: Better Map (ReworkedMinimap, 2863707757) | already made | install via the panel | Everything it lists | Check the Workshop before building any feature here |
| Middle-mouse pings (built; below) | C + D | ~1.5 h (mostly finding the game's functions) | server **2.9 s** build + hot reload; client 18 s VPS build + game restart | A label with distance on every DLL player's screen at any range | Client half reloads only with the game; no icon art without route B |
| Gameplay rules: what happens when a player fires, tames, crafts, builds, chats | C (wrap the RPC's exec thunk, `rpc.rs`) | ~1 h per rule | **2.9 s** hot reload | Any server decision: refuse, change, add, reply | Was a map restart (~58 s boot, no dinos) when each hook lived in arkfix; RPC wraps in livemods removed that |
| Gameplay rules inside non-RPC functions (damage, decay, AI ticks) | C via arkfix taps (`taps.rs`) | ~1 h | **~58 s** (map restart: arkfix isn't hot-reloaded) | Same as above, any function | arkfix patches machine code at load; addresses from `pdbscan server linux` |
| Server-run events, bosses, waves, loot drops | C (`SpawnActor` of existing classes, chat/HUD messages) | hours | 2.9 s | Any existing creature, item or structure, placed, scaled, recoloured, with stats set | New creatures/looks need B |
| Creature variants (stats, size, colours, behaviour flags) | C at spawn (`spawns.rs`) or A (`Remap_NPC` data) | hours | 0.5–3 s | Existing meshes and animations only | A new actor subclass needs a `SimpleConstructionScript` only the editor writes (proven: without it `SpawnActor` crashes) |
| HUD/UI additions (text, lines, boxes, existing textures) | D (`UCanvas` calls after `AShooterHUD::DrawHUD`, `pings.rs`) | hours | 18 s build + game restart | Anything `UCanvas` draws; menus and clickable widgets would need input handling we haven't built | DLL reload means a game restart; drawing fed from the server (C) changes in 3 s |
| Tame/death trackers, anything a map mod doesn't cover | C + D (same pieces as pings) | ~hours each, not built | as pings | Server knows every position; the DLL draws them | Same as pings |
| Visual effects, post-processing, colour grading | D (we own the shader translator, `crates/dxbc`) | days, not built | 18 s + game restart | Any screen-space effect | No new materials without B |
| New items, weapons, structures with their own look | B | days | Dev Kit cook (unmeasured) | Anything | The Dev Kit is ~500 GB ([ARK wiki, Modding](https://ark.wiki.gg/wiki/Modding)): doesn't fit the VPS (140 GB free) and can't run on the PC while it's being played on |
| Map edits (terrain, caves) and whole new maps | B (POIs from existing structures/props: C) | weeks | Dev Kit cook (unmeasured) | Anything | As above, plus landscape authoring is hand work |

Not measured: a Dev Kit cook. Nothing in this repo can run one (size above); the only primary
numbers found are the ~500 GB install and, from a Dev Kit automation project's readme, 1–2 minutes
to open one creature Blueprint the first time ([DevKitApi](https://lobehub.com/mcp/opall11-devkitapi)).

## Middle-mouse pings (C + D)

Waypoints, the map and the minimap are the Workshop map mod's (Better Map, ReworkedMinimap
2863707757: double-tap M); we don't build those. Ours is only the ping:

- With the DLL (`crates/ark-render/src/pings.rs`), a middle mouse press asks the game's own ping
  trace (`AShooterPlayerController::DoPingTrace`) where the player looks and sends it to the server.
- The server (`crates/livemods/src/pings.rs`) gives it an id and sends it to every DLL player, who
  sees "<name> pinged  <distance> m" in orange at that spot for 30 s; a new ping from the same player
  replaces the old one, and a player who joins gets the pings still showing.
- Middle mouse is also the game's `FireAbilityC` (a ridden creature's third attack), `ToggleRtsMode`
  and `SpectatorResetBaseSpeed` (DefaultInput.ini). The DLL only reads the key, never takes it, and
  doesn't ping while riding, while the pawn isn't a survivor, or while the cursor shows (any menu,
  including the map mod's overlay).

Not yet proven in game: it waits on a client joining from off the PC.

## Arrow hits the player saw (C + D)

Blood without damage on a wild creature: a bow or crossbow arrow is flown twice. The player's
game flies its own copy (`bSpawnProjectileOnClient`) and plays the blood where that copy strikes;
the server flies its own arrow half a round trip later against its own copy of the creature, with
no lag compensation, and only that arrow does damage. A creature that moved or turned its head in
between, or one far away, is elsewhere on the server, so the server's arrow misses. Melee is not
affected the same way: its blood comes back from the server after the hit counts.

- With the DLL (`crates/ark-render/src/hitreg.rs`), each own arrow that strikes a wild creature
  sends `arkmods hit <class> <where the creature was> <the point relative to it> <bone>`, then,
  for a named bone, where that bone was relative to the creature (so the server can measure how
  far its own copy of the creature differs from the screen; older DLLs leave it off).
- The server (`crates/livemods/src/hitreg/mod.rs`) stays the judge. A claim counts only through one of
  that player's real arrows on the server (an arrow or bolt projectile they fired, landing within
  1.2 s of the claim; one arrow serves one claim), and is refused when that arrow struck the
  creature itself (already counted), struck another character, landed short of the creature
  (something stood in the way), when no living wild creature of that class is within 10 m of where
  the client saw it, or beyond 150 m. More than 8 waiting claims per player are dropped. A claim
  that passes is handed to that same server arrow's `OnImpact` (its first-impact flags cleared, as it already
  landed where the server flew it), so the game's own code applies its
  damage, body-part multiplier and stuck arrow once. Verdicts are counted in
  `<testmap state>/hitreg.json`, one line per claim in `hitreg.jsonl`.
- Rewinding creatures to the shooter's fire time (lag compensation) was the other way: it keeps
  every creature's position and pose near players every tick and sweeps each arrow through that
  history, and still disagrees with the screen wherever the client's smoothing differs. Judging
  only hits a player saw costs nothing per tick and keeps every check on the server.

Proof: `tools/bench/fight.txt` (charging Raptors shot at the head up close, fleeing Parasaurs
from 15-40 m; under 60 s on the warm client), before and after, on a testmap.

Measured on a TheIsland testmap copy, arkfix on as on the live maps (2026-12-07):
- Long fights (charging Raptor's head up close, then Parasaurs from 15-40 m, 6.5 min a run): the
  server counted 10 of 25 arrows the player saw strike before (5 of 18 head shots), 26 of 33 after
  (two runs).
- Every claim the judge saw on the testmap (125, short checks included): 54 the server's own arrow
  had already counted, 24 it had missed and were applied (31% of the hits a player saw that had a
  server arrow), 21 refused because the server's arrow struck another character (Raptors charge in
  a pack), 10 on a creature already dead, 7 with no such creature near where the client saw it
  (early runs also counted dead ones here), 6 with no server arrow in time, 3 blocked short.
- The 50 s `fight.txt` (three runs each) is too short to tell before from after: 24 of 33 before,
  18 of 24 after. It proves the path works, not the size of the gain.

How far the server's creature is from the one on the screen, when a claim arrives (each
`hitreg.jsonl` line: `moved_cm` for where it stands, `pose_cm` for the struck bone relative to
the creature, with its `speed` and send rate `net_hz`; `struck` names what the server's arrow hit
instead). Measured on ~100 hits, 2026-12-07:
- Where it stands: 21 cm median, 1.4 m at p90 (running creatures).
- Its pose: 84 cm median, 1.7 m at p90, about as large for creatures standing still (76 cm) as
  for running ones (114 cm). The server never draws, so it never animates a creature
  (`MeshComponentUpdateFlag` 2, "only when rendered", on every wild creature); forcing it to
  animate creatures within 60 m of a player did not shrink the gap (82 cm), because the two
  sides' animations still play out of step.
- Raptors are sent 7 times a second, Parasaurs 9. Raising creatures near players to 30 shrank the
  gap on running creatures from 1.3 m to 0.85 m and doubled the arrows the server counted on its
  own (5 to 10 of ~22) in one small A/B. That cost was not measured and is paid on every player's
  connection.
- Every "struck another character" checked was another Raptor of the same pack.
So closer syncing narrows the gap but cannot close it; the judge above is what makes the hits
the player saw count.

## Measured loop speed (before vs after)

Measured from this Windows PC to the VPS (`build-box`, 12-core EPYC, 98 ms ping RTT):

| Stage | Before (baseline) | After | Speedup |
| --- | --- | --- | --- |
| Full server boot per test (`TheIsland`) | 129.77–145.65 s | 0 s (warm `modtest` + 45–145 ms live mount) | >1,000x |
| `livemods` 1-file edit build on VPS | 2,679 ms (`--release`) | 434 ms (`--fast`) | 6.2x |
| `arkfix` 1-file edit build on VPS | 2,186 ms (`--release`) | 480 ms (`--fast`) | 4.6x |
| `modharness` 1-file edit build + hot-install | — | 346 ms compile / 1.89 s PC->VPS | — |
| `ark-panel` 1-file edit build on VPS | 20,477 ms (`--release`) | 1,681 ms (`--fast`) | 12.2x |
| SSH upload + build (`tar \| ssh` + separate SSH calls) | 3–5 SSH handshakes (5–10 s) + full mtime clobber | 1 SSH stream, deflated SHA-256 delta (~200 ms unpack) | ~5x |
| Wild dino census inside test harness | 15,049.9 ms (unindexed property walk) | 25.6 ms (cached `UClass*` offsets) | 588x |
| End-to-end warm mod test (Workshop mod `1404697612`) | ~135 s (full server restart + manual checks) | **1.60 s wall** (78.8 ms game thread) | **~84x** |
| End-to-end custom mod edit -> rebuild -> live reload -> verify (`123456789`, no Dev Kit) | ~135 s (+ Dev Kit cook) | **1.84 s wall** (15.5 ms build, 63 ms upload, 0.5 ms unload, 42.8 ms mount, 124 ms game thread) | **~73x** |
| Same, as a mod maker runs it: save `mod.json` under `mod.ts watch` -> PASS/FAIL (5 edits in a row, item stat + mod description each time) | 2.0-2.3 s, and a new mod silently tested the previous mod's game data | **0.51-0.56 s** (one SSH session per watch; ~250 ms game thread, of which ~200 ms is the engine's own `LoadGameMods`) | **~4x**, and correct |

## Durable VPS workflow commands

### On the VPS (`ark` CLI, `/srv/ark/bin/ark`, `crates/panel/src/cli.rs`)

- **Event-driven waits (no sleeps, exits non-zero on crash):**
  ```
  ark wait <map|testmap> ready
  ark wait <map|testmap> stopped
  ark wait <map|testmap> players [--count N | --empty]
  ```
  Streams the unit's systemd journal and server log into one channel, prints startup/player milestones live, and fails immediately with the journal tail if the process exits or hits a fatal error.

- **Admin commands with real output:**
  ```
  ark run <map|testmap|all> <command>
  ```
  Stock ARK `RCONClientConnection::ProcessRCONPacket` only invokes `UShooterCheatManager::ProcessConsoleExec` (never `StaticExec` / `UEngine::Exec`), and several cheat commands early-return when `bIsRCONCheatManager == 1` or write to `GLog` instead of `URCONServer::ClientMessage`, producing `"Server received, But no response!!"`. `ark run` now captures:
  1. Direct RCON replies when present (`ListPlayers`, `SaveWorld`, etc.).
  2. Server log lines flushed during the command (via `inotify`).
  3. In-process game-thread execution (`rcon-exec.req`/`rcon-exec.res`) for `GetAllState`, `GetAll`, `ListDinos`, `GetAllNumbers`, `GetAllTamesNumber`, and any UE4 `StaticExec` command via a custom `FOutputDevice`.
  4. Live dino-census fallback on cluster maps.

- **Isolated named testmaps (own unit, ports, save, log, owner lock):**
  ```
  ark testmap hold <name> [up options]   # up while this command's input is open
  ark testmap up <name> [--owner <who>] [--map TheIsland] [--mods <id,id>] [--livemods <so>] [--no-dinos] [--wait]
  ark testmap down <name> [--purge]
  ark testmap list
  ark testmap status <name> [--json]
  ```
  Allocates a guaranteed-free port triple starting at `7821/27042/32353` (never colliding with cluster maps or legacy units), runs as `ark-test-<name>.service` with `-AltSaveDirectoryName=TestMap_<name>`, and refuses to hijack an already-running testmap. Each testmap holds 2-4 GB of the box's
  RAM, so tie it to its user: `ark testmap hold` brings it up and stops it when its input
  closes (the ssh session, tool run or agent session that started it ends; a killed hold
  stops it too, through systemd `BindsTo`). From an agent session, keep
  `ssh game-server /srv/ark/bin/ark testmap hold <name> ...` running in the background for as long
  as you test. `vps.ts client` and `vps.ts stage` hold theirs. Plain `up` lives until `down`. The VPS firewall opens `7821-7860/udp` (game) and `27042-27061/udp` (query) for them, so a client on the PC can join one (`tools/bench/run.ts --connect <host>:<game port> --query-port <query port>`).

### From the PC (`tools/vps.ts`, zero PowerShell/SSH quoting layers)

```
bun tools/vps.ts exec <script.sh> [args...]          # run a saved script file on the VPS with safe POSIX args
bun tools/vps.ts cmd <program> [args...]             # run one remote command with every arg safely escaped
bun tools/vps.ts build [livemods|arkfix|panel|modharness|all] [--fast|--release] [--testmap <name>] [--test]
bun tools/vps.ts deploy [--dry-run]                  # deploys ONLY committed HEAD (git push ark HEAD:rust-renderer); excludes dirty files
bun tools/vps.ts testmap <up|down|list|status> ...
bun tools/vps.ts wait <map|testmap> ready|stopped|players
bun tools/vps.ts run <map|testmap> <command...>
```

`crates/panel/deploy/post-receive` runs `git checkout -f <new>` and `git clean -fd -e target`, so uncommitted files in a shared working tree can never leak into a deploy.

## Making & testing mods (`tools/mod/`)

### What works without the ARK Dev Kit vs what needs the editor

Verified from `ShooterGameServer.pdb`, `FSteamWorkshop::LoadInstalledMods`, `UShooterEngine::LoadGameMods`, and cooked Workshop mods (`1404697612` AwesomeSpyglass, `1967741708` LethalReusable):

- **Works without the ARK Dev Kit (~10 ms build via `tools/mod/uasset.ts`):**
  Every data-only Blueprint asset in ARK is a cooked 5-export UE4.5 (`ver=404`, `lic=10`, `PKG_FilterEditorOnly`) `.uasset` (`EntryPoint`, `ExecuteUbergraph_*`, `<Name>_C`, `Default__<Name>_C` CDO property stream, `<Name>` Blueprint). Our writer generates byte-exact `.uasset`, `mod.info`, `modmeta.info`, and `<id>.mod` files for:
  - `UPrimalGameData` overrides (`ModName`, `ModDescription`, `AdditionalEngramBlueprintClasses`, `RemoveEngramBlueprintClasses`, `Remap_Items`, `Remap_NPC`, `Remap_NPCSpawnEntries`, `Remap_Engrams`, `Remap_SupplyCrates`, `AdditionalStructuresToPlace`, `AdditionalDefaultBuffs`, `AdditionalDinoEntries`, global multipliers).
  - Custom item subclasses (any `UPrimalItem` CDO override: name, description, weight, stack size, durability, spoil time, rating).
  - Custom engram entries (`/Script/ShooterGame.PrimalEngramEntry`: `BluePrintEntry`, level, points, hidden/auto-unlock flags).
  - Custom spawn-table containers (`UNPCSpawnEntriesContainer` + `Remap_NPCSpawnEntries`).
  - Local unpublished mod testing uses Wildcard's hardcoded local dev mod ID **`123456789`** (`0x75bcd15` in `FSteamWorkshop::LoadInstalledMods`), which bypasses Steam Workshop `UGC_GetItemInstallInfo` natively on both server and client.

- **Needs the ARK Dev Kit editor (`bun tools/mod/mod.ts cook <dir>`):**
  - `AActor` / `APrimalDinoCharacter` / `APrimalStructure` Blueprint subclasses with instanced `SimpleConstructionScript` component hierarchies (proven live: a 5-export Blueprint without `SimpleConstructionScript` crashes `UWorld::SpawnActor` with SIGSEGV).
  - Custom Kismet Blueprint event graphs / custom `UFunction` VM bytecode.
  - Custom 3D Static/Skeletal meshes with cooked PhysX collision & LODs.
  - Custom textures (`UTexture2D` cooked DXT/BC mips) and materials (`UMaterial` HLSL->DXBC shader maps).
  - Custom audio (`USoundWave`) and terrain/sublevel `.umap` maps.

  When the ARK Dev Kit is installed (`ARK_DEVKIT_DIR` or standard Epic Games / Steam paths), `bun tools/mod/mod.ts cook <dir>` invokes `UE4Editor-Cmd.exe -run=cook -targetplatform=WindowsNoEditor+LinuxNoEditor` and packages `dist/<id>.mod` + `dist/<id>/`.

### Commands

```
bun tools/mod/mod.ts new <dir> --id 123456789 --name "MyMod"   # scaffold mod.json with item, engram, dino, tests
bun tools/mod/mod.ts build <dir>                               # compile cooked .uasset + .mod in ~10 ms
bun tools/mod/mod.ts test <dir-or-id> [--testmap modtest]      # upload delta, live-mount/reload, inspect/spawn/census/log check
bun tools/mod/mod.ts watch <dir> [--testmap modtest]           # the edit loop: rebuild + retest on every save of mod.json (~0.5 s)
bun tools/mod/mod.ts cook <dir>                                # script ARK Dev Kit cook for editor-only assets
bun tools/mod/mod.ts inspect <file.uasset|file.mod>            # inspect binary package tables
```

`watch` keeps one SSH session open for its whole run, so a save costs one round trip instead of
a 1.6 s SSH handshake; one-shot `test` still pays the handshake (~2 s total). Every test
rebuilds, uploads only changed files, removes files the build no longer makes, and reloads every
package the build makes, so `mod.json` needs no reload list.

What the engine does that the loop depends on (from `ShooterGameServer.pdb`):
- `UShooterEngine::LoadGameMods` loads the PrimalGameData named in the mod's metadata, which
  `FSteamWorkshop::LoadInstalledMods` reads from `<id>.mod` only when it scans. The default
  online subsystem is the SteamEOSComposite wrapper, which hides the Workshop, so the harness asks
  for the "Steam" subsystem by name and rescans on every mount; without that, a new or renamed mod
  loads the game data from the server's boot scan, or none.
- With no metadata it falls back to the first `*PrimalGameData*` file in `Mods/<id>/`, which is why
  uploads remove stale files.
- Mod packages are loaded as `/Game/Mods/<id>/<file>` and also under `/Game/Mods/<folder>/<file>`
  when the mod's own references name them that way; the reload unloads both.
- The first mounted mod becomes `PrimalGameDataOverride`; later mounts merge into it
  (`UPrimalGameData::MergeModData`).
- Git Bash rewrites `/Game/...` arguments to `C:/Program Files/Git/Game/...`; `test.ts` cuts them
  back to the `/Game/` or `/Script/` root.

### Warm test server (`modtest`) & optional GPU-free client check

- Keep one warm test server for your session (background command; stops when it ends):
  ```
  ssh game-server /srv/ark/bin/ark testmap hold modtest --owner mod-suite --livemods /srv/ark/testmaps/modtest/libmodharness.so
  ```
  `libmodharness.so` (`crates/modharness`) hot-reloads within 0.5 s via `libarkfix.so` (`ARKFIX_LIVEMODS`), runs on the game thread, mounts/reloads mods via `LoadGameMods`, loads classes via `StaticLoadClass`, spawns and destroys real actors via `UWorld::SpawnActor` / `UWorld::DestroyActor`, reads properties and `MyCharacterStatusComponent` stats by UE4 reflection, and runs live wild dino census scans.
- For client-only checks (UI widgets, materials, client-side live mount), pass `--client-headless` to `tools/mod/test.ts`, which joins `testmap:modtest` through `tools/bench/run.ts --renderer headless` (0% GPU, 0 MB VRAM, `FNullDynamicRHI`). Never launch the client on this PC while a game is running.
