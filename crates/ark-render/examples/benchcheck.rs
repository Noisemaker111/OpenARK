//! `benchcheck <ARK dir> [scripts...]`: checks, without running anything of the game,
//! that what `-arkbench` relies on is where the DLL will look, in both exes.
//!
//! For ShooterGame.exe and ShooterGameServer.exe: every symbol the benchmark resolves
//! exists in that exe's PDB, and an engine vtable holds `UGameEngine::Tick` (the DLL
//! finds the slot the same way). For the client, the player controller's ConsoleCommand
//! and SetControlRotation sit in the slots generated from the PDB at build time. Then
//! every script given must parse.
use pdb::FallibleIterator;
use std::collections::HashMap;

#[allow(dead_code, non_snake_case)]
mod game {
    include!(concat!(env!("OUT_DIR"), "/game.rs"));
}
#[allow(dead_code)]
#[path = "../src/bench_script.rs"]
mod bench_script;
#[path = "../src/call_sites.rs"]
mod call_sites;
#[path = "../src/rhi_init.rs"]
mod rhi_init;

/// Slot counts of the two renderer tables, as generated from the PDB for the DLL's
/// wrappers (`dynamic_rhi` first, then `command_context`).
fn rhi_slots() -> Vec<usize> {
    include_str!(concat!(env!("OUT_DIR"), "/rhi.rs"))
        .lines()
        .filter_map(|l| l.trim().strip_prefix("pub const SLOTS: usize = ")?.trim_end_matches(';').parse().ok())
        .collect()
}

/// What `bench::install` and `bench::start_sampler` resolve by name.
const NEEDED: [&str; 10] = [
    "?TickStasisForCharacter@AShooterPlayerController@@SAXPEAVUWorld@@PEAVAPrimalCharacter@@VFVector@@@Z",
    "?StaticClass@APrimalDinoCharacter@@SAPEAVUClass@@XZ",
    "?GetAllActorsOfClass@UGameplayStatics@@SAXPEAVUObject@@V?$TSubclassOf@VAActor@@@@AEAV?$TArray@PEAVAActor@@V?$TSizedDefaultAllocator@$0CA@@@@@@Z",
    "?Tick@UGameEngine@@UEAAXM_N@Z",
    "?GWorld@@3VUWorldProxy@@A",
    "?GIsAsyncLoading@@3_NA",
    "?GetPlayerController@UGameplayStatics@@SAPEAVAPlayerController@@PEAVUObject@@H@Z",
    "?Free@FMemory@@SAXPEAX@Z",
    "?RequestExit@FWindowsPlatformMisc@@SAX_N@Z",
    "?GRenderThreadId@@3IA",
];

/// Client-only symbols resolved by `vulkan::install` and `hooks::install`.
const CLIENT_VULKAN_NEEDED: [&str; 13] = [
    "??_7FVulkanDynamicRHI@@6B@",
    "??_7FVulkanCommandListContext@@6B@",
    "?GMaxRHIShaderPlatform@@3W4EShaderPlatform@@A",
    "?GShaderPlatformForFeatureLevel@@3PAW4EShaderPlatform@@A",
    "?Lock@FVulkanResourceMultiBuffer@@QEAAPEAX_NW4EResourceLockMode@@II@Z",
    "?Unlock@FVulkanResourceMultiBuffer@@QEAAX_N@Z",
    "?GGameThreadTime@@3IA",
    "?GRenderThreadTime@@3IA",
    "?GGPUFrameTime@@3IA",
    "?SecondsPerCycle@FGenericPlatformTime@@1NA",
    "?InitRenderingInterface@FTrueSkyPlugin@@QEAA_NXZ",
    "?RenderFrame@FTrueSkyPlugin@@QEAAXAEAVFPostOpaqueRenderParameters@@@Z",
    "?RenderOverlays@FTrueSkyPlugin@@QEAAXAEAVFPostOpaqueRenderParameters@@@Z",
];

/// Client-only symbols and exact Windows x64 prologues verified by `cpufix::install`,
/// `mallocfix::install`, `tickfix::install`, `chunkmerge::install`, and `bench.rs`.
const CLIENT_CPUFIX_NEEDED: &[&str] = &[
    "?FindFunctionByName@UClass@@QEBAPEAVUFunction@@VFName@@W4Type@EIncludeSuperFlag@@@Z",
    "??$InitInternal_FindOrAddNameEntry@D@FName@@CA_NPEBDW4EFindName@@W4ENameCase@@AEAH@Z",
    "??$InitInternal_FindOrAddNameEntry@_W@FName@@CA_NPEB_WW4EFindName@@W4ENameCase@@AEAH@Z",
    "?GetNames@FName@@CAAEAV?$TStaticIndirectArrayThreadSafeRead@UFNameEntry@@$0EAAAAA@$0EAAA@@@XZ",
    "?GFrameCounter@@3_KA",
    "?InternalSetTimerForNextTick@FTimerManager@@AEAAXAEBVFTimerUnifiedDelegate@@_N@Z",
    "?Tick@FTimerManager@@QEAAXM@Z",
    "?Get@FWeakObjectPtr@@QEBAPEAVUObject@@XZ",
    "?UpdateBuffer@@YAXPEAEHHPEAVFColor@@HHHHM@Z",
    "?GCreateMalloc@@YAXXZ",
    "?GMalloc@@3PEAVFMalloc@@EA",
    "??_7FTickTaskManager@@6B@",
    "?FillLevelList@FTickTaskManager@@AEAAXXZ",
    "?StartFrame@FTickTaskSequencer@@QEAAXXZ",
    "?ReleaseTickGroup@FTickTaskSequencer@@QEAAXW4ETickingGroup@@_N@Z",
    "?QueueTickFunction@FTickFunction@@AEAAXAEBUFTickContext@@@Z",
    "?QueueNewlySpawned@FTickTaskLevel@@QEAAHW4ETickingGroup@@@Z",
    "?Release@FGraphEvent@@QEAAIXZ",
    "??_7FActorTickFunction@@6B@",
    "??_7FActorComponentTickFunction@@6B@",
    "?StaticClass@USkeletalMeshComponent@@SAPEAVUClass@@XZ",
    "?IsA@UObjectBaseUtility@@QEBA_NPEBVUClass@@@Z",
    "?AddTickFunction@FTickTaskLevel@@QEAAXPEAUFTickFunction@@@Z",
    "?RemoveTickFunction@FTickTaskLevel@@QEAAXPEAUFTickFunction@@@Z",
    "?SetTickFunctionEnable@FTickFunction@@QEAAX_N@Z",
    "?Tick_SearchForPOIs@AShooterPlayerController@@QEAAXM@Z",
    "?TickComponent@UPaintingStreamingComponent@@UEAAXMW4ELevelTick@@PEAUFActorComponentTickFunction@@@Z",
    "?PopulateWidgetGeometryCache@UPrimalUI@@QEAAXAEAVFArrangedWidget@@@Z",
    "?GetViewportClient@UShooterGameViewportClient@@SAPEAV1@PEAVUWorld@@@Z",
    "?GetUISceneFromClass@UShooterGameViewportClient@@QEAAPEAVUPrimalUI@@V?$TSubclassOf@VUPrimalUI@@@@PEAVAShooterPlayerController@@@Z",
    "?StaticClass@UUI_Spawn@@SAPEAVUClass@@XZ",
    "?RemoveFromViewport@UUI_Spawn@@UEAAXXZ",
    // chunkmerge.rs
    "?InitResources@FStaticMeshLODResources@@QEAAXPEAVUStaticMesh@@@Z",
    "?CreateSceneProxy@UStaticMeshComponent@@UEAAPEAVFPrimitiveSceneProxy@@XZ",
    "?DestroyRenderState_Concurrent@UPrimitiveComponent@@MEAAXXZ",
    "?SendRenderTransform_Concurrent@UPrimitiveComponent@@MEAAXXZ",
    "?CleanupWorld@UWorld@@QEAAX_N0PEAV1@@Z",
    "?Tick@UWorld@@QEAAXW4ELevelTick@@M@Z",
    "?Malloc@FMemory@@SAPEAX_KI@Z",
    "?StaticConstructObject@@YAPEAVUObject@@PEAVUClass@@PEAV1@VFName@@W4EObjectFlags@@1_NPEAUFObjectInstancingGraph@@@Z",
    "?GetTransientPackage@@YAPEAVUPackage@@XZ",
    "?GetOwner@UActorComponent@@QEBAPEAVAActor@@XZ",
    "?ShouldRender@USceneComponent@@QEBA_NXZ",
    "?GetMaterial@UStaticMeshComponent@@UEBAPEAVUMaterialInterface@@H@Z",
    "?SetStaticMesh@UStaticMeshComponent@@UEAA_NPEAVUStaticMesh@@@Z",
    "?SetCollisionEnabled@UPrimitiveComponent@@UEAAXW4Type@ECollisionEnabled@@@Z",
    "?SetCastShadow@UPrimitiveComponent@@QEAAX_N@Z",
    "?SetMobility@USceneComponent@@UEAAXW4Type@EComponentMobility@@@Z",
    "?RegisterComponentWithWorld@UActorComponent@@QEAAXPEAVUWorld@@@Z",
    "?UnregisterComponent@UActorComponent@@QEAAXXZ",
    "?MarkRenderStateDirty@UActorComponent@@QEAAXXZ",
    "?StaticClass@UStaticMesh@@SAPEAVUClass@@XZ",
    "?StaticClass@UStaticMeshComponent@@SAPEAVUClass@@XZ",
    "?StaticClass@APrimalStructure@@SAPEAVUClass@@XZ",
    "?StaticClass@APrimalStructureDoor@@SAPEAVUClass@@XZ",
    "?StaticClass@APrimalStructureTurret@@SAPEAVUClass@@XZ",
    "?StaticClass@APrimalStructurePlacer@@SAPEAVUClass@@XZ",
    "??0FStaticMeshRenderData@@QEAA@XZ",
    "??0FStaticMeshLODResources@@QEAA@XZ",
    "?AllocateData@FPositionVertexBuffer@@AEAAX_N@Z",
    "?AllocateData@FStaticMeshVertexBuffer@@AEAAX_N@Z",
    "?InitFromColorArray@FColorVertexBuffer@@QEAAXPEBVFColor@@II@Z",
    "?SetIndices@FRawStaticIndexBuffer@@QEAAXAEBV?$TArray@IV?$TSizedDefaultAllocator@$0CA@@@@@W4Type@EIndexBufferStride@@@Z",
    "?InitResources@UStaticMesh@@UEAAXXZ",
    "?ReleaseResources@UStaticMesh@@UEAAXXZ",
    // base-3000 GT query gates
    "?TagFriendlyStructures@APrimalCharacter@@QEAAXXZ",
    "?IsPointInVacuumBase@ABiomeZoneVolume@@SA_NPEAVUWorld@@VFVector@@@Z",
    "?DrawUIHUD@AShooterHUD@@UEAAXPEAVUCanvas@@@Z",
    "?OverlappingActors@UVictoryCore@@SA_NPEAVUWorld@@AEAV?$TArray@UFOverlapResult@@V?$TSizedDefaultAllocator@$0CA@@@@@VFVector@@MHPEAVAActor@@VFName@@_N@Z",
    // lazy UI geom, voice throttle, and zero-copy RT heightfield borrow
    "?GetWidgetGeometry@UPrimalUI@@QEAA_NPEAVUWidget@@AEAUFGeometry@@@Z",
    "?GetCachedWidget@UWidget@@QEBA?AV?$TSharedPtr@VSWidget@@$0A@@@XZ",
    "??1?$TSharedPtr@VSWidget@@$0A@@@QEAA@XZ",
    "?Tick@FVoiceEngineSteam@@UEAAXM@Z",
    "?SetupVisibleHeightfields@FHeightfieldLightingViewInfo@@QEAAXAEBVFViewInfo@@AEAVFRHICommandListImmediate@@@Z",
    "??4FHeightfieldDescription@@QEAAAEAV0@AEBV0@@Z",
    "??1FViewInfo@@QEAA@XZ",
    // UE4.12-style pruned SWidget::TickWidgetsRecursively
    "?TickWidgetsRecursively@SWidget@@QEAAXAEBUFGeometry@@NM@Z",
    "?Tick@SWidget@@UEAAXAEBUFGeometry@@NM@Z",
    "?All@EVisibility@@2U1@B",
    // Cached-bone UPhysicsAsset::CalcAABB
    "?CalcAABB@UPhysicsAsset@@QEBA?AUFBox@@PEBVUSkinnedMeshComponent@@@Z",
    "?GetBoneIndex@USkinnedMeshComponent@@QEBAHVFName@@@Z",
    "?CalcAABB@FKAggregateGeom@@QEBA?AUFBox@@AEBVFTransform@@@Z",
    // Leaf FWeakObjectPtr, GetInterfaceAddress cache, stationary FindFloor cache
    "?IsValid@FWeakObjectPtr@@QEBA_N_N0@Z",
    "?GUObjectArray@@3VFUObjectArray@@A",
    "?GetInterfaceAddress@UObjectBaseUtility@@QEAAPEAXPEAVUClass@@@Z",
    "?FindFloor@UCharacterMovementComponent@@MEBAXAEBVFVector@@AEAUFFindFloorResult@@_NPEBUFHitResult@@@Z",
    // bench.rs `attack`, `use-slot`, `reload`, and `shoot-reload`
    "?OnStartFire@AShooterPlayerController@@QEAAXXZ",
    "?OnStopFire@AShooterPlayerController@@QEAAXXZ",
    "?OnReload@AShooterCharacter@@QEAAXXZ",
    "?SetRunning@APrimalCharacter@@UEAAX_N@Z",
    "?MoveForward@APrimalCharacter@@UEAAXM@Z",
    "?AddMovementInput@APawn@@UEAAXVFVector@@M_N@Z",
    "?ServerRequestDropAllItems@AShooterPlayerController@@QEAAXAEBVFString@@0@Z",
    "?ToString@FName@@QEBAXAEAVFString@@@Z",
    "?ServerRequestInventoryUseItem@AShooterPlayerController@@QEAAXPEAVUPrimalInventoryComponent@@UFItemNetID@@@Z",
    "?ServerRequestInventoryUseItemWithItem@AShooterPlayerController@@QEAAXPEAVUPrimalInventoryComponent@@UFItemNetID@@1H@Z",
    "?OnImpact_Implementation@AShooterProjectile@@UEAAXAEBUFHitResult@@_N@Z",
    "?ClientSpawnMeleeEffects_Implementation@AShooterWeapon@@UEAAXVFVector@@0@Z",
    "?GetActor@FHitResult@@QEBAPEAVAActor@@XZ",
    "?GetBoneName@USkinnedMeshComponent@@QEBA?AVFName@@H@Z",
    "?IsBroken@UPrimalItem@@QEBA_NXZ",
    "?StartReload@AShooterWeapon@@UEAAX_N@Z",
    "?GetBoneLocation@USkinnedMeshComponent@@QEBA?AVFVector@@VFName@@H@Z",
    "??$OnUseItemSlot@$0A@@AShooterPlayerController@@QEAAXXZ",
    "??$OnUseItemSlot@$08@AShooterPlayerController@@QEAAXXZ",
    // dino_collision.rs
    "?Realloc@FMemory@@SAPEAXPEAX_KI@Z",
    "?GetNetMode@UWorld@@QEBA?AW4ENetMode@@XZ",
    "?StaticClass@APrimalRaft@@SAPEAVUClass@@XZ",
    "?StaticClass@APrimalWheeledVehicleCharacter@@SAPEAVUClass@@XZ",
    "?SetCollisionResponseToChannel@UPrimitiveComponent@@QEAAXW4ECollisionChannel@@W4ECollisionResponse@@@Z",
    "?ClientAdjustPosition_Implementation@UCharacterMovementComponent@@UEAAXMVFVector@@0PEAVUPrimitiveComponent@@VFName@@_N3E@Z",
    // loadfix/stream_file.rs & file_index.rs (thin-client VFS streaming hooks)
    "??_7FWindowsPlatformFile@@6B@",
    "?FileExists@FWindowsPlatformFile@@UEAA_NPEB_W@Z",
    "?DirectoryExists@FWindowsPlatformFile@@UEAA_NPEB_W@Z",
    "?FileSize@FWindowsPlatformFile@@UEAA_JPEB_W@Z",
    "?IsReadOnly@FWindowsPlatformFile@@UEAA_NPEB_W@Z",
    "?GetTimeStamp@FWindowsPlatformFile@@UEAA?AUFDateTime@@PEB_W@Z",
    "?GetAccessTimeStamp@FWindowsPlatformFile@@UEAA?AUFDateTime@@PEB_W@Z",
    "?OpenRead@FWindowsPlatformFile@@UEAAPEAVIFileHandle@@PEB_W@Z",
    "?IterateDirectory@FWindowsPlatformFile@@UEAA_NPEB_WAEAVFDirectoryVisitor@IPlatformFile@@@Z",
];
const CLIENT_CPUFIX_PROLOGUES: &[(&str, &[u8])] = &[
    // hitreg.rs arrow impacts, bench.rs `fight` melee hit effects, dino_collision.rs rubberband telemetry
    ("?OnImpact_Implementation@AShooterProjectile@@UEAAXAEBUFHitResult@@_N@Z", &[0x44, 0x88, 0x44, 0x24, 0x18, 0x48, 0x89, 0x54, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08, 0x56]),
    ("?ClientSpawnMeleeEffects_Implementation@AShooterWeapon@@UEAAXVFVector@@0@Z", &[0x4c, 0x89, 0x44, 0x24, 0x18, 0x48, 0x89, 0x54, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08, 0x56]),
    ("?ClientAdjustPosition_Implementation@UCharacterMovementComponent@@UEAAXMVFVector@@0PEAVUPrimitiveComponent@@VFName@@_N3E@Z", &[0x40, 0x55, 0x53, 0x57, 0x41, 0x55, 0x48, 0x8d, 0x6c, 0x24, 0xe9, 0x48, 0x81, 0xec, 0xf8, 0x00, 0x00, 0x00]),
    (
        "?FindFunctionByName@UClass@@QEBAPEAVUFunction@@VFName@@W4Type@EIncludeSuperFlag@@@Z",
        &[0x48, 0x89, 0x5c, 0x24, 0x08, 0x44, 0x89, 0x44, 0x24, 0x18, 0x48, 0x89, 0x54, 0x24, 0x10],
    ),
    (
        "??$InitInternal_FindOrAddNameEntry@D@FName@@CA_NPEBDW4EFindName@@W4ENameCase@@AEAH@Z",
        &[0x48, 0x89, 0x5c, 0x24, 0x18, 0x55, 0x56, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57, 0x48, 0x83, 0xec, 0x60],
    ),
    (
        "??$InitInternal_FindOrAddNameEntry@_W@FName@@CA_NPEB_WW4EFindName@@W4ENameCase@@AEAH@Z",
        &[0x48, 0x89, 0x5c, 0x24, 0x08, 0x48, 0x89, 0x6c, 0x24, 0x10, 0x48, 0x89, 0x74, 0x24, 0x18],
    ),
    (
        "?TickStasisForCharacter@AShooterPlayerController@@SAXPEAVUWorld@@PEAVAPrimalCharacter@@VFVector@@@Z",
        &[0x4c, 0x89, 0x44, 0x24, 0x18, 0x48, 0x89, 0x54, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08, 0x56, 0x57],
    ),
    (
        "?InternalSetTimerForNextTick@FTimerManager@@AEAAXAEBVFTimerUnifiedDelegate@@_N@Z",
        &[0x40, 0x57, 0x41, 0x54, 0x41, 0x57, 0x48, 0x81, 0xec, 0x90, 0x00, 0x00, 0x00, 0x80, 0x3d, 0xfc, 0x46, 0xe1, 0x01, 0x00],
    ),
    (
        "?Tick@FTimerManager@@QEAAXM@Z",
        &[0x40, 0x53, 0x57, 0x41, 0x54, 0x48, 0x83, 0xec, 0x50, 0xf3, 0x0f, 0x10, 0x05, 0xc3, 0x98, 0xe9, 0x01],
    ),
    (
        "?UpdateBuffer@@YAXPEAEHHPEAVFColor@@HHHHM@Z",
        &[0x4c, 0x89, 0x4c, 0x24, 0x20, 0x44, 0x89, 0x44, 0x24, 0x18, 0x89, 0x54, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08],
    ),
    (
        "?GCreateMalloc@@YAXXZ",
        &[0x40, 0x53, 0x48, 0x83, 0xec, 0x20, 0xb9, 0x08, 0x0e, 0x04, 0x00, 0xff, 0x15],
    ),
    (
        "?AddTickFunction@FTickTaskLevel@@QEAAXPEAUFTickFunction@@@Z",
        &[0x48, 0x89, 0x54, 0x24, 0x10, 0x53, 0x48, 0x83, 0xec, 0x20, 0x8b, 0x42, 0x0c, 0x48, 0x8b, 0xd9],
    ),
    (
        "?RemoveTickFunction@FTickTaskLevel@@QEAAXPEAUFTickFunction@@@Z",
        &[0x48, 0x89, 0x5c, 0x24, 0x08, 0x57, 0x48, 0x83, 0xec, 0x20, 0x8b, 0x42, 0x0c, 0x48, 0x8b, 0xfa],
    ),
    (
        "?SetTickFunctionEnable@FTickFunction@@QEAAX_N@Z",
        &[0x48, 0x89, 0x5c, 0x24, 0x08, 0x57, 0x48, 0x83, 0xec, 0x20, 0x48, 0x8b, 0xd9, 0x8b, 0x49, 0x0c],
    ),
    (
        "?AddPrerequisite@FTickFunction@@QEAAXPEAVUObject@@AEAU1@@Z",
        &[0x48, 0x89, 0x5c, 0x24, 0x08, 0x57, 0x48, 0x83, 0xec, 0x30, 0x41, 0x8b, 0x40, 0x0c],
    ),
    (
        "?RemovePrerequisite@FTickFunction@@QEAAXPEAVUObject@@AEAU1@@Z",
        &[0x48, 0x89, 0x5c, 0x24, 0x08, 0x57, 0x48, 0x83, 0xec, 0x30, 0x49, 0x8b, 0xd8, 0x48, 0x8b, 0xf9],
    ),
    (
        "?Tick_SearchForPOIs@AShooterPlayerController@@QEAAXM@Z",
        &[0xf3, 0x0f, 0x11, 0x4c, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08, 0x56, 0x57, 0xb8, 0x48, 0x38, 0x00, 0x00],
    ),
    (
        "?TickComponent@UPaintingStreamingComponent@@UEAAXMW4ELevelTick@@PEAUFActorComponentTickFunction@@@Z",
        &[0x4c, 0x89, 0x4c, 0x24, 0x20, 0x44, 0x89, 0x44, 0x24, 0x18, 0xf3, 0x0f, 0x11, 0x4c, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08],
    ),
    (
        "?PopulateWidgetGeometryCache@UPrimalUI@@QEAAXAEAVFArrangedWidget@@@Z",
        &[0x48, 0x89, 0x54, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08, 0x48, 0x83, 0xec, 0x58],
    ),
    (
        "?InitResources@FStaticMeshLODResources@@QEAAXPEAVUStaticMesh@@@Z",
        &[0x48, 0x89, 0x5c, 0x24, 0x08, 0x48, 0x89, 0x74, 0x24, 0x10, 0x57, 0x48, 0x83, 0xec, 0x30],
    ),
    (
        "?CreateSceneProxy@UStaticMeshComponent@@UEAAPEAVFPrimitiveSceneProxy@@XZ",
        &[0x40, 0x53, 0x48, 0x83, 0xec, 0x20, 0x48, 0x8b, 0x81, 0x98, 0x06, 0x00, 0x00, 0x48, 0x8b, 0xd9],
    ),
    (
        "?DestroyRenderState_Concurrent@UPrimitiveComponent@@MEAAXXZ",
        &[0x40, 0x53, 0x48, 0x83, 0xec, 0x20, 0x48, 0x8b, 0xd9, 0x48, 0x8b, 0x89, 0xd0, 0x00, 0x00, 0x00],
    ),
    (
        "?SendRenderTransform_Concurrent@UPrimitiveComponent@@MEAAXXZ",
        &[0x40, 0x53, 0x48, 0x83, 0xec, 0x20, 0x48, 0x8b, 0x01, 0x48, 0x8b, 0xd9, 0xff, 0x90, 0x98, 0x04, 0x00, 0x00],
    ),
    (
        "?CleanupWorld@UWorld@@QEAAX_N0PEAV1@@Z",
        &[0x48, 0x89, 0x5c, 0x24, 0x08, 0x48, 0x89, 0x6c, 0x24, 0x10, 0x48, 0x89, 0x74, 0x24, 0x18],
    ),
    (
        "?Tick@UWorld@@QEAAXW4ELevelTick@@M@Z",
        &[0x48, 0x8b, 0xc4, 0x48, 0x89, 0x58, 0x20, 0x55, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57],
    ),
    (
        "?TagFriendlyStructures@APrimalCharacter@@QEAAXXZ",
        &[0x48, 0x89, 0x4c, 0x24, 0x08, 0x56, 0x57, 0x48, 0x81, 0xec, 0x68, 0x01, 0x00, 0x00],
    ),
    (
        "?IsPointInVacuumBase@ABiomeZoneVolume@@SA_NPEAVUWorld@@VFVector@@@Z",
        &[0x48, 0x89, 0x54, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08, 0x48, 0x81, 0xec, 0x28, 0x01, 0x00, 0x00],
    ),
    (
        "?DrawUIHUD@AShooterHUD@@UEAAXPEAVUCanvas@@@Z",
        &[0x48, 0x89, 0x54, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08, 0x56, 0x57, 0xb8, 0x68, 0x59, 0x00, 0x00],
    ),
    (
        "?OverlappingActors@UVictoryCore@@SA_NPEAVUWorld@@AEAV?$TArray@UFOverlapResult@@V?$TSizedDefaultAllocator@$0CA@@@@@VFVector@@MHPEAVAActor@@VFName@@_N@Z",
        &[0x48, 0x89, 0x5c, 0x24, 0x18, 0x55, 0x56, 0x57, 0x41, 0x56, 0x41, 0x57, 0x48, 0x8d, 0x6c, 0x24, 0xc0],
    ),
    (
        "?GetWidgetGeometry@UPrimalUI@@QEAA_NPEAVUWidget@@AEAUFGeometry@@@Z",
        &[0x4c, 0x89, 0x44, 0x24, 0x18, 0x48, 0x89, 0x54, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08],
    ),
    (
        "?Tick@FVoiceEngineSteam@@UEAAXM@Z",
        &[0x40, 0x53, 0x48, 0x83, 0xec, 0x20, 0x48, 0x8b, 0xd9, 0x48, 0x8b, 0x49, 0x10, 0x45, 0x33, 0xc9],
    ),
    (
        "?SetupVisibleHeightfields@FHeightfieldLightingViewInfo@@QEAAXAEBVFViewInfo@@AEAVFRHICommandListImmediate@@@Z",
        &[0x4c, 0x89, 0x44, 0x24, 0x18, 0x48, 0x89, 0x54, 0x24, 0x10, 0x55, 0x53, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55],
    ),
    (
        "??4FHeightfieldDescription@@QEAAAEAV0@AEBV0@@Z",
        &[0x40, 0x53, 0x48, 0x83, 0xec, 0x20, 0x8b, 0x02, 0x48, 0x8b, 0xd9, 0x48, 0x83, 0xc2, 0x70],
    ),
    (
        "??1FViewInfo@@QEAA@XZ",
        &[0x48, 0x89, 0x5c, 0x24, 0x10, 0x48, 0x89, 0x6c, 0x24, 0x18, 0x56, 0x57, 0x41, 0x56, 0x48, 0x83, 0xec, 0x30],
    ),
    (
        "?TickWidgetsRecursively@SWidget@@QEAAXAEBUFGeometry@@NM@Z",
        &[0x48, 0x89, 0x5c, 0x24, 0x08, 0x57, 0x48, 0x83, 0xec, 0x70, 0x48, 0x8b, 0x01, 0x0f, 0x29, 0x74, 0x24, 0x60],
    ),
    (
        "?CalcAABB@UPhysicsAsset@@QEBA?AUFBox@@PEBVUSkinnedMeshComponent@@@Z",
        &[0x48, 0x89, 0x54, 0x24, 0x10, 0x55, 0x41, 0x54, 0x41, 0x56, 0x41, 0x57, 0x48, 0x8d, 0x6c, 0x24, 0x98],
    ),
    (
        "?IsValid@FWeakObjectPtr@@QEBA_N_N0@Z",
        &[0x41, 0x56, 0x48, 0x83, 0xec, 0x40, 0x83, 0x79, 0x04, 0x00, 0x48, 0x89, 0x6c, 0x24, 0x58, 0x48, 0x89, 0x7c, 0x24, 0x38],
    ),
    (
        "?Get@FWeakObjectPtr@@QEBAPEAVUObject@@XZ",
        &[0x48, 0x89, 0x5c, 0x24, 0x18, 0x57, 0x48, 0x83, 0xec, 0x30, 0x83, 0x79, 0x04, 0x00, 0x48, 0x8b, 0xf9],
    ),
    (
        "?GetInterfaceAddress@UObjectBaseUtility@@QEAAPEAXPEAVUClass@@@Z",
        &[0x48, 0x89, 0x6c, 0x24, 0x18, 0x48, 0x89, 0x7c, 0x24, 0x20, 0x41, 0x56, 0x48, 0x83, 0xec, 0x30],
    ),
    (
        "?FindFloor@UCharacterMovementComponent@@MEBAXAEBVFVector@@AEAUFFindFloorResult@@_NPEBUFHitResult@@@Z",
        &[0x48, 0x89, 0x5c, 0x24, 0x10, 0x48, 0x89, 0x6c, 0x24, 0x18, 0x48, 0x89, 0x74, 0x24, 0x20, 0x57, 0x41, 0x54],
    ),
];

struct Image {
    by_name: HashMap<String, u32>,
    by_rva: HashMap<u32, String>,
    exe: Vec<u8>,
}

impl Image {
    fn load(bin: &std::path::Path, stem: &str) -> Image {
        let mut pdb = pdb::PDB::open(std::fs::File::open(bin.join(format!("{stem}.pdb"))).expect("pdb")).expect("pdb");
        let map = pdb.address_map().unwrap();
        let syms = pdb.global_symbols().unwrap();
        let (mut by_name, mut by_rva) = (HashMap::new(), HashMap::new());
        let mut it = syms.iter();
        while let Some(s) = it.next().unwrap() {
            if let Ok(pdb::SymbolData::Public(p)) = s.parse() {
                let rva = p.offset.to_rva(&map).map(|r| r.0).unwrap_or(0);
                let n = p.name.to_string().into_owned();
                if p.function {
                    by_rva.entry(rva).or_insert_with(|| n.clone());
                }
                by_name.insert(n, rva);
            }
        }
        Image { by_name, by_rva, exe: std::fs::read(bin.join(format!("{stem}.exe"))).expect("exe") }
    }

    /// The function a vtable slot points at, read from the exe file.
    fn slot(&self, vtable: &str, slot: usize) -> Option<String> {
        use object::{Object, ObjectSection};
        let pe = object::read::pe::PeFile64::parse(&*self.exe).ok()?;
        let base = pe.relative_address_base();
        let rva = *self.by_name.get(vtable)? as u64 + slot as u64 * 8;
        let sec = pe.sections().find(|s| (s.address() - base..s.address() - base + s.size()).contains(&rva))?;
        let off = (rva - (sec.address() - base)) as usize;
        let ptr = u64::from_le_bytes(sec.data().ok()?.get(off..off + 8)?.try_into().ok()?);
        self.by_rva.get(&(ptr.wrapping_sub(base) as u32)).cloned()
    }

    /// Raw code bytes at `sym`, read from the exe file.
    fn bytes_at(&self, sym: &str, len: usize) -> Option<Vec<u8>> {
        self.bytes_at_rva(*self.by_name.get(sym)? as u64, len)
    }

    fn bytes_at_rva(&self, rva: u64, len: usize) -> Option<Vec<u8>> {
        use object::{Object, ObjectSection};
        let pe = object::read::pe::PeFile64::parse(&*self.exe).ok()?;
        let base = pe.relative_address_base();
        let sec = pe.sections().find(|s| (s.address() - base..s.address() - base + s.size()).contains(&rva))?;
        let off = (rva - (sec.address() - base)) as usize;
        Some(sec.data().ok()?.get(off..off + len)?.to_vec())
    }
}

fn short(name: &str) -> String {
    msvc_demangler::demangle(name, msvc_demangler::DemangleFlags::NAME_ONLY).unwrap_or_else(|_| name.to_string())
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let bin = std::path::PathBuf::from(&a[1]).join("ShooterGame").join("Binaries").join("Win64");
    let mut bad = 0;
    let mut check = |ok: bool, what: String| {
        bad += !ok as usize;
        println!("{} {what}", if ok { "ok  " } else { "BAD " });
    };
    for stem in ["ShooterGame", "ShooterGameServer"] {
        let img = Image::load(&bin, stem);
        let missing: Vec<&str> = NEEDED.iter().copied().filter(|n| !img.by_name.contains_key(*n)).collect();
        check(missing.is_empty(), format!("{stem}: {} of {} benchmark symbols {missing:?}", NEEDED.len() - missing.len(), NEEDED.len()));
        let tick = ["??_7UShooterEngine@@6BUObject@@@", "??_7UGameEngine@@6BUObject@@@"]
            .iter()
            .find_map(|vt| (0..512).find(|&i| img.slot(vt, i).as_deref() == Some("?Tick@UGameEngine@@UEAAXM_N@Z")).map(|i| format!("{vt} slot {i}")));
        check(tick.is_some(), format!("{stem}: UGameEngine::Tick at {}", tick.unwrap_or_else(|| "<not found>".into())));
        // loadfix.rs: one AddUnique to GObjLoaded in CreateExport, and a plain Emplace to point it at.
        let loads = (|| {
            let f = *img.by_name.get("?CreateExport@ULinkerLoad@@AEAAPEAVUObject@@H@Z")?;
            let list = *img.by_name.get("?GObjLoaded@@3V?$TArray@PEAVUObject@@V?$TSizedDefaultAllocator@$0CA@@@@@A")?;
            let len = img.by_rva.keys().copied().filter(|&r| r > f).min().map_or(0x1000, |r| (r - f) as usize).min(0x4000);
            let adds = call_sites::adds_to(&img.bytes_at("?CreateExport@ULinkerLoad@@AEAAPEAVUObject@@H@Z", len)?, f as usize, list as usize);
            let names: Vec<String> = adds.iter().map(|a| img.by_rva.get(&(a.target as u32)).map_or("?".into(), |n| short(n))).collect();
            Some(names)
        })()
        .unwrap_or_default();
        let unique = loads.iter().filter(|n| n.contains("AddUniqueImpl")).count();
        check(unique == 1 && loads.iter().any(|n| n.contains("Emplace")), format!("{stem}: map-load fix finds CreateExport's adds to GObjLoaded: {loads:?}"));
        if stem == "ShooterGame" {
            let vmissing: Vec<&str> = CLIENT_VULKAN_NEEDED.iter().copied().filter(|n| !img.by_name.contains_key(*n)).collect();
            check(
                vmissing.is_empty(),
                format!("{stem}: {} of {} Vulkan/instancing/timer symbols {vmissing:?}", CLIENT_VULKAN_NEEDED.len() - vmissing.len(), CLIENT_VULKAN_NEEDED.len()),
            );
            for (s, want) in [(game::slot::APlayerController_ConsoleCommand, "?ConsoleCommand@AShooterPlayerController@@"), (game::slot::AController_SetControlRotation, "SetControlRotation@")] {
                let got = img.slot("??_7AShooterPlayerController@@6BAActor@@@", s).unwrap_or_default();
                check(got.contains(want), format!("{stem}: AShooterPlayerController slot {s}: {}", short(&got)));
            }
            let cmissing: Vec<&str> = CLIENT_CPUFIX_NEEDED.iter().copied().filter(|n| !img.by_name.contains_key(*n)).collect();
            check(
                cmissing.is_empty(),
                format!("{stem}: {} of {} cpufix symbols {cmissing:?}", CLIENT_CPUFIX_NEEDED.len() - cmissing.len(), CLIENT_CPUFIX_NEEDED.len()),
            );
            // modsync.rs: the default online subsystem and, in each subsystem's vtable,
            // the two Workshop methods it finds there by address.
            check(img.by_name.contains_key("?Get@IOnlineSubsystem@@SAPEAV1@AEBVFName@@@Z"), format!("{stem}: modsync IOnlineSubsystem::Get"));
            for vt in ["??_7FSteamEOSCompositeSubsystem@@6BIOnlineSubsystem@@@", "??_7FOnlineSubsystemSteam@@6BIOnlineSubsystem@@@"] {
                let names: Vec<String> = (0..64).filter_map(|i| img.slot(vt, i)).collect();
                let has = |m: &str| names.iter().any(|n| n.contains(m));
                check(has("?SubscribeAndInstall@") && has("?GetModInstallStatus@"), format!("{stem}: modsync {vt} holds SubscribeAndInstall + GetModInstallStatus"));
            }
            // `-arkheadless`: the branch it patches, and the null renderer's tables it wraps
            // are as long as the D3D11 ones the wrappers were generated from.
            let at = |n: &str| img.by_name.get(n).copied();
            let branch = (|| {
                let rhi_init = at("?RHIInit@@YAX_N@Z")?;
                let code = img.bytes_at("?RHIInit@@YAX_N@Z", 0x60)?;
                rhi_init::find_null_branch(&code, rhi_init, at("?GIsConsoleServer@@3_NA")?, at("?InitNullRHI@@YAXXZ")?)
            })();
            check(branch.is_some(), format!("{stem}: headless RHIInit null-renderer branch at {branch:x?}"));
            for spawn in [
                "?ServerRequestRespawnAtPoint@AShooterPlayerController@@QEAAXHH@Z",
                "?ServerRequestCreateNewPlayer@AShooterPlayerState@@QEAAXUFPrimalPlayerCharacterConfigStructReplicated@@@Z",
                "?Malloc@FMemory@@SAPEAX_KI@Z",
                "?GetNetMode@AActor@@QEBA?AW4ENetMode@@XZ",
                "?FindFunction@UObject@@QEBAPEAVUFunction@@VFName@@@Z",
                "?SHOOTERGAME_ServerRequestRespawnAtPoint@@3VFName@@A",
                "?SHOOTERGAME_ServerRequestCreateNewPlayer@@3VFName@@A",
            ] {
                check(at(spawn).is_some(), format!("{stem}: `spawn` step's {}", short(spawn)));
            }
            let flag = (|| {
                let code = img.bytes_at("?InitNullRHI@@YAXXZ", 0x200)?;
                rhi_init::find_null_flag_store(&code, at("?InitNullRHI@@YAXXZ")?, at("?GUsingNullRHI@@3_NA")?)
            })();
            check(flag.is_some(), format!("{stem}: headless InitNullRHI GUsingNullRHI store at {flag:x?}"));
            for f in [
                "?LockVertexBuffer_RenderThread@FDynamicRHI@@UEAAPEAXAEAVFRHICommandListImmediate@@PEAVFRHIVertexBuffer@@IIW4EResourceLockMode@@@Z",
                "?LockIndexBuffer_RenderThread@FDynamicRHI@@UEAAPEAXAEAVFRHICommandListImmediate@@PEAVFRHIIndexBuffer@@IIW4EResourceLockMode@@@Z",
            ] {
                let skip = (|| rhi_init::find_check_skip(&img.bytes_at(f, 0x400)?, 1790, at("?AssertFailed@FDebug@@SAXPEBD0HPEB_WZZ")?, at(f)?))();
                check(skip.is_some(), format!("{stem}: headless double-lock check in {} at +{skip:x?}", short(f)));
            }
            // Where each null table ends. FDynamicRHI's is cut where the command-context
            // table starts (as `headless::install` does), and must not be longer than the
            // generated wrappers; the command-context one is followed by another class's
            // table, which opens with its deleting destructor (`??_G`/`??_E`).
            let (dyn_vt, ctx_vt) = ("??_7FNullDynamicRHI@@6BFDynamicRHI@@@", "??_7FNullDynamicRHI@@6BIRHICommandContext@@@");
            let slots = rhi_slots();
            let dyn_len = at(dyn_vt).zip(at(ctx_vt)).map_or(0, |(d, c)| ((c - d) / 8) as usize);
            check(dyn_len > 0 && dyn_len <= slots[0], format!("{stem}: {} wraps {dyn_len} of {} generated slots", short(dyn_vt), slots[0]));
            let next = img.slot(ctx_vt, slots[1]).unwrap_or_default();
            check(
                next.starts_with("??_G") || next.starts_with("??_E"),
                format!("{stem}: {} wraps {} slots (next table opens with {})", short(ctx_vt), slots[1], short(&next)),
            );
            for &(sym, want) in CLIENT_CPUFIX_PROLOGUES {
                let got = img.bytes_at(sym, want.len());
                check(got.as_deref() == Some(want), format!("{stem}: cpufix prologue ({}B) {}", want.len(), short(sym)));
            }
            for (slot, want) in [(3usize, "?StartFrame@FTickTaskManager@@"), (5, "?RunTickGroup@FTickTaskManager@@"), (6, "?EndFrame@FTickTaskManager@@")] {
                let got = img.slot("??_7FTickTaskManager@@6B@", slot).unwrap_or_default();
                check(got.contains(want), format!("{stem}: FTickTaskManager slot {slot}: {}", short(&got)));
            }
            let slate_ok = (|| {
                let twac = at("?TickWindowAndChildren@FSlateApplication@@IEAAXV?$TSharedRef@VSWindow@@$0A@@@@Z")?;
                let prepass = at("?SlatePrepass@SWidget@@QEAAXXZ")?;
                let code = img.bytes_at("?TickWindowAndChildren@FSlateApplication@@IEAAXV?$TSharedRef@VSWindow@@$0A@@@@Z", 0x200)?;
                const TAIL: [u8; 12] = [0x48, 0x8b, 0x0e, 0x83, 0xb9, 0xf0, 0x02, 0x00, 0x00, 0x01, 0x75, 0x13];
                (0..code.len().saturating_sub(20)).find(|&i| {
                    code[i..i + 4] == [0x48, 0x8b, 0x0e, 0xe8]
                        && code[i + 8..i + 20] == TAIL
                        && (twac as usize + i + 8).wrapping_add_signed(i32::from_le_bytes(code[i + 4..i + 8].try_into().unwrap()) as isize) == prepass as usize
                })
            })();
            check(slate_ok.is_some(), format!("{stem}: SlatePrepass reorder site in TickWindowAndChildren at +{slate_ok:x?}"));
            // visfix.rs: FrustumCull SSE2 replacement, FetchVisibility zero-word skip, and 5x OcclusionHistory hash sites
            let visfix_syms = [
                "?IsDistanceCulled@FViewInfo@@QEAA_NMMMPEBVFPrimitiveSceneInfo@@@Z",
                "??$?2VFViewInfo@@V?$TSizedDefaultAllocator@$0CA@@@@@YAPEAX_KAEAV?$TArray@VFViewInfo@@V?$TSizedDefaultAllocator@$0CA@@@@@@Z",
                "?GetCachedScalabilityCVars@@YAAEBUFCachedSystemScalabilityCVars@@XZ",
                "?ParallelFor@@YAXHV?$TFunctionRef@$$A6AXH@Z@@_N@Z",
                "?ShouldUseThreadingForPerformance@FApp@@SA_NXZ",
                "?IsDetailMesh@FPrimitiveSceneProxy@@UEBA_NXZ",
                "?IsViewDependentMesh@FPrimitiveSceneProxy@@UEBA_NXZ",
                "??0FGroundClutterSceneProxy@@QEAA@PEAVUGroundClutterComponent@@W4Type@ERHIFeatureLevel@@@Z",
                "??1FGroundClutterSceneProxy@@UEAA@XZ",
                "?Rehash@?$TSet@VFPrimitiveOcclusionHistory@@UFPrimitiveOcclusionHistoryKeyFuncs@@VFDefaultSetAllocator@@@@AEBAXXZ",
                "??$Emplace@VFPrimitiveOcclusionHistory@@@?$TSet@VFPrimitiveOcclusionHistory@@UFPrimitiveOcclusionHistoryKeyFuncs@@VFDefaultSetAllocator@@@@QEAA?AVFSetElementId@@$$QEAVFPrimitiveOcclusionHistory@@PEA_N@Z",
                "?FindId@?$TSet@VFPrimitiveOcclusionHistory@@UFPrimitiveOcclusionHistoryKeyFuncs@@VFDefaultSetAllocator@@@@QEBA?AVFSetElementId@@UFPrimitiveOcclusionHistoryKey@@@Z",
            ];
            let vmiss: Vec<&str> = visfix_syms.iter().copied().filter(|n| !img.by_name.contains_key(*n)).collect();
            check(vmiss.is_empty(), format!("{stem}: {} of {} visfix symbols {vmiss:?}", visfix_syms.len() - vmiss.len(), visfix_syms.len()));
            // livemods.rs: client-side live mod install RPCs and LoadGameMods symbols
            let livemod_syms = [
                "?ClientRunLocalConsoleCommand_Implementation@AShooterPlayerController@@UEAAXAEBVFString@@_N@Z",
                "??_7AShooterPlayerController@@6BAActor@@@",
                "?ServerGlobalCommand@AShooterPlayerController@@QEAAXAEBVFString@@@Z",
                "?ServerCheat@ABasePlayerController@@QEAAXAEBVFString@@@Z",
                "?GEngine@@3PEAVUEngine@@EA",
                "?ActiveMods@FPackageName@@0V?$TArray@VFModInfo@@V?$TSizedDefaultAllocator@$0CA@@@@@A",
                "??4?$TArray@VFModInfo@@V?$TSizedDefaultAllocator@$0CA@@@@@QEAAAEAV0@AEBV0@@Z",
                "??1?$TArray@VFModInfo@@V?$TSizedDefaultAllocator@$0CA@@@@@QEAA@XZ",
                "?LoadGameMods@UShooterEngine@@UEAA_NAEBV?$TArray@VFModInfo@@V?$TSizedDefaultAllocator@$0CA@@@@@_N@Z",
                "?PostLoadedMods@UShooterEngine@@UEAAXXZ",
            ];
            let lmiss: Vec<&str> = livemod_syms.iter().copied().filter(|n| !img.by_name.contains_key(*n)).collect();
            check(lmiss.is_empty(), format!("{stem}: {} of {} livemods symbols {lmiss:?}", livemod_syms.len() - lmiss.len(), livemod_syms.len()));
            let convert_slot = img.slot("??_7FOnlineSubsystemSteam@@6BIOnlineSubsystem@@@", 2).unwrap_or_default();
            check(convert_slot.contains("ConvertIdsToModInfos"), format!("{stem}: FOnlineSubsystemSteam slot 2: {}", short(&convert_slot)));
            // steamjoin hooks in bench.rs: GameServerChangeRequested callback vtable & InviteAccepted::Finalize
            let gscr_slot2 = img.slot("??_7?$CCallback@VFOnlineAsyncTaskManagerSteam@@UGameServerChangeRequested_t@@$0A@@@6B@", 2).unwrap_or_default();
            check(gscr_slot2.contains("GetCallbackSizeBytes"), format!("{stem}: CCallback<GameServerChangeRequested_t> slot 2: {}", short(&gscr_slot2)));
            let evia_slot2 = img.slot("??_7FOnlineAsyncEventSteamInviteAccepted@@6B@", 2).unwrap_or_default();
            check(evia_slot2.contains("Finalize@FOnlineAsyncEventSteamInviteAccepted"), format!("{stem}: FOnlineAsyncEventSteamInviteAccepted slot 2: {}", short(&evia_slot2)));
            let vis_prologues: [(&str, u64, &[u8], &str); 4] = [
                ("?IsDistanceCulled@FViewInfo@@QEAA_NMMMPEBVFPrimitiveSceneInfo@@@Z", 0xE0, &[0x4c, 0x8b, 0xdc, 0x53, 0x48, 0x83, 0xec, 0x70, 0x80, 0x3d, 0x75, 0xae, 0x27, 0x01, 0x00], "FrustumCull"),
                ("??$?2VFViewInfo@@V?$TSizedDefaultAllocator@$0CA@@@@@YAPEAX_KAEAV?$TArray@VFViewInfo@@V?$TSizedDefaultAllocator@$0CA@@@@@@Z", 0x13E0, &[0x4c, 0x8b, 0xdc, 0x55, 0x56, 0x49, 0x8d, 0xab, 0x88, 0xfe, 0xff, 0xff, 0x48, 0x81, 0xec, 0x68, 0x02, 0x00, 0x00], "FetchVisibilityForPrimitives_Range<false>"),
                ("??0FGroundClutterSceneProxy@@QEAA@PEAVUGroundClutterComponent@@W4Type@ERHIFeatureLevel@@@Z", 0, &[0x48, 0x89, 0x5c, 0x24, 0x08, 0x48, 0x89, 0x6c, 0x24, 0x10, 0x48, 0x89, 0x74, 0x24, 0x18, 0x48, 0x89, 0x7c, 0x24, 0x20], "FGroundClutterSceneProxy::ctor"),
                ("??1FGroundClutterSceneProxy@@UEAA@XZ", 0, &[0x48, 0x89, 0x5c, 0x24, 0x08, 0x48, 0x89, 0x74, 0x24, 0x10, 0x57, 0x48, 0x83, 0xec, 0x20], "FGroundClutterSceneProxy::dtor"),
            ];
            for (sym, off, want, label) in vis_prologues {
                let got = at(sym).and_then(|r| img.bytes_at_rva(r as u64 + off, want.len()));
                check(got.as_deref() == Some(want), format!("{stem}: visfix prologue ({}B) {label}", want.len()));
            }
            let occ_sites: [(&str, u64, &[u8], &str); 5] = [
                ("?Rehash@?$TSet@VFPrimitiveOcclusionHistory@@UFPrimitiveOcclusionHistoryKeyFuncs@@VFDefaultSetAllocator@@@@AEBAXXZ", 0x10d, &[0x41, 0xc1, 0xe9, 0x14], "Rehash"),
                ("??$Emplace@VFPrimitiveOcclusionHistory@@@?$TSet@VFPrimitiveOcclusionHistory@@UFPrimitiveOcclusionHistoryKeyFuncs@@VFDefaultSetAllocator@@@@QEAA?AVFSetElementId@@$$QEAVFPrimitiveOcclusionHistory@@PEA_N@Z", 0x127, &[0xc1, 0xea, 0x14], "Emplace"),
                ("?FindId@?$TSet@VFPrimitiveOcclusionHistory@@UFPrimitiveOcclusionHistoryKeyFuncs@@VFDefaultSetAllocator@@@@QEBA?AVFSetElementId@@UFPrimitiveOcclusionHistoryKey@@@Z", 0x29, &[0x41, 0xc1, 0xe9, 0x14], "FindId"),
                ("??$?2VFViewInfo@@V?$TSizedDefaultAllocator@$0CA@@@@@YAPEAX_KAEAV?$TArray@VFViewInfo@@V?$TSizedDefaultAllocator@$0CA@@@@@@Z", 0x590, &[0xc1, 0xea, 0x14], "FetchVis<true>"),
                ("??$?2VFViewInfo@@V?$TSizedDefaultAllocator@$0CA@@@@@YAPEAX_KAEAV?$TArray@VFViewInfo@@V?$TSizedDefaultAllocator@$0CA@@@@@@Z", 0x17a5, &[0xc1, 0xea, 0x14], "FetchVis<false>"),
            ];
            let mut occ_ok = 0usize;
            for (sym, off, want, _label) in occ_sites {
                if at(sym).and_then(|r| img.bytes_at_rva(r as u64 + off, want.len())).as_deref() == Some(want) {
                    occ_ok += 1;
                }
            }
            check(occ_ok == 5, format!("{stem}: visfix PrimitiveOcclusionHistorySet hash sites ({occ_ok}/5)"));
            let cvar_leaf_prologues: [(&str, &[u8], &str); 7] = [
                ("?GetValueOnRenderThread@?$TConsoleVariableData@M@@QEBAMXZ", &[0x40, 0x53, 0x48, 0x83, 0xec, 0x20, 0x48, 0x83, 0x3d, 0xca, 0x03, 0x0c, 0x02, 0x00, 0x48, 0x8b], "CVar<float>::GetValueOnRenderThread"),
                ("?GetValueOnRenderThread@?$TConsoleVariableData@H@@QEBAHXZ", &[0x40, 0x53, 0x48, 0x83, 0xec, 0x20, 0x48, 0x83, 0x3d, 0xfa, 0x82, 0x50, 0x02, 0x00, 0x48, 0x8b], "CVar<int>::GetValueOnRenderThread"),
                ("?GetValueOnGameThread@?$TConsoleVariableData@M@@QEBAMXZ", &[0x48, 0x89, 0x4c, 0x24, 0x08, 0x48, 0x83, 0xec, 0x38, 0xe8, 0x92, 0xc2, 0xee, 0x00, 0x0f, 0xb6], "CVar<float>::GetValueOnGameThread"),
                ("?GetValueOnGameThread@?$TConsoleVariableData@H@@QEBAHXZ", &[0x40, 0x53, 0x48, 0x83, 0xec, 0x20, 0x80, 0x3d, 0x13, 0x2c, 0xa5, 0x04, 0x00, 0x48, 0x8b, 0xd9], "CVar<int>::GetValueOnGameThread"),
                ("?IsInGameThread@@YA_NXZ", &[0x48, 0x83, 0xec, 0x28, 0x80, 0x3d, 0xe5, 0x5c, 0x97, 0x02, 0x00, 0x74, 0x23, 0xff, 0x15, 0xcd], "IsInGameThread"),
                ("?GetShadowIndex@?$TConsoleVariableData@M@@CAIXZ", &[0x48, 0x83, 0xec, 0x38, 0xe8, 0xf7, 0xc1, 0xee, 0x00, 0x0f, 0xb6, 0xc0, 0x85, 0xc0, 0x74, 0x0a], "CVar<float>::GetShadowIndex"),
                ("?GetValueOnAnyThread@?$TConsoleVariableData@H@@QEBAHXZ", &[0x48, 0x89, 0x5c, 0x24, 0x08, 0x57, 0x48, 0x83, 0xec, 0x20, 0x33, 0xdb, 0x48, 0x8b, 0xf9, 0x38], "CVar<int>::GetValueOnAnyThread"),
            ];
            let mut cvar_ok = 0usize;
            for (sym, want, _label) in cvar_leaf_prologues {
                if img.bytes_at(sym, want.len()).as_deref() == Some(want) {
                    cvar_ok += 1;
                }
            }
            let gt_globals_ok = [
                "?GIsGameThreadIdInitialized@@3_NA",
                "?GGameThreadId@@3IA",
                "?GSlateLoadingThreadId@@3IA",
            ].iter().all(|s| img.by_name.contains_key(*s));
            check(cvar_ok == 7 && gt_globals_ok, format!("{stem}: visfix CVar/TEB leaf getters ({cvar_ok}/7, globals={gt_globals_ok})"));
            // browserfix.rs: server browser symbols, vtables, and exact x64 prologues
            let browserfix_syms = [
                "?OnFoundSession@AShooterGameSession@@IEAAXXZ",
                "?FindSessions_Internal@UUI_ListSessions@@IEAAXXZ",
                "?OnFoundSession@UUI_ListSessions@@IEAAXXZ",
                "?RefreshSlotButtons@UUI_ListSessions@@QEAAXXZ",
                "?RemoveAllSlots@UUI_ListSessions@@IEAAXXZ",
                "?OnTextChanged@UUI_ListSessions@@QEAAXAEBVFText@@@Z",
                "?OnTextCommitted@UUI_ListSessions@@QEAAXAEBVFText@@W4Type@ETextCommit@@@Z",
                "?GetSessionResultFromData@UUI_ListSessions@@IEAA?AVFOnlineSessionSearchResult@@AEAUFShooterSessionData@@@Z",
                "??_7UUI_ListSessions@@6B@",
                "??_7UUI_ClusterServersListSessions@@6B@",
                "?AddToViewport@UUI_ListSessions@@UEAAXXZ",
                "?RemoveFromViewport@UUI_ListSessions@@UEAAXXZ",
                "?SlotButtonSelected@UUI_ListSessions@@UEAAXPEAVUWidget@@@Z",
                "??_7FOnlineSessionSteam@@6B@",
                "?AddToFavoritesList@FOnlineSessionSteam@@UEAAXVFString@@0H@Z",
                "?RemoveFromFavoritesList@FOnlineSessionSteam@@UEAAXVFString@@0H@Z",
                "?IsFavoriteServer@FOnlineSessionSteam@@UEAA_NVFString@@0H@Z",
                "__imp_SteamMatchmaking",
                "?RefreshSearchingTextBlock@UUI_ListSessions@@IEAAXXZ",
                "?CancelFindSessions@UUI_ListSessions@@IEAAXXZ",
                "?GetSelectedSearchType@UUI_ListSessions@@IEAA?AW4Type@EListSessionStatus@@XZ",
                "?GetSelectedSortType@UUI_ListSessions@@IEAA?AW4Type@EListSessionSort@@XZ",
                "?GetSelectedGameModeType@UUI_ListSessions@@IEAA?AW4Type@EListSessionPVE@@XZ",
                "?GetSearchResults@AShooterGameSession@@QEBAAEBV?$TArray@VFOnlineSessionSearchResult@@V?$TSizedDefaultAllocator@$0CA@@@@@XZ",
                "??0FOnlineSessionSearchResult@@QEAA@AEBV0@@Z",
                "?GetBuildUniqueId@@YAIXZ",
                "?GEngine@@3PEAVUEngine@@EA",
                "?GetGameUserSettings@UEngine@@QEAAPEAVUGameUserSettings@@XZ",
                "?Get@IOnlineSubsystem@@SAPEAV1@AEBVFName@@@Z",
                "??1?$TArray@VFString@@V?$TSizedDefaultAllocator@$0CA@@@@@QEAA@XZ",
                "?SetIsEnabled@UWidget@@QEAAX_N@Z",
                "?IsVisible@UWidget@@QEAA_NXZ",
                "?HasKeyboardFocus@UWidget@@QEBA_NXZ",
                "?IsChecked@UCheckBox@@QEBA_NXZ",
                "?GetText@UEditableTextBox@@QEBA?AVFText@@XZ",
                "?ToString@FText@@QEBAAEBVFString@@XZ",
                "??1FText@@QEAA@XZ",
                "?SetString@UTextBlock@@QEAAXAEBVFString@@@Z",
                "?AddChild@UPanelWidget@@QEAAPEAVUPanelSlot@@PEAVUWidget@@@Z",
                "?ClearChildren@UPanelWidget@@QEAAXXZ",
                "?SetScrollOffset@UScrollBox@@QEAAXM@Z",
                "?GetScrollOffset@UScrollBox@@QEAAMXZ",
                "?GetScrollMax@UScrollBox@@QEAAMXZ",
                "?GetScrollContentSize@UScrollBox@@QEAA?AUFVector2D@@XZ",
                "?StaticClass@UDataListEntryButton_ListSession@@SAPEAVUClass@@XZ",
                "?IsChildOf@UStruct@@QEBA_NPEBV1@@Z",
                "??$CreateWidget@VUDataListEntryButton_ListSession@@@@YAPEAVUDataListEntryButton_ListSession@@PEAVUWorld@@PEAVUClass@@@Z",
                "?InitializeMe@UDataListEntryButton_ListSession@@QEAAXXZ",
                "?SetParentScrollBox@UDataListEntryButton_ListSession@@QEAAXPEAVUScrollBox@@@Z",
                "?SetLastJoinedSession@UDataListEntryButton_ListSession@@QEAAX_N@Z",
                "?SetShowBuildColumn@UDataListEntryButton_ListSession@@QEAAX_N@Z",
                "?UpdateButton@UDataListEntryButton_ListSession@@QEAAXXZ",
                "??4FShooterSessionData@@QEAAAEAU0@AEBU0@@Z",
                "??0FShooterSessionData@@QEAA@AEBU0@@Z",
                "??1FShooterSessionData@@QEAA@XZ",
                "?DestructAndFreeItems@?$TIndirectArray@VFSlot@SScrollBox@@V?$TSizedDefaultAllocator@$0CA@@@@@AEAAXXZ",
                "?Empty@?$TSet@VFString@@U?$DefaultKeyFuncs@VFString@@$0A@@@VFDefaultSetAllocator@@@@QEAAXH@Z",
                "??$Emplace@AEBVFString@@@?$TSet@VFString@@U?$DefaultKeyFuncs@VFString@@$0A@@@VFDefaultSetAllocator@@@@QEAA?AVFSetElementId@@AEBVFString@@PEA_N@Z",
                "??$__Internal_AddDynamic@VUAllClustersInventory@@@?$TBaseDynamicMulticastDelegate_ThreeParams@X_NAEBVFString@@_NUFWeakObjectPtr@@@@QEAAXPEAVUAllClustersInventory@@P81@EAAX_NAEBVFString@@1@Z2@Z",
                "?Malloc@FMemory@@SAPEAX_KI@Z",
                "?Free@FMemory@@SAXPEAX@Z",
            ];
            let bmiss: Vec<&str> = browserfix_syms.iter().copied().filter(|n| !img.by_name.contains_key(*n)).collect();
            check(
                bmiss.is_empty(),
                format!("{stem}: {} of {} browserfix symbols {bmiss:?}", browserfix_syms.len() - bmiss.len(), browserfix_syms.len()),
            );
            let browser_prologues: [(&str, &[u8]); 8] = [
                ("?OnFoundSession@AShooterGameSession@@IEAAXXZ", &[0x48, 0x89, 0x4c, 0x24, 0x08, 0x56, 0x57, 0x48, 0x81, 0xec, 0x48, 0x0a, 0x00, 0x00]),
                ("?FindSessions_Internal@UUI_ListSessions@@IEAAXXZ", &[0x48, 0x89, 0x4c, 0x24, 0x08, 0x48, 0x81, 0xec, 0xe8, 0x01, 0x00, 0x00, 0x48, 0x8b, 0x84, 0x24, 0xf0, 0x01, 0x00, 0x00]),
                ("?OnFoundSession@UUI_ListSessions@@IEAAXXZ", &[0x48, 0x89, 0x4c, 0x24, 0x08, 0x48, 0x81, 0xec, 0x78, 0x06, 0x00, 0x00, 0x48, 0x8b, 0x8c, 0x24, 0x80, 0x06, 0x00, 0x00]),
                ("?RefreshSlotButtons@UUI_ListSessions@@QEAAXXZ", &[0x48, 0x89, 0x4c, 0x24, 0x08, 0x56, 0x57, 0x48, 0x81, 0xec, 0xd8, 0x07, 0x00, 0x00]),
                ("?RemoveAllSlots@UUI_ListSessions@@IEAAXXZ", &[0x48, 0x89, 0x4c, 0x24, 0x08, 0x48, 0x83, 0xec, 0x58, 0xc7, 0x44, 0x24, 0x30, 0x00, 0x00, 0x00, 0x00]),
                ("?OnTextChanged@UUI_ListSessions@@QEAAXAEBVFText@@@Z", &[0x48, 0x89, 0x54, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08, 0x48, 0x81, 0xec, 0x28, 0x02, 0x00, 0x00]),
                ("?OnTextCommitted@UUI_ListSessions@@QEAAXAEBVFText@@W4Type@ETextCommit@@@Z", &[0x44, 0x89, 0x44, 0x24, 0x18, 0x48, 0x89, 0x54, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08, 0x48, 0x83, 0xec, 0x28]),
                ("?GetSessionResultFromData@UUI_ListSessions@@IEAA?AVFOnlineSessionSearchResult@@AEAUFShooterSessionData@@@Z", &[0x4c, 0x89, 0x44, 0x24, 0x18, 0x48, 0x89, 0x54, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08]),
            ];
            let mut bp_ok = 0usize;
            for (sym, want) in browser_prologues {
                if img.bytes_at(sym, want.len()).as_deref() == Some(want) {
                    bp_ok += 1;
                }
            }
            check(bp_ok == 8, format!("{stem}: browserfix x64 prologues ({bp_ok}/8)"));
            // browserfix fix 9 (our servers first): the hooks find Tick and CreateQuery by
            // address among the first 16 slots of the server-list task's vtable.
            let fs_vt = "??_7FOnlineAsyncTaskSteamFindServers@@6BFOnlineAsyncTaskSteam@@@";
            let fs_slots: Vec<String> = (0..16).filter_map(|i| img.slot(fs_vt, i)).collect();
            let fs_ok = [
                "?Tick@FOnlineAsyncTaskSteamFindServerBase@@UEAAXXZ",
                "?CreateQuery@FOnlineAsyncTaskSteamFindServerBase@@UEAAXPEAPEAUMatchMakingKeyValuePair_t@@AEAH@Z",
            ]
            .iter()
            .all(|f| fs_slots.iter().any(|s| s == f))
                && img.by_name.contains_key("?ParseSearchResult@FOnlineAsyncTaskSteamFindServerBase@@QEAAXPEAVgameserveritem_t@@@Z");
            check(fs_ok, format!("{stem}: server-list task Tick/CreateQuery in its vtable, ParseSearchResult present"));
            // fix 10 (servers asked as the list scrolls): Steam's per-server answers, found by
            // address in the task's ISteamMatchmakingServerListResponse table.
            let resp_vt = "??_7FOnlineAsyncTaskSteamFindServers@@6BISteamMatchmakingServerListResponse@@@";
            let resp_slots: Vec<String> = (0..3).filter_map(|i| img.slot(resp_vt, i)).collect();
            let resp_ok = [
                "?ServerResponded@FOnlineAsyncTaskSteamFindServerBase@@UEAAXPEAXH@Z",
                "?ServerFailedToRespond@FOnlineAsyncTaskSteamFindServerBase@@UEAAXPEAXH@Z",
            ]
            .iter()
            .all(|f| resp_slots.iter().any(|s| s == f));
            check(resp_ok, format!("{stem}: server-list answers (ServerResponded/FailedToRespond) in their vtable"));
            // vis_oracle: unified 5-domain `[!CanSee] -> Zero Work` symbols, vtables, and exact x64 prologues
            let oracle_syms = [
                "?TickComponent@USkeletalMeshComponent@@UEAAXMW4ELevelTick@@PEAUFActorComponentTickFunction@@@Z",
                "?SendRenderDynamicData_Concurrent@USkinnedMeshComponent@@MEAAXXZ",
                "??_7FSkeletalMeshComponentPreClothTickFunction@@6B@",
                "?ExecuteTick@FSkeletalMeshComponentPreClothTickFunction@@UEAAXMW4ELevelTick@@W4Type@ENamedThreads@@AEBV?$TRefCountPtr@VFGraphEvent@@@@@Z",
                "?UpdateIK@APrimalCharacter@@UEAAXXZ",
                "?UpdateIK@APrimalDinoCharacter@@MEAAXXZ",
                "??_7APrimalCharacter@@6BAActor@@@",
                "??_7AShooterCharacter@@6BAActor@@@",
                "??_7APrimalDinoCharacter@@6BAActor@@@",
                "?UpdateStencilValues@APrimalCharacter@@UEAAXXZ",
                "?DrawDinoFloatingHUD@APrimalDinoCharacter@@UEAAXPEAVAShooterHUD@@_N@Z",
                "?TickComponent@UCharacterMovementComponent@@UEAAXMW4ELevelTick@@PEAUFActorComponentTickFunction@@@Z",
                "?TickComponent@UParticleSystemComponent@@UEAAXMW4ELevelTick@@PEAUFActorComponentTickFunction@@@Z",
                "?SendRenderDynamicData_Concurrent@UParticleSystemComponent@@MEAAXXZ",
                "?GatherShadowPrimitives@FSceneRenderer@@IEAAXAEBV?$TArray@PEAVFProjectedShadowInfo@@VSceneRenderingAllocator@@@@0_N@Z",
                "?GetWantedMips@FStreamingHandlerTextureStatic@@UEAA?AVFFloatMipLevel@@AEAUFStreamingManagerTexture@@AEAUFStreamingTexture@@AEAM@Z",
                "?StaticClass@APrimalCharacter@@SAPEAVUClass@@XZ",
                "?GUsingNullRHI@@3_NA",
            ];
            let omiss: Vec<&str> = oracle_syms.iter().copied().filter(|n| !img.by_name.contains_key(*n)).collect();
            check(
                omiss.is_empty(),
                format!("{stem}: {} of {} vis_oracle symbols {omiss:?}", oracle_syms.len() - omiss.len(), oracle_syms.len()),
            );
            let oracle_prologues: [(&str, &[u8]); 9] = [
                ("?TickComponent@USkeletalMeshComponent@@UEAAXMW4ELevelTick@@PEAUFActorComponentTickFunction@@@Z", &[0x44, 0x89, 0x44, 0x24, 0x18, 0x53, 0x57, 0x41, 0x55, 0x48, 0x81, 0xec, 0x80, 0x00, 0x00, 0x00]),
                ("?SendRenderDynamicData_Concurrent@USkinnedMeshComponent@@MEAAXXZ", &[0x40, 0x53, 0x48, 0x83, 0xec, 0x50, 0xf6, 0x81, 0xc8, 0x00, 0x00, 0x00, 0x01, 0x48, 0x8b, 0xd9]),
                ("?TickComponent@UCharacterMovementComponent@@UEAAXMW4ELevelTick@@PEAUFActorComponentTickFunction@@@Z", &[0x40, 0x55, 0x56, 0x57, 0x41, 0x56, 0x48, 0x8d, 0xac, 0x24, 0xd8, 0xfe, 0xff, 0xff, 0x48, 0x81, 0xec, 0x28, 0x02, 0x00, 0x00]),
                ("?TickComponent@UParticleSystemComponent@@UEAAXMW4ELevelTick@@PEAUFActorComponentTickFunction@@@Z", &[0x40, 0x55, 0x53, 0x41, 0x55, 0x41, 0x57, 0x48, 0x8d, 0x6c, 0x24, 0xc1, 0x48, 0x81, 0xec, 0xf8, 0x00, 0x00, 0x00]),
                ("?SendRenderDynamicData_Concurrent@UParticleSystemComponent@@MEAAXXZ", &[0x40, 0x53, 0x48, 0x83, 0xec, 0x20, 0x48, 0x83, 0xb9, 0x30, 0x08, 0x00, 0x00, 0x00, 0x48, 0x8b, 0xd9]),
                ("?DrawDinoFloatingHUD@APrimalDinoCharacter@@UEAAXPEAVAShooterHUD@@_N@Z", &[0x44, 0x88, 0x44, 0x24, 0x18, 0x48, 0x89, 0x54, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08, 0x56, 0x57]),
                ("?GatherShadowPrimitives@FSceneRenderer@@IEAAXAEBV?$TArray@PEAVFProjectedShadowInfo@@VSceneRenderingAllocator@@@@0_N@Z", &[0x44, 0x88, 0x4c, 0x24, 0x20, 0x4c, 0x89, 0x44, 0x24, 0x18, 0x48, 0x89, 0x54, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08]),
                ("?GetWantedMips@FStreamingHandlerTextureStatic@@UEAA?AVFFloatMipLevel@@AEAUFStreamingManagerTexture@@AEAUFStreamingTexture@@AEAM@Z", &[0x48, 0x8b, 0xc4, 0x55, 0x57, 0x41, 0x55, 0x41, 0x56, 0x48, 0x81, 0xec, 0x08, 0x01, 0x00, 0x00]),
                ("?UpdateStencilValues@APrimalCharacter@@UEAAXXZ", &[0x48, 0x89, 0x4c, 0x24, 0x08, 0x48, 0x81, 0xec, 0xe8, 0x01, 0x00, 0x00, 0x0f, 0xb6, 0x05, 0x09, 0xfd, 0x66, 0x04]),
            ];
            let mut op_ok = 0usize;
            for (sym, want) in oracle_prologues {
                if img.bytes_at(sym, want.len()).as_deref() == Some(want) {
                    op_ok += 1;
                }
            }
            check(op_ok == 9, format!("{stem}: vis_oracle x64 prologues ({op_ok}/9)"));
            let pc_slot = img.slot("??_7FSkeletalMeshComponentPreClothTickFunction@@6B@", 1).unwrap_or_default();
            check(pc_slot.contains("ExecuteTick@FSkeletalMeshComponentPreClothTickFunction"), format!("{stem}: PreClothTick slot 1: {}", short(&pc_slot)));
            for (vt, want) in [
                ("??_7APrimalCharacter@@6BAActor@@@", "?UpdateIK@APrimalCharacter@@UEAAXXZ"),
                ("??_7AShooterCharacter@@6BAActor@@@", "?UpdateIK@APrimalCharacter@@UEAAXXZ"),
                ("??_7APrimalDinoCharacter@@6BAActor@@@", "?UpdateIK@APrimalDinoCharacter@@MEAAXXZ"),
            ] {
                let got = img.slot(vt, 589).unwrap_or_default();
                check(got == want, format!("{stem}: {vt} slot 589: {}", short(&got)));
            }
        }
    }
    for f in &a[2..] {
        let r = std::fs::read_to_string(f).map_err(|e| e.to_string()).and_then(|t| bench_script::parse(&t));
        check(r.is_ok(), format!("{f}: {}", r.map(|s| format!("{} steps", s.len())).unwrap_or_else(|e| e)));
    }
    std::process::exit(bad as i32);
}
