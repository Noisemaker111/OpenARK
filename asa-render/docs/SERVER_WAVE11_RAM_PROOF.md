# ASA dedicated server Wave 11 proof

Goal: hibernate the ~2,000 always-live `bDirectlyLinkDinoCount` cave/water dinos through ARK's own
`AHibernationManager` so an empty server stays below 1.00 GiB private RAM on both cold and warm boot,
with all wild dinos intact.

Wave 11 is now **default ON** (`ASA_WAVE11` unset or `=1`). Explicit `ASA_WAVE11=0` closes the
direct-link spawn gate while keeping wake/resync accounting and native hibernation serialization
active so saves already written with Wave 11 never double-count or lose spawner names. `ASA_NO_HIBERNATION=1`
or `-PreventHibernation` disables Wave 11 completely.

## Cold-vs-warm 110 MiB root cause & sub-1 GiB fix

Paired `ASA_MEM_AUDIT=1` + `uobject_census` diff on `TheIsland_WP` (`AltSaveDirectoryName=AsaWave11Sub1G`)
between cold Wave 11 (`1.004–1.024 GiB` Private) and warm Wave 11 (`0.914–0.920 GiB` Private) isolated
the entire gap (`+92.60 MiB` tracked `FMallocBinned2` commit, `+16,933` live `UObject`s, `+2,880`
`UPackage`s, `+503` `BlueprintGeneratedClass`es, `+91` `AnimBlueprintGeneratedClass`es, `+833`
`AnimSequence`s, `+586` `AnimMontage`s, `+785` `SkeletalBodySetup`s, `+750` `PhysicsConstraintTemplate`s,
`+1,562` `SkeletalMeshSocket`s):

- `UPrimalAssets::LoadSynchronous` (`0x05259260`, called by `prepare_direct_spawn_class` for the ~32
  selected direct-link dino classes so `IsNPCSpawnEntryAllowed` sees them during cold population) calls
  `FStreamableManager::LoadSynchronous(..., bManageActiveHandle=false)` (`0x030D3370`) and then
  permanently stamps `EInternalObjectFlags::RootSet` (`0x4000_0000`) on each loaded `UClass` via
  `FUObjectItem::ThisThreadAtomicallySetFlags` (`0x0157AA60` at `0x052593BC`).
- Because `UPrimalAssets` never clears `RootSet`, the engine's own post-spawn `Attempted GC & Defrag`
  (`0x054DEEF0` → `0x0329DAD0`) right before `"Server has completed startup and is now advertising for join"`
  could not collect any of the 32 temporary cold-boot dino classes or their transitive closures.

Fix (`crates/asa-abi/src/lib.rs`, `crates/asa-payload/src/boot_fixes.rs`, `crates/asa-payload/src/wave11_ram.rs`):
1. Track only the `UClass*` pointers that Wave 11 itself synchronously loaded during cold hibernation
   spawns (`resident_class == 0 -> load()`); skip `UPrimalAssets::RetainClass` (`0x05259130`) for those
   already-tracked classes so `UPrimalAssets::RetainedObjects` (`+0x170`) never pins them across GC.
   Any class later woken by `AwakenSpawnData` is removed from the release set and retained normally.
2. As `boot_fixes::hook_gamemode_tick` settles `StartupAdvertiseDelayFrames -> 0` (right before the
   engine's own Frame-35 `Attempted GC & Defrag`), clear `RootSet` (`0x4000_0000`) on each tracked
   `UClass*` via verified `FUObjectItem::ThisThreadAtomicallyClearedFlags` (`0x01562C70`) after checking
   exact `GUObjectArray` slot pointer identity (`[item + 0x08] == cls`). UE5's own Frame-35 GC then
   collects `15,407` of `16,933` extra `UObject`s (`91%`) and `2,700` packages with zero extra GC pass
   (`cold_purge_gcs=0`). Any straggler cold-loaded class arriving after advertise is handled by a single
   idle-only `UEngine::CollectGarbageAndTrim` (`0x0329DAD0`) fallback when `client_connections == 0`
   and `direct_awakened == 0` (`ASA_WAVE11_NO_PURGE=1` opts out for diagnostics).

## Final default-on proof (`AsaWave11Sub1G`, `TheIsland_WP`, 0 players)

| Run | Mode | Boot wall | Private / WS (peak WS) | CPU (1 core) | SaveWorld log / RCON | Saved wild dinos (ocean / land / direct-link) | Sectors | SQLite `.ark` / `.arkrbf` |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| Prior Wave 11 off | `ASA_WAVE11=0` | — | `1.230 / 1.287 GiB` | `2.22%` | `17.6 / 78.9 ms` | `14,140` (`5,403` / `6,482` / `0`, `2,179` live) | `16/16` | `ok / ok` |
| Prior Wave 11 on (no unroot) | `ASA_WAVE11=1` | — | `1.024 / 1.083 GiB` | `1.74%` | `12.1 / 48.5 ms` | `15,428` (`6,461` / `6,901` / `1,999`, `0` live) | `16/16` | `ok / ok` |
| Cold 90 s (opt-in verify) | `ASA_WAVE11=1` | `19.66 s` | **`0.982 / 1.043 (1.087) GiB`** | `1.22%` | **`12.8 / 54.4 ms`** | **`15,296`** (`6,553` / `6,748` / `1,995`, `0` live) | `16/16` | `ok / ok (2)` |
| Warm 30 s + 2× hot-reload | `ASA_WAVE11=1` | `11.88 s` | **`0.918 / 0.978 (0.989) GiB`** | `2.45%` | `15.3 / 49.4 ms` | **`15,296`** bit-exact SHA-256 (`0` drops) | `16/16` | `ok / ok (4)` |
| **Cold 90 s (default ON)** | **unset** | **`18.90 s`** | **`0.986 / 1.047 (1.094) GiB`** | **`1.34%`** | **`15.1–15.4 / 49.8 ms`** | **`15,258`** (`6,512` / `6,730` / `2,016`, `0` live) | `16/16` | `ok / ok (2)` |
| **Warm 30 s + 2× hot-reload (default ON)** | **unset** | **`11.02 s`** | **`0.911 / 0.971 (0.980) GiB`** | **`1.35%`** | **`14.0 / 49.2 ms`** | **`15,258`** bit-exact SHA-256 (`0` drops) | `16/16` | `ok / ok (4)` |
| Warm 15 s (explicit opt-out on Wave 11 save) | `ASA_WAVE11=0` | `10.41 s` | **`0.911 / 0.971 (0.980) GiB`** | `3.75%` | **`12.1 / 45.5 ms`** | **`15,258`** bit-exact SHA-256 (`0` drops) | `16/16` | `ok / ok (4)` |

- **Bit-exact SHA-256 across cold → warm + 2× same-PID hot-reload → `ASA_WAVE11=0` warm:**
  `6ca6d079c5b727d7b202263a94ef5d5e5f1b519d6a74b69ef5b604a9baba13c9` (`15,258 / 15,258` records, `120` species, `0` unresolved spawner names, `0` drops).
- **Same-PID hot-reloads (default ON):** `414.2 ms` (gen 2) and `567.8 ms` (gen 3) through RCON `ListPlayers` ok (`46` detaches per transition, `SpawnEntry_DirectLinkGate restored rc=0` and re-opened cleanly).
- **Offline gate:** `77` Rust unit tests (`2` `asa-abi` + `75` `asa-payload`) and `96/96` `asatool verify server` binary targets matched.
- **Process/file hygiene:** `0` crashes (`asa-crash.log` absent), `0` stray `ArkAscendedServer.exe`, `0` stray `VERSION.dll` or shadow payloads across all runs.

## Prior cold A/B (before RootSet unroot fix)

Both 90 s runs used the same server build, zero players and native hibernation serialization.
The saved populations and spawner counts were read from SQLite after each clean shutdown.

| Metric | Wave 11 off | Fixed Wave 11 on |
| --- | ---: | ---: |
| Private / working set | 1.230 / 1.287 GiB | 1.024 / 1.083 GiB |
| CPU as a percent of one core | 2.22% | 1.74% |
| SaveWorld log / RCON | 17.6 / 78.9 ms | 12.1 / 48.5 ms |
| Saved wild dinos | 14,140 | 15,428 |
| Regular ocean | 5,403 | 6,461 |
| Regular land | 6,482 | 6,901 |
| Live/stasised wild dinos | 2,179 | 0 |
| Direct-link hibernated | 0 | 1,999 |
| Populated sectors | 16/16 | 16/16 |
| SQLite integrity of save and backup | ok / ok | ok / ok |

The control fell below its prior stock band. The fixed ocean population also matched the
independent diagnostics that measured 6,289 and 6,322 ocean dinos with Wave 11 off. A prior
90 s pair with the original save cache still enabled recorded 15,266 saved dinos off and
15,056 on, both across 16/16 sectors. Fixed cold private RAM measured 1.012 GiB in that
pair and 1.024 GiB here. The final cold run synchronously loaded 32 selected direct-link
classes with zero misses. The warm run needed no synchronous direct-link class loads before
sampling and came in at 0.914 GiB private. The cold RAM gate is still unmet.

## Ocean-spawner root cause

The failure starts before `SpawnEntry` (`0x05A26610`). The direct-link gate at `0x05A27537` routes
the selected dino to `AddSpawnedDinoToHibernation` instead of the actor path at `0x05A25850`.
The actor path resolves at `0x05A258B0`, retains an already loaded class at `0x05A25945`, and
loads an unresolved class at `0x05A2595F`. The hibernation route originally did none of those.

`IsNPCSpawnEntryAllowed` resolves each candidate via non-loading `TSoftObjectPtr::Get`
(`0x015FBE10`, called at `0x05A22E5F`). Null branches from `0x05A22E6A` to the reject block
at `0x05A22FD0`. When no entry survives that filter, `0x05A24D6A` exits before tracing a spawn
location. The parent increments `NumSpawnFailures` at `0x05A1D7D5`.

Paired breakpoint counts at the first 15 s game-thread checkpoint, with branches replayed
unchanged, isolated the failure to regular water managers (`bOnlySpawnInWater=1`,
`bDirectlyLinkDinoCount=0`):

| Path | Wave 11 off | Original Wave 11 on |
| --- | ---: | ---: |
| No spawn candidate allowed, `0x05A24D6A` | 804 / 16,466 | 19,066 / 21,551 |
| Candidate reached the soft-path equality check, `0x05A22F27` | 303,672 | 0 |
| Reached `SpawnEntry`, `0x05A2668E` | 65,284 | 6,683 |
| Entered native hibernation, `0x05A27572` | 6,171 | 2,737 |

Loading every missing class from the filter overshot the control, reaching 23,119 wild dinos.
The fix preserves native class resolution only for the direct-link class already selected for
hibernation. It uses the same asset manager and keeps the native species and location checks.
The targeted run loaded 31 classes and missed none. A separate diagnostic pair recovered regular
ocean from the broken run's 2,527 to 6,461, with 6,322 in the control. The targeted diagnostic
run had 15,192 wild dinos and 1,987 direct-link hibernated records.

## Warm save and hot reload

- The existing hibernation cache replays the serialized body through `FArchive::Serialize`
  (`FPrimalSaveArchive` vtable slot `+0x178`) on a repeat save. Native serialization walks the
  FName table at `0x05A194E8 → 0x014CEFB0` and registers those names in the new save header.
  The replay lost 21 names in one 15,056-record save. The engine kept all records on load, but
  15,056 records could no longer resolve their spawner names. Explicit Wave 11 on and off
  use native serialization through the existing `ASA_NO_HIBER_CACHE` install option. The option
  is restored to its incoming value immediately after initialization.
- With native serialization, the engine restored the saved direct-link count of 2,066. The
  previous resync hook added 1,641.4 again, reporting 3,707.4. Resync now refreshes the manager
  index without changing the saved count. The wake hook subtracts the CDO weight used by the
  actor-spawn increment at `0x05A25E52`, rather than the separate DinoDB volume weight.
- The clean warm run kept 15,415 / 15,415 records from 120 classes with zero drops. Before and
  after warm start and both hot reloads, sorted raw hibernation records had the same SHA-256
  `a910afe70cacbc07340129dfd44986794636d7be0246d6b474596bd8bd4afe32`. Population was 6,529
  ocean, 6,753 land and 2,066 direct-link. Private / WS was 0.91 / 0.96 GiB. SaveWorld logged
  15.5 ms and took 51.3 ms over RCON. SQLite returned `ok` for the save and both backups.
- Same-PID hot reload into explicit opt-out and back to opt-in took 460 ms and 602 ms,
  measured through a successful RCON response. The loader reported 46 detaches for each transition.
  The outgoing on generation restored the stock gate with `rc=0`, the off generation left it
  closed, and the final on generation opened it and restored it at shutdown. The run ended
  with no crash log, server process, `VERSION.dll` or shadow payloads.
- The Wave 11 census now runs only in the game-thread stats callback. The historical
  `WRITE 0x24` crashes were logged before `asa_payload_shutdown`, so the exit callback cannot
  account for those incidents. The census-enabled opt-out diagnostic runs in this investigation
  exited cleanly. The original heap write remains unattributed.

The final offline gate passes 75 Rust tests and 94 binary targets. All new live runs used
`AltSaveDirectoryName=AsaWave11Test`, the local hidden dedicated server and the isolated
`target/wave11-srv` build directory.

## Original Wave 11 measurements

### Live A/B (local Ryzen 9 3900X, `TheIsland_WP`, 0 players, BuildID 27074209)

| Run | Mode | Private / WS (peak) | CPU 1 core | SaveWorld log / RCON | Save | Live census (regular hibernated + cave) |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| `06-49-55` 90 s | `ASA_WAVE11=0` | 1.21 / 1.26 (1.31) GB | 2.31% | 14.5 / 73.7 ms | 21.3 MB | **15,016** (12,778 + 2,238 live) |
| `06-51-46` 90 s | `=1`, WIP as committed in `3bde8a9` | 0.92 / 0.98 (0.99) GB | 1.72% | 6.7 / 50.9 ms | 6.9 MB | **9,868** (8,876 + 992) |
| `06-59-04` 90 s | `=1` + volume-charge fix | **0.93 / 0.99 (0.99) GB** | 1.79% | 7.3 / 52.0 ms | 7.6 MB | **11,031** (9,018 + 2,013) |
| `07-21-49` 60 s | `=1 ASA_WAVE11_GATE=0 ASA_WAVE11_STASIS=1` (stasis route) | 1.04 / 1.10 (1.22) GB | (census diag on) | 7.5 / 55.9 ms | 11.7 MB | **14,201** (12,651 + 1,538) |
| `07-18-24` 30 s | `=0` (census diag) | — | (census diag on) | — | — | **15,474** (13,197 + 2,277 live) |

Stock baseline with Wave 9's boot fast-forward disabled (`ASA_NO_FAST_ADVERTISE=1`, `=0`): 15,322.
Every run: `post no stray ArkAscendedServer.exe or VERSION.dll remains` except the two exit crashes
noted under Open items.

### Original parity failure (per-spawner census, `ASA_WAVE11_CENSUS=<file>`)

The census walks `AHibernationManager::Entities` and every `ANPCZoneManager`, and dumps hibernated
entities per manager and per species plus each spawner's `cur / desired / spawned / fails`.

1. **Spawn route (gate open), ocean starves.** Cave spawners gain +1,974 hibernated, but regular ocean
   spawners (`NPCZoneManagerBlueprint_Water`) drop **6,384 → 2,702** and land drops ~400. The loss is
   uniform: 292 of 364 ocean spawners sit at a median 31% of baseline. Spawner state shows why: with
   Wave 11, **420 of 471** enabled ocean spawners have ≥ 20 consecutive spawn failures (238 without),
   `cur` far below `desired` (e.g. `Water_211`: 23/23 → 1/23, 48 fails). Species lost are broad ocean
   species (Manta −952, Coel −593, Trilobite −481, Salmon −439, Megalodon −201), not cave species.
   Ruled out by live runs: the zone-volume charge (fixed, see below; only helped caves), the octree
   density weight (`[rec+0x20]`, zeroed: no change), and Wave 9's boot fast-forward (disabled: same
   loss). The class-residency failure is documented above.
2. **Stasis route (gate closed, live cave spawns re-hibernated on `Stasis()`), much closer.** Ocean is
   intact (−56), but regular land is ~−490 and only 1,538 of ~2,250 cave dinos come back as
   hibernated actors; total 14,201 vs 15,474.

### Bugs fixed in the original Wave 11 implementation

| Bug | Effect | Fix |
| --- | --- | --- |
| `AddSpawnedDinoToHibernation` charges every `LinkedZoneVolumes` entry (`0x05A15A7C` loop → `0x05A28E90`); `AwakenSpawnData` un-charges (`0x05A12071`) | Hibernated cave dinos counted against shared volume density; caves stopped at 992 | Hide `LinkedZoneVolumes.Num` around both engine calls for direct-link managers. The respawn path `0x05A25850` never reads `+0x498/+0x4A0` (scanned 157 functions, 3 levels) |
| `Entities` (`hiber+0x538`) read with an 8-byte stride | It is a `TSet` sparse array with 16-byte slots: resync/census saw only half the list, and none of the cave entities | `hiber_entity_slot_offset(i) = i * 16` (matches `save_fixes.rs`) |
| Every wake did a full `GUObjectArray` scan to find the manager | CPU spike per dino wake | `ZmNameIndex` built once per world, extended by each spawn hook, stale hits revalidated |
| Spawn-gate byte patch survives hot reload | Reload into `ASA_WAVE11=0` or a failed install left cave spawners spawning into hibernation with no accounting | Gate is patched last, only once accounting detours are live; `wave11_ram::shutdown()` restores stock bytes (live: `SpawnEntry_DirectLinkGate restored rc=0` on every `=1` exit); an unset install re-closes it if still open |
| Opting out on a Wave 11 save | Double-count / overspawn | `ASA_WAVE11=0` keeps wake + resync accounting |
| Stasis re-hibernation unproven | Actor-hibernation path untested with players | Opt-in `ASA_WAVE11_STASIS=1` |

### Open items from the original implementation

- **Stasis route census gap** (land −490, cave −700): check whether actor-hibernated cave entities are
  dropped or merged, and why land spawners lose dinos at all.
- **Exit-time crash, 2 of 6 `ASA_WAVE11=0` runs, 0 of 9 `=1` runs, 0 of 2 default runs.**
  Both exceptions occurred after the final exit `SaveWorld` with the census enabled.

### Original default build regression proof

Final build, `ASA_WAVE11` unset, two back-to-back cold 90 s runs. Both log
`wave11_ram off (default; ASA_WAVE11=1 opts in) gate_was_open=false`.

| Run | Boot wall | Private / WS (peak) | CPU 1 core | SaveWorld log / RCON | Census | Exit |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| `07-25-09` | 14.72 s | 1.23 / 1.28 (1.33) GB | 2.59% | 16.7 / 82.6 ms | 15,175 (12,986 + 2,189) | clean, 0 stray, `VERSION.dll` removed |
| `07-27-01` | 19.75 s | 1.24 / 1.29 (1.34) GB | 2.81% | 17.6 / 73.8 ms | 14,962 (12,756 + 2,206) | clean, 0 stray, `VERSION.dll` removed |

Same band as Wave 10 (1.23–1.24 GB private, 15,130–15,240 census). `PRAGMA integrity_check = ok` on
the `07-27-01` `TheIsland_WP.ark` and its `.arkrbf` backup (6,352 `game` rows each). The opted-in
saves were overwritten by later runs, so no integrity check was taken on a Wave 11 save.

## Reproduce

```
$env:CARGO_TARGET_DIR = 'target/wave11-srv'
compute --here cargo test -p asa-abi -p asa-payload
compute --here cargo build --release -p asa-loader -p asa-payload -p asatool
target/wave11-srv/release/asatool.exe verify server
bun tools/inspect-save.ts <isolated-save.ark>
```

The proof harness reused `tools/bench.ts` with the isolated save directory and prebuilt
artifacts above. Set `ASA_WAVE11_CENSUS` to an absolute JSON filename for the extra
per-manager and species counts. Leave it unset for CPU and RAM measurements.
