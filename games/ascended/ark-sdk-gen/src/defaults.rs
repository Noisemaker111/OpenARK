// defaults.rs — Preset class lists and default CVar tables for ark-sdk-gen.
// Declarative data only; emission logic lives in `codegen.rs`, per-field
// allowlists live in `allowlist.rs`.

use crate::asaindex::CvarRustType;

/// Default curated set of core gameplay/perf/server/client UE 5.8.3 classes (`--preset core`, default for `--target server`).
/// Any subset (or additional classes from the 12,345 UClasses) can be selected via `--classes`, `--preset`, or `--all-classes`.
pub const DEFAULT_CORE_CLASSES: &[&str] = &[
    "PrimalDinoCharacter",
    "PrimalActor",
    "ShooterGameUserSettings",
    "ShooterCharacter",
    "ShooterPlayerController",
    "ShooterGameMode",
    "ShooterGameState",
    "PrimalWorldSettings",
    "WorldSettings",
    "HibernationManager",
    "NPCZoneManager",
    "WorldPartition",
    "CharacterMovementComponent",
    "PrimitiveComponent",
    "SkeletalMeshComponent",
    "RecastNavMesh",
    "PrimalStructure",
];

/// Full client rendering/world/streaming/animation/networking UE 5.8.3 preset (`--preset renderer`, default for `--target client`).
/// Covers every reflected UObject class needed by the Vulkan renderer, scene extractor, animation/physics/net bridges, and settings UI.
pub const DEFAULT_RENDERER_CLASSES: &[&str] = &[
    // Engine, World, Level, Actor
    "Engine",
    "GameEngine",
    "World",
    "Level",
    "Actor",
    "WorldSettings",
    "PrimalWorldSettings",
    "WorldPartition",
    // Scene & Primitive Components
    "ActorComponent",
    "SceneComponent",
    "PrimitiveComponent",
    "MeshComponent",
    // Static & Instanced Meshes
    "StaticMeshComponent",
    "InstancedStaticMeshComponent",
    "HierarchicalInstancedStaticMeshComponent",
    "StaticMesh",
    // Skeletal & Skinned Meshes + Animation
    "SkinnedMeshComponent",
    "SkeletalMeshComponent",
    "SkeletalMesh",
    "AnimInstance",
    // Landscape & Water
    "LandscapeProxy",
    "LandscapeComponent",
    "LandscapeHeightfieldCollisionComponent",
    "WaterMeshComponent",
    // Lighting
    "LightComponentBase",
    "LightComponent",
    "LocalLightComponent",
    "DirectionalLightComponent",
    "PointLightComponent",
    "SpotLightComponent",
    "SkyLightComponent",
    // Materials & Textures
    "MaterialInterface",
    "Material",
    "MaterialInstance",
    "Texture",
    "Texture2D",
    // Settings, Character, Movement, Networking
    "GameUserSettings",
    "ShooterGameUserSettings",
    "CharacterMovementComponent",
    "NetDriver",
    "ActorChannel",
    "PrimalActor",
    "PrimalDinoCharacter",
    "ShooterCharacter",
    "ShooterPlayerController",
];

/// Default core client CVars extracted directly from `ArkAscended-*.asaindex` (zero manual wrapper RVAs).
/// Includes active Tier 0/1/2 CVars plus historical regression CVars so their non-`SchedulingOrCache`
/// compile-time phantom types are statically verified in `asa-sdk`.
pub const DEFAULT_CLIENT_CVARS: &[(&str, CvarRustType)] = &[
    // Data / Texture & Mesh Streaming / VRAM stability
    ("r.Streaming.PoolSize", CvarRustType::I32),
    ("r.Streaming.UseFixedPoolSize", CvarRustType::I32),
    ("r.Streaming.LimitPoolSizeToVRAM", CvarRustType::I32),
    ("r.Streaming.HiddenPrimitiveScale", CvarRustType::F32),
    ("r.Streaming.FramesForFullUpdate", CvarRustType::I32),
    ("r.Streaming.DropMips", CvarRustType::I32),
    ("r.Streaming.MaxTempMemoryAllowed", CvarRustType::I32),
    ("r.Streaming.PoolSizeForMeshes", CvarRustType::I32),
    ("D3D12.AdjustTexturePoolSizeBasedOnBudget", CvarRustType::I32),
    ("r.VT.PoolSizeScale", CvarRustType::F32),
    ("r.Nanite.Streaming.StreamingPoolSize", CvarRustType::I32),
    ("r.Nanite.CoarseStreamingMeshMemoryPoolSizeInMB", CvarRustType::I32),
    ("r.RenderTargetPoolMin", CvarRustType::I32),
    ("s.IoDispatcherCacheSizeMB", CvarRustType::I32),
    ("wp.Runtime.ForceRuntimeSpatialHashZCulling", CvarRustType::I32),
    // Tensor DLSS / Upscaling / AA / FSR Frame Gen / Reflex
    ("r.ScreenPercentage", CvarRustType::F32),
    ("r.NGX.Enable", CvarRustType::I32),
    ("r.NGX.DLSS.Enable", CvarRustType::I32),
    ("r.NGX.DLSS.Preset", CvarRustType::I32),
    ("r.FidelityFX.FI.Enabled", CvarRustType::I32),
    ("r.FidelityFX.FI.OverrideSwapChainDX12", CvarRustType::I32),
    ("r.FidelityFX.FI.UpdateGlobalFrameTime", CvarRustType::I32),
    ("r.FidelityFX.FI.AllowAsyncWorkloads", CvarRustType::I32),
    ("t.Streamline.Reflex.Enable", CvarRustType::I32),
    ("t.Streamline.Reflex.Mode", CvarRustType::I32),
    ("r.AntiAliasingMethod", CvarRustType::I32),
    ("r.TemporalAA.Upscaler", CvarRustType::I32),
    ("r.TemporalAA.Upsampling", CvarRustType::I32),
    // GPU Visibility / HZB / Clouds / Bloom / Lumen / VSM
    ("r.HZBOcclusion", CvarRustType::I32),
    ("r.SceneDepthHZBAsyncCompute", CvarRustType::I32),
    ("r.Bloom.AsyncCompute", CvarRustType::I32),
    ("r.VolumetricRenderTarget.PreferAsyncCompute", CvarRustType::I32),
    ("r.VolumetricRenderTarget.Mode", CvarRustType::I32),
    ("r.VolumetricCloud.ApplyFogLate", CvarRustType::I32),
    ("r.VolumetricCloud.EmptySpaceSkipping", CvarRustType::I32),
    ("r.VolumetricCloud.ViewRaySampleMaxCount", CvarRustType::F32),
    ("r.VolumetricCloud.StepSizeOnZeroConservativeDensity", CvarRustType::I32),
    ("r.VolumetricFog.ConservativeDepth", CvarRustType::I32),
    ("r.Lumen.WaveOps", CvarRustType::I32),
    ("r.Lumen.AsyncCompute", CvarRustType::I32),
    ("r.Lumen.DiffuseIndirect.AsyncCompute", CvarRustType::I32),
    ("r.Lumen.Reflections.AsyncCompute", CvarRustType::I32),
    ("r.LumenScene.Lighting.AsyncCompute", CvarRustType::I32),
    ("r.LumenScene.SurfaceCache.CullUndergroundTexels", CvarRustType::I32),
    ("r.LumenScene.SurfaceCache.MeshCardsCullFaces", CvarRustType::I32),
    ("r.LumenScene.SurfaceCache.Feedback", CvarRustType::I32),
    ("r.LumenScene.SurfaceCache.AtlasSize", CvarRustType::I32),
    (
        "r.LumenScene.SurfaceCache.NumFramesToKeepUnusedPages",
        CvarRustType::I32,
    ),
    ("r.LumenScene.GlobalSDF.Resolution", CvarRustType::I32),
    ("r.AOGlobalDistanceField.NumClipmaps", CvarRustType::I32),
    ("r.Lumen.TranslucencyReflections.HZBOcclusionTest", CvarRustType::I32),
    (
        "r.Lumen.ScreenProbeGather.ShortRangeAO.HorizonSearch",
        CvarRustType::I32,
    ),
    ("r.Lumen.RadianceCache.SortTraceTiles", CvarRustType::I32),
    ("r.Shadow.Virtual.Cache.InvalidateUseHZB", CvarRustType::I32),
    (
        "r.Shadow.Virtual.Cache.CPUCullInvalidationsOutsideLightRadius",
        CvarRustType::I32,
    ),
    ("r.Shadow.Virtual.Cache.ForceInvalidateDirectional", CvarRustType::I32),
    ("r.Shadow.Virtual.UseReceiverMaskLocal", CvarRustType::I32),
    ("r.Shadow.Virtual.NonNanite.UseHZB", CvarRustType::I32),
    ("r.Shadow.Virtual.DynamicHZB", CvarRustType::I32),
    ("r.Shadow.Virtual.SMRT.RayCountDirectional", CvarRustType::I32),
    ("r.Shadow.Virtual.SMRT.RayCountLocal", CvarRustType::I32),
    ("r.Shadow.Virtual.Clipmap.WPODisableDistance", CvarRustType::I32),
    ("r.Shadow.Virtual.Clipmap.WPODisableDistance.LodBias", CvarRustType::I32),
    ("r.Shadow.Virtual.Cache.FramesStaticThreshold", CvarRustType::I32),
    // Niagara simulation culling (historically regressed foliage/fluid sims -> non-SchedulingOrCache)
    ("fx.Niagara.Scalability.VisibilityCulling", CvarRustType::I32),
    ("fx.Niagara.AllowVisibilityCullingForDynamicBounds", CvarRustType::I32),
    // Animations / URO / Budget Allocator
    ("a.URO.Enable", CvarRustType::I32),
    ("a.Budget.Enabled", CvarRustType::I32),
    ("a.Budget.ComponentsWithZeroSigAreNonRendered", CvarRustType::I32),
    ("a.Budget.MaintainReduceWorkWhenOffScreen", CvarRustType::I32),
    ("a.Budget.ForceTickWhenComponentExitsOffScreen", CvarRustType::I32),
];

/// Default core dedicated-server CVars extracted directly from `ArkAscendedServer-*.asaindex`.
pub const DEFAULT_SERVER_CVARS: &[(&str, CvarRustType)] = &[
    ("s.IoDispatcherCacheSizeMB", CvarRustType::I32),
    ("s.IoDispatcherBufferMemoryMB", CvarRustType::I32),
    ("s.IoDispatcherBufferSizeKB", CvarRustType::I32),
    ("s.IoDispatcherDecompressOnIdle", CvarRustType::I32),
    ("TaskGraph.OversubscriptionRatio", CvarRustType::F32),
    ("TaskGraph.NumForegroundWorkers", CvarRustType::I32),
    ("ark.OnLoadResyncHibernation", CvarRustType::I32),
    ("structurehibernation.AwakenMaxFrameMs", CvarRustType::F32),
    ("structurehibernation.AwakenNearRadius", CvarRustType::F32),
    ("structurehibernation.AwakenBudgetScale", CvarRustType::F32),
    ("wp.Runtime.ForceRuntimeSpatialHashZCulling", CvarRustType::I32),
    ("gc.TimeBetweenPurgingPendingKillObjects", CvarRustType::F32),
    (
        "gc.TimeBetweenPurgingPendingKillObjectsOnIdleServerMultiplier",
        CvarRustType::F32,
    ),
    ("p.Chaos.Solver.UseCCD", CvarRustType::Bool),
    ("p.Chaos.Solver.UseMACD", CvarRustType::Bool),
    ("a.URO.Enable", CvarRustType::I32),
];
