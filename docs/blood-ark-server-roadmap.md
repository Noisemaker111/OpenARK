# Blood ARK Server (`blood-ark-server`) — Architecture Feasibility Map & Roadmap

An honest, crate-by-crate breakdown of rewriting the paused Rust ASE (`games/evolved/`) server stack in Blood (`v0.0.19`), grounded in the real 18 crates (~217k LOC total; ~189k LOC runtime excluding offline PDB/ABI tooling) and what Slice 1 proved on Linux x86_64.

## Executive Verdict

- **Pure Blood covers ~97% of the server runtime cleanly** — including binary `.ark`/`.uasset` parsing, UE 4.5 bitstreams/UDP/A2S/RCON, SoA world simulation, SAH BVH collision queries (`ark-physics` already decodes cooked PhysX 3.4 shapes without linking `libPhysX`), Kismet Blueprint bytecode VM (`ark-bpvm`), AI, gameplay, and mods runtime.
- **Only ONE hard C ABI shim is required for stock `ShooterGame.exe` Steam clients:** `libsteam_api.so` (`SteamGameServer012` vtable calls for Valve Master Server registration + `ISteamGameServer::SendUserConnectAndAuthenticate` auth-ticket verification). In offline / Goldberg / Blood-client mode (`--no-steam-auth`), **zero C shims are needed**.
- **The real engineering bottleneck is NOT Blood — it is ASE wire/gameplay parity surface area**, specifically `FRepLayout` generated property tables + RPC dispatch (`ark-server-net`: 35k LOC) and stock `ShooterGameServer` gameplay/BP thunks (`ark-server` + `ark-bp-thunks` + `ark-gameplay` + `ark-ai`: ~96k LOC). Blood's `@derive(std.SoA)`, `@budget(max_heap_allocs: 0)`, `pkg/verify` DPOR/property proofs, and sub-second builds make iterating on that surface dramatically faster and safer than Rust.

---

## Slice 1 Measured Benchmarks (Linux x86_64, Blood `0.0.19`)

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
| `ark-server-net` | 38 / 35,208 | `net.blood` + `rep.blood` + `rcon.blood` | **Pure Blood + 1 thin C shim (`libsteam_api.so`)** | **Slice 1 done:** A2S (`INFO`/`PLAYER`/`RULES`/challenge/split), bitstream, pre-connect, reliable UDP/ACK/NAK/partial bunches, Control handshake. **Remaining (largest net chunk):** `PackageMapClient` NetGUID export cache, `FRepLayout` property serialization (~12k LOC generated/table-driven), RPC dispatch, relevancy grid, Source RCON (already proven in `blood/panel/rcon.blood`), and a ~150-LOC `@ptr` FFI shim to `libsteam_api.so` (`SteamGameServer012` vtable) only when real Steam auth/Master Server is enabled. |
| `ark-world` | 12 / 5,490 | `server.blood` + `world.blood` | **Pure Blood** | **Slice 1 done:** `@derive(std.SoA)` actor store, `.ark` save hydration, 30 Hz fixed tick. **Remaining:** CDO/level sub-package loader, `FTimerManager`, dense object handle map, `.ark` auto-save writer. |
| `ark-movement` | 11 / 8,105 | `server.blood` + `blood-ark-core/movement.blood` | **Pure Blood** | **Core physics done** (walking, braking, falling, air control, swimming, buoyancy, flying, stamina, bounds, `@budget(max_heap_allocs: 0)`). **Remaining:** capsule sweeps against BVH terrain/structures, step-up/walkable floor, movement base (platforms/rafts/saddles), PDB replay parity checks. |
| `ark-physics` | 14 / 9,809 | `physics.blood` | **Pure Blood** (no PhysX SDK!) | **Not started.** Notably, `games/evolved/ark-physics` does **not** link PhysX C++ — it decodes UE 4.5 cooked PhysX 3.4 convex/trimesh/heightfield collision directly into a compact SAH BVH + raycast/capsule-sweep engine. Maps 1:1 to pure Blood `@derive(std.SoA)` BVH nodes with zero heap allocs on queries. Optional fallback: thin C shim to PhysX 3.4 only if a specific cooked shape diverges. |
| `ark-bpvm` | 15 / 6,586 | `bpvm.blood` | **Pure Blood** | **Not started.** Stack/bytecode interpreter for UE 4.5 Kismet (`EExprToken`) scripts. Clean pure Blood port; flat bytecode + value stack fits Blood ownership with zero GC overhead. |
| `ark-bp-thunks` | 11 / 9,807 | `bp_thunks.blood` | **Pure Blood** | **Not started.** Native C++ thunk bindings callable from cooked Blueprints (math, actor getters, inventory/status helpers). Port incrementally by cooked-map demand. |
| `ark-ai` | 16 / 12,010 | `ai.blood` | **Pure Blood** | **Slice 1:** zero-alloc dino wander steering. **Remaining:** aggro/targeting, torpor/taming, navmesh/pathfinding, wild spawner zones, stasis/hibernation. |
| `ark-gameplay` | 12 / 10,909 | `gameplay.blood` | **Pure Blood** | **Not started.** Stats (HP/stam/food/water/weight/torpor), damage/combat, harvesting, inventory/containers, crafting/engrams, structures/snapping, doors, tribes. |
| `ark-mods-runtime` | 6 / 6,773 | `mods.blood` | **Pure Blood** | **Not started.** `GameUserSettings.ini`/`Game.ini` parser, `.arkprofile`/`.arktribe` reader/writer, `PrimalGameData` remap overlays, cluster transfers. |
| `ark-handover` | 7 / 6,458 | `handover.blood` | **Pure Blood** | **Not started.** Seamless live handover delta protocol between stock C++ and Blood server processes (only needed once live cluster swaps are targeted). |
| `ark-server` | 92 / 63,343 | `server.blood` + `main.blood` + subsystems | **Pure Blood** | **Slice 1:** standalone binary, live UDP game+query loop, 30 Hz SoA tick, save load, E2E harness. **Remaining:** wiring full gameplay/world/replication/RPC loop, admin commands, RCON server, graceful save-on-shutdown. |
| `ark-native-diag` | 7 / 4,825 | `diag.blood` | **Pure Blood** | **Not started.** Structured boot/tick/net diagnostics and trace recorder. |
| `ark-server-abi` | 36 / 10,710 | *Keep offline / generate tables* | **Offline reference** | Not linked into runtime; defines PDB-verified offsets, maps, and replication layouts used to generate Blood tables. |
| `arkpdb` | 30 / 17,650 | *Keep as offline tool* | **Offline tool** | Windows PDB / Linux binary symbol scanner. No reason to rewrite in Blood; continue running offline to verify game math and wire layouts. |

---

## Thin C Shims Required (Honest Boundary)

1. **`libsteam_api.so` (`SteamGameServer012`) — REQUIRED only for public Steam stock clients:**
   - Needed for Steam Master Server listing + `ISteamGameServer::SendUserConnectAndAuthenticate` real Steam auth tickets.
   - Surface is tiny: ~20 verified vtable slots (documented in `games/evolved/ark-server-net/src/steam_master.rs`) callable through Blood's `std.os.Libc` / `@ptr` FFI (`dlopen` + function pointer dispatch).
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

### Milestone 2 — Stock Client Join & Spawn on TheIsland (Empty Beach)
- Port `PackageMapClient` (NetGUID export table + GUID-aware partial bunch splitting) and `ActorChannel` creation (`UActorChannel::SerializeContentBlockHeader`).
- Generate Blood `FRepLayout` property tables from `ark-server-abi` for the minimal join set: `GameState`, `PlayerController`, `PlayerState`, `PlayerPawnTest`, `CharacterStatusComponent`, `PrimalInventoryComponent`.
- Handle `ServerShortTimeout` / `ServerMove` / `ServerUpdateCamera` RPCs so a stock `ShooterGame.exe` (Goldberg `--no-steam-auth`) loads TheIsland, spawns on the beach, and walks around without disconnecting.
- **Gate:** Hidden rig `ShooterGame.exe` joins `blood-ark-server` over localhost UDP and stays connected for 60 seconds with live movement replication.

### Milestone 3 — Terrain & Structure Collision + Faithful Movement
- Port `ark-physics` cooked PhysX 3.4 heightfield/convex/trimesh decoder + SAH BVH into `physics.blood`.
- Connect `blood-ark-server` movement step to BVH floor traces & capsule sweeps; replay `games/evolved/ark-movement` PDB movement traces against Blood.
- **Gate:** Survivor walks up hills, swims in ocean, stops at rocks/walls, and matches stock movement traces within tolerance.

### Milestone 4 — Core Survival Loop (Dinos, Inventory, Harvesting, Building, Save Persistence)
- Port `ark-gameplay` (stats, damage, inventory, harvesting, crafting, structure placement, containers/doors) + `ark-ai` (wild dino wander/aggro/combat/taming).
- Wire periodic `.ark` v9 save persistence (`write_ark_save`) + `.arkprofile`/`.arktribe` saves (`ark-mods-runtime`).
- **Gate:** Harvest resources, craft & place a thatch hut + storage box, tame a dodo, restart `blood-ark-server`, rejoin, and verify everything persists cleanly (and loads in stock `ShooterGameServer`).

### Milestone 5 — Blueprint VM, Steam Auth, & Production Readiness
- Port `ark-bpvm` + demand-driven `ark-bp-thunks` for cooked Blueprint actors & Workshop mods.
- Add the thin `libsteam_api.so` (`SteamGameServer012`) C FFI shim for real Steam auth + server browser listing, plus Source RCON (`blood/panel/rcon.blood`).
- **Gate:** Real Steam client joins a modded Island server, passes all offline parity suites, and holds 30 Hz under 10,000+ dinos and 50+ simulated players.

> **Fast track for a Blood Client:** If a custom Blood client connects instead of stock `ShooterGame.exe`, Milestones 2 & 5 collapse dramatically — you skip `FRepLayout` bit-level UE4 compatibility, `libsteam_api.so`, and Kismet Blueprint bytecode emulation, and can replicate the SoA actor columns directly over the already-working `net.blood` reliable/unreliable UDP channels!
