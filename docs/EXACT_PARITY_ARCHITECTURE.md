# Exact-Parity Architecture (ASA & ASE)

**Decision Date:** 2026-12-09 (from `take-a-step-back` blind solver + CaffeineMC Lithium / Dolphin FifoCI / Valve Fossilize primary sources)
**Canonical Spec:** Identical 4-layer parity contract shared across `ark-render` (ASE) and `../asa-render` (ASA).

## 1. Core Decision

Stop guarding parity with incident-driven blacklists, map-name substring checks, or sunny-beach visual spot checks. Enforce exact parity structurally across all 13 ASE maps (including Aberration caves, Extinction Sanctuary, Genesis 1 Lunar/Ocean, Genesis 2 Space, Aquatica) and all ASA maps through four layers:

1. **Layer 1 — Provenance-Typed Static Contracts (`< 1 s`, `0` Game Launches):**
   - Auto-classify every shipped CVar from binary flags/help + `BaseScalability.ini`/`DefaultEngine.ini` + `.text` write-xrefs (`UShooterGameUserSettings::ApplySettings` in ASE via `pdbscan`; `0x06492B70`/`0x064D2857` in ASA) into phantom-typed `CvarSpec<T, ProvenanceClass>`. `TIER0` accepts only `SchedulingOrCache` — quality/scalability/pool/experimental/Wildcard-controlled CVars fail `cargo check` at compile time.
   - Replace hardcoded asset family lists with full transitive asset-graph closure (`.uasset` import graph across all 13 ASE maps + `PrimalEarth` + mods; `AssetRegistry.bin` + `.utoc` in ASA).
   - Extract `world-atlas.json` offline from shipped `.umap` files (`736+` ASE submaps across Genesis2/Genesis/Aberration/Abyss/Island/Extinction; `.utoc` DataLayers in ASA) so hooks never assume outdoor 2D heightfields or hardcoded map names.
2. **Layer 2 — Universal Runtime Conservation & Liveness Traps (`< 0.1%` Overhead):**
   - `ASSET_FALLBACK_BOUND`, `VISIBLE_SIM_FROZEN`, `STREAM_THRASH_OSCILLATION`, `VIS_ORACLE_WAKE_MISS`, `SPAWNER_STARVED`, `WORLD_CLOCK_OR_SAVE_DRIFT`, and staging `SHADOW_PARITY_DIVERGENCE` (`ARK_PARITY_SHADOW=1`, generalizing `arkfix`'s existing `ism_physx.rs` 256/256 and `dino_dehydrate.rs` 16/16 differential proofs).
3. **Layer 3 — Stock-vs-Patched Differential Oracle & Extreme-Regime Covering Probes:**
   - Auto-synthesized covering set (~8–12 orthogonal engine regimes from `world-atlas.json`: Zero-G Space, Underground/Rad Cave, Deep Ocean, Cloud Flight/Horizon, Night/Tek Megabase, 360° Foliage/Dino Wake, Headless Server Pop/Save/PhysX) with worst 8×8 tile perceptual diff + temporal motion-delta parity (proves foliage/water animate) + logical entity/save/PhysX equality.
4. **Layer 4 — Hierarchical `OptId` Registry & `O(log N)` Automatic Hot-Reload Bisection:**
   - Every optimization registers `{ id, tier: Tier0 | Tier1 | Tier2OptIn, reload_scope, subsystems, deps, enabled: AtomicBool }` so PRs run only impact-scoped probes and regressions bisect automatically in `ceil(log2 N)` steps.

See full binary provenance evidence, scaling analysis, and falsification criteria in `../asa-render/docs/EXACT_PARITY_ARCHITECTURE.md`.
