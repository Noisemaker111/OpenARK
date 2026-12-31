# `blood-ark-bpvm` — Pure-Blood UE 4.5 / ARK Kismet Blueprint VM & AOT Compiler

Pure-Blood UE 4.5.1 / ARK: Survival Evolved Kismet Blueprint bytecode VM, real cooked `.uasset`/`.umap` loader, `ShooterGameServer.pdb` (v361.7) native thunk host, BLAKE3 content-addressed multi-package Kismet-to-Blood native AOT `cdylib` compiler (Linux `.so` + Windows `.dll`), and zero-alloc server runtime entry API.

## Architecture

| Module | Role |
|---|---|
| `blood-ark-bpvm/opcodes.blood` | Complete 74-opcode `EExprToken` + 3 `ECastToken` binary codec matching `UStruct::SerializeExpr` (including ARK custom `0x64` `EX_DoubleConst` and `0x65` `EX_StringLocConst`) and `TokenCensus`. |
| `blood-ark-bpvm/vm.blood` | Flat-arena zero-alloc hot-path Kismet interpreter (`CompiledFunction`, dense local slots, pre-resolved jumps, fast pure math dispatch, `LValue` out-params, multicast delegates). |
| `blood-ark-bpvm/loader.blood` | Strict UE 4.5 `.uasset`/`.umap` parser: `FPackageFileSummary`, `UStruct`/`UFunction`/`UClass`/`UScriptStruct`, CDO `FPropertyTag` decoding (`TextProperty` `FText`, static `ArrayIndex` arrays, `ArrayProperty<StructProperty>` / `TextProperty` / enum `ByteProperty`), and `/Game/...` dependency extraction. |
| `blood-ark-bpvm/pkg_graph.blood` | Recursive cross-package dependency loader (`load_package_with_deps`) resolving `SuperStruct` parent Blueprints, `BlueprintFunctionLibrary` helpers, `UserDefinedStruct` layouts, and Steam Workshop mod virtual mounts (`/Game/Mods/<ModName>/...` -> `Mods/<WorkshopId>/...`), plus cooked component initialization (`DinoCharacterStatusComponent_BP_*` `MaxStatusValues[0..11]`). |
| `blood-ark-bpvm/natives.blood`, `blood-ark-bpvm/thunks_*.blood`, `blood-ark-bpvm/host_subsystems.blood` | `ArkBpHost` service + `ArkNativeHost` standalone host with 1,130+ UE 4.5 & ARK native C++ thunks (Kismet Math/String/Array/System/Text, GameplayStatics, World/Physics/Timers, Actor, PrimalCharacter/Dino/Buff/Structure/AI, Inventory/Item, plus `thunks_ark_ext.blood`..`thunks_ark_ext4.blood` corpus-driven PDB-verified thunks). |
| `blood-ark-bpvm/latent.blood` | Deterministic UE 4.5 `FLatentActionManager` (`Delay`, `RetriggerableDelay`), multi-frame ubergraph resumption, named timers, and multicast delegate broadcasting. |
| `blood-ark-bpvm/bp_aot.blood`, `blood-ark-bpvm/bp_aot_emit_helpers.blood`, `blood-ark-bpvm/bp_aot_rt_emit.blood`, `blood-ark-bpvm/bp_aot_cdylib.blood`, `blood-ark-bpvm/bp_aot_graph.blood`, `blood-ark-bpvm/c/bp_aot_bridge.c` | BLAKE3 content-addressed Kismet-to-Blood AOT compiler (`exe` and in-process `cdylib` via Linux `dlopen` and Windows `LoadLibraryA`), multi-package linked dependency graph AOT (`compile_and_load_graph_aot`), single per-function `bp_off_<idx>` offset lookup, 64-statement chunking for mega-ubergraphs (>128 stmts), pre-interned property slots, and zero-framing scalar/handle C ABI (`BpAotHostC`). |
| `blood-ark-bpvm/bp_runtime_api.blood` | Zero-alloc server-facing `BpRuntimeSession` entry API (`spawn_blueprint_actor`, `dispatch_event`, `dispatch_tick`, `tick_world`, `dispatch_multi_use`, `dispatch_item_use`, `dispatch_damage`, `dispatch_buff_event`, `dispatch_harvest_quantity`, `dispatch_craft_item`, `run_gameplay_scenario`) ready for `blood-ark-server` integration. |
| `blood-ark-bpvm/corpus_audit.blood` | Two-pass static corpus call-site auditor (`thunk-audit`) separating same-package Blueprints, cross-package corpus Blueprints, supported native C++ thunks, and genuinely missing native calls. |

## Verified Real Cooked Corpus Results (2026-12-24)

Measured across **68,818 real unmodified cooked ARK: Survival Evolved, Official DLC, and Steam Workshop mod `.uasset`/`.umap` packages**:

- **Opcode Decode Census (`census`):** **100.00% opcode coverage, 0 field errors** across **27,316 Workshop Mod & Official DLC packages** (`1,943,175 / 1,943,175` tokens across 22,093 scripts) plus **22,193 PrimalEarth + TheIsland packages** (`1,294,219 / 1,294,219` tokens).
- **AOT Lowerability Sweep (`aot-inspect`):** **100.00% lowerable (0 fallbacks)** across all scanned Dinos (4,101 funcs), Buffs (1,270 funcs), Items (1,613 funcs), `TheIsland.umap` (172 funcs), and sampled S+ mod packages (1,324 funcs).
- **2-Pass Corpus Call-Site Coverage (`thunk-audit` across 68,818 pkgs / 246,133 call sites):**
  - **All 27,316 Workshop Mods + Official DLC Maps (23 mods/DLCs, 170,084 call sites):** **168,937 / 170,084 (99.33%)** resolved (**99.21%** of native).
    - **Awesome SpyGlass (`1404697612`, 47 pkgs, 1,560 call sites):** **100.00%** (`1,560 / 1,560`, 0 missing)
    - **Ultra Stacks (`761535755`, 482 pkgs):** **100.00%** (`18 / 18`, 0 missing)
    - **Shiny! Dinos (`2016338122`, 492 pkgs, 4,285 call sites):** **99.95%** (`4,283 / 4,285`, 2 missing)
    - **Structures Plus S+ (`731604991`, 2,243 pkgs, 36,933 call sites):** **99.66%** (`36,808 / 36,933`)
    - **Dino Storage v2 (`1609138312`, 178 pkgs, 33,377 call sites):** **99.48%** (`33,204 / 33,377`)
    - **Upgrade Station (`821530042`, 367 pkgs, 965 call sites):** **99.48%** (`960 / 965`)
    - **Super Structures (`1999447172`, 2,245 pkgs, 44,131 call sites):** **99.39%** (`43,862 / 44,131`)
    - **Kraken's Better Dinos (`1565015734`, 1,584 pkgs, 36,252 call sites):** **98.66%** (`35,768 / 36,252`)
  - **PrimalEarth + TheIslandSubMaps (41,502 pkgs, 15,698 funcs, 76,049 call sites):** **74,624 / 76,049 (98.13%)** resolved (**98.55%** excluding 317 procedural map-editor `TerrainGenerator:*` calls).
- **Multi-Package Linked AOT `cdylib` + Bit-Exact Cross-OS Parity (Linux `dlopen` `.so` & Windows `LoadLibraryA` `.dll`):**
  - **End-to-End Gameplay Scenarios (`runtime-probe --scenario --aot-cache`, `BeginPlay -> MultiUse -> Event -> TakeDamage -> Buff(BeginPlay+BuffTickServer) -> Harvest -> Craft -> tick_world`):**
    - `Rex_Character_BP.uasset` + `Buff_HealAura_Passive.uasset` (16 linked pkgs, `max_hp=1100 -> 975`, `mu=1`, `buff_steps=53`, `harv=10.00`): **bit-for-bit identical BLAKE3 world-state hash `75c95d74e314862841c7e93a950eb9f3` on BOTH Linux `.so` and Windows `.dll`**.
    - `Daeodon_Character_BP.uasset` + `Buff_HealAura_Passive.uasset` (16 linked pkgs, `max_hp=900 -> 820`, `mu=1`, `events=7, aot_hits=7`): **bit-for-bit identical BLAKE3 world-state hash `965298dd6d23f83737d5d7e5a94ee581` on BOTH Linux `.so` and Windows `.dll`**.
  - **Multi-Package Linked AOT Speedups (all `ret=true args=true world_blake3=true`):**
    - `Rex_Character_BP::GetSocketForMeleeTraceForHitBlockers` (16 pkgs, 56 funcs): Linux **10.46x** (`0.70 us/call`), Windows `.dll` **16.54x** (`0.42 us/call`).
    - **Structures Plus `731604991`** `TurretFunctions::SP_HandleTurretTargeting` (8 pkgs, 22 funcs): Linux **11.09x** (`3.98 us/call`), Windows `.dll` **4.08x** (`3.49 us/call`, `5.42s` cold build).
    - **Shiny! Dinos `2016338122`** `Buff_ShinyVariantPsychotropic::BPExcludeAoEActor` (8 pkgs, 49 funcs): Linux **27.75x parked** (`1.88 us/call`), Windows `.dll` **5.37x parked** (`1.84 us/call`, `5.73s` cold build).
    - **Dino Storage v2 `1609138312`** `SoulFinder_DS::BPGetCustomInventoryWidgetText` (8 pkgs, 47 funcs, returns `"(DS)"`): Linux **8.52x** (`0.67 us/call`).
    - **Super Structures `1999447172`** `TurretFunctions::SP_ApplyTurretSettingsBuff` (8 pkgs, 34 funcs): Linux **7.76x** (**24.11x parked**, `0.39 us/call`).
    - **`TheIsland.umap`** (172 funcs, 1,042-stmt mega-ubergraph, 8 shards): cold cdylib `36.39 s` (warm load `3.85 ms`); `stoprain` **36.65x** (`45.3 us` vs `1,660.6 us`, 2 live `FLatentActionManager` delays); `heatwave` **101.64x** (`141.76x` parked).

## CLI Commands

The command-line program is the `bin/blood-ark-bpvm` package (entry `blood_ark_bpvm_bin.main`); build it from that folder with `blood build --release -o <path>`. The `blood-ark-bpvm` package is the library.

```sh
blood-ark-bpvm self-check
blood-ark-bpvm census [--limit N] <file-or-dir>...
blood-ark-bpvm thunk-audit [--limit N] [--top K] <file-or-dir>...
blood-ark-bpvm real-scripts <ShooterGame/Content> ark-server-list/scripts.tsv [part of a path]   # every event of every class a player can reach
blood-ark-bpvm inspect <file.uasset>
blood-ark-bpvm disasm <file.uasset> [FuncNameFilter]   # what a Blueprint does, one statement a line under its jump offset
blood-ark-bpvm run <file.uasset> <FuncName> [--aot-cache DIR] [args...]
blood-ark-bpvm aot-inspect [--limit N] <file-or-dir>...
blood-ark-bpvm aot-compile <file.uasset> [--cache DIR] [--cdylib] [--force] [--emit-only]
blood-ark-bpvm aot-hybrid-bench <file.uasset> <FuncName> [iters] [--cache DIR] [-- args...]
blood-ark-bpvm aot-graph-bench <file.uasset> <FuncName> [iters] [--max-deps N] [--cache DIR] [-- args...]
blood-ark-bpvm runtime-probe <file.uasset> [--aot-cache DIR] [--max-deps N] [--scenario] [--buff FILE] [--damage F] [--event Name] [--multi-use] [--tick dt]
```

## How many of ARK's own scripts run

`real-scripts` takes the list of what a player can reach (`ark-server-list/scripts.tsv`), makes one object of every class and raises every event ARK raises into it, on the cooked script itself. It prints what ran to its end, what the rest stop on, and which engine functions no code of ours answers, most scripts first; all 4,019 classes take 23 s. On 2026-12-28: 16,204 events, 14,473 run to their end, 1,725 stop. The world is empty and every argument is nothing, so many take their shortest way: running to the end here is needed, not enough. No opcode stops any of them; engine functions do.

## What Is Still Missing

- Remaining ~1.45% rare native C++ thunks across `PrimalEarth` (plus 317 editor-only `TerrainGenerator:*` calls) and ~0.67% across the 23 Workshop mods & DLCs.
- `blood-ark-server` dispatches only `BPAdjustDamage` and `BPGetFuelConsumptionMultiplier` live (`blood-ark-server/bp_events.blood`). Other events (multi-use, activation, begin play, buffs, Workshop structures) are not dispatched, and the server does not use `BpRuntimeSession` yet.
