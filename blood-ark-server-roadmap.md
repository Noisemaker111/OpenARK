# Blood ARK Server (`blood-ark-server`) — Architecture Feasibility Map & Roadmap

The paused Rust server crates compared below (everything under `games/evolved/` except the save, package and wire readers and the two reference crates) were deleted from trunk on 2026-12-27. Read them from git history.

An honest, crate-by-crate breakdown of rewriting the paused Rust ASE (`games/evolved/`) server stack in Blood (`v0.0.19`), grounded in the real 18 crates (~217k LOC total; ~189k LOC runtime excluding offline PDB/ABI tooling) and what Slice 1 proved on Linux x86_64.

## Executive Verdict

- **Pure Blood covers ~97% of the server runtime cleanly** — including binary `.ark`/`.uasset` parsing, UE 4.5 bitstreams/UDP/A2S/RCON, SoA world simulation, SAH BVH collision queries (`ark-physics` already decodes cooked PhysX 3.4 shapes without linking `libPhysX`), Kismet Blueprint bytecode VM (`ark-bpvm`), AI, gameplay, and mods runtime.
- **Only ONE hard C ABI shim is required for stock `ShooterGame.exe` Steam clients:** `libsteam_api.so` (`SteamGameServer012` vtable calls for Valve Master Server registration + `ISteamGameServer::SendUserConnectAndAuthenticate` auth-ticket verification). In offline / Goldberg / Blood-client mode (`--no-steam-auth`), **zero C shims are needed**.
- **The real engineering bottleneck is NOT Blood — it is ASE wire/gameplay parity surface area**, specifically `FRepLayout` generated property tables + RPC dispatch (`ark-server-net`: 35k LOC) and stock `ShooterGameServer` gameplay/BP thunks (`ark-server` + `ark-bp-thunks` + `ark-gameplay` + `ark-ai`: ~96k LOC). Blood's `@derive(std.SoA)`, `@budget(max_heap_allocs: 0)`, `pkg/verify` DPOR/property proofs, and sub-second builds make iterating on that surface dramatically faster and safer than Rust.

---

## Slice 3 Measured Benchmarks (Linux x86_64 & Windows x86_64, Blood `0.0.19`)

| Metric | Measured Result | Notes |
|---|---|---|
| Check & Lint (Linux + Windows) | **0 errors, 0 lint findings** | `blood check --all-errors`: `ok`; `blood lint` on all 20 `.blood` files: `0 findings` |
| Release test suite (`BLOOD_RT_SCRUB=1` Linux + Windows) | **24/24 passed** | Includes all 10 stock v361.7 layouts/checksums, 12 golden post-join RPC byte vectors, cooked `PxConvexMesh`+`PhysXPC`+multi-tile BVH, live UDP E2E, `verify.property`, and `verify.explore_dpor` |
| Standalone binary size (stripped Linux / Windows) | **1,285 KiB** (`1,315,600 B`) Linux / **1,326 KiB** (`1,357,824 B`) Windows | Entire Slice 3 server in ~1.3 MiB standalone native binary |
| Stock v361.7 `FRepLayout` & `FClassNetCache` parity | **10 core classes, 761 handles; 711 calls of 46 classes** | 1:1 with the deleted Rust `stock_layouts.rs` reference in git history (`WorldSettings`, `ShooterGameState`, `DayCycleManager`, `ShooterPlayerController`, `ShooterPlayerState`, `ShooterCharacter`, `PrimalDinoCharacter`, `PrimalCharacterStatusComponent`, `PrimalInventoryComponent`, `CharacterMovementComponent`); the calls are `stock_calls.blood`, written by `bun tools/gen-stock-calls.ts` from ARK's own registration code (only `ClientWasKicked` is left out: a localised text) |
| Real cooked `TheIsland` `.umap` streaming load (Windows) | **6 real `.umap`s decoded in ~647 ms total** | `TheIsland.umap` (`15.01 ms`, 289/291 `BodySetup`s, 372 `PxConvexMesh` hulls, 4,382 BVH tris), `landscapesublevel.umap` (1.49 GB streamed in **`628.42 ms`**, **729/729 `PxHeightField` tiles**, **47,403,225 samples**, **94,064,328 terrain tris**), `b1_far.umap` (`0.91 ms`, 1 `PxTriangleMesh`, 2,422 BVH tris), plus `d4_near_wip`/`e3_near_wip`/`e4_near_wip` real `PackageGuid`s, `WorldTileInfo`, and 310 static `NetGUID`s; `CollisionWorld` SAH BVH built in `95.12 ms` with live raycast + capsule sweep hits |
| Live localhost UDP E2E (1k dinos, 5 clients, 60 ticks) | **0.1811 ms avg MSPT** (`min=0.1264`, `max=0.4309`) | 5/5 `NMT_Join`, 50 `ActorChannel` spawns (10 channels/client), 669 `FRepLayout` deltas, 30 inbound post-join PC RPCs (`ServerNotifyLoadedWorld`, `ServerAcknowledgePossession`, `ServerShortTimeout`, `ServerUpdateCamera`, `ServerRequestActorItems`, `ServerRequestRespawnAtPoint`), 50 outbound spawn RPCs (`ClientSetViewTarget`, `ClientRestart`, `ClientSetHUD`, etc.), 5 `ClientSetHUDAndInitUIScenes`, 10 actor-item fences, 60 `ServerMove` RPCs, collision snaps/blocks, `.arkprofile` disk persistence, and A2S INFO/PLAYER/RULES |

---

## Slice 2 Measured Benchmarks (Linux x86_64, Blood `0.0.19`)

| Metric | Measured Result | Notes |
|---|---|---|
| Release build (`blood build`) | **9.11 s** (`9,111 ms`) | Full standalone binary (save + profile/tribe + A2S/UDP + NetGUID/`FRepLayout`/`UActorChannel`/RPCs + cooked PhysX/SAH BVH + 30 Hz SoA) |
| Check & Lint | **0 errors, 0 lint findings** | `blood check --all-errors`: `ok`; `blood lint` on all 13 `.blood` files: `0 findings` |
| Release test suite (`BLOOD_RT_SCRUB=1`) | **18/18 passed** | Includes zero-alloc collision tick, cooked PhysX/BVH sweeps, `.arkprofile`/`.arktribe` round-trip, `PackageMapClient`/`FRepLayout`/`ServerMove` RPCs, live UDP E2E, `verify.property`, and `verify.explore_dpor` |
| Standalone binary size (stripped) | **1,009 KiB** (`1,033,336 B`) | Entire Slice 2 server in ~1 MiB static binary |
| SAH BVH build (4,080 tris, 3,277 nodes) | **2.96 ms** | 12-bin SAH with in-place leaf-order triangle packing |
| SAH BVH raycast (0 heap allocs) | **421.47 ns/ray** (**2.37M rays/s**) | `@budget(max_heap_allocs: 0)` front-to-back traversal |
| SAH BVH sphere sweep (0 heap allocs) | **566.15 ns/sweep** (**1.77M sweeps/s**) | `@budget(max_heap_allocs: 0)` expanded-AABB traversal |
| SAH BVH capsule sweep (0 heap allocs) | **682.42 ns/sweep** (**1.47M sweeps/s**) | `@budget(max_heap_allocs: 0)` exact distance + conservative advancement |
| 1,000-actor 30 Hz tick + live collision + `FRepLayout` | **0.3237 ms/tick total** (`0.3052` sim+collision, `0.0186` rep) | **102.96x headroom** inside 33.33 ms budget; **2.75 MiB peak RSS** (`2,816 KiB`); 0 heap allocs in sim+collision |
| Live localhost UDP E2E (1k dinos, 5 clients, 60 ticks) | **0.3323 ms avg MSPT**, **3.00 MiB peak RSS** (`3,072 KiB`) | 5/5 `NMT_Join` + 40 `ActorChannel` spawns + 605 `FRepLayout` deltas + 60 `ServerMove` RPCs (`20` acks, `40` adjusts) + foundation ground-snap + wall block + byte-exact `.arkprofile` disk persistence + A2S INFO/PLAYER/RULES |

## Slice 1 Baseline Benchmarks (Linux x86_64, Blood `0.0.19`)

| Metric | Measured Result | Notes |
|---|---|---|
| Cold release build (`blood build`) | **7.06 s** (`7,064 ms`) | Full standalone binary (`.ark` + A2S + UE4 UDP + 30 Hz SoA) |
| Incremental `blood check` | **3.35 s** (`3,345 ms`) | `blood check --all-errors`: `ok`; `blood lint`: `0 findings` |
| Release test suite (`BLOOD_RT_SCRUB=1`) | **10/10 passed** (17 s) | Includes live UDP E2E, `verify.property`, and `verify.explore_dpor` |
| Standalone binary size (stripped) | **644 KiB** (`659,272 B`) | vs Rust `arksave` (save-only) at 492 KiB stripped / 3.34 MiB unstripped |
| `.ark` v9 parse (6.63 MiB, 20k objects) | **14.40 ms best** (**460.4 MiB/s**, **1.39M obj/s**) | **1.74x faster** than Rust `arksave` (25 ms best) on the exact same file; byte-identical cross-interop verified |
| 1,000-dino 30 Hz SoA tick (0 heap allocs) | **0.0433 ms/tick** (`43.3 ns/actor-tick`) | **770x headroom** inside 33.33 ms budget; **2.3 MiB peak RSS** |
| 10,000-dino 30 Hz SoA tick (0 heap allocs) | **0.5537 ms/tick** (`55.4 ns/actor-tick`) | **60.2x headroom** inside 33.33 ms budget; **3.7 MiB peak RSS** |
| Live localhost UDP E2E (1k dinos, 5 clients) | **0.0492 ms avg MSPT**, **2.56 MiB RSS** | 5/5 handshakes + A2S INFO/PLAYER/RULES + 2,160 decoded `FRepMovement` updates |
| Cross-process Python UDP -> live `serve` | **PASS** (`0.0723 ms avg MSPT` at 30 Hz) | External UDP client verified A2S_INFO, A2S_RULES challenge, and ARK pre-connect |

---

## Crate-by-Crate Feasibility Matrix (`games/evolved/`)

| Rust Crate | Files / LOC | Blood Target | Pure Blood or C Shim? | Slice 1 Status & Honest Assessment |
|---|---:|---|---|---|
| `ue-archive` | 2 / 400 | `save.blood` + `blood-ark-core/uasset.blood` | **Pure Blood** | **Done.** Byte-exact `FString` (`ArkStr`), `FName`, `FGuid`, `FPropertyTag`. |
| `ark-save` | 5 / 799 | `save.blood` | **Pure Blood** | **Done.** Full `.ark` v9 read/write (byte-identical round-trip), typed property decoder, dino extractor. |
| `ark-package` | 13 / 5,577 | `blood-ark-core/uasset.blood` (extend) | **Pure Blood** | **~50% done** in `blood-ark-core` (summary, Name/Import/Export tables, `FPropertyTag`, mod sidecars). Remaining: Blueprint `UClass`/`UStruct` bytecode & CDO extraction. |
| `ark-net` | 12 / 2,657 | `net.blood` | **Pure Blood** | **Core done.** Bitstream, packet/bunch framing, control messages. Remaining: passive `.arknet` wire-capture replay tool. |
| `ark-server-net` | 38 / 35,208 | `net.blood` + `replication.blood` | **Pure Blood + 1 thin C shim (`libsteam_api.so`)** | **Slice 2 done:** A2S, bitstream, pre-connect, reliable UDP/ACK/NAK/partial bunches, Control handshake, `PackageMapClient` hierarchical NetGUID export/ACK/NAK cache, `UActorChannel` `bOpen`/`bClose`/`MustBeMappedGUIDs`/content-block framing, `FRepLayout` delta serialization (ascending handles, `Role`/`RemoteRole` swap, dynamic arrays), and `FClassNetCache` RPC marshaling (`ServerMove`, `ClientAckGoodMove`, `ClientAdjustPosition`, `PlayerController` core RPCs). **Remaining:** full generated 38-class stock `FRepLayout` property tables + Blueprint RPC tables (`gen_layouts`), relevancy spatial grid, Source RCON, and the ~150-LOC `libsteam_api.so` (`SteamGameServer012`) shim when public Steam auth is enabled. |
| `ark-world` | 12 / 5,490 | `server.blood` + `world.blood` | **Pure Blood** | **Slice 1 done:** `@derive(std.SoA)` actor store, `.ark` save hydration, 30 Hz fixed tick. **Remaining:** CDO/level sub-package loader, `FTimerManager`, dense object handle map, `.ark` auto-save writer. |
| `ark-movement` | 11 / 8,105 | `server.blood` + `blood-ark-core/movement.blood` | **Pure Blood** | **Core physics done** (walking, braking, falling, air control, swimming, buoyancy, flying, stamina, bounds, `@budget(max_heap_allocs: 0)`). **Remaining:** capsule sweeps against BVH terrain/structures, step-up/walkable floor, movement base (platforms/rafts/saddles), PDB replay parity checks. |
| `ark-physics` | 14 / 9,809 | `physics.blood` | **Pure Blood** (no PhysX SDK!) | **Slice 2 core done:** cooked PhysX 3.4 `PxTriangleMesh` (`NXS\x01MESH`) and `PxHeightField` (`NXS\x01HFHF`) binary decoders, 12-bin SAH BVH builder, zero-alloc (`@budget(max_heap_allocs: 0)`) front-to-back raycast / sphere-sweep / capsule-sweep kernels, 2D DDA heightfield raycast, and `CollisionWorld` wired into 30 Hz ticks and `ServerMove` ground-snap/wall-blocking (`682 ns/capsule-sweep`). **Remaining:** cooked `PxConvexMesh` half-space hull decoder, `UBodySetup` `.uasset`/`.umap` map collision extractor, and oriented box/capsule primitives. |
| `ark-bpvm` | 15 / 6,586 | `blood-ark-bpvm/` | **Pure Blood** | **Core VM done (`blood-ark-bpvm/`).** Complete 74-token `EExprToken` decoder/encoder, `ECastToken` casts, flat-arena zero-alloc interpreter, core Kismet native libraries (Math, String, Array, System, Text), and UE 4.5 `.uasset` Blueprint loader. Remaining: wire into `blood-ark-server/` actor/mod execution. |
| `ark-bp-thunks` | 11 / 9,807 | `bp_thunks.blood` | **Pure Blood** | **Not started.** Native C++ thunk bindings callable from cooked Blueprints (math, actor getters, inventory/status helpers). Port incrementally by cooked-map demand. |
| `ark-ai` | 16 / 12,010 | `ai.blood` | **Pure Blood** | **Slice 1:** zero-alloc dino wander steering. **Remaining:** aggro/targeting, torpor/taming, navmesh/pathfinding, wild spawner zones, stasis/hibernation. |
| `ark-gameplay` | 12 / 10,909 | `gameplay.blood` | **Pure Blood** | **Not started.** Stats (HP/stam/food/water/weight/torpor), damage/combat, harvesting, inventory/containers, crafting/engrams, structures/snapping, doors, tribes. |
| `ark-mods-runtime` | 6 / 6,773 | `profile.blood` + `mods.blood` | **Pure Blood** | **Slice 2 done:** byte-exact `.arkprofile` (`UPrimalPlayerData`: SteamID, character name, level, XP, engrams, stat points, `normalize_on_load`) and `.arktribe` (`UPrimalTribeData`: tribe ID/name/owner/members, FIFO 400-cap `TribeLog`) binary container codecs wired into player join/move persistence. **Remaining:** `GameUserSettings.ini`/`Game.ini` parser, `PrimalGameData` remap overlays, and obelisk cluster-transfer blobs. |
| `ark-handover` | 7 / 6,458 | `handover.blood` | **Pure Blood** | **Not started.** Seamless live handover delta protocol between stock C++ and Blood server processes (only needed once live cluster swaps are targeted). |
| `ark-server` | 92 / 63,343 | `server.blood` + `main.blood` + subsystems | **Pure Blood** | **Slice 1:** standalone binary, live UDP game+query loop, 30 Hz SoA tick, save load, E2E harness. **Remaining:** wiring full gameplay/world/replication/RPC loop, admin commands, RCON server, graceful save-on-shutdown. |
| `ark-native-diag` | 7 / 4,825 | `diag.blood` | **Pure Blood** | **Not started.** Structured boot/tick/net diagnostics and trace recorder. |
| `ark-server-abi` | 36 / 10,710 | *Keep offline / generate tables* | **Offline reference** | Not linked into runtime; defines PDB-verified offsets, maps, and replication layouts used to generate Blood tables. |
| `arkpdb` | 30 / 17,650 | *Keep as offline tool* | **Offline tool** | Windows PDB / Linux binary symbol scanner. No reason to rewrite in Blood; continue running offline to verify game math and wire layouts. |

---

## Thin C Shims Required (Honest Boundary)

1. **`libsteam_api.so` (`SteamGameServer012`) — REQUIRED only for public Steam stock clients:**
   - Needed for Steam Master Server listing + `ISteamGameServer::SendUserConnectAndAuthenticate` real Steam auth tickets.
   - Surface is tiny: ~20 verified vtable slots (previously documented in the deleted Rust `steam_master.rs`, readable from git history) callable through Blood's `std.os.Libc` / `@ptr` FFI (`dlopen` + function pointer dispatch).
   - **Not needed** for localhost, LAN, Goldberg rig, or a future Blood client (`--no-steam-auth`).
2. **PhysX / Collision — NOT required** (pure-Blood cooked shape decoder + SAH BVH mirrors `ark-physics`), unless a specific UE 4.5 cooked heightfield/convex edge case demands a validation oracle.
3. **Zlib / Decompression (for compressed `.uasset` chunks / cooked maps):**
   - Standard `.ark` v9 saves are uncompressed (already 100% pure Blood).
   - Compressed cooked `.umap`/`.uasset` bulk chunks (`COMPRESSION_ZLIB` / `Oodle`) can use Blood's std/pkg compression or a tiny zlib C shim if stock compressed `.umap` files are loaded directly.

---

## Exact Milestone Order to a Joinable Island Server

### Milestone 1 — Foundation & Live UDP Core (**Done in Slice 1**)
- `.ark` v9 byte-exact save parser/writer + typed property decoder + dino extractor (`save.blood`).
- Steam A2S UDP responder + UE 4.5 bitstream + pre-connect + reliable UDP framing + Control handshake (`net.blood`).
- Live 30 Hz `@derive(std.SoA)` world server with `@budget(max_heap_allocs: 0)` tick + `pkg/verify` DPOR actor/channel lock proof (`server.blood`, `main.blood`).

### Milestone 2 — Stock Client Join & Spawn on TheIsland (**Slice 3 Complete — Ready for `--no-steam-auth` Rig Smoke**)
- **Done in Slice 2:** `PackageMapClient` NetGUID export/ACK/NAK cache, `UActorChannel` `bOpen`/`bClose`/`MustBeMappedGUIDs`/content-block framing, `FRepLayout` delta codec + `Role`/`RemoteRole` swap, `FClassNetCache` RPC marshaling (`ServerMove`, `ClientAckGoodMove`, `ClientAdjustPosition`), and live multi-client UDP join + spawn + movement loop.
- **Done in Slice 3:**
  - Full 1:1 stock v361.7 `FRepLayout` & `FClassNetCache` tables (`stock_layouts.blood`: 10 core classes, 761 contiguous handles, 74 RPCs, verified 1:1 checksums + `StockNetGuidRegistry`).
  - Streaming real cooked `.umap` loader (`umap_loader.blood`): parses real read-only `TheIsland` `.umap` packages (`PackageGuid`, static actor `NetGUID` paths, `FWorldTileInfo`, 729/729 `PxHeightField` tiles, and `UBodySetup` `PxTriangleMesh` + `PxConvexMesh` hulls) directly into the zero-alloc SAH BVH `CollisionWorld`.
  - Full post-join stock spawn RPC sequence (`rpc_join.blood`): `ServerNotifyLoadedWorld`, `ServerAcknowledgePossession`, `ServerShortTimeout`, `ServerUpdateCamera`, `ClientSetHUD`, `ClientSetHUDAndInitUIScenes`, `ClientRestart`, `ClientSetViewTarget`, `ServerRequestActorItems`, `ClientStartReceivingActorItems`/`ClientFinishedReceivingActorItems`, and `ServerRequestRespawnAtPoint` wired live into `ArkServer` with 12 byte-exact golden wire vectors.
- **Remaining before live `--no-steam-auth` `ShooterGame.exe` rig smoke:**
  - Wire `--map-dir` startup flag into `serve` to load `TheIsland.umap` + `landscapesublevel.umap` into `ArkServer.collision` and `ArkServer.guid_cache` at boot (instead of the beach fixture).
  - Attach initial `PrimalCharacterStatusComponent` & `PrimalInventoryComponent` subobject property blocks inside the `ShooterCharacter` open bunch (health/stamina/max-weight CDO baselines).
  - Record a live join and 60 seconds of movement with the recorder, then check it by replay.

### Milestone 3 — Terrain & Structure Collision + Faithful Movement (**Core SAH BVH, Multi-Tile Real HeightField & Convex Hulls Done in Slice 3**)
- **Done in Slice 2–3:** cooked PhysX 3.4 `PxTriangleMesh`, `PxConvexMesh` (including `ICE\x01SUPM`/`GAUS`/`VALE` big convex hulls), and `PxHeightField` decoders; streaming real `TheIsland` `.umap` extraction (all 729 landscape tiles + 290 `BodySetup`s); 12-bin SAH BVH builder; zero-alloc `@budget(max_heap_allocs: 0)` multi-tile raycast/sphere/capsule sweeps; and `CollisionWorld` ground-snap + wall-blocking wired into `ServerMove` and 30 Hz SoA ticks.
- **Remaining:** resolving external `StaticMeshComponent` `.uasset` references across sublevels (`d4_near_wip`, `e3_near_wip`, etc.) into world instances, step-up/walkable-floor/platform movement-base support, and parity checks against ARK's own movement answers (`stock-answers`).
- **Gate:** Survivor walks up hills, swims in ocean, stops at rocks/walls, and matches stock movement traces within tolerance.

### Milestone 4 — Core Survival Loop (Dinos, Inventory, Harvesting, Building, Save Persistence)
- Port `ark-gameplay` (stats, damage, inventory, harvesting, crafting, structure placement, containers/doors) + `ark-ai` (wild dino wander/aggro/combat/taming).
- Wire periodic `.ark` v9 save persistence (`write_ark_save`) + `.arkprofile`/`.arktribe` saves (`ark-mods-runtime`).

---

## Live Stock `ShooterGame.exe v361.7` Verification (2026-12-23)

- **Specimen Implant icon fixed at root (`replication.blood`, `gameplay_rpcs.blood`, `server.blood`):** `Default__PrimalItem_StartingNote_C` has `bIgnoreDrawingItemButtonIcon=1`, `bUseBPDrawItemIcon=1`, `bUseBPGetItemIcon=1`, and `bUseBPInitializeItem=1`; `BPPreInitializeItem` only populates `LocalItemIcon` when `HasCustomItemData("InitData") == true`. `StockItemNetInfo` now serializes the exact PDB `operator<<(FArchive&, FCustomItemData&)` (`0x007a2df0`) entry (`CustomDataName="InitData"`, `CustomDataStrings=[Gender, NumID, PlayName]`, `CustomDataFloats=[0.0; 9]`) and `SerializeIntPacked(0)` for `CustomResourceRequirements.ArrayNum` (`FArchive` vtable `+0x48` in `FItemNetInfo::NetSerialize` `0x007a3760`). Verified live inside unmodified stock `ShooterGame.exe v361.7`: slot 0 renders the real glowing Specimen Implant crystal icon (no solid white square) with `0` NetGUID/RPC/NetFailure lines.
- **Survival & combat loop (`server.blood`):**
  - Stock `Weap::ServerStartFire` / `ServerStartAltFire` now routes melee hits through `apply_damage_and_torpor` (picking the nearest living dino in range), marks lethal kills dead with `ForceNetUpdate` + `15 XP`, and supports 2 corpse-harvest swings granting `RawMeat` + `Hide` + `5 XP`.
  - `ServerRequestLevelUp` now covers Health, Stamina, Oxygen, Food, Water, Weight, Melee, and Movement Speed with `[net-levelup]` / `[net-xp]` / `[net-place]` server audit logs.
  - Placed structures replicate to stock `ShooterGame.exe` peers with the stock `APrimalStructure` `FRepLayout` handle table (`stock_structures.blood`), the cooked class archetype, and the inventory subobject. Verified live: a crafted Campfire shows its placement ghost, places on South Beach sand, reads `Campfire (0): 100 / 100` with tribe and personal owner in the stock HUD, and is still there after disconnect and reconnect. (That run slotted the campfire server-side with a temporary rig-only line. `rig.ts drive` now does the slot and placement as a player; not yet re-run against this server.)
  - Survivor level-up caps (stamina, oxygen, food, water, weight, melee) persist across a server restart; a survivor killed while logged out wakes where they fell (there is no respawn screen yet).
  - Using a resource or an unplaced structure no longer consumes it; only consumables are used up.
  - Fixed: every movement packet added 2.5 XP to the saved profile (tens of thousands of XP after a rejoin). Fixed: the staged beach Dodos came back from a save as predators that killed the survivor.
  - Verified live against unmodified stock `ShooterGame.exe v361.7`: beach E-harvesting (Stone, Mejoberry, Fiber, Thatch, Wood, Flint, Narcoberry), crafting (`Stone Pick`, `Torch`, `Campfire`), hotbar equip (`WeapStonePick_C`), wild Dodo melee hits (`hp=40 -> 28 -> 18.1`), XP accumulation (`53.0 / 5`, `3` level-up points available), disconnect -> `.ark` save -> reconnect persistence, and `0` client/server decode errors.
  - Proof screenshots (under local `_proof/blood-ark-server/`): `blood-ark-probe-inventory.png`, `blood-ark-probe-pick-equipped.png`, `blood-ark-milestone-inventory.png`.
  - Spending level-up points on Health and Weight updates the stock inventory screen.
  - Fixed: wild Dodos sat half-sunk for stock players (they are now placed by capsule centre). Fists hit for their item spec's 8 damage, not a hard-coded 12.
  - Fixed: the staged beach Dodos kept their generated species' stats, including a torpor drain six times a Dodo's, so a knocked-out Dodo woke after about 20 seconds.
  - Verified live in stock: killing a wild Dodo and harvesting `RawMeat` + `Hide` from the corpse; punching one unconscious (stock ragdoll and `(Unconscious)` tag); and taming it on Mejoberries (stock reads `Tamed By: <survivor>`). That run held the Dodos still and placed the berries in the unconscious Dodo server-side.
  - Not yet verified in stock: chasing down a Dodo that flees, and everything in the "one wire protocol" list below. Feeding through the stock inventory screen and a tamed Dodo surviving a restart are covered by the player-driven pass below.

### One wire protocol for every client (2026-12-24, server tests only)

`blood-ark-server` no longer picks a protocol by client. Every peer gets the stock stream: Blueprint PlayerController, pawn, HUD and per-species dino archetypes, per-species inventory subobjects, the Specimen Implant and starter engrams, the level's own `DayCycleManager`, the stock item-list sequence, one capsule-centre movement resolver with the same 64 cm² correction threshold, and one spawn rule.

- **Three shims remain for `blood-ark-client`**, chosen only by its zero-HMAC preconnect and logged as `[NOT-1:1]`: the 8-byte `OK36` preconnect ack over raw UDP, the 6-field `FItemNetInfo` (engram entries are withheld and its weapon carries no `AssociatedItemNetInfo`), and the 10-handle structure layout.
- **`[NOT-1:1][HANDWRITTEN]` telemetry:** every other non-stock path (unported or undecodable RPCs, hand-written forage, corpse yields, item stats, fixed spawn point, staged Dodos, unvalidated movement without `--map-dir`, unreplicated foliage depletion, unreadable or unported recipes) prints once when first taken and again in a tally at shutdown.
- **Crafting recipes are read from cooked `PrimalItem*.uasset`** `BaseCraftingResourceRequirements` (54 recipes; the Campfire needs its stock 2 Wood). There is no hand-written fallback: without cooked content, crafting is off. Fifteen invented structure class paths and four item paths now name real cooked assets.
- **Item weights and stack sizes now match the cooked `PrimalItem` assets** (many were wrong: Thatch stacks to 200, the Bow weighs 7), item names come from the cooked class names, and saves write real item classes. Combat, food and taming numbers are still hand-entered.
- **Corpses** get `CorpseDestructionTime` from the cooked `CorpseLifespan` / `TamedCorpseLifespan` (300 s wild, 1800 s tamed by native default); wild and tamed dino bodies are removed when it passes and stay gone after a restart.
- Fixed along the way: survivors were snapped to foot height between movement packets; a capsule resting exactly on a floor mesh could not move; a dead survivor holding only the implant shed an empty death bag every tick; a cluster upload turned engram entries into real items.
- **Engram costs, level requirements and level points are read from cooked `PrimalGameData`** (`engrams.blood`, 46 entries). A new survivor knows only Stone Pick and Torch; everything else is learned with points. A level-up is refused without the XP on the cooked player ramp, and a crafted item whose cooked class allows slotting (`bCanSlot`, not equipment) goes to the first free hotbar slot. Items gained other ways (loot, `GiveItemNum`) are not auto-slotted yet.

### Player-driven stock pass on Windows (2026-12-23)

Stock `ShooterGame.exe` against this server with full `TheIsland` (`--map-dir`), driven only by `rig.ts drive` and movement input:

- Works: join on dry South Beach, walking, harvesting (rock, tree, bush, Stone Pick flint), levelling, learning Campfire, crafting Stone Pick and Campfire from their cooked recipes, hotbar placement, opening the placed Campfire, punching a Dodo unconscious, opening its inventory, depositing Mejoberries until it reads `Tamed By: <survivor>`, a dead Dodo reading `Decomposes In: 4:47` and giving Raw Meat and Hide, and, after an RCON `SaveWorld` + `DoExit` restart, the Campfire, the tamed Dodo and the survivor (engrams, inventory, hotbar, XP) all still there.
- Fixed by this pass: survivors could get stuck for good on low rocks (the server's capsule was narrower and reached below the feet; it now uses the cooked 45 x 86 capsule with 70 cm step-up); "Access Inventory" ran beach harvesting instead of opening the container; unknown view-inventory RPCs left the panel at "Receiving Remote Inventory..."; an item request for a container returned the player's own items; a rejoined survivor's punches hit like the pick they had out; wild dinos sat on team 50000, so stock treated them as another player's and offered no way into a knocked-out Dodo (their team is now the cooked `NamedTeamDefinitions` index, e.g. Herbivores 1).
- Known gaps: the Campfire's storage counter reads `-6 / 3` because the server does not yet give it its built-in cooking blueprint items, so cooking does not work; dinos walk into large rocks; a melee swing hits the nearest dino within 360 cm even behind the survivor, including their own tame; tamed dinos read `Aggression Level: Attacking Target`; corpse yields are a hand-written table; harvested trees and bushes stay visible.
- **Still to do:** `blood-ark-client` needs SteamNetworkingSockets, the stock item and structure layouts, and `CurrentWeapon` for equip state; the stock `InstancedFoliageActor` depletion path is unported.
- **Gate:** Harvest resources, craft & place a thatch hut + storage box, tame a dodo, restart `blood-ark-server`, rejoin, and verify everything persists cleanly (and loads in stock `ShooterGameServer`).

### Stock pass over the newer waves (2026-12-24)

Stock `ShooterGame.exe` v361.7 (ARK (Stream) content) against a local server:

- Seen working: join, spawn, rejoin with inventory, XP and engrams restored, walking, harvesting with E, punching and Stone Pick foraging, levelling, learning and crafting, placing and lighting a campfire, wood burning to charcoal, hunting a Dodo for meat and hide.
- Fixed, each with a wire test: a fire fuelled after the client saw it could not be lit (`bHasFuel` is initial-only, stock multicasts it); a fire with all three slots full never cooked; harvested foliage channels opened before the client had streamed the sublevel came back as `NMT_Abort` and stayed broken until rejoin.
- Confirmed in stock afterwards: "Light Fire" appears on a campfire the moment it is fuelled, with no reconnect; no channel abort on rejoin. Meat that had been stuck in a full fire cooked after the restart; a controlled full-slot cook was not repeated.
- Open: two craft requests in one session produced nothing (not reproduced, now logged); most staged wild dinos on a fresh world die within 40 minutes (the seeded synthetic herd; `serve` no longer seeds it by default).
- Not tried against stock: taming and riding in this pass, electricity and turrets, armor and guns, farming, breeding, high-level crafting stations.

### Stock client with no graphics (2026-12-24)

Only the recorder starts the stock client: `bun truth/record.ts client up --headless` runs `ShooterGame.exe` with Unreal's null renderer (`-arkheadless`), so it draws nothing and takes no GPU. It is for recording something missing, never for checking a change. The server needs full game content: a Tiny (streaming) install is not enough for `--map-dir`.

- Seen working: rejoining a saved survivor onto a beach with dropped items, staying connected.
- Fixed, with a wire test: the client dropped the connection (`ConnectionLost`) as soon as a dropped dung pile replicated. The server guessed which items carry stat values; it now reads each item's cooked `bUseItemStats`. The guess was wrong for dung, fertilizer, the paintbrush, rocket launcher, blood extractor, Tek trident, Thalassian launcher, and Gallimimus and Megalosaurus saddles.
- Fixed in the payload: the headless client crashed when The Island's sun shadows drew (the shader and culling patches expect real Direct3D).
- Fixed, with a wire test: no bow or gun could fire. A reload or equip sent `ClientSetClipAmmo` with `bOnlyUpdateItem` set, so the held weapon's own clip stayed empty. A hook on the client showed the clip going from 0 to 1 after the fix, and a Longneck then fired tranquilizer darts.
- Null-renderer limit: a bow cannot be shot headless, because the animation that shows the nocked arrow never runs.
- Fixed, with a wire test: shots flew over a creature's drawn body. Projectiles now hit the bodies of each creature's cooked physics asset in its reference pose (a lying creature also answers on its capsule); melee still uses the capsule.
- Fixed, with a wire test: the client could drop the connection right after rejoining. It names an inventory it has no NetGUID for yet by path, and the server echoed the placeholder GUID back. The request now resolves to that actor's inventory, and a bare placeholder is never written.
- Fixed, with a wire test: a client that crashed was never dropped, so its session kept driving the survivor beside the rejoined one. The same account joining again now ends the older session, and a connection silent for the game's `ConnectionTimeout` (300 s) is closed.
- Seen on the null renderer only: clicking Respawn after a death left the stock client waiting on its loading movie (`FDefaultGameMoviePlayer::WaitForMovieToFinish`); restarting the client rejoins fine.
- Seen working: three tranquilizer darts from a quality Longneck knock out a level-15 Phiomia. A hook on the stock client read `bIsSleeping` set and its torpor at 418.8, draining from 441.6. The null renderer draws nothing, so the fall itself was not watched.
- Fixed in the payload: the headless client asserted when the inventory screen opened, because the sky-light capture reads pixels back from a renderer that draws none (`ReflectionEnvironmentDiffuseIrradiance.cpp`). `-arkheadless` now skips that read.
- Seen working: feeding a knocked-out Phiomia Mejoberries through its inventory until it tamed (at 20x taming speed); the tame's radial menu then listed riding, inventory, behavior, ordering groups, harvest settings and options.
- Fixed, with a wire test: a saddled creature still offered "(Equip Saddle to Ride)". The server saddled it but never told the client; a worn saddle now goes to everyone who has the creature open.
- Fixed, with a wire test: Ride only changed server state, so the mount never moved. The rider's client now possesses the creature and its moves on the creature's channel drive it. The ridden creature must not also be the survivor's `MountedDino` (stock reads that as a shoulder pet and stops its movement).
- Fixed, with a wire test: dismounting flung a stock client into the sky. The survivor was put down half underground and the server then followed the client, still on the saddle, into the creature's body.
- Seen working: riding a saddled Phiomia forward and around, then dismounting onto the ground and walking off.
- Not fixed: on some of the beach the server's ground sits 20–30 cm above the client's, so it keeps correcting the client's height there, mounted or not.
- Seen working: whistle Stay held a tamed Phiomia while the survivor walked away and Follow brought it back. Its Behavior menu toggled wandering, ignoring group whistles, attacking only the conscious and looking at allies, and the labels flipped and survived a server restart. `rig.ts drive` now opens submenus: `menu:[Behavior]::Disable Wandering`.
- Fixed, with a wire test: "Enable Following" did nothing, and ordering-group picks would have done nothing. The stock client runs those itself, but only after the server answers the pick with `ClientDoMultiUse`; the server now does. It also tells clients who a tame follows (`TamedFollowTarget`), so the entry reads "Disable Following" while it does.
- Seen working: placing a generator, a vertical cable and an outlet, fuelling the generator through its inventory and turning it on (the menu then read "Turn Off"); placing a small crop plot and putting a seed and fertilizer in it.
- Fixed, with a wire test: a planted seed showed no plant. A crop plot now sends its crop state (`PlantedCrop`, `CurrentCropPhase`, water and fertilizer amounts, the watered/seeded/fruit flags), and a hook on the stock client saw it build the plant’s mesh from the seed’s cooked growth phases.
- Fixed, with a wire test: drinking from a waterskin, jar or canteen did nothing on land, and using one inside a crop plot did not water it. In stock a skin filled in the sea took the survivor’s water from 48 to 100, and another watered the plot before the seed went in (`rig.ts drive` step `use:item=<name>`).
- Not tried against stock: a crop growing to fruit (hours at normal speed; the server has no crop growth multiplier yet).
- Fixed: an Auto Turret would not go into the survivor's hands. Its item wears, and the server granted it with no durability; turret items now carry their cooked 100.
- Fixed, with a wire test: a turret on a live outlet offered no "Turn On". The server never told the client it was powered (`bIsPowered`).
- Fixed: the turret's targeting, range and warning submenus did not open (the server now answers the pick), and its ammo count stayed stale while it fired.
- Seen working: generator, outlet, turret switched on, set to "Only Wild Creatures", killing Dodos and using Advanced Rifle Bullets.
- Fixed, with a wire test: every creature showed level 1 and its class’s base health. The server never sent a dino’s status component; it now sends it under the name the creature’s Blueprint gives it, with level and stats. At difficulty 5 a stock client showed Dodos at levels 10 and 20 with 40 and 80 health. Admin `summon` now rolls a level like a wild spawn.
- Seen working: placing a metal foundation, walls, a doorframe, a door and a ceiling; the client asked for a snap, and the piece landed where its preview showed. A wall's Demolish removed it. Admin `gfi` now takes any part of a class name, as stock does (`gfi StoneWall` gave stone before).
- Fixed: armor used from the inventory stayed in the bag on a stock client. Putting it on or off now removes the item and adds it again, as stock does, and the client wears a Flak Chestpiece and Cloth Pants (`rig.ts drive` tree `worn`). Joining took armor off again (the fists swap cleared every equipped flag); it now stays on across a server restart.
- Open: aiming at an edge that already holds a wall, the headless client's preview stays on it while the server moves the piece to the next free point, which on flat ground can be a wall hanging below the foundation (there is no terrain check yet).
- Open: the headless client did not snap cables and outlets itself while placing; the server moves them onto the nearest point within 1.5 m, which does not always join the run you meant.
- Not tried against stock: the stance, targeting-range, follow-distance and add-to-group submenus (the harness cannot open them yet), harvest settings and options, tribe ranks and alliances (the harness cannot click inside the tribe screen), greenhouses, the ARK data screen (no way to reach an Obelisk), and everything else in the newer waves.

### Milestone 5 — Blueprint VM Integration, Steam Auth, & Production Readiness
- Wire `blood-ark-bpvm/` + demand-driven `ark-bp-thunks` into `blood-ark-server/` for cooked Blueprint actors & Workshop mods.
- Add the thin `libsteam_api.so` (`SteamGameServer012`) C FFI shim for real Steam auth + server browser listing, plus Source RCON (`blood/panel/rcon.blood`).
- **Gate:** Real Steam client joins a modded Island server, passes all offline parity suites, and holds 30 Hz under 10,000+ dinos and 50+ simulated players.

> **Fast track for a Blood Client:** If a custom Blood client connects instead of stock `ShooterGame.exe`, Milestones 2 & 5 collapse dramatically — you skip `FRepLayout` bit-level UE4 compatibility, `libsteam_api.so`, and Kismet Blueprint bytecode emulation, and can replicate the SoA actor columns directly over the already-working `net.blood` reliable/unreliable UDP channels!
