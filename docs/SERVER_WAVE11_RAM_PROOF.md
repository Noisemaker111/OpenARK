# ASA Dedicated Server — Wave 11 RAM (cave/water dino hibernation): measured, NOT shipped default

Goal: hibernate the ~2,200 always-live `bDirectlyLinkDinoCount` cave/water dinos through ARK's own
`AHibernationManager` so an empty server drops below 1.00 GB private RAM, with all wild dinos intact.

Result: the RAM cut is real (**1.21 → 0.92–0.93 GB private**, **1.26 → 0.98–0.99 GB WS**), but
every route tried changes how many wild dinos the rest of the map spawns. Wave 11 therefore ships
**opt-in only** (`ASA_WAVE11=1`). Unset is zero hooks and zero patches, so the default server is
byte-for-byte the Wave 10 server. Code: `crates/asa-payload/src/wave11_ram.rs`; targets in
`crates/asa-abi/src/lib.rs` (`hooks::SPAWN_ENTRY_DIRECT_LINK_GATE`, `HIBER_ADD_SPAWNED_DINO`,
`HIBER_AWAKEN_SPAWN_DATA`, `PRIMAL_DINO_STASIS`, `RESYNC_ZONE_VOLUMES_HIBER`, `DINO_DB_FIND_ENTRY_FN`,
`SOFT_OBJECT_PATH_SET_PATH_FN`, `FMEMORY_FREE_FN`), `91/91` matched by `asatool verify server`.

## Live A/B (local Ryzen 9 3900X, `TheIsland_WP`, 0 players, BuildID 27074209, cold boot, hidden console)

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

## What breaks parity (per-spawner census, `ASA_WAVE11_CENSUS=<file>`)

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
   loss). Root cause of the ocean spawn failures is not yet found.
2. **Stasis route (gate closed, live cave spawns re-hibernated on `Stasis()`), much closer.** Ocean is
   intact (−56), but regular land is ~−490 and only 1,538 of ~2,250 cave dinos come back as
   hibernated actors; total 14,201 vs 15,474.

## Bugs fixed in the WIP (all kept, all unit-tested)

| Bug | Effect | Fix |
| --- | --- | --- |
| `AddSpawnedDinoToHibernation` charges every `LinkedZoneVolumes` entry (`0x05A15A7C` loop → `0x05A28E90`); `AwakenSpawnData` un-charges (`0x05A12071`) | Hibernated cave dinos counted against shared volume density; caves stopped at 992 | Hide `LinkedZoneVolumes.Num` around both engine calls for direct-link managers. The respawn path `0x05A25850` never reads `+0x498/+0x4A0` (scanned 157 functions, 3 levels) |
| `Entities` (`hiber+0x538`) read with an 8-byte stride | It is a `TSet` sparse array with 16-byte slots: resync/census saw only half the list, and none of the cave entities | `hiber_entity_slot_offset(i) = i * 16` (matches `save_fixes.rs`) |
| Every wake did a full `GUObjectArray` scan to find the manager | CPU spike per dino wake | `ZmNameIndex` built once per world, extended by each spawn hook, stale hits revalidated |
| Spawn-gate byte patch survives hot reload | Reload into `ASA_WAVE11=0` or a failed install left cave spawners spawning into hibernation with no accounting | Gate is patched last, only once accounting detours are live; `wave11_ram::shutdown()` restores stock bytes (live: `SpawnEntry_DirectLinkGate restored rc=0` on every `=1` exit); an unset install re-closes it if still open |
| Opting out on a Wave 11 save | Double-count / overspawn | `ASA_WAVE11=0` keeps wake + resync accounting |
| Stasis re-hibernation unproven | Actor-hibernation path untested with players | Opt-in `ASA_WAVE11_STASIS=1` |

## Open items

- **Ocean spawn failures under the spawn route.** Next step: find what `ANPCZoneManager::SpawnEntry`'s
  failure path checks for ocean entries (spawn-location validity vs. hibernation state) by diffing
  failure reasons per attempt, not per spawner.
- **Stasis route census gap** (land −490, cave −700): check whether actor-hibernated cave entities are
  dropped or merged, and why land spawners lose dinos at all.
- **Exit-time crash, 2 of 6 `ASA_WAVE11=0` runs, 0 of 9 `=1` runs, 0 of 2 default runs** (VEH log:
  `AccessViolation WRITE 0x24` in ntdll heap on a worker thread after the final exit `SaveWorld`, before
  `asa_payload_shutdown`). Both crash runs had the census diagnostic on; Wave 11 only read memory in
  `=0`. Not attributed; the default build installs nothing from this module.
- Warm-boot resync and live hot-reload of an opted-in server were not re-proven after the fixes
  above (the cold A/B already disqualified default-on).

## Default build regression proof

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
CARGO_TARGET_DIR=target/wave11-srv compute --here cargo test -p asa-abi -p asa-payload    # 74 tests, 0 warnings
CARGO_TARGET_DIR=target/wave11-srv compute --here cargo build --release -p asa-loader -p asa-payload -p asatool
target/release/asatool.exe verify server                                                  # 91/91
bun tools/bench.ts --map TheIsland_WP --sample-sec 90 --cold --loader --env ASA_WAVE11=0
bun tools/bench.ts --map TheIsland_WP --sample-sec 90 --cold --loader --env ASA_WAVE11=1
# per-spawner census (diagnostic, ~30% of a core while on):
bun tools/bench.ts --map TheIsland_WP --sample-sec 30 --cold --loader --env ASA_WAVE11=1 --env ASA_WAVE11_CENSUS=C:\path\census-1.json
```
