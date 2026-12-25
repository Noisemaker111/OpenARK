# OpenARK

**ARK: Survival Evolved (ASE, UE 4.5)** native client, public desktop app, and dedicated server built in **Blood (`v0.0.19`)** from real cooked UE 4.5 game assets — alongside a live Blood cluster panel, Mod Studio, and frozen compatibility shims for stock `ShooterGame.exe` and `ShooterGameServer`.

Download: [openark.noisemakerjon.com](https://openark.noisemakerjon.com/)

Everything is in this one repository, [Noisemaker111/OpenARK](https://github.com/Noisemaker111/OpenARK). The Minecraft projects ([minecraft-modding-tools](https://github.com/Noisemaker111/minecraft-modding-tools), [mc-client-hyper](https://github.com/Noisemaker111/mc-client-hyper)) are unrelated to it.

## Where it stands (2026-12-25)

This table is the live status; update it here. Ranked gaps: [server](docs/blood-ark-server-gaps.md), [client](docs/blood-ark-client-roadmap.md#what-is-still-missing).

| | State |
| --- | --- |
| **A player can use today** | The public download, [release v0.1.20](https://github.com/Noisemaker111/OpenARK/releases/latest): `OpenARK.exe` for stock ARK. Its Blood replacement (`openark-blood-ui/`, `v0.4.6`) is ready for a release go-ahead but not published. The cluster web panel is live |
| **Works in local tests (not live cluster)** | Stock `ShooterGame.exe` joining a local Blood server (spawn, rejoin with inventory/XP/engrams, walking, harvesting, crafting, placing/fuelling/lighting/cooking on a campfire, hunting Dodos, rejoining beside dropped dung, loading a Longneck and firing tranquilizer darts, knocking out and taming a Phiomia, saddling, riding and dismounting it, whistling it, using its behaviour menu, placing and switching on a generator, powering an auto turret that then shoots wild creatures, drinking from a waterskin, planting and watering a crop plot until the plant shows, seeing creatures at their own level and health, and placing a metal foundation, walls, doorframe, door and ceiling that snap where the preview showed, then demolishing a wall, and putting on armor — [details](docs/blood-ark-server-roadmap.md#stock-client-with-no-graphics-2026-12-24)). Headless/local only: the Blood desktop app (`v0.4.6`, not released), most newer Blood server waves (other powered devices, irrigation pipes, greenhouses and harvesting a grown crop, breeding, fertilized eggs that can be carried, thrown down to incubate and sent between servers, kibble and soups in the Industrial Cooking Pot and the buffs soups give, tribe rank groups/alliances/wars, custom folders, saved order groups and hotbar, the dino menu's settings, unclaim and claim, copying turret settings, dragging bodies, sending items, tames and characters through the ARK data screen on a cluster, the list of creatures being tamed, admin password, cheat commands, kick, ban and the message of the day, flyers landing the stock way, relieving yourself, chainsaw and flamethrower, ballista, catapult, minigun and rocket turrets, creature attack animations, hand tools including the GPS, compass and metal tools, gathering that follows the game's own harvest tables for every tool, bare hands and ridden creatures, The Island's real explorer notes with their XP buffs, weapon attachments and item skins, dyes with creature and building painting, charging on a ridden creature, family lines with inherited colours for bred creatures, claiming, imprinting and cuddling babies, the body colours picked for a new survivor, every creature in the Island's spawn tables (ants, leeches and ammonites included), and wild creature levels rolled from stock's cooked curve with a stat point per level, up to 150 at official difficulty, metal and Tek building, pillars, ramps, ladders, gates, hatches, signs and torches, stairs and triangle pieces, shut doors and gates that the server itself holds, writing on signs and naming beds and boxes, snapping on the game's own cooked snap points, obelisk tributes and The Island's three boss arenas with their cooked costs, levels, timers and rewards, and supply crate loot in real quality tiers with rolled stats that make better tools harvest more), and the Blood client joining the Blood server on loopback (59 live transpiled cooked UE 4.5 DXBC shaders; **0** hand-written 3D scene, shadow, or Slate UI shaders remaining — `wgpu_shaders.h` deleted! Real cooked `M_Sky_Panning_Clouds2` VS+PS sky clouds, `MM_CheapDistantWater` VS+PS 6-MRT ocean, `MI_NewIsland` 33-op VS + 848-op 44-tex 6-MRT landscape, `c3_near_wip.umap` `TBasePassVS<FInstancedStaticMeshVertexFactory>` + Opaque & Masked Two-Sided Foliage 6-MRT `TBasePassPS` + `DefaultParticle` VS+PS FX, 3-cascade CSM `TDepthOnlyVS<FInstancedStaticMeshVertexFactory>` + `TShadowDepthVS<FLocalVertexFactory>` + single-pass `TShadowDepthPS` masked foliage shadows, cooked `FPostProcessVS` and `TDeferredLightVS` bloom, lens-flare, and point-light passes, and cooked `FSlateElementVS` + `TSlateElementPS*` + `PanelBackgroundAnimation` UMG UI all verified live on GPU with automated `OPENARK_DUMP_GPU_INPUTS` 23/23 pass & constant-buffer parity checks) |
| **Not built yet** | A Blood client that replaces `ShooterGame.exe` on real servers, full material and animation support, whole-map streaming, a Linux window, 141 of 338 stock server calls |

## The 3 Core Pillars (Goal vs. Current Status)

| Pillar | Goal | Current Status (Honest) |
|---|---|---|
| **1. OpenARK Client** (`blood-ark-client/`) | Native Blood rewrite of the ARK: Survival Evolved client for huge FPS/frame-time gains, derived **100% from real read-only cooked UE 4.5 game files** (meshes, textures, landscapes, `UFont`, `UWidgetBlueprint` UMG UI, `Kismet` blueprints — zero invented chrome or hand-drawn fake UI). | **Maturing toward real-player gameplay parity** (not yet a drop-in replacement for stock `ShooterGame.exe` on live servers). Decodes real cooked `.uasset`/`.umap` Static/Skeletal meshes, textures, landscapes, cooked UMG Inventory UI + `UFont` SDF GPU rendering, and runs a zero-alloc `@derive(std.SoA)` world + `wgpu-native` 3D renderer and loopback gameplay/net audits. Full UE 4.5 material/DXBC shader translation, `AnimBlueprint` state machines, streaming world composition, and full live multiplayer loops are still in progress. |
| **2. OpenARK Desktop App** (`openark-blood-ui/` → `OpenARK.exe`) | Public all-players Windows desktop app (native D3D12 Blood `pkg/ui`) for discovering/joining any ARK server, syncing Workshop mods, hosting local Blood ARK servers, and launching either stock Steam ARK or `blood-ark-client.exe`. | **`v0.4.6` is ready to replace the public `v0.1.20`, pending the release go-ahead.** Works: live public server list with UDP A2S pings and a `<100 ms` filter, direct IP/invite and cluster links, Workshop mod status, installing/verifying/uninstalling the in-game fixes (same files and install record as `v0.1.20`), in-game on/off switches, **creating, repairing and playing a Tiny Install** (a real one built from Steam on Dec 24 matched `v0.1.20`'s core files byte for byte: 1749 files, 316 MB), a warning before joining a BattlEye server (joins start ARK with `-NoBattlEye`), and RCON. The public download carries only `OpenARK.exe`, so local hosting, the Blood client and Studio audits stay hidden unless their executables sit beside it. **Publishing:** `openark app-release` tags the app's own `APP_VERSION`, signs the game payload at that version, and `release.yml` builds and proves the exe on GitHub; `ark-payload.dll` + `ark-payload.manifest.json` stay on the latest release. A dry-run of that workflow passed on Dec 24. **Not tried:** a real game join or a Tiny Install game start from this build, and a real publish. |
| **3. OpenARK Server in Blood** (`blood-ark-server/` + `blood-ark-bpvm/`) | Native Blood dedicated ARK server targeting huge TPS/RAM gains with **1:1 `ShooterGameServer.pdb` v361.7 wire-protocol + Kismet Blueprint VM/AOT compatibility** — paired with `openark-blood-studio/` (real cooked asset/mod inspection) and `blood/panel/` (cluster web panel). | **Split status:** **`blood/panel/` is LIVE in production** on `gameservers.noisemakerjon.com` (`ark-panel.service`, OAuth2, RCON, backups; `/api/v1` serves the old panel's full command table once this build is deployed). **`openark-blood-studio/` works** for real cooked `.uasset`/UMG/`UFont` inspection, 3D GPU preview, and mod auditing. **`blood-ark-server/` + `blood-ark-bpvm/` are still maturing toward live gameplay parity** (not run on the live player cluster): `.ark` v9 / `.arkprofile` / `.arktribe` persistence, real `.umap` PhysX/BVH collision, `ShooterGameServer.pdb` v361.7 wire-protocol parity, zero-alloc 30 Hz SoA ticks, and the 74-opcode Kismet VM work, while full stock gameplay/AI/Blueprint parity is still in progress. |

## Active Stack (Blood `v0.0.19`)

All new product, tooling, and engine development lives in Blood. Read the paused Rust trees only as reverse-engineered UE 4.5 format/protocol references.

| Directory | Role | Status & Truth |
|---|---|---|
| `blood-ark-client/` | **Pillar 1:** Standalone 3D ARK client (`wgpu-native`) | **Maturing.** Real cooked UE 4.5 Static/Skeletal mesh, Texture2D, Landscape, `UWidgetBlueprint` UMG UI & `UFont` SDF GPU renderer + zero-alloc SoA world. Replaces paused Rust `ark-render/` rewrites. See [docs/blood-ark-client-roadmap.md](docs/blood-ark-client-roadmap.md). |
| `openark-blood-ui/` | **Pillar 2:** Public all-players Windows desktop app (`pkg/ui`, native D3D12 → `OpenARK.exe`) | **Ready, unreleased (`v0.4.6`).** Public server browser, direct IP/invite, Workshop mods, game-fix install/repair/uninstall, Tiny Install create/repair/play, BattlEye warning, local Blood server hosting + RCON, dual Steam + `blood-ark-client.exe` launch, zero hardcoded personal servers. |
| `blood-ark-server/` | **Pillar 3:** Native dedicated ARK server | **Maturing.** `.ark` v9 + `.arkprofile`/`.arktribe` saves, `ShooterGameServer.pdb` v361.7 NetGUID/`FRepLayout`/`UActorChannel`/RPC UDP parity, cooked PhysX SAH BVH collision, 30 Hz SoA world, DPOR proofs. Replaces paused Rust `games/evolved/`. See [docs/blood-ark-server-roadmap.md](docs/blood-ark-server-roadmap.md). |
| `blood-ark-bpvm/` | **Pillar 3:** UE 4.5 Kismet Blueprint VM & AOT | **Maturing.** 74-opcode codec (100% across 22,193 cooked packages), cross-package inheritance & CDO/component reflection, 960+ PDB-verified native thunks (95.93% PrimalEarth call-site coverage), and BLAKE3 native AOT `cdylib` compiler (`TheIsland.umap` 36x–141x faster with exact world-state parity). See [docs/blood-ark-bpvm.md](docs/blood-ark-bpvm.md). |
| `blood/panel/` | Private cluster web panel (`openark-panel`) | **Live in production (`gameservers.noisemakerjon.com`).** SQLite WAL (`pkg/bsqlite`), Google OAuth2/PKCE, Source RCON, Linux `HostOps`, INI/live-settings apply, mods/backups, the full `/api/v1` command table, client feed/SSE, `migrate` CLI. Replaced the Rust `ark-panel` website; [what is still missing](docs/blood-vertical-slice.md#still-missing). |
| `openark-blood-studio/` | Mod Studio + Mod Packer (`blood-ark-core` + `wgpu-native`) | **Working dev tool.** Loads and GPU-renders **real read-only cooked ARK meshes, textures, `UWidgetBlueprint` UMG widgets, `UFont` atlases, and `.uasset` files** — never procedural placeholders. |
| `blood-ark-core/` | UE 4.5 `.uasset` codec + zero-alloc SoA movement kernel | **Active foundation.** Shared library imported by `openark-blood-studio/` via root `workspace.blood`. |
| `blood/cli/` | Native developer CLI (`openark-cli`) | **Active dev tool.** `hygiene-check`, `status`, `maps-check`, `offset-lint`, `stock-drift`, `dev-check`, `symbols`, `files`, `search`, `lookup`, `have`, `pdb`, `vps`, `mod`, `server`, `setup-worktree`, `mod-pack`, `asset dump`. `openark hygiene-check` and other read-only checks use it when installed; `openark asset` needs it. Build and test from the repo root (`blood test blood/cli`). |

**Frozen / minimal live in-game shims (stock `ShooterGame.exe` / `ShooterGameServer` compatibility only):**
- `ark-render/crates/ark-loader` (`d3d11.dll` proxy) and `ark-render/crates/ark-render` (`ark_payload.dll` hot-swappable client patches), plus `ark-stream` / `ark-texwire` (Tiny Streaming).
- `ark-render/crates/{arkfix,arkhook,ark-net-fast,livemods,modharness}` (Linux stock-server hooks and live mods).
- `installer/` is the paused, legacy Rust Win32 `OpenARK.exe` patcher/CLI. `openark-blood-ui/` builds its replacement under the same file name, with a different CLI (`OpenARK.exe --help`); releases build only the Blood app. The app pins Blood `0.0.21` (`toolchain` in its `package.blood`), the first pinned version with a Windows download for the release runner.

**Reference-only / paused Rust (do NOT build new features here):**
- `games/evolved/` (paused Rust `ark-server` rewrite + offline `arkpdb` / `ark-server-abi` reference ground truth).
- `ark-render/crates/{ark-mesh-preview,ark-ui,ui-raster,dxbc}` and archived renderer tags. Read them for reverse-engineered UE 4.5 binary layouts, PDB offsets, and protocol facts when porting into Blood.

## Build & Real-Asset Verification

### 1. Linux build host (Blood `v0.0.19`)

Blood is installed at `/srv/t3/.blood/bin/blood` on the Linux build host:

```sh
export PATH="/srv/t3/.blood/bin:$PATH"
cd <workspace-or-package>     # blood/, blood-ark-core/, blood-ark-server/, blood-ark-client/, blood-ark-bpvm/, or repo root for workspace.blood
blood test                    # the edit loop
blood build
```

From a checkout on another machine the same loop is `blood-t3 <pkg> -- test`. Only for memory, FFI or unsafe changes and releases, run `blood-t3 <pkg> -- verify` (check, lint, scrubbed release tests). By hand that is `blood check --all-errors`, `blood lint <files>` (explicit files skip transitive dependency noise) and `BLOOD_RT_SCRUB=1 blood test --release`.

The Blood server's stock structure replication reports occupied stacks separately from slot capacity. It reads `MaxInventoryItems` from each structure's cooked inventory template and its Blueprint parents. The headless server tests use read-only cooked assets via `ARK_DIR`.

Fuel containers read fuel priorities, burn times, byproducts, and default blueprints from cooked structure and inventory classes. The same processor cooks supported Campfire and Cooking Pot recipes, smelts supported Refining Forge recipes, updates open stock inventories, and checkpoints active fuel and recipe timers. Cooking Pot recipes can match filled water-container subclasses and exchange them for their cooked empty counterparts. Recipes that depend on unported ingredients, connected pipes, or Blueprint hooks still need support.

A survivor can fast travel between two of the tribe's beds; what they carry stays behind in an item cache. On The Island, rain, heat waves and cold fronts run from the cooked level script and matinees. Rain waters crop plots under open sky, greenhouse walls and roofs speed their growth, and eggs indoors keep warmer. Stock clients are told when it rains (checked with the headless stock-protocol client, not yet with `ShooterGame.exe`).

Food spoils on cooked timers (`SpoilingTime`, `SpoilingItem`) with each inventory's cooked multipliers; the Preserving Bin lights itself on sparkpowder and keeps food ten times longer. Survivors can split and merge stacks, timers travel with a transferred stack and persist in `.ark`, and loading a save resumes its world clock. Spoil deadlines travel with cluster uploads, so food keeps spoiling while uploaded. Knocked-out dinos tame by the cooked rules of their own Blueprint chain (food table, affinity and level scaling, effectiveness, torpor recovery, hunger while asleep); waking wild loses the tame. Hungry tames eat from their tribe's or an ally's Feeding Trough within about 30 m, before their own inventory when both hold the same food. Not yet: encumbrance does not slow movement.

What is still missing for playable parity, ranked: [server gap list](docs/blood-ark-server-gaps.md).

Survivor melee checks the forward view ray, then a swept sphere, against cooked dino capsules and the loaded world collision. Walking wild and tamed dinos use cooked capsule dimensions and movement settings to resolve obstacles in the loaded static collision BVH. The headless tests check the melee geometry and sweep real cooked rock collision.

Each dino's sight, wander, follow and herd-alert distances, reach, speed, flee-or-fight choice and hunted teams come from its own cooked Blueprint, AI controller and the game's named teams. Survivors' whistles (follow, stay, move, attack, stance, follow distance, land) order their own tames on foot or from the saddle, and dino order groups narrow them to chosen classes and tames (saved in the survivor's profile, as are hotbar defaults). Inventories take custom folders and a tame can be named. A tribe can demolish its structures for half the cooked cost, and what rested on a piece comes down with it. Not yet: behaviour trees and aggro decay, dino swings against structures, species beyond the 14 with their own id. Tribe invites, accepts, member actions, the tribe log, rank groups, government settings, alliances and tribe wars use the stock protocol and are saved in the tribe file (what alliances, wars and government change in the world is not built yet; no stock client has used them), and a tamed dino can be saddled, ridden, swum and flown with its cooked numbers, SCUBA gear can be worn and its tank gives air, every cooked food, drink and medicine (Medical Brew, Narcotic, Stimulant and the rest) acts at its cooked rate, tames lay eggs and drop dung and eat from feeding troughs, swings cost stamina and wear tools until they break, the Chemistry Bench, Industrial Forge, Grill and Cooker work and more of The Island's building pieces place. The bow, thrown spear, Simple Pistol and Longneck shoot with their cooked ammunition, wear, torpor and structure damage.

### 2. Windows native Blood build (`openark-blood-ui/`, Windows studio/client targets)

Deep worktree paths plus `.blood/store` object paths hit Windows `MAX_PATH` (260 chars). Build from a short directory or junction (such as `C:\b\ui` or `%TEMP%\openark-ui`) using:

- Compiler: `%LOCALAPPDATA%\Programs\Blood\bin\blood.exe`
- Clang / LLD: `%LOCALAPPDATA%\Programs\LLVM\bin` (`clang.exe`, `lld-link.exe`)
- Read-only Windows CRT & SDK sysroot: `%USERPROFILE%\.xwin\splat-desktop` (`crt\include`, `sdk\include\{ucrt,um,shared}`, `crt\lib\x86_64`, `sdk\lib\{ucrt,um}\x86_64`)

Hard boundaries:
- Never modify `%USERPROFILE%\.xwin\splat` (use `splat-desktop` read-only).
- Never modify the Steam ARK install (`<ARK_DIR>`) or drop unsigned `ark_payload.dll` into it.
- Never launch `ShooterGame.exe` in automated tests.

### 3. Real-asset verification (no synthetic placeholders)

Synthetic self-written fixtures are only for unit-level codec regression tests. Visual, studio, server, and asset checks must verify against **real read-only cooked ARK `.uasset`, `.umap`, and `.ark` files** from `<ARK_DIR>\ShooterGame\Content\...` or saved worlds:

- `.uasset` round-trip check: `blood-ark-core inspect-uasset <ARK_DIR>/.../Asset.uasset`
- Studio 3D & asset preview: `openark-blood-studio inspect-uasset <file.uasset>` and `openark-blood-studio render3d <out_dir> --asset <file.uasset>`
- Standalone client asset decode: `blood-ark-client inspect <file.uasset>` (scene renders: `blood-ark-client island <out.png>` or `showcase <out.png>`)
- Blueprint VM opcode census on cooked mods/maps: `blood-ark-bpvm census <file.uasset>`
- Real `.ark` v9 world save parity: `blood-ark-server inspect-save <save.ark>`
- Desktop app headless verification (no game launch): `openark-blood-ui --version`, `--status`, `--dry-run-launch`, `--verify-fixes`, `--tiny-status`, `--screenshot-all <out_dir>`; `--tiny-install --tiny-dir <folder>` builds a real Tiny Install there without changing which ARK you play
- Drive the desktop app like a user, no window: `OpenARK.exe --drive tree|state|act <click:<label|#id>|key:<name>|type:<text>|tree|state>... [--page p] [--live]` (nothing is launched or written; work it would have started comes back as `effects`)
- Test a server feature from a recording, not the live game. A corpus holds one recording per feature, each starting where the last one's world ended: play the feature once on `bun tools/accept/replay.ts record <corpus> <feature> --bin <server>`, then after each fix `replay.ts run <corpus> [<feature>...] --bin <server> [--until <tick>] [--grep <regex>]` (no game; a short feature takes ~20 s, 15 s of it loading TheIsland; four run at once). Run the build before your change with `--bless` first: every later run then says which channels send the client something different (two runs of one build send the same bytes). `replay.ts query <corpus> <regex>` answers from the last run with no server, in under a second. It checks what the server decides and sends, not what the client draws. The server's cooked content is copied once into `%LOCALAPPDATA%\OpenARK-accept\server-content`; a recording holds player names, so it stays out of Git
- Only to capture a missing recording, drive the hidden-desktop rig game like a player, never with server cheats: `bun tools/accept/rig.ts drive --owner <who> tree|state|ui|act <step>...` — real keys (`key:F`), inventory transfer, `level:` / `learn:` / `craft:`, `hotbar-assign:` and `place:`; run it with no step for the list
- Rig slots are thin overlays of the Tiny folder (hardlinks; junctions when the rig is on another drive), in `OPENARK_ACCEPT_RIG`, else `V:\OpenARK-accept` if that folder exists, else `%LOCALAPPDATA%\OpenARK-accept`. `prepare`/`install` prune day-old dumps and logs and fail a slot holding over 2 GiB of its own files; the shared stream cache starts empty and is dropped past 8 GiB

## What OpenARK does

`openark` is `bun tools/openark.ts`; `openark vps` forwards to `ark-render/tools/vps.ts`; `ark` runs on the game server (`openark vps sh --cmd "ark ..."`). `openark hygiene-check` verifies every path and command below exists.

| Side | Task | How | Code |
|---|---|---|---|
| Client | Public all-players Windows desktop app, the new `OpenARK.exe` (`openark-blood-ui/`, native D3D12 Blood `pkg/ui`) | `blood build` (`--version`, `--status`, `--dry-run-launch`, `--verify-fixes`, `--install-fixes`, `--uninstall-fixes`, `--tiny-status`, `--tiny-install`, `--screenshot-all`); release packaging `openark-blood-ui/package-release.ps1` | `openark-blood-ui/package.blood`, `openark-blood-ui/main.blood`, `openark-blood-ui/cli.blood`, `openark-blood-ui/patcher.blood`, `openark-blood-ui/bundle.blood`, `openark-blood-ui/tiny.blood`, `openark-blood-ui/steam_depot.blood`, `openark-blood-ui/steam_cdn.blood`, `openark-blood-ui/battleye.blood`, `openark-blood-ui/views.blood`, `openark-blood-ui/backend.blood`, `openark-blood-ui/native/openark_win.c` |
| Server | Private cluster panel in Blood (SQLite WAL, OAuth2/PKCE, RCON, `HostOps`, INI/mods/backups, client feed/SSE, `migrate`) | `blood test`, `blood build` (`blood/workspace.blood`) | `blood/workspace.blood`, `blood/panel/api.blood`, `blood/panel/people.blood`, `blood/panel/host.blood`, `blood/panel/oauth.blood`, `blood/panel/ini.blood`, `blood/panel/client_routes.blood`, `blood/panel/migrate.blood` |
| Both | Native Blood developer CLI (`openark-cli`: `hygiene-check`, `status`, `maps-check`, `offset-lint`, `stock-drift`, `dev-check`, `symbols`, `files`, `search`, `lookup`, `have`, `pdb`, `vps`, `mod`, `server`, `setup-worktree`, `mod-pack`, `asset`) | `blood test blood/cli`, `blood build openark_cli.main` (`workspace.blood`) | `blood/cli/main.blood`, `blood/cli/asset.blood`, `blood/cli/hygiene.blood`, `blood/cli/pdb.blood`, `blood/cli/have.blood`, `blood/cli/modpack.blood` |
| Both | Read cooked values instead of guessing them: class defaults, component transforms, sockets, bones, material parameters, dino colour RGB, widget slots, referenced assets | `openark asset dump <target>`: a file, `/Game/` path or bare name (`--filter`, `--inherit`, `--json`, `--content`) | `blood-ark-core/dump.blood`, `blood/cli/asset.blood` |
| Both | Blood Mod Studio + 3D `wgpu-native` preview + Mod Packer (real read-only `.uasset` meshes/textures, FX timeline, audio, `.mod.zip`) | `blood test`, `blood build` (`workspace.blood`; `inspect-uasset`, `render3d --asset`) | `workspace.blood`, `openark-blood-studio/main.blood`, `openark-blood-studio/uasset_loader.blood`, `openark-blood-studio/scene3d.blood`, `openark-blood-studio/mod_pack.blood` |
| Both | Pure-Blood UE 4.5 `.uasset` codec & zero-alloc SoA movement kernel | `blood test` (`inspect-uasset`, `bench`, `self-check`) | `blood-ark-core/package.blood`, `blood-ark-core/uasset.blood`, `blood-ark-core/movement.blood` |
| Server | Pure-Blood dedicated server (`.ark` v9, `.arkprofile`/`.arktribe`, NetGUID/`FRepLayout`/RPC UDP, SAH BVH collision, 30 Hz SoA) | `blood test`, `blood build` (`inspect-save`, `e2e-udp`, `serve`) | `blood-ark-server/package.blood`, `blood-ark-server/save.blood`, `blood-ark-server/profile.blood`, `blood-ark-server/net.blood`, `blood-ark-server/replication.blood`, `blood-ark-server/physics.blood`, `blood-ark-server/server.blood`, `blood-ark-server/server_rpc.blood`, `blood-ark-server/dino_rules.blood`, `blood-ark-server/world_movement.blood` |
| Client | Pure-Blood standalone 3D client (UE 4.5 mesh/texture/landscape decoder, SoA world, `wgpu-native`) | `blood test`, `blood build` (`inspect`, `island`, `render-umg`, `join`, `self-check`) | `blood-ark-client/package.blood`, `blood-ark-client/ue4_mesh.blood`, `blood-ark-client/soa_world.blood`, `blood-ark-client/renderer.blood`, `blood-ark-client/c/wgpu_shim.c` |
| Server | Pure-Blood UE 4.5 Kismet Blueprint bytecode VM, multi-package AOT `cdylib` (Linux `.so` + Windows `.dll`), & runtime API | `blood test`, `blood build` (`self-check`, `census`, `thunk-audit`, `run`, `aot-compile`, `aot-hybrid-bench`, `aot-graph-bench`, `runtime-probe`) | `blood-ark-bpvm/package.blood`, `blood-ark-bpvm/opcodes.blood`, `blood-ark-bpvm/vm.blood`, `blood-ark-bpvm/loader.blood`, `blood-ark-bpvm/pkg_graph.blood`, `blood-ark-bpvm/thunks_ark_ext.blood`, `blood-ark-bpvm/thunks_ark_ext2.blood`, `blood-ark-bpvm/thunks_ark_ext3.blood`, `blood-ark-bpvm/thunks_ark_ext4.blood`, `blood-ark-bpvm/bp_aot.blood`, `blood-ark-bpvm/bp_aot_graph.blood`, `blood-ark-bpvm/bp_runtime_api.blood` |
| Both | Find existing pieces before building (CLIs, crates, scripts, overlaps, unlanded branches, sibling repos) | `openark have`, `openark have --domains`, `openark have --audit`, `openark have --check` | `tools/have.ts`, `tools/have-map.json` |
| Both | Hygiene, doc-drift, rails, FString & raw-offset gate | `openark hygiene-check`, `openark hygiene-check --rules` | `tools/openark-hygiene.ts`, `tools/openark-hygiene-rules.ts` |
| Both | Land (`main` FF only, one gate) and release train | `door`, `openark train status`, `openark train --rehearse`, `openark train` | `door.json`, `tools/check.ts`, `tools/train.ts`, `tools/ship-inputs.ts`, `tools/app-release.ts`, `tools/app-version.ts`, `.github/workflows/release.yml` |
| Both | Live cluster truth, 30 s sweeps, and live payload reload (live stock shims) | `openark live`, `openark sweep`, `openark reload` | `cluster/wanted.json`, `tools/sweep.ts`, `tools/reload.ts` |
| Both | Offline mod UI previews, API checks & cooked `.uasset`/`.mod` packager (legacy TS/Rust mod tooling) | `openark mod ui`, `openark mod check`, `openark mod pack` | `tools/mod.ts`, `ark-render/tools/mod/mod.ts`, `ark-render/crates/ark-ui`, `ark-render/crates/ui-raster` |
| Both | Live-swap frozen shims into Tiny / Steam / server maps | `openark dev` | `tools/dev.ts`, `ark-render/crates/ark-loader/src/local_swap.rs`, `ark-render/tools/vps/live.ts`, `ark-render/crates/arkfix/src/hotswap.rs` |
| Both | Symbol/layout queries & Ghidra pseudo-C lookup (reference ground truth from Windows PDB + Linux server) | `openark lookup`, `openark pdb where`, `openark sdk`, `openark map check`, `openark decompile` | `tools/lookup.ts`, `tools/openark-pdb.ts`, `tools/pdb-fast.ts` (its src, symbols, struct and disasm verbs use binary-decompile when it is on PATH: no Java), `tools/map.ts`, `tools/decompile.ts`, `games/evolved/arkpdb/src/bin/pdbscan.rs`, `games/evolved/ark-server-abi/src/offsets.rs` |
| Server | Live server tracing: `openark hook server [Class::Method...]` boots a disposable Linux `ShooterGameServer` (no network, live maps untouched) with runtime-hook in from the first instruction; bare `openark hook <verb>` drives runtime-hook on a process of your own | `openark hook` | `blood/cli/hook.blood`, `blood/cli/pdb.blood` |
| Client | Legacy `OpenARK.exe`: the paused Rust `installer/` patcher (Tiny install, server join, Workshop mods, diagnostics, updates). These subcommands are not in the Blood `OpenARK.exe` | `OpenARK.exe install`, `OpenARK.exe tiny status`, `OpenARK.exe servers`, `OpenARK.exe mods status`, `OpenARK.exe game status`, `OpenARK.exe update check`; `bun run bench` | `installer/src/api/install.rs`, `installer/src/api/tiny.rs`, `installer/src/api/servers.rs`, `installer/src/api/mods.rs`, `installer/src/api/game.rs`, `installer/src/api/update.rs`, `ark-render/crates/ark-stream/src/cache.rs`, `tools/tiny-bench.ts` |
| Client | Frozen stock-client D3D11 proxy loader, boot-crash rollback & in-game patches (`d3d11.dll` + `ark_payload.dll`) | Automatic (`ARK_OPT_DISABLE=...`); `openark sim run tame-orders`, `openark sim run craft-two-way`, `openark sim run shrink-gate` | `ark-render/crates/ark-loader/src/lifecycle.rs`, `ark-render/crates/ark-render/src/opt_registry.rs`, `ark-render/crates/ark-render/src/wheel`, `ark-render/crates/ark-render/src/phone`, `ark-render/crates/ark-render/src/hitreg.rs` |
| Server | Live stock-server cluster ops, RCON, settings, backups, testmaps, profiling & handover (`ark` commands that go through the panel are served by `blood/panel/`) | `ark start`, `ark stop`, `ark restart`, `ark players`, `ark backup`; `openark server`, `openark vps ship`, `openark vps testmap`, `openark vps profile` | `ark-render/crates/panel/src/api/cli.rs`, `ark-render/crates/arkrcon/src/lib.rs`, `ark-render/crates/livemods/src/live_settings/mod.rs`, `ark-render/crates/arkfix/src/lib.rs`, `ark-render/tools/vps/ship.ts`, `ark-render/tools/vps/profile.ts` |
| Server | In-game chat control (`ai <request>`) & live Workshop mod add/remove | `openark chat watch`; `ark boot-mods`; `openark sim run live-mod-add` | `tools/chat-agent.ts`, `ark-render/crates/livemods/src/chat_requests.rs`, `ark-render/crates/livemods/src/sync.rs`, `ark-render/crates/panel/src/modinstall.rs` |
| Both | Release proof & retired PC accept rig (code/sim probes + single isolated client-join smoke) | `openark ingame score`, `openark ingame code`, `openark ingame pc-smoke` | `tools/ingame/probes.json`, `tools/ingame/ingame.ts`, `tools/ingame/proof.ts`, `accept.json` |
| Server | Reference-only paused Rust server & parity tools (read for UE 4.5 formats/movement truth; do NOT build new features here) | `openark rust-loop plan`, `openark stock-compare`, `openark difftest`, `openark pkg`, `openark net` | `games/evolved/ark-server`, `games/evolved/ark-movement`, `games/evolved/ark-package`, `games/evolved/ark-server-net`, `tools/rust-plan.ts`, `tools/stock-compare.ts` |

## Frozen Stock-Client Shims (`ark-render`): On, Off, Archived, Dropped

This section applies only to the frozen D3D11 shim inside stock `ShooterGame.exe` (`ark-render/crates/ark-render/src/opt_registry.rs`). Standalone client work lives in `blood-ark-client/`.

- **On by default:** `visfix` / `vis_oracle` (repaired visibility & texture ordering), `visfix.shadow_gather`, `cpufix` (`gc_incremental_purge`, `hud_view`), `loadfix` (`stream_file`, `missing_movie`), `shaderfix.terrain_shadow`, `browserfix`, `graphics`, `hitreg`, `dino_collision`, `buildfix`, `wheel`.
- **Built but OFF (`-arkriskyfixes` / opt-in):** `boot.tickfix` (needs listless redesign; Dec 7 audit found use-after-free), `boot.mallocfix` (memory races; safe version had negligible FPS gain), `boot.chunkmerge` (crash/stale destroyed walls), `cpufix.gc_walk` & `cpufix.stream_fetch_ahead` (unmeasured in-game), `cullfix.hidden_draws` (0 FPS gain), `visfix.near_box`, `keep_world`, `chat` (unconfirmed live), `-vulkan` (descriptor-set cap + missing D3D11 sky plug-in).
- **Archived (git tags, not in product):** `archive/ark-render/rust-renderer` and `archive/asa-render/main` (guessed materials by name, 0.43 visual similarity — dead end for matching ARK's picture; DXBC translator remains in `ark-render/crates/dxbc`).
- **Dropped (do not rebuild):** `vis_oracle` skipping unseen creature updates (froze distant dinos), stasis/FindFloor/POI/HUD skip gates (altered gameplay), `-arkslatefix` (sluggish menus), process-priority boosts, triangle reordering, faster physics POI/mate searches (0 FPS gain), moving sky off the render thread, smaller foliage occlusion clumps.

## Architecture

| Path | Status | Responsibility |
|---|---|---|
| `blood-ark-client/` | **Maturing (Blood)** | Pillar 1: Standalone 3D ARK client derived 100% from real cooked UE 4.5 assets |
| `openark-blood-ui/` | **Ready, unreleased `v0.4.6`** | Pillar 2: Public all-players Windows desktop app (`pkg/ui` D3D12 → `OpenARK.exe`) |
| `blood-ark-{server,bpvm,core}/` | **Maturing (Blood)** | Pillar 3: Dedicated server (`ShooterGameServer.pdb` v361.7 parity), Kismet Blueprint VM, UE 4.5 core |
| `blood/panel/` | **Live in prod (Blood)** | Private cluster web panel (`openark-panel`, live on `gameservers.noisemakerjon.com`) |
| `blood/cli/` | **Active (Blood)** | Native developer CLI (`openark-cli`: `hygiene-check`, `status`, `maps-check`, `offset-lint`, `stock-drift`, `dev-check`, `symbols`, `files`, `search`, `lookup`, `have`, `pdb`, `vps`, `mod`, `server`, `setup-worktree`, `mod-pack`, `asset dump`) |
| `openark-blood-studio/` | **Working (Blood)** | Mod Studio + 3D `wgpu-native` preview + UMG/`UFont` inspector + Mod Packer (real `.uasset` assets) |
| `ark-render/crates/{ark-loader,ark-loader-abi,ark-render,ark-stream,ark-texwire}` | **Frozen shim** | Stock `ShooterGame.exe` `d3d11.dll` proxy, signed `ark_payload.dll`, Tiny Streaming |
| `ark-render/crates/{arkfix,arkhook,ark-net-fast,livemods,modharness,arkrcon,arkswarm,panel}` | **Frozen shim / legacy** | Stock Linux server hooks, live mods, and legacy Rust cluster panel |
| `installer/` | **Legacy (replacing)** | Legacy Rust Win32 `OpenARK.exe` patcher/CLI (replaced by `openark-blood-ui/`) |
| `games/evolved/` | **Reference / paused Rust** | Ground truth (`arkpdb`, `ark-server-abi`) and paused Rust `ark-server` rewrite |
| `helpers/{ark-contracts,ark-metrics,game-toolkit}` | **Shared (shim/ref)** | Rust contracts, metrics, and typed memory rails for frozen shims |
| `tools/` & `ark-render/tools/` | **Active tooling** | Root `openark` CLI, `check.ts` after-land suite (`door.json` compiles the retired Rust only when a Rust file landed), hygiene gates, cluster ops (`vps.ts`) |

## Docs

- **Active Blood stack:** [docs/blood-vertical-slice.md](docs/blood-vertical-slice.md), [docs/blood-ark-server-roadmap.md](docs/blood-ark-server-roadmap.md), [docs/blood-ark-bpvm.md](docs/blood-ark-bpvm.md), [docs/blood-ark-client-roadmap.md](docs/blood-ark-client-roadmap.md), [docs/blood-ark-client.md](docs/blood-ark-client.md)
- **Frozen live-mod shims:** [docs/dino-books.md](docs/dino-books.md), [docs/dino-books-motion.md](docs/dino-books-motion.md), [docs/live-mod-add-speed.md](docs/live-mod-add-speed.md)
- **Archived / historical notes:** [docs/live-truth-and-rollout-audit.md](docs/live-truth-and-rollout-audit.md), [docs/unlanded-work.md](docs/unlanded-work.md), [docs/possible-mobile.md](docs/possible-mobile.md)

## Commands

```sh
bun tools/openark.ts have <words>  # Find existing CLIs, packages, crates, overlaps, branches
bun tools/openark.ts commands      # List all CLI commands
bun tools/openark.ts hygiene-check # Docs, drift, rails, FString & raw-offset gate
bun tools/openark.ts dev-check     # Fast off-PC cross-platform verification
bun tools/openark.ts live --brief  # Live running cluster truth (never guess from prose)
door                               # The one gate: lands your committed slice on main
bun run check                      # Full after-land suite
```

See [AGENTS.md](AGENTS.md) for hard boundaries and workflow.
