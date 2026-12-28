# OpenARK

**ARK: Survival Evolved (ASE, UE 4.5)** server, client and public desktop app in **Blood**, built from the real game's files. The Blood server is meant to run Jon's live maps. The repository also holds the live cluster panel and frozen compatibility shims for stock `ShooterGame.exe` and `ShooterGameServer`.

Download: [openark.noisemakerjon.com](https://openark.noisemakerjon.com/)

Everything for OpenARK is in this one repository, [Noisemaker111/OpenARK](https://github.com/Noisemaker111/OpenARK).

## Goals

- **A Blood server.** Stock ARK players join and play normally, mods included, far lighter than stock, eventually good enough for Jon's live maps.
- **A Blood client.** Identical to stock at the same settings, with big real FPS gains.
- **The public desktop app,** with Mod Studio as a slice of that same client.

And for all of it:

- Copied from the real game's files, never invented.
- All Blood, with no hidden C or Rust.
- Speed only counts when the comparison is fair.

## Score

A score is what a locked scorer prints after replaying recordings of the real game. Builders' own tests and notes are not a score.

- **OpenARK server:** trunk's newest score is on the [`score` branch](https://github.com/Noisemaker111/OpenARK/tree/score) (`bun truth/score.ts`, locked, the same on the PC and both build servers)
- **OpenARK client:** 156 of 182 recorded features match (`bun truth-pack/score.ts`, locked — self-reported `render_passes.*` booleans removed, isolated `--no-cache` build enforced on `--no-cache` and `--base`, and real pixel-parity checks across all 6 world scenes, `home-inventory` UI, and 3 held-out scenes: `13/13` RTs, `39/39` cbuffers, `30/30` geometry, `24/36` visual parity, `5/8` HUD/inventory, `8/8` cross-scene, `37/48` held-out)

What a player can download today is [release v0.1.20](https://github.com/Noisemaker111/OpenARK/releases/latest), `OpenARK.exe` for stock ARK. Its Blood replacement in `openark-blood-ui/` is not published, and the Blood server does not run the live maps. Known gaps (builders' notes, not checked): [server](docs/blood-ark-server-gaps.md), [client](docs/blood-ark-client-roadmap.md#what-is-still-missing). The client's renderer and DXBC→WGSL transpiler are now 100% Blood (`0` custom C renderer/transpiler lines left across `blood-ark-client/c/` after Waves 1–9 deleted all 20 custom C files / 11,712 lines, leaving only vendored `stb_vorbis.c`/WebGPU headers and 739 lines of thin OS/audio/opaque-`u64` FFI bridges), though the repository still holds paused/compatibility Rust, so "all Blood" is not yet met repo-wide.

## Active Stack (Blood `v0.0.19`)

All new product, tooling, and engine development lives in Blood. Read the paused Rust trees only as reverse-engineered UE 4.5 format/protocol references.

| Directory | Role | What it holds |
|---|---|---|
| `blood-ark-client/` | **Client:** the Blood ARK client (`wgpu-native`) | Cooked mesh, texture, landscape, UMG UI and `UFont` rendering over a SoA world. The map's post-process volumes blend at the camera (biome colour grading, exposure, bloom). The inventory survivor is lit by its own preview world (directional light and ambient cubemap), not by the map. Sun shadows split the view into stock's cascades, and ground cover casts into them. The sun goes through the island's caustics light function, which dims it with water depth. Indirect diffuse comes from the island's reflection captures and ARK's baked cubemaps for them, with the sky light only where no capture reaches. See [docs/blood-ark-client-roadmap.md](docs/blood-ark-client-roadmap.md). |
| `openark-blood-ui/` | **Public desktop app** (`pkg/ui`, native D3D12 → `OpenARK.exe`) | Not published. Server browser with streaming pings, direct IP/invite, Steam Workshop browser (search, sort, item details, one-click mod download and install, also before a join), built-in Mod Studio world-slice tab with cooked `.uasset` browser, asset placement/weapon/inventory controls, one-click render viewer, built-in UE4 Workshop mod validator & multi-mod conflict auditor, and host-preset bridge (single `blood-ark-client.exe` renderer), game-fix install/repair/uninstall, Tiny Install, BattlEye warning, local Blood server hosting + RCON, launching Steam ARK or `blood-ark-client.exe`. |
| `blood-ark-server/` | **Server:** the Blood dedicated server, meant to run the live maps | `.ark` v9 + `.arkprofile`/`.arktribe` saves, stock wire protocol, cooked collision. See [docs/blood-ark-server-roadmap.md](docs/blood-ark-server-roadmap.md). |
| `blood-ark-bpvm/` | **Server:** UE 4.5 Kismet Blueprint VM & AOT | Opcode codec, component reflection, native thunks, AOT compiler. See [docs/blood-ark-bpvm.md](docs/blood-ark-bpvm.md). |
| `blood/panel/` | Private cluster web panel (`openark-panel`) | **Live in production (`gameservers.noisemakerjon.com`).** SQLite WAL (`pkg/bsqlite`), Google OAuth2/PKCE, Source RCON, Linux `HostOps`, INI/live-settings apply, mods/backups, the full `/api/v1` command table, client feed/SSE, `migrate` CLI. Replaced the Rust `ark-panel` website; [what is still missing](docs/blood-vertical-slice.md#still-missing). |
| `openark-blood-studio/` | Mod Studio + Mod Packer (`blood-ark-core` + `wgpu-native`) | A slice of the same Blood client and public desktop app, not a separate tool; its code is still its own package. Loads and renders real cooked ARK meshes, textures, UMG widgets, `UFont` atlases and `.uasset` files. |
| `blood-ark-core/` | UE 4.5 `.uasset` codec + zero-alloc SoA movement kernel | **Active foundation.** Shared library imported by `openark-blood-studio/` via root `workspace.blood`. |
| `openark-mod-check/` | Mod check: what a mod's action loses, changes or copies without saying so | **Active (Blood).** Runs the mod's own library on a small real world with no ARK and compares everything before and after. `openark-mod-check/README.md`. |
| `blood/cli/` | Native developer CLI (`openark-cli`) | **Active dev tool.** `hygiene-check`, `status`, `maps-check`, `offset-lint`, `dev-check`, `symbols`, `files`, `search`, `lookup`, `have`, `pdb`, `vps`, `mod`, `server`, `setup-worktree`, `mod-pack`, `asset dump`. `openark hygiene-check` and other read-only checks use it when installed; `openark asset` needs it. `pdb … src` replays an earlier decompile from `~/.cache/openark/pdb-src` until the exe, PDB or decompiler changes. Build and test from the repo root (`blood test blood/cli`). |

**Frozen / minimal live in-game shims (stock `ShooterGame.exe` / `ShooterGameServer` compatibility only):**
- `ark-render/crates/ark-loader` (`d3d11.dll` proxy) and `ark-render/crates/ark-render` (`ark_payload.dll` hot-swappable client patches), plus `ark-stream` / `ark-texwire` (Tiny Streaming).
- `ark-render/crates/{arkfix,arkhook,ark-net-fast,livemods,modharness}` (Linux stock-server hooks and live mods).
- `installer/` is the paused, legacy Rust Win32 `OpenARK.exe` patcher/CLI. `openark-blood-ui/` builds its replacement under the same file name, with the legacy command API, its `mcp` stdio server and a few flags of its own (`OpenARK.exe --help`); releases build only the Blood app. The app pins Blood `0.0.21` (`toolchain` in its `package.blood`), the first pinned version with a Windows download for the release runner.

**Reference-only / paused Rust (do NOT build new features here):**
- `games/evolved/` (save, package and wire readers the recorded score builds, plus offline `arkpdb` / `ark-server-abi` reference). The paused Rust server rewrite is deleted; read it from git history.
- `ark-render/crates/{ark-mesh-preview,ark-ui,ui-raster,dxbc}` and archived renderer tags. Read them for reverse-engineered UE 4.5 binary layouts, PDB offsets, and protocol facts when porting into Blood.

## Build & Real-Asset Verification

### 1. Blood (`v0.0.19`)

In a T3 box, Blood is at `/srv/t3/.blood/bin/blood`:

```sh
export PATH="/srv/t3/.blood/bin:$PATH"
cd <workspace-or-package>     # blood/, blood-ark-core/, blood-ark-server/, blood-ark-client/, blood-ark-bpvm/, or repo root for workspace.blood
blood test                    # the edit loop
blood build
```

Only for memory, FFI or unsafe changes and releases, run `blood check --all-errors`, `blood lint <files>` (explicit files skip transitive dependency noise) and `BLOOD_RT_SCRUB=1 blood test --release`.

A client is shown every creature and structure in a box reaching 22,000 units from its survivor on each axis, less for a class that cooks `NetworkAndStasisRangeMultiplier`, as the real server does. Structures come from the world save by class: one the built-in table does not hold, such as a mod's piece or an artifact crate, is loaded from its cooked Blueprint, and an object the save lists twice under one name is spawned once. A mod container's own start-up script is run once per class (`station_scripts.blood`), so an S+ station has the slot count and crafting speed the owner's `[StructuresPlus]` settings give it, and clients are told what the Blueprint adds. Mod classes go by the package name in `mod.info`, not the workshop folder. Survivors whose player is away lie asleep where they were left, in their own body class (`sleeping_survivors.blood`) and the pose the save holds, with their tribe's name (`sleeper_bodies.blood`), and the actors a mod keeps in the world are there too: the ones its game data names and those its own start-up script spawns (`mod_actors.blood`). A buff that script puts on each survivor who spawns, such as S+'s, is worked out by running the script and given to every player. A player who comes back stands up from where they slept as the real server does it: the ground under the sleeping body, then the walking code's own gap above it.

The Blood server's stock structure replication reports occupied stacks separately from slot capacity. It reads `MaxInventoryItems` from each structure's cooked inventory template and its Blueprint parents. The headless server tests use read-only cooked assets via `ARK_DIR`.

Fuel containers read fuel priorities, burn times, byproducts, and default blueprints from cooked structure and inventory classes. The same processor cooks supported Campfire and Cooking Pot recipes, smelts supported Refining Forge recipes, updates open stock inventories, and checkpoints active fuel and recipe timers. Cooking Pot recipes can match filled water-container subclasses and exchange them for their cooked empty counterparts. Recipes that depend on unported ingredients, connected pipes, or Blueprint hooks still need support.

A survivor can fast travel between two of the tribe's beds; what they carry stays behind in an item cache. On The Island, rain, heat waves and cold fronts run from the cooked level script and matinees. Rain waters crop plots under open sky, greenhouse walls and roofs speed their growth, and eggs indoors keep warmer. Stock clients are told when it rains (checked with the headless stock-protocol client, not yet with `ShooterGame.exe`).

Food spoils on cooked timers (`SpoilingTime`, `SpoilingItem`) with each inventory's cooked multipliers and the owner's `GlobalSpoilingTimeMultiplier` from `Game.ini`; the Preserving Bin lights itself on sparkpowder and keeps food ten times longer. Survivors can split and merge stacks, timers travel with a transferred stack and persist in `.ark`, and loading a save resumes its world clock. A save keeps every survivor's and creature's current status and levels, and those win over the older ones the real server left in the same file. Spoil deadlines travel with cluster uploads, so food keeps spoiling while uploaded. A cluster download the server refuses (an archive it cannot read or check, a dino species it cannot load) stays uploaded for later. Knocked-out dinos tame by the cooked rules of their own Blueprint chain (food table, affinity and level scaling, effectiveness, torpor recovery, hunger while asleep); waking wild loses the tame. Hungry tames eat from their tribe's or an ally's Feeding Trough within about 30 m, before their own inventory when both hold the same food. Not yet: encumbrance does not slow movement.

What is still missing for playable parity, ranked: [server gap list](docs/blood-ark-server-gaps.md).

Survivor melee checks the forward view ray, then a swept sphere, against cooked dino capsules and the loaded world collision. Walking wild and tamed dinos use cooked capsule dimensions and movement settings to resolve obstacles in the loaded static collision BVH. The headless tests check the melee geometry and sweep real cooked rock collision.

Each dino's sight, wander, follow and herd-alert distances, reach, speed, flee-or-fight choice and hunted teams come from its own cooked Blueprint, AI controller and the game's named teams. Survivors' whistles (follow, stay, move, attack, stance, follow distance, land) order their own tames on foot or from the saddle, neutral and aggressive tames come to defend a hurt tribe mate, using water fills you up (neither checked against the real game), and dino order groups narrow them to chosen classes and tames (saved in the survivor's profile, as are hotbar defaults). Inventories take custom folders and a tame can be named. A tribe can demolish its structures for half the cooked cost, and what rested on a piece comes down with it. Not yet: behaviour trees and aggro decay, dino swings against structures, species beyond the 14 with their own id. Tribe invites, accepts, member actions, the tribe log, rank groups, government settings, alliances and tribe wars use the stock protocol and are saved in the tribe file (what alliances, wars and government change in the world is not built yet; no stock client has used them), and a tamed dino can be saddled, ridden, swum and flown with its cooked numbers, SCUBA gear can be worn and its tank gives air, every cooked food, drink and medicine (Medical Brew, Narcotic, Stimulant and the rest) acts at its cooked rate, tames lay eggs and drop dung and eat from feeding troughs, swings cost stamina and wear tools until they break, the Chemistry Bench, Industrial Forge, Grill and Cooker work and more of The Island's building pieces place. The bow, thrown spear, Simple Pistol and Longneck shoot with their cooked ammunition, wear, torpor and structure damage.

**Live cooked Blueprints** `[HEADLESS]` (no `[LIVE-REPLAY]` or stock-client check yet): the server runs `BPAdjustDamage` for every dino whose cooked class chain has one, official or mod, as it first sees the species (a Stegosaurus takes half from a rifle), and `BPGetFuelConsumptionMultiplier` for placed Tek Generators. A Blueprint that fails to load or run is logged by class name and the hit lands unchanged. RCON `BpAotStats` counts runs, changes and errors. Not yet: Workshop structures (the server cannot place them) and every other Blueprint event.

**Survivor level-ups** `[HEADLESS]` add the amounts cooked in `PlayerCharacterStatusComponent_BP` and are refused when it cannot be read. Not yet: `PerLevelStatsMultiplier_Player` settings and the crafting-speed stat.

### 2. Windows native Blood build (`openark-blood-ui/`, Windows studio/client targets)

Deep worktree paths plus Blood store object paths hit Windows `MAX_PATH` (260 chars). Build from a short directory or junction (such as `C:\b\ui` or `%TEMP%\openark-ui`) using:

- Compiler: `%LOCALAPPDATA%\Programs\Blood\bin\blood.exe`
- Clang / LLD: `%LOCALAPPDATA%\Programs\LLVM\bin` (`clang.exe`, `lld-link.exe`)
- Read-only Windows CRT & SDK sysroot: `%USERPROFILE%\.xwin\splat-desktop` (`crt\include`, `sdk\include\{ucrt,um,shared}`, `crt\lib\x86_64`, `sdk\lib\{ucrt,um}\x86_64`)

Hard boundaries:
- Never modify `%USERPROFILE%\.xwin\splat` (use `splat-desktop` read-only).
- Never modify the Steam ARK install (`<ARK_DIR>`) or drop unsigned `ark_payload.dll` into it.
- Tests, checks, releases and deploys never start `ShooterGame.exe` or `ShooterGameServer`. Only the two locked recorders do.

### 3. Real-asset verification (no synthetic placeholders)

Synthetic self-written fixtures are only for unit-level codec regression tests. Visual, studio, server, and asset checks must verify against **real read-only cooked ARK `.uasset`, `.umap`, and `.ark` files** from `<ARK_DIR>\ShooterGame\Content\...` or saved worlds:

- `.uasset` round-trip check: `blood-ark-core inspect-uasset <ARK_DIR>/.../Asset.uasset`
- Studio 3D & asset preview: `openark-blood-studio inspect-uasset <file.uasset>` and `openark-blood-studio render3d <out_dir> --asset <file.uasset>`
- Standalone client asset decode: `blood-ark-client inspect <file.uasset>` (scene renders: `blood-ark-client island <out.png>` or `showcase <out.png>`)
- Blueprint VM opcode census on cooked mods/maps: `blood-ark-bpvm census <file.uasset>`
- Real `.ark` v9 world save parity: `blood-ark-server inspect-save <save.ark>`
- Desktop app headless verification (no game launch): `openark-blood-ui --version`, `--status`, `--dry-run-launch`, `--dry-run-slice`, `--verify-fixes`, `--tiny-status`, `--screenshot-all <out_dir>`; `--tiny-install --tiny-dir <folder>` builds a real Tiny Install there without changing which ARK you play
- Drive the desktop app like a user, no window: `OpenARK.exe --drive tree|state|act <click:<label|#id>|key:<name>|type:<text>|tree|state>... [--page p] [--live]` (nothing is launched or written; work it would have started comes back as `effects`)
- How much of the real server the Blood server matches: `bun truth/score.ts` replays 30 sessions of the real game on the real server (taming, building, crafting, storage, tribes, a boss, a mod's station and crafting at it, a four-minute stay, leaving and coming back, and coming back after the server saved and started again; played by our own rig from a script, as one survivor from saved worlds, all without our livemods add-on). The second half of a session that comes back (`<scene>-take1-after`, whose `after.txt` names the first) is played on the same server, or on a new one started from what this server saved. As many worlds and sessions play at once as the machine has cores and memory for. `bun truth/record.ts stage <scene> ...` swaps a scene for its new recordings. A replayed player joins a world that has been up as long as the recorded one had, and takes as long to load the map. A session that loses packets on the scoring machine is played again (the score line says how many were); after three tries there is no score, only the reason. The replay goes into this checkout's server and compares every message by feature: what the world shows, what it says about itself from first to last, where the player is at every move, and every value of every answer, decimals and items included. Both sides are read by the field layouts the real server itself had in that recording (`net-layout.txt`), mods included, and what that recording never met by those of every recording ever made (`layouts.txt`). What stock does the same way in every take has to match; where its takes differ, a build has to stay in the range they show. A creature that stock itself sends off a floor and back again in one recording may end on any floor stock stands it on, not in the air: which one is last is only when the recording stopped. How many of a thing there are is only asked where stock's takes of every scene agree on it. Nothing extra is free: strangers, unreadable packets and calls stock never makes are features too, and a build that answers nothing right earns none of them. `stage` refuses a pack that a fake server gets past (silent, junk-filled, wrong numbers, wrong files, standing still; `truth/openark-server/src/fakes.rs`) or that stock answering sooner does not win outright. A placed structure is matched by its class and where it stands, since the real server renumbers structures on every start. `--why <text>` says what a feature still gets wrong, and `--json` prints every feature by family for HQ. It takes about 95 s on a GitHub runner once the source is built, more than the 15 s it should: the longest recordings set the time. A score already kept is read back without waiting for whoever is scoring. While you work on one family, `bun truth/score.ts --family <tribe|storage|building|state|...> [--server <your build>]` plays only its recordings beside anyone else's run and lists what differs (it is no score; most of its time is the server starting and playing). `TRUTH_KEEP=1` keeps everything the server said, one message a line. It checks every byte of the game files as it plays (each pack has its own folder, `OpenARK-accept/game-files/<id>`). The recordings have every listed name and address taken out before they leave the PC and are kept in our private store (`tools/pack-store.ts`); `truth/pack.json` holds only their hashes and the name they are stored as. A new recording is judged against the other takes of its own scene (`tribe-take1`, `tribe-take2`), so adding one never drops an older check. The recorded server's own `Game.ini` and `GameUserSettings.ini` are put in the scored server's save folder under `Config/LinuxServer/`, where ARK keeps them. Pull requests run it on every server change and refuse one that loses a feature trunk matches. The scorer is built from the checkout, from `truth/openark-server/` and the crates it reads the wire with (`games/evolved/ark-server-net/` and those below it). All of that and `truth/` is locked in `door.json`: it changes only in a pull request of its own, titled `Scorer change`, which the queue plays and nobody has to sign. The recorder also keeps recordings no builder is shown: `bun truth/record.ts held` says how many of those match and nothing else. `openark-server-truth show <stock.jsonl> [<net-layout.txt>]` (built into `OpenARK-accept/truth/bin/`) prints a recording in full, one message a line
  In a T3 box run `bash tools/server-box.sh` instead, with the same arguments: the first run fetches the recordings and the game files (`boxReads` in `package.json` lets it read the recordings), and it holds itself to the memory the box has.
- How much of the real client the Blood client matches: `bun truth-pack/score.ts` draws the recorded scenes off-screen with our own client and compares them with the recording; ARK never starts. In a T3 box run `bash tools/client-box.sh` instead (same arguments): it needs no graphics card, and reads the ARK files our client opens from T3's private folder, never from GitHub.
- Only the recorder starts the real ARK: `bun truth/record.ts stock open <scene>`, `join`, `play`, `close` records the real server and game, hidden, on a throwaway copy of the pack's world or of the one the scene names (`truth/scenes/` holds what is played, a `prepare-<world>` scene and `keep <world>` make another world to start from; `again` has the player leave and come back, `take <scene>...` does all of it for each scene in turn, and `quit` closes the game after the last one), and refuses while Jon has a game open; `client up|restart|ab|capture` starts the hidden rig game; `cut` puts a session in the pack; `stage` takes the people out, checks it and names it in `truth/pack.json`, and `bun tools/pack-store.ts push` stores it. `stage scorer` checks a changed scorer on the recordings as they are, in any box, and stores nothing
- Look into one server feature between scores from a kept recording of the Blood server: `bun tools/accept/replay.ts run <corpus> [<feature>...] --bin <server> [--until <tick>] [--grep <regex>]` (no game; a short feature takes ~20 s, 15 s of it loading TheIsland; four run at once). Run the build before your change with `--bless` first: every later run then says which channels send the client something different (two runs of one build send the same bytes). A recording also keeps what the live server sent and each tick's clock, so every replay says whether it sends exactly what the live run sent. `replay.ts query <corpus> <regex>` answers from the last run with no server, in under a second. It checks what the server decides and sends, not what the client draws. The server's cooked content is copied once into `%LOCALAPPDATA%\OpenARK-accept\server-content`; a recording holds player names, so it stays out of Git. A feature with no recording is added as a scene for `truth/record.ts`
- Rig slots are thin overlays of the Tiny folder (hardlinks; junctions when the rig is on another drive), in `OPENARK_ACCEPT_RIG`, else `V:\OpenARK-accept` if that folder exists, else `%LOCALAPPDATA%\OpenARK-accept`. `prepare`/`install` prune day-old dumps and logs and fail a slot holding over 2 GiB of its own files; the shared stream cache starts empty and is dropped past 8 GiB

## What OpenARK does

`openark` is `bun tools/openark.ts`; `openark vps` forwards to `ark-render/tools/vps.ts`; `ark` runs on the game server (`openark vps sh --cmd "ark ..."`). `openark hygiene-check` verifies every path and command below exists.

| Side | Task | How | Code |
|---|---|---|---|
| Client | Public all-players Windows desktop app, the new `OpenARK.exe` (`openark-blood-ui/`, native D3D12 Blood `pkg/ui`) | `blood build` (`--version`, `--status`, `--dry-run-launch`, `--dry-run-slice`, `--verify-fixes`, `--install-fixes`, `--uninstall-fixes`, `--tiny-status`, `--tiny-install`, `--screenshot-all`); release packaging `openark-blood-ui/package-release.ps1` | `openark-blood-ui/package.blood`, `openark-blood-ui/main.blood`, `openark-blood-ui/cli.blood`, `openark-blood-ui/studio_slice.blood`, `openark-blood-ui/studio_view.blood`, `openark-blood-ui/patcher.blood`, `openark-blood-ui/bundle.blood`, `openark-blood-ui/tiny.blood`, `openark-blood-ui/steam_depot.blood`, `openark-blood-ui/steam_cdn.blood`, `openark-blood-ui/battleye.blood`, `openark-blood-ui/shell_view.blood`, `openark-blood-ui/backend.blood`, `openark-blood-ui/win_ffi.blood` |
| Server | Private cluster panel in Blood (SQLite WAL, OAuth2/PKCE, RCON, `HostOps`, INI/mods/backups, client feed/SSE, `migrate`) | `blood test`, `blood build` (`blood/workspace.blood`) | `blood/workspace.blood`, `blood/panel/api.blood`, `blood/panel/people.blood`, `blood/panel/host.blood`, `blood/panel/oauth.blood`, `blood/panel/ini.blood`, `blood/panel/client_routes.blood`, `blood/panel/migrate.blood` |
| Both | Native Blood developer CLI (`openark-cli`: `hygiene-check`, `status`, `maps-check`, `offset-lint`, `dev-check`, `symbols`, `files`, `search`, `lookup`, `have`, `pdb`, `vps`, `mod`, `server`, `setup-worktree`, `mod-pack`, `asset`) | `blood test blood/cli`, `blood build openark_cli.main` (`workspace.blood`) | `blood/cli/main.blood`, `blood/cli/asset.blood`, `blood/cli/hygiene.blood`, `blood/cli/pdb.blood`, `blood/cli/have.blood`, `blood/cli/modpack.blood` |
| Both | Read cooked values instead of guessing them: class defaults, component transforms, sockets, bones, material parameters, dino colour RGB, widget slots, referenced assets | `openark asset dump <target>`: a file, `/Game/` path or bare name (`--filter`, `--inherit`, `--json`, `--content`) | `blood-ark-core/dump.blood`, `blood/cli/asset.blood` |
| Both | Blood Mod Studio + 3D `wgpu-native` preview + Mod Packer (real read-only `.uasset` meshes/textures, FX timeline, audio, `.mod.zip`) | `blood test`, `blood build` (`workspace.blood`; `inspect-uasset`, `render3d --asset`) | `workspace.blood`, `openark-blood-studio/main.blood`, `openark-blood-studio/uasset_loader.blood`, `openark-blood-studio/scene3d.blood`, `openark-blood-studio/mod_pack.blood` |
| Both | Pure-Blood UE 4.5 `.uasset` codec & zero-alloc SoA movement kernel | `blood test` (`inspect-uasset`, `bench`, `self-check`) | `blood-ark-core/package.blood`, `blood-ark-core/uasset.blood`, `blood-ark-core/movement.blood` |
| Server | Pure-Blood dedicated server (`.ark` v9, `.arkprofile`/`.arktribe`, NetGUID/`FRepLayout`/RPC UDP, SAH BVH collision, 30 Hz SoA) | `blood test`, `blood build` (`inspect-save`, `e2e-udp`, `serve`) | `blood-ark-server/package.blood`, `blood-ark-server/save.blood`, `blood-ark-server/profile.blood`, `blood-ark-server/net.blood`, `blood-ark-server/replication.blood`, `blood-ark-server/physics.blood`, `blood-ark-server/server.blood`, `blood-ark-server/server_rpc.blood`, `blood-ark-server/dino_rules.blood`, `blood-ark-server/world_movement.blood` |
| Client | Pure-Blood standalone 3D client (UE 4.5 mesh/texture/landscape decoder, SoA world, `wgpu-native`) | `blood test`, `blood build` (`inspect`, `island`, `render-umg`, `join`, `self-check`) | `blood-ark-client/package.blood`, `blood-ark-client/ue4_mesh.blood`, `blood-ark-client/soa_world.blood`, `blood-ark-client/renderer.blood`, `blood-ark-client/gpu_renderer.blood`, `blood-ark-client/gpu_encode.blood`, `blood-ark-client/c/wgpu_ffi.c` |
| Server | Pure-Blood UE 4.5 Kismet Blueprint bytecode VM, multi-package AOT `cdylib` (Linux `.so` + Windows `.dll`), & runtime API | `blood test`, `blood build` (`self-check`, `census`, `disasm` (a Blueprint's bytecode as readable lines), `thunk-audit`, `run`, `aot-compile`, `aot-hybrid-bench`, `aot-graph-bench`, `runtime-probe`) | `blood-ark-bpvm/package.blood`, `blood-ark-bpvm/opcodes.blood`, `blood-ark-bpvm/vm.blood`, `blood-ark-bpvm/loader.blood`, `blood-ark-bpvm/pkg_graph.blood`, `blood-ark-bpvm/thunks_ark_ext.blood`, `blood-ark-bpvm/thunks_ark_ext2.blood`, `blood-ark-bpvm/thunks_ark_ext3.blood`, `blood-ark-bpvm/thunks_ark_ext4.blood`, `blood-ark-bpvm/bp_aot.blood`, `blood-ark-bpvm/bp_aot_graph.blood`, `blood-ark-bpvm/bp_runtime_api.blood` |
| Both | Find existing pieces before building (CLIs, crates, scripts, overlaps, unlanded branches, sibling repos) | `openark have`, `openark have --domains`, `openark have --audit`, `openark have --check` | `tools/have.ts`, `tools/have-map.json` |
| Both | Hygiene, doc-drift, rails, FString & raw-offset gate | `openark hygiene-check`, `openark hygiene-check --rules` | `tools/openark-hygiene.ts`, `tools/openark-hygiene-rules.ts` |
| Both | Pull request checks, and shipping trunk to players in one command | `gh pr create --fill`, `openark ship --dry-run`, `openark ship` | `.github/workflows/checks.yml`, `.github/workflows/queue.yml`, `tools/check.ts`, `tools/ship.ts`, `ark-render/tools/vps/live-build.ts`, `tools/ship-inputs.ts`, `tools/app-release.ts`, `tools/app-version.ts`, `.github/workflows/release.yml` |
| Server | What the server is (maps, settings, mods) in one file: what the running game does not have, and making it match | `openark plan`, `openark apply`, the website's settings page | `server.json`, `tools/server-file.ts`, `blood/panel/server_file.blood`, `.github/workflows/server-file.yml` |
| Both | Put what landed into Jon's game and the maps (live stock shims) | `openark reload` | `tools/reload.ts` |
| Both | Offline mod UI previews, API checks & cooked `.uasset`/`.mod` packager (legacy TS/Rust mod tooling) | `openark mod ui`, `openark mod check`, `openark mod pack` | `tools/mod.ts`, `ark-render/tools/mod/mod.ts`, `ark-render/crates/ark-ui`, `ark-render/crates/ui-raster` |
| Both | Live-swap frozen shims into Tiny / Steam / server maps | `openark dev` | `tools/dev.ts`, `ark-render/crates/ark-loader/src/local_swap.rs`, `ark-render/tools/vps/live.ts`, `ark-render/crates/arkfix/src/hotswap.rs` |
| Both | Symbol/layout queries & Ghidra pseudo-C lookup (reference ground truth from Windows PDB + Linux server) | `openark lookup`, `openark pdb where`, `openark sdk`, `openark map check`, `openark decompile` | `tools/lookup.ts`, `tools/openark-pdb.ts`, `tools/pdb-fast.ts` (its src, symbols, struct and disasm verbs use binary-decompile when it is on PATH: no Java), `tools/map.ts`, `tools/decompile.ts`, `games/evolved/arkpdb/src/bin/pdbscan.rs`, `games/evolved/ark-server-abi/src/offsets.rs` |
| Server | Runtime hooks on a process of your own (`openark hook <verb>`) | `openark hook` | `blood/cli/pdb.blood` |
| Client | Script or agent control of the app: status, servers, join, launch, stop, Tiny, mods status and install, logs, in-game commands, verify/repair/install, updates, diagnostics | `OpenARK.exe status`, `OpenARK.exe servers`, `OpenARK.exe mods install`, `OpenARK.exe game status`, `OpenARK.exe mcp` | `openark-blood-ui/api.blood` (the one command table), `openark-blood-ui/api_game.blood` |
| Client | Frozen stock-client D3D11 proxy loader, boot-crash rollback & in-game patches (`d3d11.dll` + `ark_payload.dll`) | Automatic (`ARK_OPT_DISABLE=...`); `openark sim run tame-orders`, `openark sim run craft-two-way`, `openark sim run shrink-gate` | `ark-render/crates/ark-loader/src/lifecycle.rs`, `ark-render/crates/ark-render/src/opt_registry.rs`, `ark-render/crates/ark-render/src/wheel`, `ark-render/crates/ark-render/src/phone`, `ark-render/crates/ark-render/src/hitreg.rs` |
| Server | Live stock-server cluster ops, RCON, settings, backups, testmaps, profiling & handover (`ark` commands that go through the panel are served by `blood/panel/`) | `ark start`, `ark stop`, `ark restart`, `ark players`, `ark backup` (a restore replaces only what its backup holds, and stops if it cannot take a safety copy first); `ark restore creature <name>` ([one lost creature back from a save](docs/restore-one-thing.md)); `openark server`, `openark vps live`, `openark vps testmap`, `openark vps profile live` | `ark-render/crates/panel/src/api/cli.rs`, `ark-render/crates/arkrcon/src/lib.rs`, `ark-render/crates/livemods/src/live_settings/mod.rs`, `ark-render/crates/arkfix/src/lib.rs`, `ark-render/tools/vps/live.ts`, `ark-render/tools/vps/profile-live.ts` |
| Server | In-game chat control (`ai <request>`) & live Workshop mod add/remove | `openark chat watch`; `ark boot-mods`; `openark sim run live-mod-add` | `tools/chat-agent.ts`, `ark-render/crates/livemods/src/chat_requests.rs`, `ark-render/crates/livemods/src/sync.rs`, `ark-render/crates/panel/src/modinstall.rs` |
| Server | Cooked-package and wire readers, and export of a recorded session for offline replay | `openark pkg`, `openark net` | `games/evolved/ark-package`, `games/evolved/ark-server-net`, `tools/net.ts` |

## Frozen Stock-Client Shims (`ark-render`): On, Off, Archived, Dropped

This section applies only to the frozen D3D11 shim inside stock `ShooterGame.exe` (`ark-render/crates/ark-render/src/opt_registry.rs`). Standalone client work lives in `blood-ark-client/`.

- **On by default:** `visfix` / `vis_oracle` (repaired visibility & texture ordering), `visfix.shadow_gather`, `cpufix` (`gc_incremental_purge`, `hud_view`), `loadfix` (`stream_file`, `missing_movie`), `shaderfix.terrain_shadow`, `browserfix`, `graphics`, `hitreg`, `dino_collision`, `buildfix`, `wheel`.
- **Built but OFF (`-arkriskyfixes` / opt-in):** `boot.tickfix` (needs listless redesign; Dec 7 audit found use-after-free), `boot.mallocfix` (memory races; safe version had negligible FPS gain), `boot.chunkmerge` (crash/stale destroyed walls), `cpufix.gc_walk` & `cpufix.stream_fetch_ahead` (unmeasured in-game), `cullfix.hidden_draws` (0 FPS gain), `visfix.near_box`, `keep_world`, `chat` (unconfirmed live), `-vulkan` (descriptor-set cap + missing D3D11 sky plug-in).
- **Archived (git tags, not in product):** `archive/ark-render/rust-renderer` and `archive/asa-render/main` (guessed materials by name, 0.43 visual similarity — dead end for matching ARK's picture; DXBC translator remains in `ark-render/crates/dxbc`).
- **Dropped (do not rebuild):** `vis_oracle` skipping unseen creature updates (froze distant dinos), stasis/FindFloor/POI/HUD skip gates (altered gameplay), `-arkslatefix` (sluggish menus), process-priority boosts, triangle reordering, faster physics POI/mate searches (0 FPS gain), moving sky off the render thread, smaller foliage occlusion clumps.

## Architecture

| Path | Status | Responsibility |
|---|---|---|
| `blood-ark-client/` | **Active (Blood)** | The Blood client, from real cooked UE 4.5 assets |
| `openark-blood-ui/` | **Unreleased (Blood)** | The public Windows desktop app (`pkg/ui` D3D12 → `OpenARK.exe`), with Mod Studio as a slice of it |
| `blood-ark-{server,bpvm,core}/` | **Active (Blood)** | The Blood server, meant to run the live maps: dedicated server, Kismet Blueprint VM, UE 4.5 core |
| `blood/panel/` | **Live in prod (Blood)** | Private cluster web panel (`openark-panel`, live on `gameservers.noisemakerjon.com`) |
| `blood/cli/` | **Active (Blood)** | Native developer CLI (`openark-cli`: `hygiene-check`, `status`, `maps-check`, `offset-lint`, `dev-check`, `symbols`, `files`, `search`, `lookup`, `have`, `pdb`, `vps`, `mod`, `server`, `setup-worktree`, `mod-pack`, `asset dump`) |
| `openark-blood-studio/` | **Active (Blood)** | Mod Studio: a slice of the Blood client (3D preview, UMG/`UFont` inspector, Mod Packer) |
| `ark-render/crates/{ark-loader,ark-loader-abi,ark-render,ark-stream,ark-texwire}` | **Frozen shim** | Stock `ShooterGame.exe` `d3d11.dll` proxy, signed `ark_payload.dll`, Tiny Streaming |
| `ark-render/crates/{arkfix,arkhook,ark-net-fast,livemods,modharness,arkrcon,arkswarm,panel}` | **Frozen shim / legacy** | Stock Linux server hooks, live mods, and legacy Rust cluster panel |
| `installer/` | **Legacy (replacing)** | Legacy Rust Win32 `OpenARK.exe` patcher/CLI (replaced by `openark-blood-ui/`) |
| `games/evolved/` | **Shared readers / reference** | Save, package and wire readers the recorded score builds; `arkpdb` and `ark-server-abi` ground truth |
| `helpers/{ark-contracts,ark-metrics,game-toolkit}` | **Shared (shim/ref)** | Rust contracts, metrics, and typed memory rails for frozen shims |
| `tools/` & `ark-render/tools/` | **Active tooling** | Root `openark` CLI, `check.ts` full suite by hand (a landing runs only what its change reaches, and nothing runs after it), hygiene gates, cluster ops (`vps.ts`) |

## Docs

- **Active Blood stack:** [docs/blood-vertical-slice.md](docs/blood-vertical-slice.md), [docs/blood-ark-server-roadmap.md](docs/blood-ark-server-roadmap.md), [docs/blood-ark-bpvm.md](docs/blood-ark-bpvm.md), [docs/blood-ark-client-roadmap.md](docs/blood-ark-client-roadmap.md), [docs/blood-ark-client.md](docs/blood-ark-client.md)
- **Frozen live-mod shims:** [docs/dino-books.md](docs/dino-books.md), [docs/dino-books-motion.md](docs/dino-books-motion.md), [docs/live-mod-add-speed.md](docs/live-mod-add-speed.md)
- **Archived / historical notes:** [docs/unlanded-work.md](docs/unlanded-work.md), [docs/possible-mobile.md](docs/possible-mobile.md)

## Commands

```sh
bun tools/openark.ts have <words>  # Find existing CLIs, packages, crates, overlaps, branches
bun tools/openark.ts commands      # List all CLI commands
bun tools/openark.ts hygiene-check # Docs, drift, rails, FString & raw-offset gate
bun tools/openark.ts dev-check     # Fast off-PC cross-platform verification
bun tools/openark.ts plan          # What the running server does not have as server.json says
bun run check                      # Every test, by hand
```

See [AGENTS.md](AGENTS.md) for hard boundaries and workflow.
