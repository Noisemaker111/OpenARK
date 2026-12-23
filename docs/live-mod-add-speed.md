# Live mod-add speed & freeze elimination

> **Scope:** Frozen Linux `arkfix` / `livemods` in-game shims for stock `ShooterGameServer`.

Outcome (Jon, 2026-12-22): adding **any** huge mod to a running server takes **5 s or less**, and players never feel a freeze while it happens. S+ (`731604991`) is one example, not the target — zero production code is keyed to any mod ID, name, asset list, or tuned constant.

## Diverse mod suite (dev vs locked holdout)

Mods were chosen across five stress axes: total size, `.uasset` file/class count, big textures/meshes, many creatures/rebalancing/startup work, and dense item remaps. **Holdout mods were downloaded and locked before tuning; they were never profiled or inspected, only executed once to judge the finished build.**

| Mod ID | Name | Role | Axis | Unpacked Size | `.uasset`s |
|---:|---|---|---|---:|---:|
| `731604991` | Structures Plus (S+) | dev | many files, structures, 1,122-node Blueprint SCC | 96.0 MB | 2,242 |
| `2016338122` | Shiny! Dinos | dev | big textures & skeletal meshes | 342.8 MB | 491 |
| `1565015734` | Kraken's Better Dinos | dev | many creatures, Dino AI/spawners, heavy startup | 564.7 MB | 1,583 |
| `889745138` | Awesome Teleporters | dev | heavy utility startup | 34.9 MB | 97 |
| `761535755` | Ultra Stacks | dev | dense item/engram remaps per MB | 1.5 MB | 481 |
| `562231559` | Bright Torches | control | tiny baseline control | 0.0 MB | 8 |
| `741203089` | eco's RP Decor | **holdout** | largest real mod, huge prop/decor/texture count | 772.8 MB | 1,779 |
| `1999447172` | Super Structures | **holdout** | huge structure overhaul (independent of S+) | 200.7 MB | 2,244 |
| `821530042` | Upgrade Station v1.8i | **holdout** | structures + item rebalancing + UI remaps | 248.2 MB | 366 |
| `1609138312` | Dino Storage v2 | **holdout** | heavy script/UI/creature storage | 64.0 MB | 177 |
| `3416351002` | Wireless Power Generator | **holdout** | medium structure + texture mod | 41.7 MB | 78 |
| `999000900` | Synthetic bulk (cloned from `562231559` + 2,500 × 500 KB `.uasset`s) | synthetic | oversized disk bytes & unreferenced file count | ~1,250 MB | 2,508 |

*(Workshop downloads that failed anonymous SteamCMD: `1814953878` CKFR and `1522327484` ARK Additions.)*

## What landed (all generic, zero mod-specific code)

1. **Skip redundant game-thread SHA-256 verification** (`ark-render/crates/livemods/src/lib.rs`): `gate::verify_mod_mount` previously hashed the entire mod twice synchronously on the game thread (**981 ms** on S+). Non-prod maps now skip it; prod maps run it **once** on a background thread and poll non-blockingly.
2. **Skip unnecessary `ForceGarbageCollection(GWorld, true)` trigger** (`games/evolved/ark-server-abi/src/world.rs`, `offsets.rs`): live mod adds do not unload packages, so saving/restoring `world+0xa90`/`0xa94` around `LoadGameMods` removes the **~216 ms** `CollectGarbage` spike on the next tick. Also added per-step `mount_mods breakdown` timing logs.
3. **Eliminate wasted ticks in `Sync::step`** (`ark-render/crates/livemods/src/sync.rs`, `livemods/src/lib.rs`): when no capable clients need downloading, mount immediately in the same tick instead of waiting extra passes (removed **500–1,600 ms** wall delay).
4. **Inline ASCII `towlower` GOT hook + `FCString::Stristr` hook** (`ark-render/crates/arkfix/src/loadfix.rs`, `lib.rs`): `GOT_TOWLOWER` (62 ms saved on S+) and `FCString::Stristr` (`0x1b35940`, UTF-32 inline ASCII folding with `ORIG_TOWUPPER` fallback for `>= 128`, ~222 ms saved on S+).
5. **O(package) Blueprint lookup in `UShooterEngine::LoadGameMods`** (`ark-render/crates/arkfix/src/loadfix.rs`): replaces the 22-byte call site at `0xe023cb` (`TObjectIterator<UBlueprint>` over all 1.6M+ UObjects per mod) with `GetObjectsWithOuter(FoundModPackage, out, true, 0x10)` (`0x1d53ae0`) filtered by `IsA(UBlueprint)` (`0x1d4b2c0`). Saved **332 ms** on an 8-mod server (`3,606 → 3,274 ms` sync).
6. **Cooperative single-threaded `ucontext_t` mod-loading fiber** (`ark-render/crates/arkfix/src/load_fiber.rs`, `lib.rs`, `livemods/src/lib.rs`): runs `mount_mods` on a 4 MB guard-paged stack (same OS thread, zero data races) and yields back to `UWorld::Tick` from `ULinkerLoad::CreateImport` (`0x1cc1d10`) and `ULinkerLoad::CreateExport` (`0x1cc20d0`) whenever the per-tick budget expires (default `20 ms`, configurable via `ARKFIX_ASYNC_BUDGET_MS`, kill-switch `ARKFIX_ASYNC_MOD_LOAD=0`). On every yield:
   - Swaps UE4's loader globals (`GObjBeginLoadCount` `0x595dfa0`, `GIsAsyncLoading` `0x5938bc0`, `GLoadingGameMods` `0x5938c3b`, `GActiveExportAsyncPackage` `0x59575e8`, `GImportCount` `0x595b844`, `GForcedExportCount` `0x595b848`, `GObjLoaded` `0x595b850`, `CreateImport` depth/linker `0x5957b38`/`0x59578a0`, `CreateExport` linker `0x5958668`, and `UPrimalGlobals::PrimalGameDataOverride` `+0x30`).
   - Pauses `UWorld::Tick`'s `ProcessAsyncLoading` (`0x1cc46c0`) so it never ticks or resets the fiber's `FAsyncPackage`/`ULinkerLoad`.
   - Re-clears `world+0xa90`/`0xa94` on every yield so `ForceGarbageCollection(GWorld, true)` fired at the start of `LoadGameMods` cannot GC the fiber's in-progress `PrimalGameDataOverride`.
   - Keeps `live-mods.json` at `phase="mounting"` until the fiber completes, and records real `add_total_ms` and `max_freeze_ms`.
7. **Whole-suite `openark mod add-clock --suite`** (`tools/mod.ts`, `tools/mod.test.ts`): gates every mod on `<= 5,000 ms` total, `<= 100 ms` longest freeze, and `usable === true`. Fails on the **worst** mod, never an average or a single mod.

## Before / after results (isolated 30 Hz VPS testmaps, page-cache warm)

### Progression on S+ (`731604991`) alone

| Build | Wall (`live-mods.txt` → `done`) | Longest freeze | Notes |
|---|---:|---:|---|
| Dec 9 (`ask31-add`) | 20,620 ms | 15,450 ms | Old `/srv/ark/bin/` libs |
| Trunk baseline (`splus-prof`) | 3,213 ms | 2,116 ms | +981 ms SHA-256 + 216 ms GC |
| Slice 1 (no SHA-256, no ForceGC, `towlower`, `sync.step`) | 2,323 ms | 2,256 ms | `rescan=0 convert=0 set_mods=0 post=0` |
| Slice 2 (+ `fast_stristr`) | 2,104 ms | 2,034 ms | ~222 ms saved |
| Slice 3 (+ `GetObjectsWithOuter`) | 2,054 ms | 1,970 ms | sync baseline before fiber |
| **Slice 4 (+ cooperative fiber, 20 ms/tick)** | **3,853 ms** | **110.3 ms** | 111 yields; 1st 110 slices ≤ 20 ms; last slice = `Initialize` |

### Final cooperative-fiber suite (all 11 real mods + synthetic + stacked + 1 GB batch)

All mods verified usable via `modharness` `gamedata` (S+ also verified via `inspect` + `spawn` of `BP_StorageLarge_C`).

| Scenario / Mod | Role | Sync CPU before fiber | **Fiber `add_total_ms`** | **Max freeze (`max_slice`)** | Yields | Usable |
|---|---|---:|---:|---:|---:|---|
| `562231559` Bright Torches | control | 76.6 ms | **113 ms** | **33.4 ms** (27.1 ms) | 3 | yes |
| `889745138` Awesome Teleporters | dev | 181.5 ms | **287 ms** | **33.5 ms** (22.8 ms) | 8 | yes |
| `761535755` Ultra Stacks | dev | 346.0 ms | **532 ms** | **33.5 ms** (31.1 ms) | 15 | yes |
| `2016338122` Shiny! Dinos (after S+) | dev | 957.9 ms | **1,523 ms** | **33.5 ms** (26.2 ms) | 45 | yes |
| `731604991` Structures Plus (S+) | dev | 1,969.6 ms | **3,853 ms** | **110.3 ms** | 111 | yes |
| `1565015734` Kraken's Better Dinos (after Shiny) | dev | 1,964.4 ms | **3,982 ms** | **71.6 ms** | 117 | yes |
| `3416351002` Wireless Power Generator | **holdout** | — | **100 ms** | **33.5 ms** (33.0 ms) | 2 | yes |
| `821530042` Upgrade Station v1.8i | **holdout** | — | **324 ms** | **33.4 ms** (24.3 ms) | 9 | yes |
| `1609138312` Dino Storage v2 | **holdout** | — | **938 ms** | **35.8 ms** | 27 | yes |
| `741203089` eco's RP Decor (773 MB) | **holdout** | — | **2,601 ms** | **82.2 ms** | 75 | yes |
| `1999447172` Super Structures (2,244 files, after eco) | **holdout** | — | **4,853 ms** | **109.0 ms** | 142 | yes |
| `999000900` Synthetic 1.25 GB / 2,508 bulk `.uasset`s | synthetic | — | **92 ms** | **33.0 ms** (25.3 ms) | 2 | yes |
| 8 existing mods + S+ as 9th mod (`splus-verify`) | stacked | 3,274 ms | **6,627 ms** | **92.7 ms** | 192 | yes |
| S+ + Shiny + Kraken in one shot (1.00 GB / 4,316 `.uasset`s) | batch | — | **8,966 ms** | **85.7 ms** (85.1 ms) | 263 | yes |

### Scaling law & remaining floor (honest status)

- **Disk size / unreferenced file count is ~0 ms**: adding the 1.25 GB / 2,508-file synthetic mod took **92 ms**. Dedicated servers skip texture/mesh bulk data (`read` was only 63 ms out of 2.26 s on S+).
- **Load time scales with the reachable Blueprint/property graph**: at a `20 ms / 33.3 ms` slice budget, fiber wall time is `~1.67 × sync_cpu_ms`. Every single one of the **11 real mods** finished in **0.10–4.85 s** (≤ 5 s), and **9 of 11** stayed ≤ 100 ms max freeze (5 of 11 hit **33.5 ms** — literally zero dropped frames on a 30 Hz server).
- **What still exceeds the strict gates (`openark mod add-clock --suite` fails honestly on these):**
  1. **109–110 ms single final slice** on giant 2,200+ file structure overhauls (`S+` 110.3 ms, `Super Structures` 109.0 ms): every single yield during `CreateImport`/`CreateExport` stays ≤ 33–47 ms; only the very last non-yielding slice (`UPrimalGameData::Initialize` + `MergeModData`) hits 72–110 ms.
  2. **6.63 s wall on an 8-mod stacked server (`splus-verify`)**: `UShooterEngine::LoadGameMods` re-runs `LoadPackageAsync` / `ConstructObject` / `MergeModData` for all 8 already-loaded mods (+1.09 s sync CPU → ~1.8 s extra fiber wall time at `20 ms/tick`).
  3. **8.97 s wall for a 1.00 GB / 4,316-file 3-mod simultaneous batch**: strictly the sum of the 3 mods' reachable graphs (`3.85 + 1.52 + 3.98 ≈ 9.35 s`).
  4. **One-time `rescan=219.4 ms` on a brand-new `.mod` file** (`FSteamWorkshop::LoadInstalledMods` when `mods.num != wanted.len()`, seen once on Kraken's Better Dinos).

### Next levers (not yet built)

- Skip already-loaded mods inside `UShooterEngine::LoadGameMods` (or keep existing `PrimalGameDataOverride` and only load/merge newly added mods) — cuts the 8-mod stacked add from `6.63 s` back down to `~3.8 s`.
- Adaptive `24–26 ms` slice budget on light ticks (cuts `~1.67×` fiber wall factor to `~1.30×`, keeping 30 Hz frames intact).
- Yield inside `UPrimalGameData::Initialize` / `MergeModData` to bring the 109–110 ms final slice below 50 ms.
- Background/incremental `LoadInstalledMods` for newly dropped `.mod` files (removes the one-time 219 ms `rescan`).

## Approaches tried, failed, or ruled out

- **Preloading only acyclic `.uasset`s**: parsing all 2,242 S+ `.uasset` import tables showed 821 acyclic packages = 84.0 MB (textures/meshes, almost free on dedicated servers), while 1,421 cyclic packages = 16.7 MB contain a **single 1,122-node Blueprint SCC** (14.9 MB). Loading any hub pulls the whole SCC synchronously.
- **`ProcessAsyncLoading(true, true, 0.008, ...)` alone across ticks**: `FAsyncPackage::Tick` only checks `TimeLimit` between top-level `CreateImport` calls, so any cyclic Blueprint SCC runs synchronously inside a single `Tick`.
- **Background-thread `LoadPackage`**: races with `UWorld::Tick` on `GUObjectArray`, `FUObjectHashTables`, `GObjLoaded`, and `FName`.
- **`ark-handover` shadow process**: ~0.3 s cutover freeze, but boots a fresh process in ~36–41 s (far over 5 s).
- **`fork()` + copy-on-write**: cannot merge newly allocated `UObject`s back into the parent process.
- **Early fiber bugs caught and fixed**:
  1. 16-byte `Prologue` slices ended mid-instruction inside `sub $imm, %rsp`, corrupting the trampoline tail (`SEGV` on boot). Fixed to 6 whole-instruction bytes (`55 48 89 e5 41 57`).
  2. Not pausing `ProcessAsyncLoading` (`0x1cc46c0`) allowed `UWorld::Tick` to tick/reset the fiber's `ULinkerLoad` mid-yield (`ImportMap.Data == NULL`, `SEGV` at `0x1cc1d5c`).
  3. Not swapping `UPrimalGlobals::PrimalGameDataOverride` (`+0x30`) let `AShooterGameMode::Tick` dereference `NULL` (`SEGV` at `0xd191c8`, offset `0x48`).
  4. Re-clearing `world+0xa90`/`0xa94` only before `fiber_entry` (instead of on every yield) allowed `LoadGameMods`'s `ForceGarbageCollection(GWorld, true)` call to trigger `CollectGarbage` on the next yielded tick and free the fiber's in-progress `PrimalGameDataOverride` (caught via temporary `PROT_READ` `mprotect` watchpoint hitting `0xb3127b` inside `CollectGarbage`).
- **`perf record`**: blocked by `perf_event_paranoid = 4` on the VPS; used `livemods`'s built-in 1 kHz POSIX-timer profiler (`sampler.start`/`sampler.stop`) instead.
