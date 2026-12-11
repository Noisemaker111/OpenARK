# Exact-Parity Architecture (ASA & ASE)

**Decision Date:** 2026-12-09 (from `take-a-step-back` blind solver + CaffeineMC Lithium / Dolphin FifoCI / Valve Fossilize primary sources)
**Status:** Active — supersedes incident-driven CVar blacklists, hardcoded Island asset lists, map-name substring heuristics, and beach-only visual checks across both `asa-render` (ASA) and `ark-render` (ASE).

## 1. Why the Old Gate Failed

1. **Incident-driven blacklists don't scale (`O(N_bugs)`):** Hand-coding 14–24 CVar names in `lint.rs` and 5 Island asset strings (`CRITICAL_ASSET_FAMILIES`) left ~8,085 other ASA CVars unguarded until a player hit them in a weird biome.
2. **Map-topology assumptions baked into native hooks:** `world_pop.rs` checked `name.contains("landscape")`, which works on The Island's outdoor heightfield but silently starves spawners on Aberration cave meshes, Extinction buildings, and Gen2 Space asteroids where `ANPCZoneManager` uses `DefaultZoneSpawnVolumeFloors` / `DefaultZoneSpawnVolumeFloorTags`.
3. **Conflating 3 different change tiers under "zero downgrade":** Equivalence-preserving optimizations (async compute, `MapViewOfFile` CAS), bounded approximations (`0.08°` VSM sun snap), and opt-in features (DLSS `66.7%`, FSR Frame Gen, ASE dino tail pass-through) lived in one bucket and were checked on sunny South Beach frames covering <15% of ARK's engine regimes.

## 2. Core Principles

- **Static checking guarantees structure, never arbitrary C++ behavior (Rice's theorem):** Compile-time checks enforce ABI, **default-deny CVar provenance**, 100% transitive asset-graph closure, and data-driven map topology. Behavioral/visual parity pairs static provenance with runtime conservation laws and differential execution against the unmodified stock binary as the oracle.
- **Explicit 3-Tier Optimization Type System:**
  - **Tier 0 (`Exact`):** Mathematically equivalence-preserving (async compute scheduling, I/O transport, `O(1)` algorithmic equivalence). Default-on.
  - **Tier 1 (`Bounded`):** Measurable bounded envelope (e.g., `0.08°` VSM sun hysteresis, off-screen animation budget) gated by runtime preconditions and stock-vs-patched differential tolerance.
  - **Tier 2 (`OptIn`):** Visible/behavioral feature change Jon explicitly turns on (DLSS Quality `66.7%`, `ASA_FRAME_GEN=1`, ASE dino tail pass-through). Can never masquerade as Tier 0.

## 3. The 4-Layer Structural Parity Engine

### Layer 1 — Provenance-Typed Static Contracts (`< 1 s`, `0` Game Launches)
- **Default-Deny `CvarSpec<T, ProvenanceClass>` in `ark-sdk-gen` (`asa-sdk` & `ase-sdk`):** Auto-classify every shipped CVar (`8,109` ASA client, `7,734` ASA server, full ASE PDB/INI set) from 4 machine-readable ground-truth sources:
  1. Binary `RegisterConsoleVariable*` `ECVF_*` flags & `.data` stock default.
  2. Binary help text (`experimental`, `debug`, `test`, `deprecated`).
  3. Shipped INIs (`BaseScalability.ini` 220 CVars, `DefaultScalability.ini`, `DefaultEngine.ini`, `BaseWindowsEngine.ini`).
  4. Binary `.text` write-xrefs (e.g., ASA `0x06492B70` writing 36 quality/pool CVars from `ApplySettings`, `0x064D2857` dynamic biome controller, ASE `UShooterGameUserSettings::ApplySettings`).
  - `TIER0_CVAR_TABLE` accepts **only `CvarSpec<T, SchedulingOrCache>`**. Putting any scalability, quality, pool-shrinking, experimental, or Wildcard-controlled CVar in Tier 0 fails `cargo check` at compile time with zero hand-coded CVar blacklists.
- **100% Transitive Asset-Graph Closure:** Replace hardcoded `CRITICAL_ASSET_FAMILIES` with graph reachability over `AssetRegistry.bin` + `.utoc` `ImportedPackages` (ASA) and `.uasset` import tables (ASE) rooted at every mounted map (`WindowsEngine.ini` `MountedDLCs` / `Content/Maps/*`) + `PrimalGameData` + `GlobalShaderCache`.
- **Offline `world-atlas.json` Extractor (`asatool atlas` / ASE map scanner):** Extracts every map's `WorldPartition` grids (`bIs2D`, `bEnableZCulling`, `DataLayers`), `ANPCZoneManager` floor classes/tags/AABBs (replacing `is_landscape_cell_name`), `PhysicsVolume` (zero-G / deep water), `PainCausingVolume` (radiation/vacuum/magma), `BiomeZoneVolume`, `DayCycleManager`, and `VolumetricCloud` coordinates.

### Layer 2 — Universal Runtime Conservation & Liveness Traps (`< 0.1%` Overhead)
Replace incident-specific trap checks with universal subsystem invariants (guarded by reflected engine preconditions to prevent false positives):
- `ASSET_FALLBACK_BOUND`: default/fallback texture, material, missing font glyph, or failed indexed read.
- `VISIBLE_SIM_FROZEN`: active `VisMask::PRIMARY` Niagara/WPO/foliage sim with `0` ticks across active frames (when wind/player motion is non-zero).
- `STREAM_THRASH_OSCILLATION`: same chunk/mip evicted and re-fetched `> 2x` inside `10 s` at `< 50 m` camera movement.
- `VIS_ORACLE_WAKE_MISS`: actor transitioning `Unseen -> PRIMARY` renders before bone/transform refresh.
- `SPAWNER_STARVED`: enabled `ANPCZoneManager` (`!bUsesManualSpawning`) with `0` live+hibernated dinos after settle or `> 95%` floor raycast miss rate.
- `WORLD_CLOCK_OR_SAVE_DRIFT`: clock rate outside `1.000 ± 0.005`, SQLite integrity failure, or entity/sector/species count drift across save/reload.
- `SHADOW_PARITY_DIVERGENCE`: dual-run Tier 0 hook (`ARK_PARITY_SHADOW=1`) disagrees with stock path on live inputs.

### Layer 3 — Stock-vs-Patched Differential Oracle & Extreme-Regime Probes
- **Auto-Synthesized Covering Set (~8–12 Orthogonal Engine Regimes from `world-atlas.json`):** Zero-G Space/Asteroids, Underground/Rad Cave, Deep Underwater Trench, Cloud Flight + Horizon Foliage Silhouette, Night/Dusk Tek Megabase, 360° Interactive Foliage/Fluid/Dino Wake, and Headless Server Pop/Save/PhysX (2D landscape + 3D cave/space).
- **Same-Binary Hot-Reload A/B (`all_opts=0` Stock Oracle vs `all_opts=1` Patched):** Fixed camera + `SetTimeOfDay` + deterministic weather. Gates on **worst 8×8 tile perceptual diff** (against measured stock-vs-stock self-noise floor), **temporal motion-delta parity** (`diff(frame_t, frame_t+10)` proves foliage/water move), logical save/entity/PhysX equality, and `0` Layer-2 traps.

### Layer 4 — Hierarchical `OptId` Registry & `O(log N)` Automatic Bisection
- Every optimization (CVar, patch, detour) registers `{ id, tier, reload_scope, subsystems, deps, enabled: AtomicBool }` (CaffeineMC Lithium DAG model).
- PRs run only the 2–4 probes matching touched `subsystems`; release runs the full covering set.
- Any regression across `N` active optimizations auto-bisects via hot-reload toggles in `ceil(log2 N)` steps (~16 s for 200 optimizations).

## 4. Falsification Criteria (When to Revise)
1. Auto-generated `CvarSpec` provenance classifier misses even 1 of the 11 historical CVar regressions without hardcoded names.
2. Stock-vs-stock temporal frame variance exceeds the 8×8 tile threshold on a fixed probe (fix: calibrate per-probe stock self-noise floor + motion-delta parity).
3. Any Layer-2 trap triggers false positives during normal unmodified stock play (fix: tighten reflected engine precondition).
4. Boot-only patches cannot hot-toggle cleanly for Layer-3 A/B (tag `ReloadScope::BootOnly` and compare paired cold runs).
