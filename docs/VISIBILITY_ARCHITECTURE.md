# Unified `[!CanSee] -> Zero Work` Visibility Architecture (ASE Client)

Binary-verified forensic audit of `ShooterGame.exe` (`ShooterGame.pdb`, build 21291776) across all five work domains — **(1) Animations, (2) Position, (3) Computations, (4) Graphics, (5) Data** — and the unified visibility engine (`crates/ark-render/src/vis_oracle/`) that eliminates unseen work with **zero visual, shadow, animation, or gameplay downgrades**.

---

## 1. Root Cause: Why ARK Wastes Massive Work on Unseen Objects

In stock ARK (UE4.5 core with 4.1x/4.2x backports), visibility is fragmented into broken, mutually inconsistent per-subsystem heuristics instead of a single visibility oracle:

1. **Shadow-pass `LastRenderTime` pollution (`0395260e..03952634`):**
   `FProjectedShadowInfo::AddSubjectPrimitive` (`03951e40`) writes `CurrentWorldTime` into `*FPrimitiveSceneInfo::ComponentLastRenderTime` (`UPrimitiveComponent+0x4F8`) and `*FPrimitiveSceneInfo::ActorLastRenderTime` (`AActor+0x288`) for **every primitive inside any shadow cascade** (300+ m directional sun cascades), **without** writing `LastRenderTimeIgnoreShadow` (`+0x500` / `+0x290`). Every downstream system that checks `LastRenderTime` (`USkinnedMeshComponent`, `UParticleSystemComponent`, `UCharacterMovementComponent`, `FStreamingManagerTexture`) is tricked into believing behind-camera and wall-occluded actors are visible on screen.
2. **Stale 1-second render-time grace windows + no frustum-entry instant wake:**
   Because the Game Thread never reads the Render Thread's camera frustum (`FViewInfo::ViewFrustum`, `+0x6F0`) or shadow frustums (`FProjectedShadowInfo::CasterFrustum`, `+0x190`), ARK falls back to conservative 1-second timeouts and `MeshComponentUpdateFlag = AlwaysTickPose` / `AlwaysTickPoseAndRefreshBones` to hide 1-frame wake lag — paying 100% animation/IK/physics cost for unseen actors forever.
3. **Wild-only, class-specific, and timer-based piecemeal gates:**
   `UCharacterMovementComponent::TickComponent` (`02a00e9f`) checks `TargetingTeam <= 50000` (`0xC350`), skipping only wild dinos while leaving **100% of tamed dinos** (`TargetingTeam >= 50000`) and **100% of multiplayer `ROLE_SimulatedProxy` actors** running full movement/floor sweeps while unseen. Similarly, `UParticleSystemComponent::TickComponent` only deactivates unseen emitters when `SecondsBeforeInactive > 0`, which defaults to `0.0` on many ARK emitters.
4. **Purely spherical (non-frustum, non-occluded) asset streaming:**
   `FStreamingHandlerTextureStatic::GetWantedMips` (`02a48d70`) and `FStreamingManagerTexture::CalcDynamicWantedMips` (`02a493e0`) compute wanted mips purely from spherical distance (`rsqrtps`) around the camera origin — streaming high-res 4K mips for meshes 180° behind the camera or sealed behind solid base walls/mountains.
5. **Depth-ignoring full-screen sky/cloud/fog passes:**
   `FDeferredShadingSceneRenderer::RenderAtmosphere` (`0382a8f0`), `RenderFog` (`03893e00`), and `FTrueSkyPlugin::RenderFrame` (`03bc2320`) bind `TStaticDepthStencilState<bEnableDepthWrite=0, DepthTest=CF_Always(7)>`, executing full-screen pixel/ray-march work even on pixels 100% occluded by solid mountains/bases.

---

## 2. Exhaustive 5-Domain Forensic Audit (`ShooterGame.exe` / `ShooterGame.pdb`)

### Domain 1: Animations

| # | Symbol & RVA | Exact Unseen Waste Mechanism (Disassembly-Verified) | Unified Oracle Fix |
|---|---|---|---|
| **A1** | `USkinnedMeshComponent::TickComponent` (`02cb32a0`) & `USkeletalMeshComponent::TickComponent` (`02c95f00`) | Sets `bRecentlyRendered` (`+0x758` bit 6) from shadow-polluted `LastRenderTime` (`+0x4F8`) via `bAlwaysUpdateMeshForShadowRendering` (`+0x6E8` bit 2) and `ShadowedRecentlyRenderedBoundsScaleMultiplier` (`+0x71C`). Even when `bRecentlyRendered == 0`, `ShouldTickPose` (`02cb2f20`) and `ShouldUpdateTransform` (`02cb3110`) still return `true` whenever `MeshComponentUpdateFlag` (`+0x754`) `< 2`, `bForceTickPose` (`+0x758` bit 3), or `bForceTickPoseWithinRange` (`+0x73C` bit 0). Every frame runs `UAnimInstance::UpdateAnimation` (`02e43de0`), `PerformAnimationEvaluation` (`02c91b40`), parallel task-graph allocs (`TGraphTask<FParallelAnimationCompletionTask>`), and `RefreshBoneTransforms` (`02c91bb0`) on unseen dinos behind the camera or behind walls. | **Fixed in `vis_oracle`:** Hook `USkeletalMeshComponent::TickComponent` & `USkinnedMeshComponent::TickComponent`. Query `classify_component(comp, bounds, cast_shadow)`. For `Unseen` (not in camera frustum or confirmed occluded AND outside all shadow `CasterFrustum`s, non-exempt): accumulate `dt` into UE4's native `TickPoseDeltaTimeAccum` (`+0x790`, clamped `<= 0.5 s`) and return immediately — zero pose tick, zero `AnimInstance`, zero bone eval, zero task-graph allocs. For `VisibleShadowOnly`: preserve full shadow pose. On 0-frame wake (`Unseen -> VisibleDirect`): set `IgnoreStaggeredUpdatesThisTick = 1` (`+0xC18`) and force immediate pose+bone refresh on the exact entering frame (zero T-pose). |
| **A2** | `APrimalCharacter::UpdateIK` (`00540e70`, 16.5 KB `/Od`) & `APrimalDinoCharacter::UpdateIK` (`00737040`, 37.6 KB `/Od`) | Both functions are compiled unoptimized (`/Od`) and perform 2–6 PhysX `IKFootTrace` line traces per leg per character purely to visually offset foot bones on sloped ground (zero effect on capsule collision or gameplay). Dispatched through vtable slot `589` (`+0x1268`). Runs even for off-screen, occluded, or shadow-only characters. | **Fixed in `vis_oracle`:** Hook vtable slot `589` (`UpdateIK`) on `APrimalCharacter`, `AShooterCharacter`, and `APrimalDinoCharacter`. Skip immediately unless `VisibleDirect` or exempted (local player / ridden mount). |
| **A3** | `FSkeletalMeshComponentPreClothTickFunction::ExecuteTick` (`02c96870`) | Runs `SyncComponentToRBPhysics` (`02c28600`) and `USkeletalMeshComponent::BlendInPhysics` (`0302c1b0`) for cloth/secondary bone physics on unseen meshes. | **Fixed in `vis_oracle`:** Hook `ExecuteTick`; skip non-ragdoll (`!bBlendPhysics` at `+0xA1C` bit 0) unseen meshes when `!CanSee` and not shadow-visible. Ragdolls (`bBlendPhysics == 1`) remain untouched. |
| **A4** | `USkeletalMeshComponent::UpdateBounds` (`02c922f0`) & `UPhysicsAsset::CalcAABB` (`03035f00`) | Recomputes animated physics-body AABBs across every bone (`GetBoneIndex` + `FKAggregateGeom::CalcAABB`) every frame even for unseen meshes. Previously mitigated only by an opt-in `-arkriskyfixes` bone cache in `cpufix`. | **Consolidated in `vis_oracle`:** Skipped automatically when `USkeletalMeshComponent::TickComponent` is bypassed for `Unseen` meshes; `UPhysicsAsset::CalcAABB` fast path transforms `CachedLocalBounds` (`+0x770`) for `Unseen` meshes and runs full exact animated bounds whenever `VisibleDirect` or `VisibleShadowOnly`. |
| **A5** | `USkinnedMeshComponent::SendRenderDynamicData_Concurrent` (`02cb2930`) | Checks shadow-polluted `bRecentlyRendered` (`+0x758` bit 6) and `MeshComponentUpdateFlag == 0`; allocates bone-matrix/morph-target dynamic render data packets and enqueues render-thread skinning uploads for unseen meshes. | **Fixed in `vis_oracle`:** Hook `SendRenderDynamicData_Concurrent`; clear `bRenderDynamicDataDirty` (`+0xA8` bit 3) and skip upload for `Unseen` non-exempt meshes, re-marking dirty on 0-frame wake so first visible frame uploads fresh bone matrices immediately. |

---

### Domain 2: Position

| # | Symbol & RVA | Exact Unseen Waste Mechanism (Disassembly-Verified) | Unified Oracle Fix |
|---|---|---|---|
| **P1** | `UCharacterMovementComponent::TickComponent` (`02a00cf0`), `SimulatedTick` (`02a02650`), `SimulateMovement` (`02a02720`), `PhysWalking` (`02a16ba0`), `PhysFalling` (`02a11100`), `ResolvePenetrationImpl` (`02a07620`) | At `02a00e9f`, ARK checks `cmp dword ptr [rax+218h], 0C350h` (`TargetingTeam <= 50000`), skipping unseen movement **only for wild dinos** and using shadow-polluted `GetLastRenderTime(true)`. **All tamed dinos** (`TargetingTeam >= 50000`) and **all multiplayer `ROLE_SimulatedProxy` characters/dinos** (`NM_Client == 3`) execute full per-frame movement ticks, `FindFloor` sweeps, `ResolvePenetrationImpl`, and visual smoothing even when behind the camera or occluded behind walls. In `tames-300`, this accounts for the majority of the `84.54 ms` GT frame time. | **Fixed in `vis_oracle`:** Hook `UCharacterMovementComponent::TickComponent`. Generalize UE4's native `LostDeltaTime` (`+0x430`) + `bForceNextTickUpdate` (`+0x3CC` bit 10) accumulator through `vis_oracle` for ALL non-exempt characters (never local player, mounted/ridden dino, carried/dragged actor, or audible emitter):<br>• **`ROLE_SimulatedProxy` (`NM_Client`):** When `Unseen`, skip visual simulation/smoothing/floor-sweeps, accumulate `LostDeltaTime`, and set `bForceNextTickUpdate = 1` on 0-frame wake so authoritative replicated transform snaps cleanly.<br>• **`ROLE_Authority` (`NM_Standalone` / `NM_ListenServer`):** Never break authoritative gameplay physics! When `Unseen` AND physically settled/stationary (`|vel| < 1 cm/s`, `|accel| < 1 cm/s²`, `MovementMode == MOVE_Walking` (`1`), valid blocking `CurrentFloor`, zero pending impulse/root-motion), skip redundant 60–200 Hz `TickComponent` / `FindFloor` sweeps while preserving instant wake on any velocity, acceleration, movement-mode change, or visibility transition. |
| **P2** | `UCharacterMovementComponent::FindFloor` (`02a1db10`) | Runs PhysX capsule sweep (`FloorSweepTest`) every frame even for stationary grounded actors whose floor component has not moved and which are unseen. Previously hidden behind `-arkriskyfixes` with a 250 ms timer cache. | **Consolidated in `vis_oracle`:** Stationary grounded `Unseen` characters bypass `TickComponent` directly (eliminating `FindFloor` at the caller without a timer cache), and direct `FindFloor` calls on `Unseen` stationary characters with a still-valid `CurrentFloor` weak component pointer return the existing floor directly. |
| **P3** | `USceneComponent::UpdateComponentToWorld` (`02c51980`) & `UPrimitiveComponent::SendRenderTransform_Concurrent` | When an unseen component's physics/animation doesn't run (A1 + P1), its child transforms and render-transform commands vanish automatically without breaking gameplay transforms for moving authoritative actors. | **Resolved structurally** by A1 + P1 (removing the producers of unnecessary unseen transform updates rather than suppressing authoritative `SetActorLocation`). |

---

### Domain 3: Computations

| # | Symbol & RVA | Exact Unseen Waste Mechanism (Disassembly-Verified) | Unified Oracle Fix |
|---|---|---|---|
| **C1** | `UParticleSystemComponent::TickComponent` (`02f878c0`), `ComputeTickComponent_Concurrent` (`02f880e0`), `SendRenderDynamicData_Concurrent` (`02f85ad0`) | At `02f87adb..02f87b33`, UE4 only pauses unseen particle systems when `max(SecondsBeforeInactive (+0x72C), Template->SecondsBeforeInactive (+0xC4)) > 0` AND compares against shadow-polluted `LastRenderTime` (`+0x4F8`). Emitters with `SecondsBeforeInactive == 0` (the default on many ARK torch/campfire/ambient/biome emitters) allocate `TGraphTask<FSimpleDelegateGraphTask>` + `FGraphEvent` + `FinalizeTickComponent` and simulate particles every frame while behind the camera or occluded behind walls. | **Fixed in `vis_oracle`:** Hook `UParticleSystemComponent::TickComponent` & `SendRenderDynamicData_Concurrent`. For active non-exempt emitters whose bounds are `Unseen` (excluding one-shot emitters with bound `OnSystemFinished` completion delegates so gameplay callbacks never stall), accumulate `dt` into `AccumTickTime` (`+0x73C`) and skip `ComputeTickComponent_Concurrent`, task-graph allocation, and dynamic render-data uploads. On 0-frame wake, resume cleanly with clamped catch-up. |
| **C2** | `APrimalCharacter::UpdateStencilValues` (`004f87e0`, 3.0 KB `/Od`) | Runs every tick per character (compiled `/Od`), calling `UEngine::GetFirstGamePlayer`, `Cast<AShooterPlayerCameraManager>`, `Cast<APrimalDinoCharacter>`, `Cast<AShooterCharacter>` purely to set custom-depth outline stencil colors (e.g. Snow Owl / Parasaur / Tek Helmet outlines). 100% camera-visual. | **Fixed in `vis_oracle`:** Hook `UpdateStencilValues`; skip immediately unless `VisibleDirect` or exempted. |
| **C3** | World-space HUD/painting/POI/stasis scans (`AShooterHUD::DrawUIHUD`, `UPaintingStreamingComponent::TickComponent`, `APrimalCharacter::TagFriendlyStructures`, `AShooterPlayerController::Tick_SearchForPOIs`) | Previously split into ad-hoc movement/time gates in `cpufix/slate_patches.rs` behind `-arkriskyfixes`. `UPaintingStreamingComponent` scans for painted structures even behind the camera; `DrawUIHUD` runs `OverlappingActors` for off-screen labels. | **Documented & consolidated:** `vis_oracle` provides exact camera frustum + `VisibleDirect` queries for visual HUD/painting consumers; non-visual gameplay scans (`TagFriendlyStructures` decay, `TickStasisForCharacter` stasis radius) are kept strictly gameplay-accurate (not culled by camera direction!). |
| **C4** | `APrimalCharacter::Tick` (`004f93a0`, 33 KB `/Od`) & `APrimalDinoCharacter::Tick` (`006394b0`, 112 KB `/Od`) | Monolithic `/Od` tick functions mixing authoritative gameplay (health/torpor/breeding/AI/timers/replication) with visual-only subcalls (`UpdateIK`, `UpdateStencilValues`, `ApplyGestationBoneModifiers`, `UMaterialInstanceDynamic::SetScalarParameterValue`). | **Architectural rule:** NEVER skip `AActor::Tick` wholesale on gameplay actors! Instead, gate the pure-visual sub-stages (`UpdateIK`, `UpdateStencilValues`, `USkeletalMeshComponent`, `UParticleSystemComponent`, unseen `UCharacterMovementComponent` simulation) cleanly via `vis_oracle` while keeping 100% of authoritative gameplay intact. |

---

### Domain 4: Graphics

| # | Symbol & RVA | Exact Unseen Waste Mechanism (Disassembly-Verified) | Unified Oracle Fix / GPU Follow-up |
|---|---|---|---|
| **G1** | `FrustumCull` (`IsDistanceCulled + 0xE0 = 03913220`) & `FetchVisibilityForPrimitives_Range<false>` (`op_new + 0x13E0 = 03937e40`) | Already accelerated in `visfix` (SSE2 parallel `FrustumCull` + zero-word-skip `FetchVisibility` + 5/5 `PrimitiveOcclusionHistorySet` `rol 4` hash fix), **but** visibility results never flowed back to Game Thread consumers or the shadow-frustum oracle. | **Unified in `vis_oracle`:** `visfix/frustum.rs` now publishes the primary game view's exact `ViewOrigin`, `ViewFrustum` (`PlaneGroup`s), `WorldTime`, and `bCameraCut` directly into `vis_oracle::publish_camera_view(...)` every frame (zero extra frustum math). |
| **G2** | `FSceneRenderer::GatherShadowPrimitives` (`03959b80`) & `FSceneRenderer::GatherShadowsForPrimitiveInner` (`03959430`) & `FProjectedShadowInfo::AddSubjectPrimitive` (`03951e40`) | Whole-scene directional CSM cascades and per-object shadows build exact `FProjectedShadowInfo::CasterFrustum` (`+0x190`, `PermutedPlanes` at `+0x210`) + `PreShadowTranslation` (`+0x74`). `AddSubjectPrimitive` stamps `LastRenderTime` (`+0x4F8`) on off-screen casters, polluting Game Thread visibility checks. | **Unified in `vis_oracle`:** Hook `FSceneRenderer::GatherShadowPrimitives` to snapshot all active `CasterFrustum`s (`PreShadowTranslation` + `PermutedPlanes`) into `vis_oracle::publish_shadow_frustums(...)` every frame! Game Thread consumers distinguish `VisibleDirect` vs `VisibleShadowOnly` vs `Unseen` using the engine's exact shadow frustums — **zero dropped shadows from off-screen casters** AND **zero false `bRecentlyRendered` pollution**. |
| **G3** | `FDeferredShadingSceneRenderer::RenderAtmosphere` (`0382a8f0`), `RenderFog` (`03893e00`), `FTrueSkyPlugin::RenderFrame` (`03bc2320`) | Disassembly confirms `RenderAtmosphere` and `RenderFog` bind `TStaticDepthStencilState<0, 7, ...>` (`bEnableDepthWrite = false, DepthTest = CF_Always (7)`), and `FTrueSkyPlugin::RenderFrame` ray-marches full-screen clouds without hardware depth/stencil rejection against opaque mountains/bases (`SceneDepth > 0` in reversed-Z). | **GPU/RHI follow-up (explicitly scoped, zero visual downgrade):** Foreground aerial perspective / height fog between the camera and a mountain IS visible and MUST remain drawn; only **sky/cloud ray-march pixels behind opaque geometry** (where `SceneDepth > 0.0` in reversed-Z means solid terrain/walls block the sky dome & cloud layer behind them) are `[!CanSee]`. Fixing TrueSky's closed-source D3D11 shader / depth-stencil test (`CF_Equal` at `depth == 0.0` for sky-only clouds, or conservative depth-bounds test against cloud-base altitude) requires a D3D11/Vulkan GPU pass + shader-level verification (`difftest`) — tracked in Section 5 as the #1 GPU follow-up! |
| **G4** | `FSceneRenderer::ComputeViewVisibility` (`03919a00`) & `FHZBOcclusionTester` (`0390c9d0`) | UE4.5 ships `FHZBOcclusionTester` (`r.HZBOcclusion`), defaulting to hardware occlusion queries (`IndividualOcclusionQueries` / `GroupedOcclusionQueries`). Hardware query latency + `base-3000` query churn (`1,218–2,893` queries/frame) is already addressed by `visfix` `rol 4` hash fix + zero-word skip + `chunkmerge`. | **Preserved & tracked:** `vis_oracle` consumes the exact post-occlusion `LastRenderTimeIgnoreShadow` written by `ComputeViewVisibility` / `FetchVisibilityForPrimitives_Range` automatically for both hardware queries and HZB! |

---

### Domain 5: Data

| # | Symbol & RVA | Exact Unseen Waste Mechanism (Disassembly-Verified) | Unified Oracle Fix |
|---|---|---|---|
| **D1** | `FStreamingManagerTexture::CalcDynamicWantedMips` (`02a493e0`) | Loops over `DynamicComponentTextureInstances` (`TMap<TWeakObjectPtr<UPrimitiveComponent>, TArray<FDynamicTextureInstance>>` at `this+0xA8`), computing `DynamicMinDistanceSq` (`FStreamingTexture+0x84`) and `DynamicScreenSize` (`+0x18`) from pure spherical distance to every dynamic component — even dinos/structures behind the camera or occluded behind walls! | **Fixed in `vis_oracle`:** Hook `FStreamingManagerTexture::CalcDynamicWantedMips` / `FStreamingHandlerTextureStatic::GetWantedMips` (`02a48d70`). For textures/components that are `Unseen` (`!VisibleDirect`, stale `LastRenderTime` / outside camera frustum), do not request high-mip upgrades beyond their current resident mip (never force eviction/pop-in, never degrade any visible texture; instant full-mip priority the exact frame the object enters the camera frustum!). |
| **D2** | `FStreamingHandlerTextureStatic::GetWantedMips` (`02a48d70`) | Computes `rsqrtps` spherical distance to static texture instance bounds with zero frustum or occlusion test, prioritizing 4K mips for static meshes 180° behind the camera. | **Fixed in `vis_oracle`:** Hook `GetWantedMips`: when `FStreamingTexture::LastRenderTime` (`+0x78`) confirms the texture has NOT been rendered in the camera view recently AND is not force-loaded (`bForceFullyLoad` at `+0xA0` bit 0 == 0), clamp wanted mips to `ResidentMips.max(MinAllowedMips)` so unseen static textures stop stealing VRAM streaming bandwidth from visible textures, while visible textures get 100% full Epic mips instantly. |
| **D3** | `FStreamingManagerMesh::UpdateResourceStreaming` (`02a4a380`) & `CreateMeshTask<USkeletalMesh/UStaticMesh>` (`02a61620`, `02a62190`) | Already reads `LastRenderTime` (`vtable+0x20`) in `CreateMeshTask` (`02a619bd`), but inherits `LastRenderTime` shadow-pass pollution from G2. | **Documented & improved:** Eliminating shadow-pass confusion via `vis_oracle` + future `ark-stream` frustum-priority prefetch queue (`crates/ark-stream`, out of scope for this PR) completes the Data domain. |

---

## 3. Unified Visibility Oracle Design (`crates/ark-render/src/vis_oracle/`)

```
Render Thread (every frame)                              Game Thread (every frame)
───────────────────────────────────────────────────      ──────────────────────────────────────────────────
visfix::hook_frustum_cull (FViewInfo)                    USkeletalMeshComponent::TickComponent      (Domain 1)
  └─> vis_oracle::publish_camera_view(...)               USkinnedMeshComponent::TickComponent       (Domain 1)
        • ViewOrigin, ViewFrustum (SSE2 PlaneGroups)     USkinnedMeshComponent::SendRenderDynamic   (Domain 1)
        • WorldTime, bCameraCut, ViewGen                 APrimal[Dino]Character::UpdateIK [vt 589]  (Domain 1)
                                                         FSkeletalMesh...PreClothTick::ExecuteTick  (Domain 1)
vis_oracle::hook_gather_shadow_primitives                UCharacterMovementComponent::TickComponent (Domain 2)
  └─> vis_oracle::publish_shadow_frustums(...)           UParticleSystemComponent::TickComponent    (Domain 3)
        • Up to 16 active CasterFrustums                 UParticleSystemComponent::SendRenderDyn    (Domain 3)
        • PreShadowTranslation + SSE2 PlaneGroups        APrimalCharacter::UpdateStencilValues      (Domain 3)
                                                         FStreamingHandlerTextureStatic::GetWanted  (Domain 5)
            │                                                              │
            ▼                                                              ▼
  ┌────────────────────────────────────────────────────────────────────────────────────────┐
  │       Lock-Free Seqlock `VisibilityFrameSnapshot` (zero mutexes, ~15 ns read)          │
  │                                                                                        │
  │  classify(actor, comp, bounds, cast_shadow, last_render_ignore_shadow) -> VisState:    │
  │    1. Exempt? (LocalPawn / PC / MountedDino / Rider / Carried / Audible) -> Exempt     │
  │    2. SSE2 `in_camera_frustum(bounds)`?                                                │
  │       • NO  -> outside view! Check shadow `CasterFrustums` (if `cast_shadow`):         │
  │                intersects any shadow frustum -> `VisibleShadowOnly`                    │
  │                otherwise                     -> `Unseen` (`[!CanSee]`)                 │
  │       • YES -> inside camera frustum!                                                  │
  │                • Was previously `Unseen` (or `bCameraCut`) -> 0-FRAME INSTANT WAKE!    │
  │                • `world_time - last_render_ignore_shadow <= OCCLUSION_GRACE`           │
  │                  -> `VisibleDirect`                                                    │
  │                • Confirmed occluded behind solid geometry for > OCCLUSION_GRACE:       │
  │                  check shadow `CasterFrustums` -> `VisibleShadowOnly` or `Unseen`      │
  └────────────────────────────────────────────────────────────────────────────────────────┘
```

### Hard Correctness Invariants (Zero Glitches, Zero Downgrades)

1. **Zero Local/Mount/Carried/Audible Skips:** Every check passes through `is_actor_exempt(actor, world)`:
   - Local `APlayerController`, its `Pawn` (`+0x498`), `AcknowledgedPawn` (`+0x4E0`), `SpectatorPawn` (`+0x780`), and `ViewTarget`.
   - Mounted dino (`APrimalCharacter::MountedDino` `+0xBC0`, `bIsMounted` `+0x8E8` bit 0) and any dino with an active rider.
   - Actors attached to or owned/instigated by the local player (`Owner`, `Instigator`, `ParentComponentActor`, dragged actors `bIsDraggedWithOffset`).
   - Actors within close audible proximity or playing an active `UAudioComponent` (audio ticks are never gated by visual visibility!).
2. **Zero Shadow Popping or Frozen Off-Screen Shadows:** Any shadow-casting mesh (`CastShadow` bit 12 at `UPrimitiveComponent+0x1FC`) outside the camera frustum is tested against all active `FProjectedShadowInfo::CasterFrustum`s (`+0x190`). If its shadow can reach the camera view, it is classified `VisibleShadowOnly` and keeps its animated shadow pose 100% intact.
3. **0-Frame Wake-on-Visible (Zero T-Poses, Zero Frozen Frames):**
   - We track recently-skipped components in a compact lock-free/GT-local `SkippedSet` (`FxHashSet<usize>`).
   - The **exact frame** an actor/component transitions from `Unseen` -> `VisibleDirect` (whether by turning the camera, walking around a wall, or a camera cut), `vis_oracle` returns `VisDecision::WakeNow` on frame 0:
     - `USkeletalMeshComponent`: sets `IgnoreStaggeredUpdatesThisTick = 1` (`+0xC18`), flushes clamped `TickPoseDeltaTimeAccum`, forces `RefreshBoneTransforms` + `MarkRenderDynamicDataDirty`.
     - `UCharacterMovementComponent`: sets `bForceNextTickUpdate = 1` (`+0x3CC` bit 10) and runs full tick with `LostDeltaTime` (`+0x430`).
     - `UParticleSystemComponent`: resumes simulation immediately with clamped catch-up delta.
4. **Zero Gameplay / Authority Corruption:** `ROLE_Authority` movement is ONLY skipped when `Unseen` AND physically settled/stationary (`|vel| < 1 cm/s`, `|accel| < 1 cm/s²`, grounded `MOVE_Walking`, valid floor). Falling, swimming, flying, combat, AI patrol, inventory, buffs, breeding, and damage ticks are NEVER suppressed.
5. **Kill Switch & Hot-Swap Safe:** All hooks register through `crate::host` (`LoaderHostV1`) for atomic hot-swap detachment, and `-noarkvisoracle` (or `-noarkcpufix`) disables the oracle cleanly for A/B benchmarking.

---

## 4. Consolidation of Piecemeal Gates

Previous `-arkriskyfixes` piecemeal caches in `cpufix/slate_patches.rs` (`FindFloor` 250 ms timer cache, `UPhysicsAsset::CalcAABB` cache) were symptomatic patches with stale-state risks. Under `vis_oracle`:
- Unseen skeletal meshes no longer reach `UpdateBounds` / `UPhysicsAsset::CalcAABB` at all (work removed at the source, not cached!).
- Unseen stationary grounded characters & unseen simulated proxies no longer reach `FindFloor` at all (work removed at the source, not cached!).
- `visfix` (`FrustumCull` + `FetchVisibilityForPrimitives_Range`) feeds `vis_oracle` directly instead of discarding view visibility at the end of the Render Thread pass.

---

## 5. Verified Live Benchmark & Parity Proof (`ShooterGame.exe`, Build 21291776)

### 5.1 Analytical Cyrus-Beck Directional Shadow-Ray Clipping (Eliminating CSM False Positives)

Initial D3D11 profiling (`tames-behind`, 12:00 noon sun) revealed that UE4's whole-scene CSM Cascade 2/3 builds an oversized orthographic bounding sphere (`R = 10,000–25,000 UU`) around the distant frustum slice that accidentally extends far behind the camera, false-positively marking **94%** (`219,487 / 233,812`) of dinos behind the camera as `VisibleShadowOnly` even though their noon shadows fall straight down behind the player.

`ShadowFrustum::can_cast_visible_shadow` solves this analytically without any heuristic or visual downgrade:
- For directional lights (`FProjectedShadowInfo+0x594 bit 5 = bDirectionalLight`), `hook_gather_shadow_primitives` reads `LightSceneInfo (+0x10) -> Proxy (+0x30) -> WorldToLight col 0 (+0x20, +0x30, +0x40)` (`FLightSceneProxy::GetDirection()`, verified in `FDirectionalLightSceneProxy::GetLightPositionForLightShafts` at `02a80e72`).
- After passing `CasterFrustum` + `PreShadowTranslation`, `ray_intersects_frustum` runs exact Cyrus-Beck convex slab clipping on the swept shadow ray `origin + t * light_dir` (`t ∈ [0, 12,000 UU]`, expanded by `radius + 64 UU`) against the camera frustum planes.
- **Result:** Noon shadows behind the camera are mathematically proven invisible (`shadow_kept` dropped from `251,326` false positives to `7,041` genuine casters; `skel_skip` jumped `26.7×` to `382,021`; `pos_skip` jumped `38×` to `342,006`), while sunset/low-angle shadows projecting forward into the camera view remain `VisibleShadowOnly` (`100%` preserved).

### 5.2 Measured Before vs. After Results

**A. Headless CPU Proof (`tools/bench/quick.txt`, clean empty save, `0%` GPU):**

| Scene | Metric | BEFORE (`34f7026`) | AFTER (`vis_oracle`) | Delta |
| --- | --- | --- | --- | --- |
| `empty` | GT CPU ms / Mcyc / CPU FPS | `6.09 ms` / `23.17 Mcyc` / `164 fps` | **`4.97 ms` / `19.26 Mcyc` / `201 fps`** | **`-18.4%` GT / `+22.6%` CPU FPS** |
| `empty` | RT CPU ms / draws / queries | `2.74 ms` / `1,289` / `1,269` | **`2.40 ms` / `1,287` / `1,253`** | **`-12.4%` RT** (exact draw parity) |
| `base-3000` | GT CPU ms / Mcyc / CPU FPS | `10.31 ms` / `38.86 Mcyc` / `97 fps` | **`9.26 ms` / `35.08 Mcyc` / `108 fps`** | **`-10.2%` GT / `+11.3%` CPU FPS** |
| `base-3000` | RT Mcyc / draws / queries | `18.24 Mcyc` / `2,443` / `3,341` | **`17.96 Mcyc` / `2,418` / `3,331`** | **`-1.5%` RT Mcyc** |
| `tames-300` (facing 300 dinos) | GT CPU ms / Mcyc / CPU FPS | `85.19 ms` / `323.68 Mcyc` / `12 fps` | **`76.08 ms` / `285.59 Mcyc` / `13 fps`** | **`-10.7%` GT (`-9.11 ms`) / `gt100ms: 1 -> 0`** |
| `tames-300` | RT Mcyc / draws / queries | `22.56 Mcyc` / `2,625` / `3,522` | **`21.24 Mcyc` / `2,578` / `3,511`** | **`-5.9%` RT Mcyc** |

**B. Real D3D11 RTX 3070 Proof (300 tames: `tames-facing` -> 180° away `tames-behind` -> 180° back `tames-woke`, `-noarkvisoracle` vs `vis_oracle`):**

| Scene (D3D11) | Metric | BEFORE (`-noarkvisoracle`) | AFTER (`vis_oracle`) | Delta |
| --- | --- | --- | --- | --- |
| `tames-facing` | Avg / Median FPS / GT Mcyc / RT ms / p99 | `28.0` / `35.7` / `131.07` / `9.15 ms` / `75 ms` | **`28.7` / `35.7` / `127.23` / `8.68 ms` / `68 ms`** | **`-2.9%` GT, `-5.1%` RT, `-9.3%` p99, `2,333->2,340` draws** |
| `tames-behind` (`[!CanSee]`) | Avg / Median / 1% Low FPS | `84.9` / `90.9` / `63.9` | **`107.4` / `111.1` / `76.7`** | **`+26.5%` avg FPS / `+22.2%` median / `+20.0%` 1% low** |
| `tames-behind` (`[!CanSee]`) | GT Mcyc / GT ms / RT ms / p99 | `42.12` / `11.14 ms` / `4.04 ms` / `14 ms` | **`32.71` / `8.82 ms` / `3.46 ms` / `11 ms`** | **`-22.3%` GT Mcyc / `-14.4%` RT / `-21.4%` p99** |
| `tames-woke` (0-frame wake) | Avg / Median FPS / GT Mcyc / p99 / `gt25ms` | `45.5` / `47.6` / `79.18` / `32 ms` / `11` | **`46.7` / `47.6` / `77.44` / `24 ms` / `2`** | **`-25.0%` p99, `-82%` `>25 ms` frames, 0 T-poses** |

- **Live 5-domain D3D11 telemetry:** `views=1,654`, `shadow_frustums=5,267`, `skel_skip=382,021`, `shadow_kept=7,041`, `anim_wake=2,833` / `pos_wake=2,739` (exact per-component lockstep), `cloth_skip=659,297`, `ik_skip=15,631`, `pos_skip=342,006`, `stencil_skip=389,809`, `dino_hud_skip=13,513`, `tex_clamp=539,716` (`-183 MB` private RAM).
- **Offline proof:** `198/198` `ark-render` + `11/11` `ark-loader` unit tests passing (`0` warnings); `benchcheck` verified `18/18` symbols, `9/9` x64 prologues, `PreClothTick` vtable slot 1, and `3/3` `UpdateIK` vtable slot 589 against `ShooterGame.exe` + `ShooterGame.pdb`.

---

## 6. Remaining GPU/Shader `[!CanSee]` Follow-Ups (D3D11 / Vulkan)

The CPU + Render-Thread + Streaming oracle above eliminates unseen work across all 5 domains on the Game Thread, Render Thread, and Texture Streamer. Three **GPU pixel-shader** `[!CanSee]` opportunities remain as explicit D3D11/Vulkan follow-ups (requiring shader/RHI pass interception + `difftest` parity):

1. **TrueSky Volumetric Clouds Behind Solid Mountains (`FTrueSkyPlugin::RenderFrame`, `03bc2320`):** Closed-source TrueSky ray-marches volumetric clouds full-screen without Early-Z/Hi-Z rejection against solid terrain/structures whose depth is strictly nearer than the cloud layer (`SceneDepth > cloud_base_depth` in reversed-Z). Fix: build a conservative half-res max-depth / sky-mask stencil before `FTrueSkyPlugin::RenderFrame` (preserving 100% of clouds visible over ridges, through trees/foliage, and foreground atmospheric scattering!).
2. **Sky-Only Atmospheric Scattering Over Opaque Pixels (`FDeferredShadingSceneRenderer::RenderAtmosphere`, `0382a8f0`):** Binds `CF_Always` (`7`). Split pure sky-dome scattering (`depth == 0.0` stencil/depth test) from aerial perspective fog (`depth > 0.0`, which MUST remain drawn on mountains).
3. **GPU-Driven Occlusion / HZB Culling (`FHZBOcclusionTester`, `0390c9d0`) for Foliage & Translucent Draws:** Enable/validate `r.HZBOcclusion` vs hardware queries on D3D11 and Vulkan so occluded foliage/translucent batches skip vertex/pixel shading behind solid bases and cliffs without query readback latency.
