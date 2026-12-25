# `blood-ark-bpvm` — Pure-Blood UE 4.5 / ARK Kismet Blueprint VM & AOT Compiler

Pure-Blood UE 4.5.1 / ARK: Survival Evolved Kismet Blueprint bytecode VM, real cooked `.uasset`/`.umap` loader, `ShooterGameServer.pdb` (v361.7) native thunk host, and BLAKE3 content-addressed Kismet-to-Blood native AOT `cdylib` compiler.

## Architecture

| Module | Role |
|---|---|
| `blood-ark-bpvm/opcodes.blood` | Complete 74-opcode `EExprToken` + 3 `ECastToken` binary codec matching `UStruct::SerializeExpr` (including ARK custom `0x64` `EX_DoubleConst` and `0x65` `EX_StringLocConst`) and `TokenCensus`. |
| `blood-ark-bpvm/vm.blood` | Flat-arena zero-alloc hot-path Kismet interpreter (`CompiledFunction`, dense local slots, pre-resolved jumps, fast pure math dispatch, `LValue` out-params, multicast delegates). |
| `blood-ark-bpvm/loader.blood` | Strict UE 4.5 `.uasset`/`.umap` parser: `FPackageFileSummary`, `UStruct`/`UFunction`/`UClass`/`UScriptStruct`, CDO `FPropertyTag` decoding (`TextProperty` `FText`, static `ArrayIndex` arrays, `ArrayProperty<StructProperty>` / `TextProperty` / enum `ByteProperty`), and `/Game/...` dependency extraction. |
| `blood-ark-bpvm/pkg_graph.blood` | Recursive cross-package dependency loader (`load_package_with_deps`) resolving `SuperStruct` parent Blueprints, `BlueprintFunctionLibrary` helpers, `UserDefinedStruct` layouts, and Steam Workshop mod virtual mounts (`/Game/Mods/<ModName>/...` -> `Mods/<WorkshopId>/...`), plus cooked component initialization (`DinoCharacterStatusComponent_BP_*` `MaxStatusValues[0..11]`). |
| `blood-ark-bpvm/natives.blood`, `blood-ark-bpvm/thunks_*.blood`, `blood-ark-bpvm/host_subsystems.blood` | `ArkBpHost` service + `ArkNativeHost` standalone host with 960+ UE 4.5 & ARK native C++ thunks (Kismet Math/String/Array/System/Text, GameplayStatics, World/Physics/Timers, Actor, PrimalCharacter/Dino/Buff/Structure/AI, Inventory/Item, and `thunks_ark_ext.blood` corpus-driven PDB-verified thunks). |
| `blood-ark-bpvm/latent.blood` | Deterministic UE 4.5 `FLatentActionManager` (`Delay`, `RetriggerableDelay`), multi-frame ubergraph resumption, named timers, and multicast delegate broadcasting. |
| `blood-ark-bpvm/bp_aot.blood`, `blood-ark-bpvm/bp_aot_emit_helpers.blood`, `blood-ark-bpvm/bp_aot_rt_emit.blood`, `blood-ark-bpvm/bp_aot_cdylib.blood`, `blood-ark-bpvm/c/bp_aot_bridge.c` | BLAKE3 content-addressed Kismet-to-Blood AOT compiler (`exe` and in-process `cdylib` via `dlopen`/`LoadLibraryA`), single per-function `bp_off_<idx>` offset lookup, 64-statement chunking for mega-ubergraphs (>128 stmts), pre-interned property slots, and zero-framing scalar/handle C ABI (`BpAotHostC`). |
| `blood-ark-bpvm/corpus_audit.blood` | Static corpus call-site auditor (`thunk-audit`) scanning real cooked `.uasset`/`.umap` trees to rank missing native and cross-package Blueprint calls. |

## Verified Real Cooked Corpus Results (2026-12-24)

Measured on real unmodified cooked ARK: Survival Evolved & Workshop mod `.uasset`/`.umap` packages:

- **Opcode Decode Census (`census`):** **22,193 real cooked packages** scanned with **0 package errors, 0 field errors, 100.00% opcode coverage (1,294,219 / 1,294,219 tokens)** across `PrimalEarth/Dinos` (12,306), `PrimalEarth/Structures` (1,472), `PrimalEarth/CoreBlueprints` (5,568), `Maps/TheIslandSubMaps` (104), `Mods/731604991` Structures Plus (2,243), and sampled Workshop mods (500).
- **AOT Lowerability Sweep (`aot-inspect`):** **100.00% lowerable (0 fallbacks)** across all scanned Dinos (4,101 funcs), Buffs (1,270 funcs), Items (1,613 funcs), `TheIsland.umap` (172 funcs), and sampled S+ mod packages (1,324 funcs).
- **Native Call-Site Coverage (`thunk-audit`):** **62,736 / 65,395 (95.93%)** resolved across all 19,450 `PrimalEarth` + `TheIslandSubMaps` packages (up from 94.77% before `thunks_ark_ext.blood`).
- **Real Cooked End-to-End Execution & Native AOT `cdylib` Parity (`aot-hybrid-bench`):**
  - `TheIsland.umap` (`TheIsland_C`, 172 funcs, 1,042-stmt mega-ubergraph, 8 shards, 482 slots):
    - Cold AOT `cdylib` build: `36.39 s` (down from >120 s timeout / 3.54 MB quadratic bloat before single `bp_off` + 64-stmt chunking); warm cache load: `3.85 ms`.
    - `TheIsland_C::stoprain` (192 ops, 2 live `FLatentActionManager` delays, 32 host callbacks/call): **36.65x faster** than interpreter (`45.3 us` vs `1,660.6 us`), exact return + BLAKE3 world-state parity.
    - `TheIsland_C::heatwave`: **101.64x faster** (`141.76x` parked), exact return + BLAKE3 world-state parity.
  - `Rex_Character_BP.uasset` (`Rex_Character_BP_C` + auto-loaded `Dino_Character_BP` + `DinoCharacterStatusComponent_BP_Rex`):
    - Real cooked CDO `DescriptiveName = "Rex"`, `AttackInfos` struct array, cooked `MaxHealth = 1100.0`.
    - `GetSocketForMeleeTraceForHitBlockers`: **7.62x faster** in AOT `cdylib`, exact parity; `BPGetMultiUseEntries` (301 ops), `BPTryMultiUse`, `BPModifyFOV`, `Roar` all execute cleanly.
  - `Daeodon_Character_BP.uasset`: `BPModifyHarvestingQuantity` (**2.88x faster** in AOT `cdylib`, exact parity), `EnablePassiveHealing`, `BlueprintCanAttack`.
  - `Buff_HealAura_Passive.uasset`: `ReceiveBeginPlay` (firing `ForceReplicateNow`) and `StartHealing` execute cleanly; AOT `cdylib` builds in `11.37 s`.
  - Workshop Mod `731604991` (Structures Plus) `TurretFunctions.uasset`: `SP_HandleTurretTargeting` (**6.45x faster** in AOT `cdylib`, exact out-param + world-state parity).

## CLI Commands

```sh
blood-ark-bpvm self-check
blood-ark-bpvm census [--limit N] <file-or-dir>...
blood-ark-bpvm thunk-audit [--limit N] [--top K] <file-or-dir>...
blood-ark-bpvm inspect <file.uasset>
blood-ark-bpvm run <file.uasset> <FuncName> [--aot-cache DIR] [args...]
blood-ark-bpvm aot-inspect [--limit N] <file-or-dir>...
blood-ark-bpvm aot-compile <file.uasset> [--cache DIR] [--cdylib] [--force] [--emit-only]
blood-ark-bpvm aot-hybrid-bench <file.uasset> <FuncName> [iters] [--cache DIR] [-- args...]
```

## What Is Still Missing

- Remaining ~4% uncommon native C++ thunks across `PrimalEarth` (plus editor-only `TerrainGenerator:*` modules not used on dedicated servers).
- Multi-package AOT `cdylib` linking (currently cross-package Blueprint calls from an AOT `cdylib` trampoline back through the live `ArkNativeHost` interpreter).
- Full runtime wiring of `ArkBpHost` into live `blood-ark-server` tick/replication loops (currently `blood-ark-server` uses `level_timers` from `loader.blood` for The Island weather; general actor Blueprint event dispatch is not wired into the live server yet).
