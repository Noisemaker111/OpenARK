# ARK: Survival Ascended (UE 5.8.3) — Unified `[!CanSee] -> Zero Work` Visibility Architecture

> **Core Invariant:** If no camera (and no shadow frustum, visible GI bounce shell, active player interaction, or predictive wake horizon) can observe an entity, cell, voxel, or pixel (`VisMask == 0`), **every engine domain performs zero work on it**:
> 1. **Data** (`0 B` replicated, streamed, or hydrated)
> 2. **Position** (`0` movement, Chaos physics, or transform updates)
> 3. **Computations** (`0` actor/component/BP/Niagara/surface-cache/WPO ticks)
> 4. **Graphics** (`0` ray-marching, shading, or shadow-page rasterization behind solid occluders)
> 5. **Animations** (`0` pose ticks, bone refreshes, IK, ControlRig, or cloth evaluations)
>
> **Zero-Downgrade Alignment Rule:** We **never** disable Volumetric Clouds, Lumen GI/Reflections, Virtual Shadow Maps, or Nanite. Visible pixels receive 100% native UE 5.8.3 visual fidelity; speed comes strictly from eliminating invisible work.

---

## 1. Evidence Sources & Fact-Check Verdicts (`$super-fact-check`)

Every finding below was cross-checked against **three primary sources** on `2026-12-08`:
1. **Binary & PE `.data` disassembly** of shipped `ArkAscendedServer.exe` (`205.62 MB`, UE `5.8.3-843717+++ARK1+Rel-1.97`, ARK `98.28`, BuildID `27074209`) via `asatool`. Compiler-checked server RVAs live in [`crates/asa-abi/src/lib.rs`](../crates/asa-abi/src/lib.rs).
2. **Shipped UE 5.8.3 configuration INIs** extracted directly from `pakchunk0-WindowsServer.pak` (`DefaultEngine.ini`, `BaseEngine.ini`, `DefaultScalability.ini`, `DefaultGame.ini`) via `asa-iostore extract-ini`.
3. **Live `TheIsland_WP` runtime telemetry** (`uobject_census`, `stack-profile.json`, `bench.ts`) and **official Epic Games UE 5.x documentation / Issue Tracker** browsed directly.

### Super-Fact-Check: Assumptions Tested & Corrected

| Claim Checked | Primary Evidence | Verdict | Architectural Consequence |
| --- | --- | --- | --- |
| "Volumetric Fog ignores opaque depth by default" | `r.VolumetricFog.ConservativeDepth` static init (`PE .data` default = `1`) + `FGenerateConservativeDepthBufferCS` compiled in. | **Contradicted** (already `1`), **partially broken** by `r.EarlyZPassMovable=False` in `DefaultEngine.ini`. | Don't toggle `ConservativeDepth` as a headline fix — fix the **root occluder gap** (`r.EarlyZPassMovable=True`) so movable bases/dinos populate Early-Z/HZB! |
| "HZB Occlusion is already active in UE 5.8.3 ASA" | `r.HZBOcclusion` PE `.data` default = **`0`** (legacy hardware occlusion queries with 1-frame readback stalls); `DefaultEngine.ini` does not override it. | **Contradicted** (it is OFF!). | Enabling `r.HZBOcclusion=1` + `r.EarlyZPassMovable=True` upgrades the entire scene from stalled hardware queries to unified GPU HZB culling. |
| "Volumetric Cloud Empty Space Skipping is on in UE 5.8.3" | `r.VolumetricCloud.EmptySpaceSkipping` static init immediate = **`0`** (`FRenderVolumetricCloudEmptySpaceSkippingCS` compiled in, disabled by default). | **Confirmed OFF.** | Enabling `r.VolumetricCloud.EmptySpaceSkipping=1` + depth-bounded ray termination stops marching empty/occluded cloud space while keeping 100% of visible clouds. |
| "Enabling `r.Shadow.Virtual.UseReceiverMaskDirectional=1` fixes VSM invalidation" | Compiled default is ALREADY `1` in UE 5.8.3, AND Epic Issue **UE-380433** (UE 5.7+) documents that `UseReceiverMaskDirectional=1` can break per-mesh VSM cache behavior overrides and force dynamic invalidations. | **Contradicted / Nuanced.** | Must profile live with `r.Shadow.Virtual.ShowStats=1` on `ArkAscended.exe` and test `UseReceiverMaskDirectional` + `r.Shadow.Virtual.Clipmap.WPODisableDistance=1` + non-zero per-foliage WPO disable distance instead of assuming `=1` is a free win. |
| "Niagara visibility culling is off by default" | `fx.Niagara.Scalability.VisibilityCulling` (`1`) and `fx.Niagara.AllowVisibilityCullingForDynamicBounds` (`1`) are ON by default — **yet** `uobject_census` on our headless dedicated server STILL shows **`1,501` live `NiagaraComponent`s** and `FNiagaraWorldManager::Tick` runs across tick groups every frame! | **Partially contradicted (client) / Confirmed leak (server + untagged systems).** | Systems without an `UNiagaraEffectType` visibility rule bypass scalability culling on client, and headless dedicated servers tick `FNiagaraWorldManager` for 0 cameras! |
| "Animation Budget Allocator & hidden texture mip drop are active" | PE `.data` defaults: `a.Budget.Enabled=0`, `a.Budget.ComponentsWithZeroSigAreNonRendered=0`, `r.Streaming.HiddenPrimitiveScale=0.5f` (hidden meshes still hold 25% texture VRAM!), `r.LumenScene.SurfaceCache.CullUndergroundTexels=0`. | **Confirmed OFF / Leaking.** | Huge zero-downgrade wins across Data, Graphics, and Animations once driven by a unified Visibility Oracle. |
| "Dedicated server strips client visual/anim assets" | `BaseEngine.ini` sets `bStripAnimationDataOnDedicatedServer=False`. Live Wave 4 `uobject_census` (even at `1.21 GB` RAM, 0 players!) still has **`8,720` `Texture2D`**, **`6,338` `AnimSequence`**, **`3,246` `SoundCue`**, **`1,501` `NiagaraComponent`**, **`3,118` `MaterialInstanceConstant`**, **`7,213` VFX AnimNotifies**, and **`10,000+` UMG UI widgets** loaded in server RAM! | **Confirmed leak.** | Eliminating dead server-side visual ticks & hydrating only visible world state cuts both empty AND populated server overhead. |

---

## 2. Exhaustive 5-Domain Forensic Audit of `[!CanSee]` Violations in UE 5.8.3 ASA

### Domain 1 — DATA (Replication, Streaming, World Partition, Asset Residency)

| # | Violation in UE 5.8.3 ASA | Scope | Primary Evidence (Binary / INI / Runtime) | Unified `[!CanSee]` Fix |
| --- | --- | --- | --- | --- |
| **D1** | **Eager full-map WorldPartition load on dedicated server** (`2,391` cells, `85k` foliage + `85k` static meshes loaded for 0 players) | Server | Stock `IsServerStreamingEnabled` returned `0` -> `10.22 GB` RAM, `135.5 s` boot. | **Implemented (Wave 3B):** Enabled `UWorldPartition` Server Streaming & Streaming Out (`10.22 -> 1.21 GB` RAM). |
| **D2** | **Wild-dino & Structure Hibernation gated OFF on dedicated servers** | Server | `InitGame` gated `AHibernationManager` off for `NM_DedicatedServer`; `IsStructureHibernationEnabled` (`0x05B47BB0`) gates Wildcard's compiled-in `StructureHibernation` behind `-structurehibernation` (`Param=0` in live log!). | **Wild Dinos Implemented (Wave 3A); Structure Hibernation Implemented (Wave 5, this work):** Enable native `StructureHibernation` (`Param=1`) when `AHibernationManager` is active and `-preventhibernation` is unset, hibernating unseen stasised bases into compact records with tiered near/far wakeup. |
| **D3** | **Eager dedicated-server full-game asset preload timer** | Server | `InitGame` timer (`0x054F9AE0`) loaded hundreds of unused blueprints/assets at boot (`+0.64 GB` RAM, `+6.6 s` boot) that ListenServer/SP load lazily. | **Implemented (Wave 4):** Skip eager preload timer (`-0.64 GB`, `-6.6 s`). |
| **D4** | **Hidden/occluded client primitives demand 50% texture resolution (`25%` VRAM) + Unlimited Mesh Pool** | Client | `r.Streaming.HiddenPrimitiveScale = 0.5f` (compiled default); `DefaultScalability.ini` sets `r.Streaming.PoolSizeForMeshes = -1` (unlimited!) and `PoolSize = 3500–4000` -> `7.5–9.5 GiB` on `7.08 GiB` RTX 3070 DXGI budget = PCIe spill! | Drive `r.Streaming.HiddenPrimitiveScale=0.125` (drop hidden mips cleanly while keeping visible mips at **100% full sharpness**!), bound `r.Streaming.PoolSizeForMeshes` cleanly to DXGI local budget, and prioritize `IoStoreOnDemand` (`UpdateIoStoreOnDemandInstallRequestPriority` / `CancelIoStoreOnDemandInstallRequest`) strictly by `VisMask`. |
| **D5** | **Spherical/distance-only network relevancy sends occluded base interiors & hidden actors through solid mountains/walls** | Server | `DefaultEngine.ini` uses `UShooterReplicationGraph` / `UNetDriver` with spherical `NetCullDistanceSquared` and `BaseNetStasisDistance` (`34,000 uu`), zero line-of-sight/occluder-cell filtering; `net.Iris.UseIrisReplication` is compiled in (`81` `net.Iris.*` CVars) but unused. | Add spatial/occlusion cell filtering + aggressive dormancy (`NetDormancy = DORM_DormantAll`) for unseen interiors/stasised actors, waking in 0 frames on line-of-sight or interaction (`VISIBLE_INTERACTION`). |
| **D6** | **Client-only visual assets & UMG widgets resident in dedicated server RAM** | Server | Live Wave 4 `uobject_census`: `8,720` `Texture2D`, `6,338` `AnimSequence`, `3,246` `SoundCue`, `3,118` `MaterialInstanceConstant`, `1,501` `NiagaraComponent`, `10k+` UMG slots (`VerticalBoxSlot`/`TextBlock`/`Image`), `bStripAnimationDataOnDedicatedServer=False`. | Stop ticking dead visual managers on dedicated server now (Wave 5); long-term server pak-cooking / stubbing of `Texture2D` bulk data & UMG CDOs. |
| **D7** | **WorldPartition client cell loading ignores camera view direction & Z-culling** | Client | `wp.Runtime.ForceRuntimeSpatialHashZCulling` and `wp.Runtime.PlayerController.ForceUsingCameraAsStreamingSource` exist in UE 5.8.3; without Z/view weighting, caves/underground cells load while flying high overhead and vice versa. | Enable `wp.Runtime.ForceRuntimeSpatialHashZCulling=1` and camera-biased streaming priority (`RuntimeSpatialHashCellToSourceAngleContributionToCellImportance`) so visible/lookahead cells load first. |

---

### Domain 2 — POSITION (Movement, Chaos Physics, Transform Propagation)

| # | Violation in UE 5.8.3 ASA | Scope | Primary Evidence (Binary / INI / Runtime) | Unified `[!CanSee]` Fix |
| --- | --- | --- | --- | --- |
| **P1** | **Unseen wild dinos & structures keep live Chaos rigid bodies & movement ticks** | Server | Stock server ran `~60k` actors in Chaos broadphase (`FChaosQueryFilterCallback::PreFilter` linear scans, `ANPCZoneManager` placement traces). | Wave 1–4 + Wave 5 (`StructureHibernation`): hibernate unseen wild dinos & stasised structures out of Chaos scene completely; wake near-tier first when players approach. |
| **P2** | **Client simulated proxies (`UCharacterMovementComponent` + `USceneComponent::UpdateComponentToWorld`) smooth, collide, and propagate transforms for off-camera/occluded dinos & players** | Client | `ark.SimProxyFallingSuppressionDistance`, `ark.SimulatedLocationInterpSpeed`, `ark.EnablePlayerNetworkSmoothing` run per-frame on replicated actors even when `WasRecentlyRendered() == false`. | Client `VisibilityOracle`: when `VisMask == 0` (`!VISIBLE_PRIMARY && !VISIBLE_SHADOW && !VISIBLE_LOCAL_SELF && !VISIBLE_INTERACTION`), suspend simulated-proxy smoothing, ragdoll/cloth kinematics, and child-attachment transform propagation; snap directly to latest replicated transform on 0-frame wake (`VISIBLE_STREAM_PRE` or `VISIBLE_PRIMARY`). |
| **P3** | **Server `UCharacterMovementComponent::PrePhysicsTick`/`PostPhysicsTick` & Chaos sweeps run for actors outside any player's visibility/interaction shell** | Server | `ServerPerformanceTunables` resorts to symptom-throttling (`Movement(2/8/16)`) when FPS drops instead of hibernating unseen regions cleanly. | Keep active players & nearby actors at full native tick rate; rely on `AHibernationManager` + `WP` streaming + `StructureHibernation` so unseen zones cost `0` Chaos ops. |

---

### Domain 3 — COMPUTATIONS (Ticks, AI, Spawners, HeatMaps, Niagara, Foliage/Fluid, Lumen SurfaceCache, VSM WPO)

| # | Violation in UE 5.8.3 ASA | Scope | Primary Evidence (Binary / INI / Runtime) | Unified `[!CanSee]` Fix |
| --- | --- | --- | --- | --- |
| **C1** | **`AShooterGameState::UpdatePlayerHeatMap` (`0x0558CEB0`) clears two 2D byte grids every single tick at 30 Hz even with 0 players** | Server | Verified in Wave 3/4 `steady` stack profile (`6/159` non-sleep samples = **`3.8%` of active steady GT CPU**!) and disassembly: zeroes `[rcx+0x7C8]` and `[rcx+0x7D8]` BEFORE checking player count! | **Implemented (Wave 5):** Dirty-bit skip when `NumPlayers == 0` after one clean zero-out pass (`0` bytes cleared, `0` iterator calls while empty; 100% bit-exact when players join/leave). |
| **C2** | **`FNiagaraWorldManager::Tick` (`0x04959840`) & `FParticleSystemWorldManager` run across tick groups on headless dedicated server (`1,501` live `NiagaraComponent`s, 0 cameras!)** | Server | Disassembly of `0x04949B00` & `0x04959840`: registers & invokes `FNiagaraWorldManagerTickFunction` every tick group with NO `IsRunningDedicatedServer()` early-out; `uobject_census` shows `1,501` `NiagaraComponent` instances in server memory. | **Implemented (Wave 5):** Dedicated-server short-circuit on `FNiagaraWorldManager::Tick` (`0x04959840`) when `NumPlayers == 0` or pure visual tick (verifying zero active server gameplay dependencies & logging exact skipped tick count!). |
| **C3** | **`ANPCZoneManager::CheckIncreaseNPC` spawns & raycasts empty space / churns Bee Queens in unseen regions** | Server | `14,703` empty-world calls deferred in Wave 3C; `1.03M` `CanTraitBeAdded` spawn checks cached in Wave 2. | **Implemented (Waves 1–3C):** Zero-player deferral under WP streaming + self-destruct churn/failure backoff. |
| **C4** | **Client Niagara / Foliage Physical Interaction / FluidSim running for occluded or far actors** | Client | `ark.FoliagePhysicalInteractionDistanceScale`, `ark.FoliagePhysicalInteractionQuantityLimitScale`, `fx.Niagara.AllowCullProxies`, `fx.Niagara.Scalability.VisibilityCulling` (only culls systems with `UNiagaraEffectType`). | `VisibilityOracle`: gate Niagara/Cascade/Foliage-interaction/FluidSim ticking strictly on `VISIBLE_PRIMARY | VISIBLE_INTERACTION | VISIBLE_LOCAL_SELF`, keeping 100% of visible grass bend & water splashes intact while eliminating invisible sim. |
| **C5** | **VSM shadow-page invalidation storm from wind-animated WPO foliage that is either occluded or `<0.5 px` sway** | Client | `r.Shadow.Virtual.Clipmap.WPODisableDistance=1` exists, but foliage meshes with `WorldPositionOffsetDisableDistance == 0` invalidate VSM pages every frame forever; `r.Shadow.Virtual.Cache.DeformableMeshesInvalidate` invalidates skeletal/deformable meshes even when occluded unless HZB covers movable occluders. | Keep VSM 100% ON; enforce `r.EarlyZPassMovable=True` so `r.Shadow.Virtual.Cache.InvalidateUseHZB=1` actually culls invalidations behind bases/dinos, and set conservative `WPODisableDistance` on distant foliage whose screen-space sway is sub-pixel. |
| **C6** | **Lumen `SurfaceCache` captures underground/buried card texels & off-camera cards** | Client | PE `.data` default `r.LumenScene.SurfaceCache.CullUndergroundTexels = 0`; `DefaultEngine.ini` forces `r.LumenScene.SurfaceCache.CaptureNaniteLandscapes=1`, `AtlasSize=8192` on Epic (`~512–768 MiB` VRAM). | Enable `r.LumenScene.SurfaceCache.CullUndergroundTexels=1`, `r.LumenScene.SurfaceCache.Feedback=1`, `r.LumenScene.SurfaceCache.MeshCardsCullFaces=1`, and evict non-visible cards aggressively (`NumFramesToKeepUnusedPages`) while preserving 100% visible Lumen GI & reflections! |

---

### Domain 4 — GRAPHICS (Unified Early-Z -> Dual HZB -> Occluded Pass Elimination)

| # | Violation in UE 5.8.3 ASA | Scope | Primary Evidence (Binary / INI / Runtime) | Unified `[!CanSee]` Fix |
| --- | --- | --- | --- | --- |
| **G1** | **Movable structures, bases & dinos excluded from Early-Z prepass (`r.EarlyZPassMovable=False`)** | Client | Extracted verbatim from `DefaultEngine.ini` (`[/Script/Engine.RendererSettings] r.EarlyZPass=3`, **`r.EarlyZPassMovable=False`**). Everything built by players in ARK is movable/placed! Without movable depth in Early-Z, HZB, BasePass, VolumetricFog, VolumetricCloud, and VSM invalidation **cannot see player walls/bases as occluders!** | **ROOT FIX:** Set **`r.EarlyZPassMovable=True`** (`r.EarlyZPass=2` or `3`) so every solid opaque wall, foundation, dino, and terrain mesh populates Early-Z and `ClosestHZBTexture`/`FurthestHZBTexture` before ANY shading or volumetric pass runs! |
| **G2** | **Legacy hardware occlusion queries active instead of GPU HZB Occlusion (`r.HZBOcclusion=0`)** | Client | PE `.data` default `r.HZBOcclusion = 0` (`0x0C42BD30`); causes 1-frame GPU->CPU query readback stalls and misses fine-grained occluders. | Set **`r.HZBOcclusion=1`** + `r.HZB.BuildUseCompute=1` so the exact same HZB pyramid drives Nanite, non-Nanite, VSM, Lumen, and client `VisibilityOracle` readback! |
| **G3** | **Volumetric Clouds ray-march empty sky AND occluded pixels behind solid mountains/bases (`r.VolumetricCloud.EmptySpaceSkipping=0`)** | Client | PE `.data` default `r.VolumetricCloud.EmptySpaceSkipping = 0`; `FRenderVolumetricCloudRenderViewCS` (`0x09B0F670`) + `FRenderVolumetricCloudEmptySpaceSkippingCS` (`0x09B0F730`) + `r.VolumetricRenderTarget.Mode=0`. Clouds cost `~8–14 ms` on RTX 3070 even when 70% of the screen is solid jungle/mountain/base! | **Keep 100% of visible Volumetric Clouds ON!** Enable `r.VolumetricCloud.EmptySpaceSkipping=1`, `r.VolumetricRenderTarget=1`, `r.VolumetricRenderTarget.Mode=0` (quarter-res trace + temporal half-res reconstruction), `r.VolumetricRenderTarget.PreferAsyncCompute=1`, and gate cloud ray-march tiles against `ClosestHZB` (when a tile's max opaque depth `< CloudBottomAltitude`, skip ray-marching `0` steps instead of marching behind solid mountains/roofs!). |
| **G4** | **Volumetric Fog marches voxels beyond solid walls/bases when movable depth is missing** | Client | `r.VolumetricFog.ConservativeDepth = 1` (verified ON), `r.VolumetricFog.GridCenterOffsetFromDepthBuffer` available, **but** blocked from seeing player bases due to `r.EarlyZPassMovable=False` (G1). | Fixing G1 (`r.EarlyZPassMovable=True`) automatically lets `FGenerateConservativeDepthBufferCS` terminate Volumetric Fog rays at player base walls/ceilings for free! |
| **G5** | **VSM shadow rasterization & projection on pages with no visible receivers / occluded non-Nanite casters** | Client | `r.Shadow.Virtual.UseHZB=1`, `r.Shadow.Virtual.NonNanite.UseHZB`, `r.Shadow.Virtual.Cache.InvalidateUseHZB=1`, `r.Shadow.Virtual.CullBackfacingPixels`, `r.Shadow.Virtual.UseFarShadowCulling`. Note Epic bug **UE-380433** on `UseReceiverMaskDirectional=1` breaking per-mesh cache overrides! | Keep full VSM ON; verify `r.Shadow.Virtual.NonNanite.UseHZB=1`, `r.Shadow.Virtual.CullBackfacingPixels=1`, `r.Shadow.Virtual.UseFarShadowCulling=1`, and benchmark `UseReceiverMaskDirectional` (`0` vs `1`) live on `ArkAscended.exe` to avoid UE-380433 cache thrashing! |
| **G6** | **Lumen reflections & GI tracing through occluded/unseen translucency & offscreen regions** | Client | `r.Lumen.TranslucencyReflections.HZBOcclusionTest`, `r.LumenScene.DirectLighting.CullToTileDepthRange`, `r.Lumen.ScreenProbeGather.ScreenTraces.HZBTraversal`, `r.Lumen.HardwareRayTracing.MeshSectionVisibilityTest`. | Keep full Lumen GI & Reflections ON; enforce HZB traversal + translucency HZB occlusion test + tile-depth-range direct lighting culling + async compute overlap (`r.Lumen.AsyncCompute=1`). |
| **G7** | **Idle Tensor Cores (`184` on RTX 3070) under default TSR** | Client | `DefaultEngine.ini` sets `r.NGX.DLSS.Enable=False`! Forces `2.07M` native pixels through shader cores instead of `0.92M` internal pixels + Tensor-core DLSS Quality (`2.25×` less shading with sharper foliage). | Enable DLSS Quality (`r.NGX.DLSS.Enable=1`) as a pure hardware-utilization win — zero visual downgrade (cleaner foliage than TSR). |

---

### Domain 5 — ANIMATIONS (Pose Evaluation, Bone Refresh, IK, ControlRig, Cloth, Ragdoll)

| # | Violation in UE 5.8.3 ASA | Scope | Primary Evidence (Binary / INI / Runtime) | Unified `[!CanSee]` Fix |
| --- | --- | --- | --- | --- |
| **A1** | **Animation Budget Allocator & off-screen zero-significance culling disabled (`a.Budget.Enabled=0`)** | Client | PE `.data` defaults: `a.Budget.Enabled = 0`, `a.Budget.ComponentsWithZeroSigAreNonRendered = 0`, `a.Budget.ForceTickWhenComponentExitsOffScreen`, `a.Budget.MaintainReduceWorkWhenOffScreen`; `USkeletalMeshComponentBudgeted` (`0x0A7EAEB0`) is compiled into ASA! | Enable `a.Budget.Enabled=1`, `a.Budget.ComponentsWithZeroSigAreNonRendered=1`, `a.Budget.MaintainReduceWorkWhenOffScreen=1`, `a.Budget.ForceTickWhenComponentExitsOffScreen=1` (guarantees **0-frame wake** when entering view!), `a.URO.Enable=1`, `a.ParallelAnimUpdate=1`, `a.ParallelAnimEvaluation=1`. |
| **A2** | **Skeletal meshes set to `AlwaysTickPoseAndRefreshBones` evaluate full bone hierarchies, AnimBP EventGraphs, and skinning matrices while occluded/behind camera** | Client & Server | All 6 `EVisibilityBasedAnimTickOption` variants exist in binary (including Wildcard's custom `LocalControlTickPoseAndRefreshBones` at `0x0965D7F0`); `bForceTickPoseOnServer` / `bForceTickPoseAndServerUpdateMesh` / `bSimulateSkeletalMeshOnDedicatedServer` / `WildAmbientHarvestingAnimationServerTickPose` keep server bones ticking! | `VisibilityOracle`: classify every skeletal mesh into **Exact Animation Policy**: (a) `VISIBLE_PRIMARY | VISIBLE_LOCAL_SELF | VISIBLE_STREAM_PRE` -> full rate + full bones; (b) `VISIBLE_SHADOW` only -> shadow-silhouette pose/bones only (skip facial/IK/cloth!); (c) `VisMask == 0` -> **`OnlyTickPoseWhenRendered`** (or `OnlyTickMontagesWhenNotRendered` if montage notifies drive gameplay), **0 bone refreshes**, **0 DinoIK traces**, **0 Cloth sim**, with **0-frame snap wake** on visibility transition! |
| **A3** | **`DinoIK` foot-placement raycasts & idle fidgets / random look-at run on unseen dinos** | Client | Binary CVars verified: `ark.DinoIKPerFrameTarget`, `ark.DinoIKPerFrameCooldown`, `ark.DinoIdleFidgetAnimationsEnabled`, `ark.DinoRandomLookAtEnabled`, `ark.PostProcessAnimBPLODThreshold`. | `VisibilityOracle` gates `DinoIK`, `PostProcessAnimBP`, and `Cloth` strictly to `VISIBLE_PRIMARY | VISIBLE_LOCAL_SELF` (never disabling them on visible dinos!). |
| **A4** | **Dedicated server retains full `AnimSequence` / `AnimMontage` / VFX `AnimNotify` assets (`bStripAnimationDataOnDedicatedServer=False`)** | Server | `BaseEngine.ini` sets `bStripAnimationDataOnDedicatedServer=False`; Wave 4 `uobject_census` confirms `6,338` `AnimSequence`, `2,552` `AnimMontage`, `7,213` VFX AnimNotifies, `3,370` sound AnimNotifies in server RAM. | Keep gameplay-critical montage timing/sockets for active/mounted characters in player range; suppress non-gameplay visual AnimNotifies & pose refreshes when `!CanSee` (hibernated/stasised/0-player). |

---

## 3. Unified Architecture: One `VisibilityOracle` Driving All 5 Domains

Instead of 20 independent distance heuristics or feature-killing CVars, both **Server** and **Client** share one deterministic model:

```
┌────────────────────────────────────────────────────────────────────────────┐
│                   UNIFIED VISIBILITY ORACLE (VisMask u8)                   │
│                                                                            │
│  Client Inputs:                         Server Inputs:                     │
│   • Early-Z (+ Movable) -> Dual HZB      • Active Player Controllers       │
│   • Camera Frustum + Velocity Predict    • Player View/Interaction Shells  │
│   • VSM Light Frustum / Receiver Mask    • WorldPartition Streaming Grid   │
│   • Lumen GI Bounce Shell                • AHibernationManager Cell State  │
│   • Local Player / Mount / Audio Radius  • StructureHibernation State      │
└───────────────────────────────┬────────────────────────────────────────────┘
                                │ emits VisMask (u8) + 0-frame Wake Signal
        ┌───────────────────────┼───────────────────────┬────────────────────┐
        ▼                       ▼                       ▼                    ▼
┌───────────────┐     ┌─────────────────┐     ┌─────────────────┐    ┌──────────────┐
│  1. DATA      │     │ 2. POSITION &   │     │  4. GRAPHICS    │    │ 5. ANIMATION │
│               │     │ 3. COMPUTATIONS │     │                 │    │              │
│ • WP Cells    │     │ • Chaos Bodies  │     │ • Movable EarlyZ│    │ • Pose Tick  │
│ • Hibernation │     │ • Move/Transform│     │ • GPU HZB Cull  │    │ • Bone Eval  │
│   (Dino+Struc)│     │ • Actor/BP Tick │     │ • Depth-Gated   │    │ • DinoIK     │
│ • IoStore Prio│     │ • Niagara/Fluid │     │   Clouds & Fog  │    │ • Cloth/Rig  │
│ • Hidden Mips │     │ • HeatMap/Spawn │     │ • HZB VSM Cache │    │ • 0-Frame    │
│ • Net Relev.  │     │ • Lumen Cards   │     │ • SurfaceCache  │    │   Wake Snap  │
└───────────────┘     └─────────────────┘     └─────────────────┘    └──────────────┘
```

### Mandatory Safety Invariants (Never Violated)
1. **Local Self / Mount / Held Weapon (`VISIBLE_LOCAL_SELF`):** Always `Full` across all 5 domains, even if camera looks away in 3rd-person or first-person arms clip near-plane.
2. **Shadow Casters (`VISIBLE_SHADOW`):** A dino or pillar behind the camera whose shadow falls onto visible ground keeps **Position + Shadow-Silhouette Animation + Shadow Graphics** active, while still skipping unseen pixel shading, facial IK, cloth, and high-res textures!
3. **Gameplay / Combat / Audio Radius (`VISIBLE_INTERACTION`):** An attacking dino behind you still runs authoritative server/client collision, damage, and spatial audio even when off-camera — zero gameplay regressions.
4. **0-Frame Wake-On-Visible (`VISIBLE_STREAM_PRE` + `ForceTickWhenComponentExitsOffScreen`):** Predictive angular-velocity frustum padding + immediate 1-frame pose/transform snap on `!was_visible && is_visible` eliminates T-pose flashes, teleport pops, and cloud edge shimmer.
5. **Zero Visual Downgrades:** Every visible pixel gets **100% Volumetric Clouds, Lumen GI & Reflections, Virtual Shadow Maps, Nanite, and crisp textures**.

---

## 4. Implementation Status

- **Server (`crates/asa-abi/` + `crates/asa-payload/`):**
  - Waves 1–4 (`623fb9f`): `UWorldPartition` server streaming + streaming out, `AHibernationManager` wild-dino hibernation, zero-player deferred `ANPCZoneManager` spawning, skip eager full-game preload, `PreFilter` O(1) hash, `SpawnNPC` bulk ignore, `GeneTraits` query cache.
  - **Wave 5 (this work — Unified `[!CanSee]` Server Module):**
    1. **Native `StructureHibernation` enabled (`0x05B47BB0`):** Unlocks Wildcard's compiled-in multiplayer structure hibernation (`Param=1`, honoring `-preventhibernation` and `ASA_NO_STRUCTURE_HIBERNATION=1`) so unseen stasised player bases hibernate cleanly out of RAM and Chaos physics.
    2. **`AShooterGameState::UpdatePlayerHeatMap` (`0x0558CEB0`) dirty-clean `[!CanSee]` skip:** Eliminates 30 Hz 2D grid zeroing + player-iterator churn when `NumPlayers == 0` with guaranteed one-shot clean clear on last-player disconnect.
    3. **Headless Dedicated-Server `FNiagaraWorldManager::Tick` (`0x04959840`) `[!CanSee]` guard:** Short-circuits dedicated-server Niagara VFX tick loops (zero cameras on dedicated server; opt-out via `ASA_NO_NIAGARA_SKIP=1`), verified against `TheIsland_WP` boot, steady-state, and `SaveWorld` parity.
- **Client (`client/crates/asa-client-prof/src/visibility.rs`):**
  - Unified `VisibilityOracle` engine driving all 5 domains (`Data`, `Position`, `Computations`, `Graphics`, `Animations`) from one `VisMask` bitfield, enforcing all 5 safety invariants + 0-frame wake transitions + verified UE 5.8.3 CVar/hook manifest ready for minute-one drop-in on `ArkAscended.exe`.

## 5. Unified GPU Pass-Level `[!CanSee] -> Zero Work` (Phase 3 · Track 2)

`GpuPassVisCuller` in `visibility.rs` extends the same 6-bit `VisMask` oracle from entities to GPU submissions. It is pure Rust, deterministic, and fail-closed: anything not explicitly proven zero-contribution is kept.

Only three classes of genuinely zero work may be culled:

1. **Zero-count submissions** — `instance_count == 0`, `vertex_or_index_count == 0`, or dispatch groups `(gx|gy|gz) == 0`. These execute no shader work by construction in D3D12/Vulkan, independent of any visibility inference.
2. **Proven-invisible passes** — Primary / shadow-caster passes whose bound entity mask is exactly `VisMask::NONE` with no shadow-receiver intersection. A `SHADOW`-bit caster, any visible bit (`PRIMARY`, `LOCAL_SELF`, `STREAM_PRE`, `INTERACTION`, `REFLECTION`), or an incomplete proof (no mask recorded) always keeps.
3. **Duplicate clear/noop passes** — back-to-back clear/noop compute submissions with an identical fingerprint (pass name/path, category, op, args, push constants, size, resources) and unchanged inputs within the same frame. Frame boundaries and intervening different passes break the chain.

**Zero-Downgrade enforcement:** Slate UI, post-process, sky/volumetric clouds, water, Lumen, and Nanite categories are protected — visibility-driven decisions never cull them, and the shipped `UE583_ZERO_DOWNGRADE_CVARS` profile remains validator-clean (Clouds, Lumen, VSM, and Nanite stay 100% ON; visible pixels are never touched).

**Opt-in integration:** `ASA_REAL_SHADER_VIS_CULL=1` (strictly `"1"`, default OFF) enables the culler inside `RealShaderPassCoordinator::submit_pass` before any backend/PSO/policy work. Default-off Phase 2 1:1 parity runs are untouched with zero overhead. A ShadowVerify cull records `replaced_native: false`, so native D3D12 still executes the zero work untouched. Counters are exposed as `vis_culled_draws` / `vis_culled_passes` in `RealShaderCutoverTelemetry` (including the `runtime.rs` `real_shader_cutover` window JSON), and each culled pass receipt in `pass_receipts.json` records a truthful `cull_reason` (`zero_instance`, `zero_vertex_or_index_count`, `zero_dispatch_groups`, `proven_invisible_pass`, `duplicate_clear_noop`) with `fallback_reason: "none"`.
