# UE 5.8.3 Client Subsystem Replacement Blueprint (`ArkAscended.exe`)

> **Binary-verified architectural contract** for replacing Unreal Engine 5.8.3's slow client subsystems inside our 1-file drop-in DLL (`ark-ue-bridge` -> `ark-vk-renderer` + `ark-subsystems`) with **zero guessed offsets**, **zero visual downgrades**, and **100% native ARK HUD/menu/mod UI preservation**.

---

## 1. Verified Target Binary & Fail-Closed Contract

All RVAs, vtable slots, `.data` globals, and client-specific struct offsets in `crates/ark-ue-bridge` are verified directly against the shipped `ArkAscended.exe` binary via `asatool` (`ArkAscended-8b49aecb.asaindex` + `sdk-server.json`) and read-only PE64 `.text`/`.rdata`/`.pdata` inspection:

| Field | Verified Value |
| --- | --- |
| Binary | `ArkAscended.exe` (UE `5.8.3`, ARK `98.15`, Steam BuildID `26821536`) |
| `TimeDateStamp` | `0x8B49AECB` |
| `SizeOfImage` | `0x0EE81000` |
| `AddressOfEntryPoint` | `0x0A6E388C` |
| `ImageBase` | `0x0000000140000000` |
| Verified Targets | **`36/36` hook RVAs & prologues**, **`20/20` `.rdata` vtable slots**, **`8` `.data` globals** |

**Fail-Closed Patch Safety:** Before installing any detour or vtable swap at DLL load, `ark_ue_bridge::verify_pe64_file` / `verify_pe64_bytes` validates `TimeDateStamp`, `SizeOfImage`, `AddressOfEntryPoint`, `ImageBase`, every 5–16 byte prologue prefix, and every expected `ImageBase + rva` vtable entry. If a Wildcard patch shifts a single byte or vtable pointer, hooking aborts cleanly into stock UE 5.8.3 pass-through (never crashes or corrupts memory) until `asatool` regenerates the table.

---

## 2. Complete Binary-Verified Hook & Vtable Matrix (All 6 Subsystems)

### Subsystem 1A — 3D Renderer Entry (`SubsystemId::Renderer3D`, 6 hooks / 4 vtable slots)

Intercepts UE5's GameThread/RenderThread 3D submission cleanly so Nanite, Lumen, VSM, Volumetric Clouds, and ~250–400 RDG passes can be bypassed into `ark-vk-renderer` while keeping UE5's frame-end housekeeping and GPU allocators healthy via `PerFrameCleanupIfSkipRenderer`.

| Hook ID | UE 5.8.3 Symbol | RVA | Vtable Base + Slot (`Entry RVA`) | Tier / Scope | Role |
| --- | --- | --- | --- | --- | --- |
| `bridge.renderer.begin_rendering_view_family` | `FRendererModule::BeginRenderingViewFamily` | `0x04026F90` | `0x0B6818D0` `+0x40` (`0x0B681910`) | `Tier1` / `HotToggle` | Primary GameThread 3D intercept; redirects `FSceneViewFamily` to `ark-vk-renderer` and invokes `PerFrameCleanupIfSkipRenderer`. |
| `bridge.renderer.begin_rendering_view_families` | `FRendererModule::BeginRenderingViewFamilies` | `0x04026FD0` | — | `Tier1` / `HotToggle` | Multi-viewfamily entry capturing split-screen & scene-capture views. |
| `bridge.renderer.per_frame_cleanup_if_skip` | `FRendererModule::PerFrameCleanupIfSkipRenderer` | `0x04028230` | `0x0B6818D0` `+0x180` (`0x0B681A50`) | `Tier0` / `HotToggle` | UE5 native skip-renderer housekeeping helper invoked when 3D RDG submission is bypassed. |
| `bridge.renderer.deferred_scene_renderer_render` | `FDeferredShadingSceneRenderer::Render` | `0x03A7D680` | `0x0B58E600` `+0x58` (`0x0B58E658`) | `Tier1` / `HotToggle` | RenderThread 18,885 B deferred pipeline entry (Nanite/Lumen/VSM); secondary swap & stock-vs-bridge shadow compare gate. |
| `bridge.renderer.deferred_scene_renderer_end` | `FDeferredShadingSceneRenderer::RenderThreadEnd` | `0x0400DE40` | `0x0B58E600` `+0x60` (`0x0B58E660`) | `Tier0` / `HotToggle` | RenderThread frame-end boundary flushing `GPUMessageManager` and cross-GPU fences. |
| `bridge.renderer.rdg_builder_execute` | `FRDGBuilder::Execute` | `0x038CECD0` | — | `Tier0` / `HotToggle` | 9,417 B RenderGraph execution boundary for per-pass GPU timestamping and hybrid RDG/Vulkan interop. |

### Subsystem 1B — Slate UI & Viewport Split (`SubsystemId::SlateUi`, 3 hooks / 2 vtable slots)

Preserves 100% of native ARK menus, inventory, crafting, tribe log, chat, and CurseForge mod UI by splitting `UGameViewportClient::Draw` cleanly between 3D view submission (`IRendererModule+0x40` / `+0x180`) and Slate composition (`FSlateRHIRenderer::DrawWindows` at `+0x58`).

| Hook ID | UE 5.8.3 Symbol | RVA | Vtable Base + Slot (`Entry RVA`) | Tier / Scope | Role |
| --- | --- | --- | --- | --- | --- |
| `bridge.slate.game_viewport_client_draw` | `UGameViewportClient::Draw` | `0x02F2B120` | entry `0x0B299B20` (also `UShooterGameViewportClient` `0x0C106840`) | `Tier0` / `HotToggle` | Top-level viewport draw calling `GetRendererModule()` (`0x02F2C596`), branching between `[r9+0x40]` 3D render and `[rdx+0x180]` skip cleanup before HUD/Canvas overlay. |
| `bridge.slate.rhi_renderer_draw_windows` | `FSlateRHIRenderer::DrawWindows` | `0x039D9EC0` | `0x0B57A140` `+0x58` (`0x0B57A198`) | `Tier0` / `HotToggle` | Virtual slot `+0x58` (5-byte tail jump to `DrawWindows_Private`) preserving native ARK menus, HUD, and mod UI. |
| `bridge.slate.rhi_renderer_draw_windows_private` | `FSlateRHIRenderer::DrawWindows_Private` | `0x039DA020` | — | `Tier0` / `HotToggle` | 685 B Slate RHI draw-buffer submission composited alpha-over the `ark-vk-renderer` backbuffer via DXGI/Vulkan shared surface (`VK_KHR_external_memory_win32`). |

### Subsystem 2 — Live Scene Extraction Anchors (`SubsystemId::SceneExtraction`, 2 hooks)

Provides lock-free, read-only, zero-allocation POD extraction (`crates/ark-ue-bridge/src/extract.rs`) from live UE `UWorld` / `ULevel` / component arrays into flat structures ready for `ark-vk-renderer` and `ark-subsystems`.

| Hook ID | UE 5.8.3 Symbol | RVA | Tier / Scope | Role |
| --- | --- | --- | --- | --- |
| `bridge.scene.engine_get_current_play_world` | `UEngine::GetCurrentPlayWorld` | `0x0386FA40` | `Tier0` / `HotToggle` | Walks `GEngine` (`0x0DEF5260`) -> `WorldList` (`+0x12C0`) -> `FWorldContext::ThisCurrentWorld` (`+0x2C0`) without stale `GWorld` guesses. |
| `bridge.scene.create_scene_renderers` | `FSceneRenderer::CreateSceneRenderers` | `0x03A40460` | `Tier0` / `HotToggle` | Camera/view-frustum capture boundary for read-only scene snapshot extraction and stock-vs-bridge parity checks. |

### Subsystem 3 — Animation & RigVM (`SubsystemId::AnimationRigVm`, 7 hooks / 6 vtable slots)

Replaces UE5's GameThread-heavy skeletal evaluation, URO scheduling, and per-dino ControlRig RigVM evaluation with SIMD Rust pose evaluation gated by the unified `[!CanSee] -> Zero Work` visibility oracle.

| Hook ID | UE 5.8.3 Symbol | RVA | Vtable Base + Slot (`Entry RVA`) | Tier / Scope | Role |
| --- | --- | --- | --- | --- | --- |
| `bridge.anim.skeletal_mesh_refresh_bone_transforms` | `USkeletalMeshComponent::RefreshBoneTransforms` | `0x02D228B0` | `0x0B1F95E8` `+0xC60` (`0x0B1FA248`) | `Tier1` / `HotToggle` | Primary bone-transform refresh; drives SIMD Rust pose evaluator and skips unseen skeletal meshes cleanly. |
| `bridge.anim.skeletal_mesh_tick_component` | `USkeletalMeshComponent::TickComponent` | `0x02D1FEA0` | `0x0B1F95E8` `+0x448` (`0x0B1F9A30`) | `Tier1` / `HotToggle` | Component tick (`UActorComponent::TickComponent` verified slot `+0x448`) for visibility-aware URO cadence. |
| `bridge.anim.skinned_mesh_tick_component` | `USkinnedMeshComponent::TickComponent` | `0x02D35FF0` | `0x0B1F4CF0` `+0x448` (`0x0B1F5138`) | `Tier1` / `HotToggle` | Base skinned-mesh tick covering leader-pose followers and skinned proxies. |
| `bridge.anim.anim_instance_update_animation` | `UAnimInstance::UpdateAnimation` | `0x02A70110` | — | `Tier1` / `HotToggle` | AnimGraph/Montage/Blueprint update entry (reads `a.ParallelAnimUpdate` `0x0DDA6028`) for worker-pool batching. |
| `bridge.anim.controlrig_evaluate_any_thread` | `FAnimNode_ControlRig::Evaluate_AnyThread` | `0x073D6560` | entry `0x0C549638` | `Tier1` / `HotToggle` | Client ControlRig AnimNode pose evaluation & post-IK curve writeback. |
| `bridge.anim.controlrig_base_evaluate_any_thread` | `FAnimNode_ControlRigBase::Evaluate_AnyThread` | `0x073D9590` | `0x0C5487C8` `+0xC8` (`0x0C548890`) | `Tier1` / `HotToggle` | Base ControlRig RigVM execution dispatcher calling `CanExecute` (`+0xB8`). |
| `bridge.anim.controlrig_base_can_execute` | `FAnimNode_ControlRigBase::CanExecute` | `0x073D8770` | `0x0C5487C8` `+0xB8` (`0x0C548880`) | `Tier1` / `HotToggle` | Zero-cost per-instance RigVM gate (reads `ControlRig.DisableExecutionInAnimNode` `0x0DDEC6E0`); enables distance/visibility-gated IK without breaking visible dino feet. |

### Subsystem 4 — Physics & Client Movement (`SubsystemId::PhysicsMovement`, 6 hooks / 2 vtable slots)

Targets client Chaos physics frame overhead, broadphase sweep/raycast hotspots (`129` combined callers across `GeomSweepMulti` + `GeomSweepSingle`), and character movement tick cost on dense mega-base/tame scenes.

| Hook ID | UE 5.8.3 Symbol | RVA | Vtable Base + Slot (`Entry RVA`) | Tier / Scope | Role |
| --- | --- | --- | --- | --- | --- |
| `bridge.physics.char_move_tick_component` | `UCharacterMovementComponent::TickComponent` | `0x0381E9E0` | `0x0B526D28` `+0x448` (`0x0B527170`) | `Tier1` / `HotToggle` | Client movement tick dispatching local prediction and simulated proxy smoothing. |
| `bridge.physics.char_move_perform_movement` | `UCharacterMovementComponent::PerformMovement` | `0x0382F830` | `0x0B526D28` `+0x9F0` (`0x0B527718`) | `Tier1` / `HotToggle` | Core movement integration (note: `UShooterCharacterMovement` subclass override sits at `0x067ABC00`). |
| `bridge.physics.chaos_scene_start_frame` | `FChaosScene::StartFrame` | `0x02478B80` | — | `Tier1` / `HotToggle` | Chaos step kick-off called by `FStartPhysicsTickFunction::ExecuteTick` (`0x033DFB10`) on `UWorld::PhysicsScene` (`+0x568`). |
| `bridge.physics.chaos_scene_end_frame` | `FChaosScene::EndFrame` | `0x02479740` | — | `Tier1` / `HotToggle` | Chaos sync & transform writeback called by `FEndPhysicsTickFunction::ExecuteTick` (`0x033DFC70` -> `0x033DFAF0`). |
| `bridge.physics.chaos_geom_sweep_multi` | `FGenericPhysicsInterface::GeomSweepMulti` | `0x02C11110` | — | `Tier0` / `HotToggle` | Multi-hit sweep/raycast dispatch (`81` callers) accelerated with flat SIMD BVH / spatial hash. |
| `bridge.physics.chaos_geom_sweep_single` | `FGenericPhysicsInterface::GeomSweepSingle` | `0x02C11C50` | — | `Tier0` / `HotToggle` | Single-hit sweep/raycast dispatch (`48` callers) for floor checks, camera spring-arm, and hitscan. |

### Subsystem 5 — Networking & Replication (`SubsystemId::NetworkReplication`, 7 hooks / 3 vtable slots)

Eliminates client replication packet bursts and `FRepLayout` reflection-loop GameThread spikes during base fly-ins and tribe-war actor spawns.

| Hook ID | UE 5.8.3 Symbol | RVA | Vtable Entry RVA | Tier / Scope | Role |
| --- | --- | --- | --- | --- | --- |
| `bridge.net.driver_tick_dispatch` | `UNetDriver::TickDispatch` | `0x031FC920` | `0x0B37CE60` | `Tier0` / `HotToggle` | Base inbound packet dispatch before per-connection bunch demuxing. |
| `bridge.net.ip_driver_tick_dispatch` | `UIpNetDriver::TickDispatch` | `0x0543D050` | `0x0BBC1B00` | `Tier0` / `HotToggle` | UDP `RecvFrom` socket pump for batched/zero-copy client packet ingestion. |
| `bridge.net.driver_tick_flush` | `UNetDriver::TickFlush` | `0x031F4B70` | `0x0B37CE70` | `Tier0` / `HotToggle` | Outbound packet flush (1,504 B) transmitting client moves, RPCs, and keepalives. |
| `bridge.net.actor_channel_received_bunch` | `UActorChannel::ReceivedBunch` | `0x02DDDBE0` | — | `Tier0` / `HotToggle` | Actor channel inbound bunch gate routing into `ProcessBunch`. |
| `bridge.net.actor_channel_process_bunch` | `UActorChannel::ProcessBunch` | `0x02DDE8F0` | — | `Tier0` / `HotToggle` | Core actor replication deserialization (6,627 B across chained body `0x02DDE92E`) for spawns & subobject updates. |
| `bridge.net.rep_layout_receive_properties_bc` | `FRepLayout::ReceiveProperties_BackwardsCompatible` | `0x034D3580` | — | `Tier0` / `HotToggle` | 3,984 B inbound property reader enabling precompiled Rust struct delta ingestion. |
| `bridge.net.rep_layout_update_changelist_mgr` | `FRepLayout::UpdateChangelistMgr` | `0x034DADF0` | — | `Tier0` / `HotToggle` | 6,438 B shadow-buffer comparison & changelist update. |

### Subsystem 6 — Niagara, Foliage/Resource Streaming & Audio (`SubsystemId::NiagaraFoliageAudio`, 5 hooks / 3 vtable slots)

Replaces offscreen particle updates, VRAM-thrashing render-asset streaming ticks, and GameThread audio mixer overhead while preserving visible VFX and crisp spatial audio.

| Hook ID | UE 5.8.3 Symbol | RVA | Vtable Base + Slot (`Entry RVA`) | Tier / Scope | Role |
| --- | --- | --- | --- | --- | --- |
| `bridge.nfa.niagara_world_manager_execute_tick` | `FNiagaraWorldManagerTickFunction::ExecuteTick` | `0x053D0A80` | `0x0BBB5850` `+0x08` (`0x0BBB5858`) | `Tier1` / `HotToggle` | 1,553 B per-tick-group Niagara dispatcher. |
| `bridge.nfa.niagara_world_manager_tick` | `FNiagaraWorldManager::Tick` | `0x053D6A90` | — | `Tier1` / `HotToggle` | Main Niagara simulation loop; feeds `[!CanSee]` culling & Vulkan compute particle sim. |
| `bridge.nfa.streaming_manager_collection_update` | `FStreamingManagerCollection::UpdateResourceStreaming` | `0x03762620` | entry `0x0B4DA768` | `Tier1` / `HotToggle` | Top-level `IStreamingManager` collection update controlling texture/foliage/mesh residency. |
| `bridge.nfa.render_asset_streaming_update` | `FRenderAssetStreamingManager::UpdateResourceStreaming` | `0x03686840` | entry `0x0B4B1BC0` | `Tier1` / `HotToggle` | Render-asset streaming update enabling hysteresis mip residency & zero-thrash VRAM budgets on 8 GiB GPUs. |
| `bridge.nfa.audio_device_update` | `FAudioDevice::Update` | `0x02B69AE0` | — | `Tier1` / `HotToggle` | Main audio mixer tick enabling low-latency Rust/WASAPI spatializer swap. |

### Verified Client `.data` / `.bss` Globals (`ark_ue_bridge::globals`)

| Constant | RVA | Meaning |
| --- | --- | --- |
| `GENGINE_RVA` | `0x0DEF5260` | `UEngine* GEngine` (verified at `0x0433A152`, `0x063F26E1`) |
| `GUOBJECT_ARRAY_OBJECTS_RVA` | `0x0DA3F740` | `GUObjectArray.ObjObjects.Objects` (`FUObjectItem**`) |
| `GUOBJECT_ARRAY_NUM_ELEMENTS_RVA` | `0x0DA3F748` | `GUObjectArray.ObjObjects.NumElements` (`i32`) |
| `RENDERER_MODULE_PTR_RVA` | `0x0DEDB038` | Cached `IRendererModule*` singleton (`GetRendererModule()` `0x02E6FE84`) |
| `CONTROLRIG_DISABLE_CVAR_PTR_RVA` | `0x0DDEC6E0` | `ControlRig.DisableExecutionInAnimNode` `IConsoleVariable*` |
| `ASYNC_CHAR_MOVE_CVAR_RVA` | `0x0DEF4FB0` | `p.AsyncCharacterMovement` `i32` CVar storage |
| `PARALLEL_ANIM_UPDATE_CVAR_RVA` | `0x0DDA6028` | `a.ParallelAnimUpdate` `TAutoConsoleVariable<int32>` storage |
| `NET_REPORT_TICK_FLUSH_CVAR_RVA` | `0x0DEE5F29` | `net.ReportGameTickFlushTime` `bool` flag |

---

## 3. Verified Live Scene Extraction Layout & Client-vs-Server Offset Divergences

`crates/ark-ue-bridge/src/layout.rs` encodes `CLIENT_98_15_LAYOUT`, and `crates/ark-ue-bridge/src/extract.rs` implements bounds-checked, null-safe, zero-allocation POD extractors (`TransformPod` with LWC `to_camera_relative_f32`, `WorldSnapshotHeader`, `StaticMeshInstancePod`, `SkeletalMeshPod`, `InstancedStaticMeshBatchPod`, `LightPod`, `LandscapeTilePod`).

**Critical Client-vs-Server Divergence Caught by Direct Disassembly:**
Using `sdk-server.json` (`98.28` dedicated server) blindly on the client (`98.15` `ArkAscended.exe`) would crash on skeletal meshes because client-only `UPrimitiveComponent` / `USkinnedMeshComponent` rendering fields shift derived offsets:

| Class::Field | Server SDK (`98.28`) | Verified Client (`ArkAscended.exe` `98.15`) | Shift | Client Disassembly Proof |
| --- | --- | --- | --- | --- |
| `USkinnedMeshComponent::SkeletalMesh` | `+0x0710` | **`+0x0728`** | **`+0x18`** | `0x02D1D306`, `0x02C8C119` |
| `USkinnedMeshComponent::SkinnedAsset` | `+0x0718` | **`+0x0730`** | **`+0x18`** | `0x02D1D319`, `0x02C8C125` |
| `USkinnedMeshComponent::ComponentSpaceTransformsArray[2]` | — | **`+0x07A0` / `+0x07B0`** | Client-verified | `0x02D22938`, `0x02C8C149` |
| `USkinnedMeshComponent::CurrentReadComponentTransforms` | — | **`+0x0808`** | Client-verified | `0x02D2292D`, `0x02C8C13F` |
| `USkinnedMeshComponent::VisibilityBasedAnimTickOption` | `+0x0984` | **`+0x099C`** | **`+0x18`** | `0x02D1F353` |
| `USkeletalMeshComponent::AnimScriptInstance` | `+0x0AF0` | **`+0x0B00`** | **`+0x10`** | `0x02D1F2EF`, `0x02D23AEE` |
| `USkeletalMeshComponent::GlobalAnimRateScale` | `+0x0C60` | **`+0x0C70`** | **`+0x10`** | `0x02D1F2A3` |

Core shared base layouts verified zero-shift between client disassembly and SDK: `UWorld::PersistentLevel` (`+0x0300`), `UWorld::Levels` (`+0x0498`), `UWorld::Scene` (`+0x0520`), `UWorld::PhysicsScene` (`+0x0568`), `ULevel::OwningWorld` (`+0x01A8`), `USceneComponent::ComponentToWorld` (`+0x0230`, 96 B LWC `FTransform`), `ULightComponentBase::Intensity` (`+0x02BC`), `ALandscapeProxy::LandscapeComponents` (`+0x0688`), `ULandscapeComponent::SectionBaseX` (`+0x0698`), `UCharacterMovementComponent::UpdatedComponent` (`+0x00F8`) / `CharacterOwner` (`+0x01D8`), `UNetDriver::ClientConnections` (`+0x0108`) / `World` (`+0x01B8`), and `UActorChannel::Actor` (`+0x0070`). Note: `UStaticMeshComponent::StaticMesh` (`+0x0710` in server SDK) must undergo live read-only assertion in Phase 1 shadow extraction for the same `+0x18` `UPrimitiveComponent` client delta (`+0x0728`) before feeding `ark-vk-renderer`.

---

## 4. Estimated RTX 3070 & Ryzen 9 3900X Performance Savings Per Subsystem

Grounded in measured baselines from `docs/SPEED_200FPS_ANALYSIS.md` (RTX 3070 `20.31 TFLOPS` FP32 / `448 GB/s` / `8.0 GiB` VRAM; Ryzen 9 3900X `12C/24T`; stock UE 5.8.3 `1080p` High = `46.7 FPS`, `20.4 ms` GPU, `10.5–11.2 ms` live MP GT, `7.1–8.1 ms` RT, `5.5–5.6 ms` RHI, `5,500–5,927 MiB` VRAM, `6.3 GB` WS):

| Subsystem | Stock UE 5.8.3 Cost (1080p High MP) | Replacement Mechanism (Zero Visual Downgrades) | Target Bridge Cost | Estimated Savings |
| --- | --- | --- | --- | --- |
| **1A. 3D Renderer (`Renderer3D`)** | `17.3–20.4 ms` GPU, `7.1–8.1 ms` RT, `5.5 ms` RHI, `~5.9 GiB` VRAM | Clean-sheet Vulkan 1.3 bindless GPU-driven mesh/cluster pipeline (`ark-vk-renderer`): eliminates ~250–400 RDG passes (`2.5–3.5 ms` irreducible UE5 floor), replaces VSM/Lumen/D3D12 barrier stalls with single Hi-Z + compute visibility buffer + RT/SDGI + DLSS/FSR | `4.2–5.5 ms` GPU, `<=1.5 ms` RT, `<=0.8 ms` RHI, `<=3.4 GiB` VRAM | **`-13.0 to -15.0 ms` GPU**, **`-5.6 ms` RT**, **`-4.7 ms` RHI**, **`-2.5 GiB` VRAM** |
| **1B. Slate UI Split (`SlateUi`)** | `~0.6–1.0 ms` GPU + RHI sync | Keep native `FSlateRHIRenderer::DrawWindows` on an independent shared DXGI/Vulkan surface composited at Present; zero UI reimplementation, zero mod breakage | `~0.4–0.6 ms` GPU | **`-0.2 to -0.4 ms` GPU** (eliminates 3D-to-Slate RDG barrier stalls) |
| **2. Live Scene Extraction (`SceneExtraction`)** | Implicit inside `FScene` proxy sync (`~1.5–2.2 ms` GT+RT) | Zero-allocation flat POD dirty-tracked extraction (`extract.rs`) reading `ComponentToWorld` + bone buffers directly into double-buffered ring | `<=0.35 ms` GT | **`-1.2 to -1.8 ms` GT/RT** |
| **3. Animation & RigVM (`AnimationRigVm`)** | `~2.2–3.8 ms` GT (tame-dense bases / dino herds) | Unified `[!CanSee] -> Zero Work` visibility oracle via `RefreshBoneTransforms` + `CanExecute` + AVX2 SIMD pose evaluator for visible rigs | `<=0.45 ms` GT | **`-1.8 to -3.3 ms` GT** |
| **4. Physics & Movement (`PhysicsMovement`)** | `~1.8–2.8 ms` GT (Chaos ticks + 129 sweep/raycast callers) | Flat SIMD BVH acceleration behind `GeomSweepSingle`/`GeomSweepMulti` + distance-batched simulated-proxy movement ticks | `<=0.55 ms` GT | **`-1.2 to -2.2 ms` GT** |
| **5. Networking & Replication (`NetworkReplication`)** | `~1.2–2.5 ms` GT (spikes to `8–15 ms` on base fly-in) | Batched UDP ingest (`UIpNetDriver::TickDispatch`) + precompiled Rust `FRepLayout` delta decoder eliminating reflection loops | `<=0.40 ms` GT | **`-0.8 to -2.1 ms` GT** (eliminates fly-in hitch spikes) |
| **6. Niagara, Foliage & Audio (`NiagaraFoliageAudio`)** | `~1.4–2.4 ms` GT, `~1.2–2.0 ms` GPU, VRAM thrash | Visibility-gated Niagara world tick (`[!CanSee]` skip) + hysteresis mip residency (`FRenderAssetStreamingManager`) + lock-free Rust/WASAPI audio mixer | `<=0.30 ms` GT, `<=0.35 ms` GPU | **`-1.1 to -2.1 ms` GT**, **`-0.9 to -1.6 ms` GPU**, **0 VRAM spill** |
| **Combined End-State Floor** | **`45–47 FPS`** (`21.4 ms`, GPU-bound) | All 7 strangler-fig phases active on RTX 3070 + 3900X | **`180–235 FPS`** (`4.2–5.5 ms` GPU, `<=2.2 ms` GT, `<=1.5 ms` RT, `<=0.8 ms` RHI) | **`4.0–5.0x` real FPS**, **`-2.5 GiB` VRAM**, **zero visual downgrades** |

---

## 5. Exact-Parity Layer 1–4 Verification Plan

Every subsystem replacement must pass all four layers from `docs/EXACT_PARITY_ARCHITECTURE.md` before defaulting ON:

1. **Layer 1 — Static Build & Binary Contract (`cargo test --release`):**
   - `ark_ue_bridge::verify_pe64_file` asserts `36/36` hook RVAs/prologues and `20/20` vtable slots against `ArkAscended.exe` (`TS=0x8B49AECB`) read-only on disk.
   - Synthetic drift tests prove fail-closed rejection on timestamp, prologue, or vtable drift.
   - Zero-allocation POD extractor unit tests validate LWC camera-relative precision, double-buffered skeletal bone selection (`CurrentReadComponentTransforms` `0|1`), and ISM `64 B` matrix bounds checks.
2. **Layer 2 — Universal Conservation & Visibility-Oracle Invariants (Runtime Traps):**
   - `VIS_ORACLE_WAKE_MISS`: Any actor/dino/VFX entering camera frustum or shadow-caster cone must wake in `<= 1` frame with exact pose/position.
   - `SHADOW_PARITY_DIVERGENCE`: Offscreen shadow casters still feed the shadow pass; `[!CanSee]` checks both primary view and active sun/local shadow frustums.
   - `VISIBLE_SIM_FROZEN`: Zero visible actors may experience skipped animation, physics, or replication updates.
   - `SLATE_UI_OCCLUSION_OR_LOST_INPUT`: Native ARK HUD/menus/mod UI must retain exact pixel alpha composition and mouse/keyboard hit-testing.
3. **Layer 3 — Same-Binary Differential Oracle Across Extreme Regimes:**
   - Because every hook is `ReloadScope::HotToggle`, one live client session captures **Stock (`mask = 0x00`)** vs **Bridge (`mask = bit(s)`)** back-to-back on identical camera poses across the `asatool` World Atlas extreme regimes (dense jungle foliage, mega-base + 100 tames, ocean/waterline, cave/torch lighting, rain/fog weather, heavy UI/inventory open).
   - Acceptance gates: `PSNR / SSIM / Flip` parity on visible 3D pixels, `<= 1 mm` skeletal bone / capsule transform delta for visible actors, `0` dropped `UActorChannel` bunches, and `0` VRAM budget spill.
4. **Layer 4 — `HotToggleRegistry` `O(log N)` Automatic Bisection:**
   - `HotToggleRegistry::apply_bisect_mask(u32)` toggles any subset of the 7 `SubsystemId` bits atomically without restarting `ArkAscended.exe`.
   - On any Layer 2 trap or Layer 3 parity failure, automated binary search over the 7 subsystem bits isolates the exact offending subsystem in `<= 3` probes and logs `active_mask()` to JSONL telemetry.

---

## 6. Strangler-Fig Swap Order Inside the 1-File Drop-In DLL

The 1-file drop-in DLL (`d3d11.dll` / `dxgi.dll` proxy + hot-swappable payload) activates subsystems strictly in `SubsystemId::swap_phase()` order (`1 -> 7`), keeping stock UE 5.8.3 as an instant `HotToggle` fallback at every step:

1. **Phase 1 — `SceneExtraction` (`bit 2`, `Tier0Exact`):** Read-only shadow mode. Hooks `UEngine::GetCurrentPlayWorld` (`0x0386FA40`) and `FSceneRenderer::CreateSceneRenderers` (`0x03A40460`) to populate the lock-free POD ring (`extract.rs`) while UE5 renders 100% stock. Verifies live client struct offsets (`UStaticMeshComponent::StaticMesh`, bone buffers, ISM, lights, landscape) against rendered counts with zero visual impact.
2. **Phase 2 — `SlateUi` (`bit 1`, `Tier0Exact`):** Hooks `UGameViewportClient::Draw` (`0x02F2B120`) and `FSlateRHIRenderer::DrawWindows_Private` (`0x039DA020`) to isolate the Slate render target onto a shared DXGI/Vulkan texture and validate clean alpha compositing + mod UI compatibility while 3D still renders through UE5.
3. **Phase 3 — `Renderer3D` (`bit 0`, `Tier1Bounded`):** Biggest single lever (`-13 to -15 ms` GPU, `-2.5 GiB` VRAM). Hooks `FRendererModule::BeginRenderingViewFamily` (`0x04026F90`): submits the Phase 1 POD snapshot to `ark-vk-renderer`, invokes UE5's native `FRendererModule::PerFrameCleanupIfSkipRenderer` (`0x04028230`) to keep UE5's queues clean, and composites Phase 2 Slate UI on top. Instant `HotToggle` reverts to UE5 RDG on the next frame for pixel-accurate A/B diffing.
4. **Phase 4 — `NiagaraFoliageAudio` (`bit 6`, `Tier1Bounded`):** Hooks `FNiagaraWorldManager::Tick` (`0x053D6A90`), `FRenderAssetStreamingManager::UpdateResourceStreaming` (`0x03686840`), and `FAudioDevice::Update` (`0x02B69AE0`) to stop offscreen particle waste, lock 8 GiB VRAM residency without mip thrashing, and offload audio mixing.
5. **Phase 5 — `AnimationRigVm` (`bit 3`, `Tier1Bounded`):** Hooks `USkeletalMeshComponent::RefreshBoneTransforms` (`0x02D228B0`) and `FAnimNode_ControlRigBase::CanExecute` (`0x073D8770`) to feed the unified `[!CanSee]` visibility oracle from `ark-vk-renderer`'s Hi-Z pyramid back into skeletal/RigVM evaluation, then swaps visible pose evaluation to SIMD Rust.
6. **Phase 6 — `PhysicsMovement` (`bit 4`, `Tier1Bounded`):** Hooks `FGenericPhysicsInterface::GeomSweepSingle`/`Multi` (`0x02C11C50`/`0x02C11110`) first (`Tier0Exact` BVH acceleration), followed by `UCharacterMovementComponent::TickComponent` (`0x0381E9E0`) and `FChaosScene::StartFrame`/`EndFrame` (`0x02478B80`/`0x02479740`).
7. **Phase 7 — `NetworkReplication` (`bit 5`, `Tier0Exact`):** Hooks `UIpNetDriver::TickDispatch` (`0x0543D050`), `UActorChannel::ProcessBunch` (`0x02DDE8F0`), and `FRepLayout::ReceiveProperties_BackwardsCompatible` (`0x034D3580`) to eliminate mega-base fly-in GameThread spikes via precompiled Rust property readers while keeping 100% wire compatibility with official and custom dedicated servers.
