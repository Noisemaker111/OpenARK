// The native Rust ASE server's module list (Stage 88) as name rules over the stock server's functions,
// so the same table sizes the rewrite from the PDB (every function the game has: `pdbscan <pdb>
// modules --funcs`) and from coverage (every function a session runs: `openark vps coverage`).
// Order matters: the first rule whose pattern matches a function name owns it.

export interface ServerModule {
  id: string;
  /** What the native server must do 1:1 for this module. */
  label: string;
  /** Client-only work a dedicated server never needs (the stock server still runs some at boot). */
  clientOnly?: boolean;
  re: RegExp;
}

const m = (id: string, label: string, re: RegExp, clientOnly = false): ServerModule => ({ id, label, re, ...(clientOnly ? { clientOnly } : {}) });

export const SERVER_MODULES: ServerModule[] = [
  m("reflection-gen", "generated reflection glue (UHT: class/struct/function registration)", /Z_Construct_|StaticRegisterNatives|::StaticClass$|GetPrivateStaticClass|__DefaultConstructor|InternalConstructor|__VTableCtorCaller|CompiledInDefer|TCppStructOps|AutoInitializeRegistrants|StaticGetBaseStructure/),
  m("net", "network: packets, channels, bunches, NetGUIDs, property replication, RPCs, relevancy", /UNetDriver|UNetConnection|UIpNetDriver|UIpConnection|UChannel|UActorChannel|UControlChannel|UVoiceChannel|FRepLayout|FObjectReplicator|FRepState|FRepChangedPropertyTracker|UPackageMap|FNetGUIDCache|FNetFieldExport|FBitWriter|FBitReader|FNetBitWriter|FNetBitReader|FInBunch|FOutBunch|FNetworkGUID|NetSerialize|FNetControlMessage|ReplicateActor|IsNetRelevantFor|GetLifetimeReplicatedProps|PreReplication|ReplicateSubobjects|::OnRep_|FRepMovement|FVector_NetQuantize|FUniqueNetIdRepl|SendBunch|ReceivedPacket|LowLevelSend|TickDispatch|TickFlush|ClassNetCache|FFieldNetCache|NetDriver|FInternetAddr|FSocket|ISocketSubsystem|ark_net_fast/),
  m("rpc-impl", "game RPC bodies (Server*/Client*/Multicast*_Implementation, _Validate)", /_Implementation$|_Validate$/),
  m("bpvm", "Blueprint VM and the Kismet libraries cooked Blueprints call", /UObject::ProcessEvent|UObject::ProcessInternal|FFrame::|UObject::exec|UFunction::Invoke|CallFunction|ProcessContextOpcode|UKismet|UGameplayStatics|UBlueprintFunctionLibrary|UBlueprintGeneratedClass|FKismet|UBlueprint|UAnimBlueprintGeneratedClass|UTimelineComponent|FTimeline/),
  m("ai-nav", "AI and navigation: controllers, behavior trees, blackboards, paths, navmesh (Recast/Detour)", /UBehaviorTree|UBT[A-Z]|UBlackboard|FBlackboard|AAIController|UPathFollowing|UNavigationSystem|ANavigationData|ARecastNavMesh|FPImplRecastNavMesh|^dt[A-Z]|^rc[A-Z]|::dt[A-Z]|UNavigation|FNavigation|UEnvQuery|UAIPerception|UPawnSensing|UCrowdManager|UNavMovementComponent|FNavMesh|UAISystem|FAIMessage|UBrainComponent|PrimalDinoAIController|UPrimalAIState|ANavMesh|UNavArea|UNavLink|FRecast|NavOctree/),
  m("movement", "character and projectile movement (walk, fly, swim, floors, steps, root motion)", /UCharacterMovementComponent|UPawnMovementComponent|UMovementComponent|UProjectileMovementComponent|UFloatingPawnMovement|URotatingMovementComponent|UInterpToMovementComponent|FRootMotion|PrimalCharacterMovement|FFindFloorResult|FSavedMove|FNetworkPredictionData/),
  m("anim", "animation: anim graphs, sequences (compressed keys), montages, notifies, bone transforms", /UAnim|FAnim|AnimNotify|USkeletalMeshComponent|USkinnedMeshComponent|USkeletalMesh|USkeleton|FReferenceSkeleton|BlendSpace|FBoneContainer|FA2|FCompactPose|FBlendedCurve|UMorphTarget|FSkeletalMesh|USkeletalMeshSocket|UPoseableMeshComponent|UAnimCompress|AEF\w*KeyLerp|AEFPerTrack|FAnimationRuntime|FAnimationUtils|FBoneReference|FSkelMesh/),
  m("physics", "physics: PhysX scene, bodies, collision queries, cooked collision", /physx::|^Px[A-Z]|::Px[A-Z]|^Sq::|^Gu::|^Sc::|^Bp::|^Dy::|^Cm::|NpScene|NpShape|NpRigid|FPhysScene|FBodyInstance|UBodySetup|UPhysicsAsset|FPhysicsAssetInstance|FConstraintInstance|UPhysicsConstraint|FCollisionShape|FCollisionQueryParams|FCollisionResponse|FHitResult|FOverlapResult|GeomSweep|GeomOverlap|GeomRaycast|RaycastSingle|RaycastMulti|LineTrace|Sweep(Single|Multi|Test)|Overlap(Single|Multi|Test|Any|Blocking)|APhysicsVolume|LandscapeHeightfieldCollision|LandscapeMeshCollision|FPhysX|PhysXFormats|USkeletalBodySetup|FKAggregateGeom|FKConvexElem|FKBoxElem|FKSphereElem|FKSphylElem|ConvexMesh|TriangleMesh|HeightField|UDestructible/),
  m("saves", "world, player and tribe saves (.ark, .arkprofile, .arktribe) and cluster transfers", /SaveWorld|LoadWorld|SaveToFile|LoadFromFile|UPrimalPlayerData|UPrimalTribeData|FPrimalPlayerData|FTribeData|ArkSave|SaveGame|PlayerDataSave|TribeDataSave|UploadedCharacter|ArkTributeData|FARKTributeData|ClusterData|USaveGame/),
  m("online", "Steam/EOS sessions, auth, server list, RCON, admin commands", /URCONServer|FRCON|OnlineSubsystem|FOnline|IOnline|Steam|FSteam|EOS|FEOS|AGameSession|AShooterGameSession|UShooterCheatManager|UCheatManager|FHttp|IHttp|curl_|BattlEye|FBattlEye|UVivox|Vivox/),
  m("client-ui", "HUD, UI, rendering, audio, particles, input (client side; a server needs none of it)", /AShooterHUD|AHUD|UUI_|UPrimalUI|Widget|FSlate|SWidget|SCompound|SPanel|STextBlock|FCanvas|UCanvas|FRHI|FRender|FShader|UMaterial|FMaterial|UTexture|FTexture|USoundBase|USoundCue|UAudioComponent|FAudio|UParticleSystem|FParticle|UFont|FSceneView|FScene\b|FPrimitiveSceneProxy|UInputComponent|UPlayerInput|FKey|UGameViewportClient|ULocalPlayer|FViewport|UMG|FSlateApplication|SViewport|UCameraComponent|APlayerCameraManager|ShooterPlayerCameraManager|UPostProcess|FPostProcess|ULightComponent|UDecal|UTextRender|UBillboard|UMovieScene|UMediaPlayer|FMovie|TrueSky|Oculus|FOculus|UInGameAdManager|Telemetry/, true),
  m("packages", "cooked packages: linker, async loading, tagged-property serialization, pak/file IO", /FLinkerLoad|ULinker|FArchive|FAsyncPackage|AsyncLoading|LoadPackage|StaticLoadObject|::Serialize\b|::Serialize$|FPackageFileSummary|FObjectExport|FObjectImport|SerializeTaggedProperties|FPropertyTag|FLinkerSave|SavePackage|FMemoryReader|FMemoryWriter|FBufferReader|FBufferArchive|FCompression|FPakFile|IPlatformFile|FFileManager|FPlatformFile|IFileHandle|FAsyncIOSystem|FArchiveAsync|FStreamable|UObjectLibrary|FAssetRegistry|FAssetData/),
  m("uobject", "object model: UObject, classes, properties, names, GC, CDOs, config", /UObject(Base|BaseUtility)?::|UClass::|UStruct::|UScriptStruct|UProperty|U\w+Property::|UFunction::|UEnum::|FName\b|FName::|FNameEntry|FUObjectArray|StaticConstructObject|StaticAllocateObject|StaticFindObject|FindObject|FObjectInitializer|FPostConstructInitializeProperties|CreateDefaultSubobject|GetDefaultObject|UPackage::|FObjectInstancingGraph|CollectGarbage|IncrementalPurgeGarbage|FArchiveRealtimeGC|FGCReferenceTokenStream|FReferenceCollector|FWeakObjectPtr|FLazyObjectPtr|FStringAssetReference|GConfig|FConfigFile|FConfigCacheIni|FConfigSection|::LoadConfig|::SaveConfig|ReloadConfig|UInterface|FScriptInterface|UDelegateFunction|FScriptDelegate|FMulticastScriptDelegate|UObjectRedirector|UMetaData/),
  m("world", "actor framework: world, levels, actors, components, spawning, ticking, timers", /AActor::|UActorComponent::|USceneComponent::|UPrimitiveComponent::|UStaticMeshComponent|UInstancedStaticMeshComponent|UHierarchicalInstancedStaticMesh|UFoliage|AInstancedFoliage|UShapeComponent|UBoxComponent|USphereComponent|UCapsuleComponent|UWorld::|ULevel::|ULevelStreaming|AWorldSettings|AGameMode::|AGameState::|APlayerController::|APlayerState::|APawn::|ACharacter::|AController::|AInfo::|FTickTaskManager|FTickTaskLevel|FTickFunction|FActorTickFunction|FActorComponentTickFunction|FTimerManager|FLatentActionManager|UEngine::|UGameEngine::|FEngineLoop|UGameInstance|FWorldContext|UChildActorComponent|FOctree|TOctree|FActorSpawnParameters|SpawnActor|DestroyActor|AVolume|ABrush|UModel|ULandscape|ALandscape|UStaticMesh::|AStaticMeshActor|AMatineeActor|UInterp|ATriggerBase|ATriggerVolume|UGameplayTagContainer|FGameplayTag|USceneCapture|AEmitter|ANote|ATargetPoint|APlayerStart|ADefaultPawn|ASpectatorPawn|UDamageType|FDamageEvent|FPointDamageEvent|FRadialDamageEvent|TakeDamage/),
  m("core", "core library: strings, containers, math, memory, threads, delegates, time, files", /FString|FCString|TCString|FText|TArray|TSet|TMap|TSparseArray|THashTable|TBitArray|TIndirectArray|TLinkedList|TQueue|TCircularBuffer|FMemory|FMalloc|FPlatform|FUnixPlatform|FLinuxPlatform|FGenericPlatform|FRunnable|FEvent|FCriticalSection|FScopeLock|FThreadSafeCounter|FMath|FVector|FRotator|FQuat|FMatrix|FTransform|FBox|FSphere|FColor|FLinearColor|FGuid|FDateTime|FTimespan|FOutputDevice|FMsg|FDebug|FCoreDelegates|TBaseDelegate|TBaseUObjectMethodDelegateInstance|TBaseRawMethodDelegateInstance|TBaseStaticDelegateInstance|TBaseSPMethodDelegateInstance|TMulticastDelegate|FDelegateBase|TFunction|FStats|FTicker|FTaskGraph|TGraphTask|FGraphEvent|FQueuedThreadPool|FPaths|FCrc|FSHA1|FMD5|FBase64|FJson|TJson|FRandomStream|FInternationalization|FCulture|ICU|icu_|FRegexPattern|FModuleManager|IModuleInterface|FCommandLine|FParse|FTimecode|FInterpCurve|FTwoVectors|FPlane|FVector2D|FVector4|FIntPoint|FIntVector|TSharedPtr|TSharedRef|TWeakPtr|FReferenceController|SharedPointerInternals|operator new|operator delete|std::|__cxa|__gnu/),
  m("game-dino", "ARK dinos: wild/tamed logic, taming, breeding, riding, stats", /PrimalDino|DinoCharacter|UPrimalDinoSettings|DinoEntry|FDinoAncestor|Taming|Tamed|Breed|Mating|Imprint|Saddle/),
  m("game-character", "ARK characters and survivors: stats, status, damage, death, player pawn", /APrimalCharacter|AShooterCharacter|UPrimalCharacterStatusComponent|PrimalCharacterStatus|AShooterPlayerState|AShooterPlayerController|FPrimalCharacter|FPrimalPersistent|Survivor/),
  m("game-items", "ARK items, inventory, crafting, engrams, loot, supply drops", /UPrimalItem|PrimalInventory|UPrimalEngram|Engram|Craft|FItemNetInfo|FItemNetID|FSupplyCrate|SupplyCrate|Loot|FPrimalItem|UPrimalSupplyCrate|ItemContainer/),
  m("game-structures", "ARK structures: placement, snapping, support, decay, power/water, doors, turrets", /APrimalStructure|PrimalStructure|FPlacementData|Snap|Foundation|Turret|Decay/),
  m("game-buffs", "ARK buffs and status effects", /APrimalBuff|PrimalBuff|UPrimalBuff/),
  m("game-world", "ARK world rules: game mode, spawning zones, day cycle, weather, missions, tribes, settings", /AShooterGameMode|AShooterGameState|UShooterGameInstance|ANPCZoneManager|ANPCZoneVolume|NPCSpawn|ADayCycleManager|Weather|AMissionType|Mission|ATribe|Tribe|UPrimalGameData|UPrimalGlobals|UVictoryCore|AShooterWorldSettings|PrimalWorldSettings|Repopulat|Biome|Obelisk|Artifact|Boss|Explorer|Note|Hexagon|Genesis|Titan|OSD|ElementNode/),
  m("game-weapons", "ARK weapons, projectiles, tools, harvesting", /AShooterWeapon|AShooterProjectile|APrimalWeapon|Harvest|Resource|Melee|Projectile|Explosive/),
];

/** The first module a function name matches, or undefined. */
export function moduleOf(name: string): ServerModule | undefined {
  return SERVER_MODULES.find((x) => x.re.test(name));
}

/** Address areas of the Linux ShooterGameServer (link order clusters each engine module; measured
 *  from the symxfer map, Dec 14: ARK's own code is 0x900000-0x1300000 plus a band at 0x15xxxxx,
 *  UE4's modules 0x1300000-0x3500000, third-party libraries above 0x3500000). */
export function areaOf(addr: number): "startup" | "ark" | "ue4" | "thirdparty" {
  if (addr < 0x900000) return "startup";
  if (addr < 0x1300000 || (addr >= 0x1500000 && addr < 0x1600000)) return "ark";
  if (addr < 0x3500000) return "ue4";
  return "thirdparty";
}

/** Fallback module for a function no name rule claims, by where the linker put it. */
export function areaModule(area: ReturnType<typeof areaOf>): string {
  return { startup: "core", ark: "game-other", ue4: "ue4-other", thirdparty: "thirdparty" }[area];
}

export const EXTRA_LABELS: Record<string, string> = {
  "game-other": "ARK game code no rule names yet (inside ARK's own code range)",
  "ue4-other": "UE4 engine code no rule names yet",
  thirdparty: "third-party libraries (OpenSSL, ICU, zlib, protobuf, libcurl, ...)",
  unattributed: "functions no name or neighbour places",
};

export function moduleLabel(id: string): string {
  return SERVER_MODULES.find((x) => x.id === id)?.label ?? EXTRA_LABELS[id] ?? id;
}

/** Every function's module: named ones by rule, unnamed ones by their nearest named neighbours
 *  (both sides agreeing, else the address area). `names[i]` is undefined for an unnamed function;
 *  `starts` is sorted. */
export function assignModules(starts: number[], names: (string | undefined)[]): string[] {
  // A named function no rule claims takes its area's fallback.
  const byName = names.map((n, i) => (n ? (moduleOf(n)?.id ?? areaModule(areaOf(starts[i]!))) : undefined));
  const prev: (string | undefined)[] = [];
  let last: string | undefined;
  for (let i = 0; i < starts.length; i++) {
    if (byName[i]) last = byName[i];
    prev[i] = last;
  }
  const out: string[] = new Array(starts.length);
  let next: string | undefined;
  for (let i = starts.length - 1; i >= 0; i--) {
    if (byName[i]) {
      next = byName[i];
      out[i] = byName[i]!;
      continue;
    }
    const p = prev[i];
    out[i] = p && p === next ? p : areaModule(areaOf(starts[i]!));
  }
  return out;
}
