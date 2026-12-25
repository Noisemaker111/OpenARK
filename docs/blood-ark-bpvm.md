# `blood-ark-bpvm` — Pure-Blood UE 4.5 / ARK Kismet Blueprint VM & AOT Compiler

Pure-Blood UE 4.5.1 / ARK: Survival Evolved Kismet Blueprint bytecode VM, real cooked `.uasset`/`.umap` loader, `ShooterGameServer.pdb` (v361.7) native thunk host, BLAKE3 content-addressed multi-package Kismet-to-Blood native AOT `cdylib` compiler (Linux `.so` + Windows `.dll`), and zero-alloc server runtime entry API.

## Architecture

| Module | Role |
|---|---|
| `blood-ark-bpvm/opcodes.blood` | Complete 74-opcode `EExprToken` + 3 `ECastToken` binary codec matching `UStruct::SerializeExpr` (including ARK custom `0x64` `EX_DoubleConst` and `0x65` `EX_StringLocConst`) and `TokenCensus`. |
| `blood-ark-bpvm/vm.blood` | Flat-arena zero-alloc hot-path Kismet interpreter (`CompiledFunction`, dense local slots, pre-resolved jumps, fast pure math dispatch, `LValue` out-params, multicast delegates). |
| `blood-ark-bpvm/loader.blood` | Strict UE 4.5 `.uasset`/`.umap` parser: `FPackageFileSummary`, `UStruct`/`UFunction`/`UClass`/`UScriptStruct`, CDO `FPropertyTag` decoding (`TextProperty` `FText`, static `ArrayIndex` arrays, `ArrayProperty<StructProperty>` / `TextProperty` / enum `ByteProperty`), and `/Game/...` dependency extraction. |
| `blood-ark-bpvm/pkg_graph.blood` | Recursive cross-package dependency loader (`load_package_with_deps`) resolving `SuperStruct` parent Blueprints, `BlueprintFunctionLibrary` helpers, `UserDefinedStruct` layouts, and Steam Workshop mod virtual mounts (`/Game/Mods/<ModName>/...` -> `Mods/<WorkshopId>/...`), plus cooked component initialization (`DinoCharacterStatusComponent_BP_*` `MaxStatusValues[0..11]`). |
| `blood-ark-bpvm/natives.blood`, `blood-ark-bpvm/thunks_*.blood`, `blood-ark-bpvm/host_subsystems.blood` | `ArkBpHost` service + `ArkNativeHost` standalone host with 1,070+ UE 4.5 & ARK native C++ thunks (Kismet Math/String/Array/System/Text, GameplayStatics, World/Physics/Timers, Actor, PrimalCharacter/Dino/Buff/Structure/AI, Inventory/Item, plus `thunks_ark_ext.blood`, `thunks_ark_ext2.blood`, and `thunks_ark_ext3.blood` corpus-driven PDB-verified thunks). |
| `blood-ark-bpvm/latent.blood` | Deterministic UE 4.5 `FLatentActionManager` (`Delay`, `RetriggerableDelay`), multi-frame ubergraph resumption, named timers, and multicast delegate broadcasting. |
| `blood-ark-bpvm/bp_aot.blood`, `blood-ark-bpvm/bp_aot_emit_helpers.blood`, `blood-ark-bpvm/bp_aot_rt_emit.blood`, `blood-ark-bpvm/bp_aot_cdylib.blood`, `blood-ark-bpvm/bp_aot_graph.blood`, `blood-ark-bpvm/c/bp_aot_bridge.c` | BLAKE3 content-addressed Kismet-to-Blood AOT compiler (`exe` and in-process `cdylib` via Linux `dlopen` and Windows `LoadLibraryA`), multi-package linked dependency graph AOT (`compile_and_load_graph_aot`), single per-function `bp_off_<idx>` offset lookup, 64-statement chunking for mega-ubergraphs (>128 stmts), pre-interned property slots, and zero-framing scalar/handle C ABI (`BpAotHostC`). |
| `blood-ark-bpvm/bp_runtime_api.blood` | Zero-alloc server-facing `BpRuntimeSession` entry API (`spawn_blueprint_actor`, `dispatch_event`, `dispatch_tick`, `tick_world`, `dispatch_multi_use`, `dispatch_item_use`, `dispatch_damage`, `dispatch_buff_event`) ready for `blood-ark-server` integration. |
| `blood-ark-bpvm/corpus_audit.blood` | Two-pass static corpus call-site auditor (`thunk-audit`) separating same-package Blueprints, cross-package corpus Blueprints, supported native C++ thunks, and genuinely missing native calls. |

## Verified Real Cooked Corpus Results (2026-12-24)

Measured on real unmodified cooked ARK: Survival Evolved & Workshop mod `.uasset`/`.umap` packages:

- **Opcode Decode Census (`census`):** **22,193 real cooked packages** scanned with **0 package errors, 0 field errors, 100.00% opcode coverage (1,294,219 / 1,294,219 tokens)** across `PrimalEarth/Dinos` (12,306), `PrimalEarth/Structures` (1,472), `PrimalEarth/CoreBlueprints` (5,568), `Maps/TheIslandSubMaps` (104), `Mods/731604991` Structures Plus (2,243), and sampled Workshop mods (500).
- **AOT Lowerability Sweep (`aot-inspect`):** **100.00% lowerable (0 fallbacks)** across all scanned Dinos (4,101 funcs), Buffs (1,270 funcs), Items (1,613 funcs), `TheIsland.umap` (172 funcs), and sampled S+ mod packages (1,324 funcs).
- **2-Pass Corpus Call-Site Coverage (`thunk-audit`):**
  - **PrimalEarth + TheIslandSubMaps (41,502 pkgs, 15,698 funcs, 76,049 call sites):** **74,534 / 76,049 (98.01%)** resolved (`10,769` same-pkg, `785` cross-pkg BP, `62,980` supported native = **97.65%** of native; **98.43%** excluding 317 procedural map-editor `TerrainGenerator:*` calls).
  - **Structures Plus Mod `731604991` (2,243 pkgs, 6,653 funcs, 36,933 call sites):** **36,779 / 36,933 (99.58%)** resolved (`4,876` same-pkg, `1,852` cross-pkg BP, `30,051` supported native = **99.49%** of native; only 154 missing call sites across the entire mod).
- **Multi-Package Linked AOT `cdylib` + Cross-OS Parity (Linux `dlopen` `.so` & Windows `LoadLibraryA` `.dll`):**
  - `Rex_Character_BP.uasset` (16 linked packages, 16 classes, 56 functions, 3 shards into ONE `cdylib`):
    - **Linux x86-64 (`libbp_aot.so`):** cold build `31.24 s`, `GetSocketForMeleeTraceForHitBlockers(0)` -> `buffsocketcenterdynamic`, **10.46x faster** (`0.70 us/call` vs `7.32 us/call`), exact return + BLAKE3 world-state parity.
    - **Windows x86-64 (`bp_aot.dll` via `LoadLibraryA`/`GetProcAddress`):** cold build `18.95 s`, `GetSocketForMeleeTraceForHitBlockers(0)` -> `buffsocketcenterdynamic`, **16.54x faster** (`0.42 us/call` vs `6.99 us/call`), exact return + BLAKE3 world-state parity.
    - **`BpRuntimeSession` (`runtime-probe --aot-cache --multi-use --event Roar --tick 0.033`):** `aot_hits=3, interp_misses=0`, real cooked `max_hp=1100.00`, `BPGetMultiUseEntries` returns real cooked `"Roar (15.0)"` `FMultiUseEntry` (`UseIndex=2000`, `RGBA(255,128,0,255)`), and **bit-for-bit identical world-state BLAKE3 hash `60ed04d73d8ced22e3522ab826cf0159` on both Linux and Windows**.
  - **Structures Plus `731604991` `TurretFunctions.uasset`** (8 linked packages, 7 classes, 22 functions): cold build `26.49 s`, `SP_HandleTurretTargeting` **11.09x faster** (`3.98 us/call` vs `44.20 us/call`), exact out-param + BLAKE3 world-state parity.
  - **`TheIsland.umap`** (172 funcs, 1,042-stmt mega-ubergraph, 8 shards): cold cdylib build `36.39 s` (warm load `3.85 ms`); `stoprain` **36.65x faster** (`45.3 us` vs `1,660.6 us`, 2 live `FLatentActionManager` delays); `heatwave` **101.64x faster** (`141.76x` parked), exact parity; `runtime-probe` advances `tick_world(1.0s)` with live `FLatentActionManager` resumptions.
  - **`Buff_HealAura_Passive.uasset`**: `ReceiveBeginPlay` (firing `ForceReplicateNow`) and `StartHealing` execute cleanly in `BpRuntimeSession`; AOT `cdylib` builds in `11.37 s`.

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
blood-ark-bpvm aot-graph-bench <file.uasset> <FuncName> [iters] [--max-deps N] [--cache DIR] [-- args...]
blood-ark-bpvm runtime-probe <file.uasset> [--aot-cache DIR] [--max-deps N] [--event Name] [--multi-use] [--tick dt]
```

## What Is Still Missing

- Remaining ~1.5% rare native C++ thunks across `PrimalEarth` (plus editor-only `TerrainGenerator:*` modules not used on dedicated servers) and 154 call sites across Structures Plus.
- Live `blood-ark-server` integration calling `BpRuntimeSession` from the server tick/RPC/multi-use/combat loops (kept untouched during the zero-conflict `blood-ark-bpvm/` track).
