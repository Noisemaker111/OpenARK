//! Generates the Rust side of the game's renderer interface from the PDB: every slot of
//! both GDynamicRHI tables with its name, C++ signature and a Win64 function type.
//! Generated at build time from the installed game, so a patch regenerates it.
use crate::types::{Types, VMethod};
use pdb::{TypeData, TypeIndex};
use std::fmt::Write;

/// One method table of the final RHI class: the class chain that fills it.
pub struct Table {
    pub rust_name: &'static str,
    pub classes: &'static [&'static str],
}

pub const RHI_CLASS: &str = "FD3D11DynamicRHI";
pub const TABLES: [Table; 2] = [
    Table { rust_name: "dynamic_rhi", classes: &["FDynamicRHI", "FD3D11DynamicRHI"] },
    Table { rust_name: "command_context", classes: &["IRHIComputeContext", "IRHICommandContext"] },
];

pub fn slots(t: &Types, table: &Table) -> Result<Vec<VMethod>, String> {
    let mut all: Vec<VMethod> = vec![];
    for c in table.classes {
        let idx = t.def(c).ok_or_else(|| format!("class {c} not in PDB"))?;
        all.extend(t.introduced_virtuals(idx));
    }
    // The destructor shows up twice in slot 0 (~X and the compiler's __vecDelDtor);
    // the table holds the latter.
    all.sort_by_key(|m| (m.slot, !m.name.starts_with("__vecDelDtor")));
    all.dedup_by_key(|m| m.slot);
    for (i, m) in all.iter().enumerate() {
        if m.slot as usize != i {
            return Err(format!("{}: gap before slot {} ({})", table.rust_name, m.slot, m.name));
        }
    }
    Ok(all)
}

fn is_udt(t: &Types, i: TypeIndex) -> bool {
    match t.get(t.resolve(i)) {
        Some(TypeData::Class(_)) | Some(TypeData::Union(_)) => true,
        Some(TypeData::Modifier(m)) => is_udt(t, m.underlying_type),
        _ => false,
    }
}

/// How a value of this type travels in a Win64 call.
fn abi(t: &Types, i: TypeIndex) -> String {
    use pdb::PrimitiveKind as K;
    match t.get(t.resolve(i)) {
        Some(TypeData::Primitive(p)) if p.indirection.is_some() => "*mut c_void".into(),
        Some(TypeData::Primitive(p)) => match p.kind {
            K::Void => "()",
            K::Bool8 => "u8",
            K::Char | K::RChar | K::I8 => "i8",
            K::UChar | K::U8 => "u8",
            K::Short | K::I16 => "i16",
            K::UShort | K::U16 | K::WChar | K::RChar16 => "u16",
            K::Long | K::I32 | K::HRESULT => "i32",
            K::ULong | K::U32 | K::RChar32 | K::Bool32 => "u32",
            K::Quad | K::I64 => "i64",
            K::UQuad | K::U64 => "u64",
            K::F32 => "f32",
            K::F64 => "f64",
            _ => "u64",
        }
        .into(),
        Some(TypeData::Pointer(_)) => "*mut c_void".into(),
        Some(TypeData::Modifier(m)) => abi(t, m.underlying_type),
        Some(TypeData::Enumeration(e)) => abi(t, e.underlying_type),
        // Win64 passes 1/2/4/8-byte aggregates in a register, anything else as a
        // pointer to a caller-owned copy.
        Some(TypeData::Class(_)) | Some(TypeData::Union(_)) => match t.size(i) {
            Some(1) => "u8",
            Some(2) => "u16",
            Some(4) => "u32",
            Some(8) => "u64",
            _ => "*const c_void",
        }
        .into(),
        _ => "u64".into(),
    }
}

fn ident(name: &str) -> String {
    name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' }).collect()
}

/// Sanitizes a C++ class or scoped type name (`A::B`) into a clean Rust identifier (`A_B`).
fn rust_ident(name: &str) -> String {
    ident(&name.replace("::", "_"))
}

/// Virtual methods resolved from `ShooterGame.pdb` into `slot::Class_Method`.
/// Field offsets for server builds are still read at runtime from `ShooterGameServer.pdb`,
/// because the client DLL isn't compiled against the server PDB.
pub const GAME_VIRTUALS: &[(&str, &str)] = &[
    ("UEngine", "Tick"),
    ("APlayerController", "ConsoleCommand"),
    ("AController", "SetControlRotation"),
    ("AHUD", "DrawHUD"),
    ("ACharacter", "Jump"),
    ("ACharacter", "Crouch"),
    ("ACharacter", "UnCrouch"),
    ("UPrimalItem", "LocalUseItemOntoItem"),
    ("UPrimalItem", "LocalUse"),
    ("UPrimalItem", "GetItemStatModifier"),
    ("AShooterWeapon", "StartReload"),
    ("AActor", "GetMultiUseEntries"),
    ("APlayerController", "GetAimedUseActor"),
    ("APlayerController", "GetCurrentMultiUseWheelCategory"),
];

/// Core ARK SDK class byte sizes emitted into `size::<ClassName>` at build time.
pub const GAME_SIZES: &[&str] = &[
    "UObjectBase",
    "UObject",
    "UWorld",
    "UEngine",
    "UGameViewportClient",
    "UPlayer",
    "ULocalPlayer",
    "AActor",
    "APawn",
    "ACharacter",
    "AController",
    "APlayerController",
    "APlayerState",
    "AHUD",
    "AShooterHUD",
    "UCanvas",
    "UPreviewImage",
    "USceneCaptureComponent2D",
    "UUI_Inventory",
    "UUI_Hub",
    "UUI_TribeManager",
    "UUI_MapMarkersEntry",
    "APrimalCharacter",
    "APrimalDinoCharacter",
    "AShooterCharacter",
    "AShooterPlayerController",
    "AShooterPlayerState",
    "AShooterGameState",
    "AShooterGameMode",
    "FEngramEntryOverride",
    "AShooterWeapon",
    "UPrimalCharacterStatusComponent",
    "UPrimalInventoryComponent",
    "UPrimalItem",
    "UPrimalGameData",
    "FPrimalItemQuality",
    "FMultiUseEntry",
    "FInputActionKeyMapping",
    "APrimalStructure",
    "APrimalStructureItemContainer",
    "APrimalStructureBed",
    "APrimalWorldSettings",
    "ANPCZoneManager",
    "UNetDriver",
    "UNetConnection",
    "APlayerCameraManager",
    "FTViewTarget",
    "FMinimalViewInfo",
    "FMeshBoneInfo",
];

/// Curated ARK SDK client fields auto-resolved from `ShooterGame.pdb` at build time into
/// `field::Class_Field` (plus `field::Class_Field_MASK` for bitfields). Supports both direct
/// fields and inherited fields so callers never hand-type hex offsets or parse the PDB on
/// the game thread.
pub const GAME_FIELDS: &[(&str, &str)] = &[
    // --- Engine / World / Viewport / LocalPlayer ---
    ("UObjectBase", "ObjectFlags"),
    ("UObjectBase", "Class"),
    ("UObjectBase", "Name"),
    ("UObjectBase", "Outer"),
    ("UStruct", "SuperStruct"),
    ("UClass", "ClassDefaultObject"),
    ("UEngine", "GameViewport"),
    ("UGameViewportClient", "ViewportConsole"),
    ("UWorld", "PersistentLevel"),
    ("UWorld", "NetDriver"),
    ("UWorld", "GameState"),
    ("UWorld", "AuthorityGameMode"),
    ("UWorld", "Levels"),
    ("UWorld", "OwningGameInstance"),
    ("UWorld", "TimeSeconds"),
    ("UWorld", "RealTimeSeconds"),
    ("UPlayer", "CurrentNetSpeed"),
    ("UPlayer", "ConfiguredInternetSpeed"),
    ("UPlayer", "ConfiguredLanSpeed"),
    ("ULocalPlayer", "PasswordToEnter"),
    ("UEngine", "GameSingleton"),

    // --- Primal Globals (GameData singleton reached via GEngine->GameSingleton) ---
    ("UPrimalGlobals", "PrimalGameData"),
    ("UPrimalGlobals", "PrimalGameDataOverride"),
    ("UPrimalGlobals", "PrimalGameDataAsset"),
    ("UPrimalGlobals", "PrimalGameDataAssetExtended"),
    ("UPrimalGlobals", "bGameMediaLoaded"),

    // --- Actors, Pawns, Components & Movement ---
    ("AActor", "RootComponent"),
    ("AActor", "TargetingTeam"),
    ("AActor", "Role"),
    ("AActor", "OwnedComponents"),
    ("ULightComponentBase", "Intensity"),
    ("UPointLightComponent", "AttenuationRadius"),
    ("USceneComponent", "RelativeLocation"),
    ("USceneComponent", "RelativeRotation"),
    ("USceneComponent", "RelativeScale3D"),
    ("USceneComponent", "ComponentToWorld"),
    ("USceneComponent", "AttachParent"),
    ("USceneComponent", "Bounds"),
    ("ACharacter", "Mesh"),
    ("ACharacter", "CapsuleComponent"),
    ("ACharacter", "CharacterMovement"),
    ("USkinnedMeshComponent", "SpaceBases"),
    ("USkeletalMeshComponent", "SkeletalMesh"),
    ("USkeletalMeshComponent", "LocalAtoms"),
    ("USkeletalMeshComponent", "SpaceBases"),
    ("USkeletalMesh", "RefSkeleton"),
    ("FReferenceSkeleton", "RefBoneInfo"),
    ("FReferenceSkeleton", "RefBonePose"),
    ("FMeshBoneInfo", "Name"),
    ("FMeshBoneInfo", "ParentIndex"),
    ("APlayerCameraManager", "ViewTarget"),
    ("FHitResult", "ImpactNormal"),
    ("FTViewTarget", "POV"),
    ("FMinimalViewInfo", "Location"),
    ("FMinimalViewInfo", "Rotation"),
    ("FMinimalViewInfo", "FOV"),
    ("UCapsuleComponent", "CapsuleRadius"),
    ("UCapsuleComponent", "CapsuleHalfHeight"),
    ("UCharacterMovementComponent", "MovementMode"),
    ("UCharacterMovementComponent", "Mass"),

    // --- Controllers, PlayerState & Tribe ---
    ("AController", "Pawn"),
    ("AController", "ControlRotation"),
    ("AController", "PlayerState"),
    ("APlayerController", "Player"),
    ("APlayerController", "NetConnection"),
    ("APlayerController", "bShowMouseCursor"),
    ("APlayerController", "PlayerCameraManager"),
    ("APlayerController", "MyHUD"),
    ("APlayerController", "PlayerInput"),
    ("APlayerController", "SpectatorPawn"),
    ("UPlayerInput", "ActionMappings"),
    ("FInputActionKeyMapping", "ActionName"),
    ("FInputActionKeyMapping", "Key"),
    ("FInputActionKeyMapping", "bShift"),
    ("FInputActionKeyMapping", "bCtrl"),
    ("FInputActionKeyMapping", "bAlt"),
    ("FInputActionKeyMapping", "bCmd"),
    ("FKey", "KeyName"),
    ("ABasePlayerController", "bCheatEnabled"),
    ("AShooterPlayerController", "ViewingWheelCategory"),
    ("AShooterPlayerController", "LastDeathLocation"),
    ("AShooterPlayerController", "LastDeathTime"),
    ("AShooterPlayerController", "LastDeathPrimalCharacter"),
    ("AShooterPlayerController", "SpawnAtBed"),
    ("AShooterPlayerController", "bIsFastTravelling"),
    ("AShooterPlayerController", "LinkedPlayerID"),
    ("AShooterPlayerController", "StructurePlacer"),
    ("APlayerState", "PlayerName"),
    ("APlayerState", "UniqueId"),
    ("AShooterPlayerState", "MyPlayerData"),
    ("AShooterPlayerState", "MyTribeData"),
    ("AShooterPlayerState", "CachedSpawnPointInfos"),
    ("AShooterPlayerState", "EngramItemBlueprints"),
    ("AShooterPlayerState", "TotalEngramPoints"),
    ("AShooterPlayerState", "FreeEngramPoints"),
    ("FPrimalPlayerCharacterConfigStructReplicated", "PlayerCharacterName"),
    ("FUniqueNetIdSteamOrEOS", "UniqueIdAsUint64"),
    ("FTribeData", "TribeID"),

    // --- World Settings, GameState, DayCycle, Biomes & Spawners ---
    ("AShooterGameState", "DayNumber"),
    ("AShooterGameState", "NetworkTime"),
    ("AShooterGameState", "bDisableStructurePlacementCollision"),
    ("AShooterGameState", "bPreventFloatingFoundationsInAir"),
    ("AShooterGameState", "OverrideEngramEntries"),
    ("AShooterGameMode", "OverrideEngramEntries"),
    ("ADayCycleManager", "CurrentTime"),
    ("ADayCycleManager", "DayTimeStart"),
    ("ADayCycleManager", "DayTimeEnd"),
    ("ADayCycleManager", "bIsRaining"),
    ("ABiomeZoneVolume", "BiomeZoneName"),
    ("APrimalWorldSettings", "bOverrideLongitudeAndLatitude"),
    ("APrimalWorldSettings", "LongitudeScale"),
    ("APrimalWorldSettings", "LatitudeScale"),
    ("APrimalWorldSettings", "LongitudeOrigin"),
    ("APrimalWorldSettings", "LatitudeOrigin"),
    ("APrimalWorldSettings", "OverrideUIMapTextureFilled"),
    ("APrimalWorldSettings", "OverrideUIMapTextureEmpty"),
    ("APrimalWorldSettings", "OverrideWeaponMapTextureFilled"),
    ("APrimalWorldSettings", "OverrideUIMapTextureSmall"),
    ("APrimalWorldSettings", "bAllowRidingFliers"),
    ("APrimalWorldSettings", "ActiveEventOverrides"),
    ("ANPCZoneManager", "LinkedZoneVolumes"),
    ("ANPCZoneManager", "NPCSpawnEntries"),
    ("ANPCZoneManager", "NPCSpawnLimits"),
    ("ANPCZoneManager", "NumNPCSpawned"),
    ("ANPCZoneManager", "NumSpawnFailures"),
    ("ANPCZoneManager", "LastIncreaseNPCTime"),
    ("ANPCZoneManager", "LastDecreaseNPCTime"),

    // --- Primal Character & Shooter Character ---
    ("APrimalCharacter", "TribeName"),
    ("APrimalCharacter", "DescriptiveName"),
    ("APrimalCharacter", "MyCharacterStatusComponent"),
    ("APrimalCharacter", "MyInventoryComponent"),
    ("APrimalCharacter", "ReplicatedCurrentHealth"),
    ("APrimalCharacter", "ReplicatedMaxHealth"),
    ("APrimalCharacter", "LastRunningTime"),
    ("APrimalCharacter", "MountedDino"),
    ("APrimalCharacter", "CarryingDino"),
    ("APrimalCharacter", "DragWeight"),
    ("APrimalCharacter", "bPreventAllBuffs"),
    ("APrimalCharacter", "Buffs"),
    ("APrimalCharacter", "bIgnoreAllImmobilizationTraps"),
    ("APrimalCharacter", "bPreventImmobilization"),
    ("AShooterCharacter", "PlayerName"),
    ("AShooterCharacter", "bIsRiding"),
    ("AShooterCharacter", "bIsFemale"),
    ("AShooterCharacter", "bIsTargeting"),
    ("AShooterCharacter", "bIsViewingInventory"),
    ("AShooterCharacter", "LocalLastViewingInventoryTime"),
    ("AShooterCharacter", "RidingDino"),
    ("AShooterCharacter", "MountedDino"),
    ("AShooterCharacter", "CurrentWeapon"),
    ("AActor", "bHidden"),
    ("UPrimitiveComponent", "bOwnerNoSee"),
    ("AShooterCharacter", "MyCharacterStatusComponent"),
    ("AShooterCharacter", "MyInventoryComponent"),
    ("AShooterCharacter", "TribeName"),
    ("AShooterCharacter", "TargetingTeam"),
    ("AShooterCharacter", "LinkedPlayerDataID"),

    ("APrimalTargetableActor", "DescriptiveName"),

    // --- Primal Dino Character (requires LF_INDEX fieldlist support in arkpdb::types) ---
    ("APrimalDinoCharacter", "DinoNameTag"),
    ("APrimalDinoCharacter", "TamedName"),
    ("APrimalDinoCharacter", "TamerString"),
    ("APrimalDinoCharacter", "ColorSetIndices"),
    ("APrimalCharacter", "bIsFlyerDino"),
    ("APrimalCharacter", "bIsWaterDino"),
    ("APrimalDinoCharacter", "bIsCarnivore"),
    ("APrimalDinoCharacter", "ColorizationIntensity"),
    ("APrimalDinoCharacter", "ColorSetIntensityMultipliers"),
    ("APrimalDinoCharacter", "bIsFemale"),
    ("APrimalDinoCharacter", "bIsBaby"),
    ("APrimalDinoCharacter", "BabyAge"),
    ("APrimalDinoCharacter", "Rider"),
    ("APrimalDinoCharacter", "MountedDino"),
    ("APrimalDinoCharacter", "SaddleItemClass"),
    ("APrimalDinoCharacter", "SaddleStruct"),
    ("APrimalDinoCharacter", "DinoID1"),
    ("APrimalDinoCharacter", "DinoID2"),
    ("APrimalDinoCharacter", "MyCharacterStatusComponent"),
    ("APrimalDinoCharacter", "MyInventoryComponent"),

    // --- Character Status Component ---
    ("UPrimalCharacterStatusComponent", "MaxStatusValues"),
    ("UPrimalCharacterStatusComponent", "BaseLevelMaxStatusValues"),
    ("UPrimalCharacterStatusComponent", "CurrentStatusValues"),
    ("UPrimalCharacterStatusComponent", "ReplicatedCurrentStatusValues"),
    ("UPrimalCharacterStatusComponent", "NumberOfLevelUpPointsApplied"),
    ("UPrimalCharacterStatusComponent", "NumberOfLevelUpPointsAppliedTamed"),
    ("UPrimalCharacterStatusComponent", "DinoImprintingQuality"),
    ("UPrimalCharacterStatusComponent", "BaseCharacterLevel"),
    ("UPrimalCharacterStatusComponent", "ExtraCharacterLevel"),
    ("UPrimalCharacterStatusComponent", "ExperiencePoints"),
    ("UPrimalCharacterStatusComponent", "ReplicatedExperiencePoints"),
    ("UPrimalCharacterStatusComponent", "MaxExperiencePoints"),

    // --- Inventory, Items, Weapons & GameData ---
    ("UPrimalInventoryComponent", "InventoryItems"),
    ("UPrimalInventoryComponent", "EquippedItems"),
    ("UPrimalInventoryComponent", "ItemSlots"),
    ("UPrimalInventoryComponent", "MaxInventoryItems"),
    ("UPrimalInventoryComponent", "MaxInventoryWeight"),
    ("UPrimalInventoryComponent", "AbsoluteMaxInventoryItems"),
    ("UPrimalItem", "ItemID"),
    ("UPrimalItem", "ItemIcon"),
    ("UPrimalItem", "ItemQualityIndex"),
    ("UPrimalItem", "ItemRating"),
    ("UPrimalItem", "ItemDurability"),
    ("UPrimalItem", "SavedDurability"),
    ("UPrimalItem", "ItemStatValues"),
    ("UPrimalItem", "CustomItemName"),
    ("UPrimalItem", "DescriptiveNameBase"),
    ("UPrimalItem", "ItemDescription"),
    ("UPrimalItem", "MyEquipmentType"),
    ("UPrimalItem", "SlotIndex"),
    ("UPrimalItem", "ItemQuantity"),
    ("UPrimalItem", "bEquippedItem"),
    ("UPrimalItem", "bIsBlueprint"),
    ("UPrimalItem", "bIsEngram"),
    ("UPrimalItem", "StructureToBuild"),
    ("UPrimalItem", "bSupportDragOntoOtherItem"),
    ("UPrimalItem", "SupportDragOntoItemClass"),
    ("UPrimalItem", "SupportDragOntoItemClasses"),
    ("UPrimalItem", "AmmoSupportDragOntoWeaponItemWeaponTemplate"),
    ("UPrimalItem", "AmmoSupportDragOntoWeaponItemWeaponTemplates"),
    ("UPrimalGameData", "ItemQualityDefinitions"),
    ("UPrimalGameData", "StatusValueModifierDescriptions"),
    ("UPrimalGameData", "EngramBlueprintClasses"),
    ("UPrimalGameData", "EngramBlueprintEntries"),
    ("UPrimalGameData", "RemoveEngramBlueprintClasses"),
    ("UPrimalGameData", "MasterItemList"),
    ("UPrimalEngramEntry", "RequiredCharacterLevel"),
    ("UPrimalEngramEntry", "RequiredEngramPoints"),
    ("UPrimalEngramEntry", "bCanBeManuallyUnlocked"),
    ("UPrimalEngramEntry", "BluePrintEntry"),
    ("UPrimalEngramEntry", "MyEngramIndex"),
    ("FEngramEntryOverride", "EngramIndex"),
    ("FEngramEntryOverride", "EngramHidden"),
    ("FEngramEntryOverride", "EngramPointsCost"),
    ("FEngramEntryOverride", "EngramLevelRequirement"),
    ("FEngramEntryOverride", "RemoveEngramPreReq"),
    ("FPrimalItemQuality", "QualityColor"),
    ("FPrimalItemQuality", "QualityName"),
    ("FPrimalItemQuality", "QualityRandomMultiplierThreshold"),
    ("FMultiUseEntry", "ForComponent"),
    ("FMultiUseEntry", "UseString"),
    ("FMultiUseEntry", "UseIndex"),
    ("FMultiUseEntry", "Priority"),
    ("FMultiUseEntry", "bHideFromUI"),
    ("FMultiUseEntry", "bDisableUse"),
    ("FMultiUseEntry", "bClientSideOnly"),
    ("FMultiUseEntry", "bPersistWheelOnActivation"),
    ("FMultiUseEntry", "WheelCategory"),
    ("FMultiUseEntry", "DefaultEntryActivationTimer"),
    ("AShooterWeapon", "CurrentAmmoInClip"),
    ("AShooterWeapon", "CurrentAmmo"),
    ("AShooterWeapon", "CurrentState"),
    ("AShooterWeapon", "bPendingReload"),
    ("AShooterWeapon", "bClientAlreadyReloaded"),
    ("AShooterWeapon", "bClientTriggersHandleFiring"),
    ("AShooterWeapon", "bWantsToAutoReload"),
    ("AShooterWeapon", "AutoReloadTimer"),
    ("AShooterWeapon", "LastFireTime"),
    ("AShooterWeapon", "bIsEquipped"),
    ("AShooterWeapon", "bIsInMeleeSwing"),
    ("AShooterWeapon", "bBPDoClientCheckCanFire"),
    ("AShooterWeapon", "bCanFire"),
    ("AShooterWeapon", "AssociatedPrimalItem"),
    ("AShooterWeapon", "Mesh1P"),
    ("AShooterWeapon", "Mesh3P"),
    ("AShooterCharacter", "Mesh1P"),
    ("APrimalWeaponGPS", "CompassMesh1P"),
    ("APrimalWeaponGPS", "CompassMesh3P"),
    ("APrimalWeaponGPS", "MapMesh3P"),
    ("USkinnedMeshComponent", "SkeletalMesh"),
    ("UDecalComponent", "SortOrder"),
    ("AShooterWeapon", "MyPawn"),
    ("AShooterWeapon", "WeaponConfig"),
    ("AShooterWeapon", "bWantsToFire"),
    ("AShooterWeapon", "bAllowFullClipReload"),
    ("FWeaponData", "AmmoPerClip"),
    ("FWeaponData", "bDontTakeAmmoOnReload"),
    ("FWeaponData", "bFullReloadFromSingleItem"),
    ("AShooterWeapon", "WeaponAmmoItemTemplate"),
    ("AShooterWeapon", "LocalInventoryViewingSkippedEquipAnimTime"),
    ("AShooterWeapon", "MyScopedBuff"),
    ("AShooterWeapon", "bForceAlwaysPlayEquipAnim"),
    ("AShooterWeapon_Placer", "StructureToPlace"),
    ("AShooterWeapon_Placer", "bStructureCanBePlaced"),

    // --- Structures & Beds ---
    ("APrimalStructurePlacer", "CurrentPlacingStructure"),
    ("APrimalStructurePlacer", "PlaceableStructures"),
    ("APrimalStructurePlacer", "PlaceUsingItemID"),
    ("APrimalStructure", "StructureTag"),
    ("APrimalStructure", "OwningPlayerName"),
    ("APrimalStructure", "OwnerName"),
    ("APrimalStructure", "DecayDestructionPeriod"),
    ("APrimalStructure", "LastHealthPercentage"),
    ("APrimalStructure", "bPreventPlacementInWater"),
    ("APrimalStructure", "bUsePlacementCollisionCheck"),
    ("APrimalStructure", "bPlacingOnGroundRequiresNoStructure"),
    ("APrimalStructure", "bAllowInRegularStructurePreventionZones"),
    ("APrimalStructure", "bForceAllowInPreventionVolumes"),
    ("APrimalStructure", "bForceAllowNearSupplyCrateSpawns"),
    ("APrimalStructure", "bRequiresGroundedPlacement"),
    ("APrimalStructure", "bForcePlacingOnGround"),
    ("APrimalStructure", "bSnapRequiresPlacementOnGround"),
    ("APrimalStructure", "bFoundationRequiresGroundTrace"),
    ("APrimalStructure", "bForceSnappedStructureToGround"),
    ("APrimalStructure", "bForceGroundForFoundation"),
    ("APrimalStructure", "bSnappingRequiresNearbyFoundation"),
    ("APrimalStructure", "bRequiresPlacementOnStructureFloors"),
    ("APrimalStructure", "bDestroyStructureIfFloorDestroyed"),
    ("APrimalStructure", "bOnlyFoundationIfSnappedToFoundation"),
    ("APrimalStructure", "MaximumFoundationSupport2DBuildDistance"),
    ("APrimalStructure", "OverrideAttachedMaximumFoundationSupport2DBuildDistance"),
    ("APrimalStructure", "MaximumHeightAboveWorldGround"),
    ("APrimalStructure", "bIsEnvironmentStructure"),
    ("APrimalStructureItemContainer", "DeathCacheCharacterID"),
    ("APrimalStructureItemContainer", "DeathCacheCreationTime"),
    ("APrimalStructureItemContainer", "MyInventoryComponent"),
    ("APrimalStructureBed", "BedName"),
    ("APrimalStructureBed", "LinkedPlayerID"),
    ("APrimalStructureBed", "LinkedPlayerName"),
    ("APrimalStructureBed", "UseCooldownTime"),
    ("APrimalStructureBed", "NextAllowedUseTime"),
    ("APrimalStructureBed", "bDestroyAfterRespawnUse"),

    // --- HUD, Canvas, Textures, Preview & UI Widgets ---
    ("AHUD", "Canvas"),
    ("AHUD", "PlayerOwner"),
    ("AHUD", "bShowHUD"),
    ("ABasePlayerController", "bAllowGameActions"),
    ("AShooterHUD", "BigFont"),
    ("AShooterHUD", "NormalFont"),
    ("AShooterHUD", "SmallFont"),
    ("AShooterHUD", "ShadowedFont"),
    ("AShooterHUD", "CurrentOpenedInventory"),
    ("AShooterHUD", "CurrentlyOpenedHubUI"),
    ("AShooterHUD", "CurrentRadialSelector"),
    ("AShooterHUD", "DeathIcon"),
    ("AShooterHUD", "MyPlayerHUD"),
    ("AShooterHUD", "bHudHidden"),
    ("AShooterHUD", "bForceHUDHidden"),
    ("AShooterHUD", "bExtraHideHUD"),
    ("AShooterHUD", "bExtraConsoleHideHUD"),
    ("AShooterHUD", "bInitializedUIScenes"),
    ("UUserWidget", "WidgetTree"),
    ("UWidgetTree", "RootWidget"),
    ("UPlayerHUDUI", "SlotItemsDataList"),
    ("UPlayerHUDUI", "SlotItemPanel"),
    ("UPlayerHUDUI", "PrimaryStatusBarsWidget"),
    ("UPlayerHUDUI", "bHubVisible"),
    ("FChatMessage", "SenderName"),
    ("FChatMessage", "SenderSteamName"),
    ("FChatMessage", "Message"),
    ("FChatMessage", "ChatType"),
    ("AShooterHUD", "AllPlayersData"),
    ("AShooterHUD", "MyOverlayHUD"),
    ("UCanvas", "OrgX"),
    ("UCanvas", "OrgY"),
    ("UCanvas", "ClipX"),
    ("UCanvas", "ClipY"),
    ("UCanvas", "DrawColor"),
    ("UCanvas", "SizeX"),
    ("UCanvas", "SizeY"),
    ("UCanvas", "ColorModulate"),
    ("UCanvas", "DefaultTexture"),
    ("UCanvas", "Canvas"),
    ("UCanvas", "SceneView"),
    ("UCanvas", "ViewProjectionMatrix"),
    ("UTexture", "Resource"),
    ("USceneCaptureComponent2D", "FOVAngle"),
    ("UPreviewImage", "PreviewScene"),
    ("UPreviewImage", "FOV"),
    ("UPreviewImage", "RenderTarget"),
    ("UPreviewImage", "MeshScale"),
    ("UPreviewImage", "MeshRotation"),
    ("UPreviewImage", "CameraLocation"),
    ("UPreviewImage", "CameraRotation"),
    ("UPreviewImage", "GameWorld"),
    ("UPreviewImage", "PreviewComponents"),
    ("UPreviewImage", "PreviewMesh"),
    ("UPreviewImage", "PreviewWorld"),
    ("UPreviewImage", "CaptureComponent"),
    // Agent screens and dialogs (ark-render agent/ui): the open-UI stack, text, buttons, fields.
    ("UShooterGameViewportClient", "ViewportContentStack"),
    ("UWidget", "Visiblity"),
    ("UTextBlock", "Text"),
    ("UUI_Hub", "ActiveSubMenuType"),
    ("UUI_Hub", "ActiveSubMenu"),
    ("UUI_TribeManager", "CreateNewTribeButton"),
    ("UUI_TribeManager", "LeaveTribeButton"),
    ("UUI_TribeManager", "RenameTribeButton"),
    ("UUI_TribeManager", "SetTribeGovernmentButton"),
    ("UUI_TribeManager", "ShowGroupRanksButton"),
    ("UUI_TribeManager", "AddNewGroupRankButton"),
    ("UUI_TribeManager", "ApplyGroupRankSettingsButton"),
    ("UUI_TribeManager", "CloseGroupRanksButton"),
    ("UUI_TribeManager", "CreateNewAllianceButton"),
    ("UUI_TribeManager", "TribeNameEditBox"),
    ("UUI_TribeManager", "RenameTribeEditBox"),
    ("UUI_TribeManager", "TribeAllianceNameEditBox"),
    ("UUI_TribeManager", "GroupRankSettingsNameEditBox"),
    ("UUI_ChatBox", "ChatEditableBox"),
    ("UUI_GenericConfirmationDialog", "AcceptButton"),
    ("UUI_GenericConfirmationDialog", "CancelButton"),
    ("UUI_GenericConfirmationDialog", "TitleTextBlock"),
    ("UUI_GenericConfirmationDialog", "MessageTextBlock"),
    ("UUI_Notification", "OkButton"),
    ("UUI_Notification", "TitleLabel"),
    ("UUI_Notification", "MessageLabel"),
    ("UUI_PinEntry", "CloseButton"),
    ("UUI_PinEntry", "TitleLabel"),
    ("UUI_TextEntry", "CloseButton"),
    ("UUI_TextEntry", "AcceptButton"),
    ("UUI_TextEntry", "TitleLabel"),
    ("UUI_TextEntry", "EditTextBox"),
    ("UUI_ListSessions", "JoinButton"),
    ("UUI_ListSessions", "PasswordAcceptButton"),
    ("UUI_ListSessions", "PasswordCancelButton"),
    ("UUI_ListSessions", "RefreshButton"),
    ("UUI_ListSessions", "CancelButton"),
    ("UUI_ListSessions", "PasswordPanel"),
    ("UUI_ListSessions", "PasswordTextField"),
    ("UUI_ListSessions", "FindSessionTextField"),
    ("UUI_ListSessions", "errorBlock"),
    ("UUI_MainMenu", "OptionsButton"),
    ("UUI_MainMenu", "HostButton"),
    ("UUI_MainMenu", "JoinButton"),
    ("UUI_MainMenu", "ExitButton"),
    ("UUI_MainMenu", "ListSessionsButton"),
    ("UUI_MainMenu", "ConnectingDialogPanel"),
    ("UUI_MainMenu", "EditableTextJoin"),
    ("UUI_SteamInventoryStatusPopup", "CloseButton"),
    ("UUI_SteamInventoryStatusPopup", "TitleTextBlock"),
    ("UUI_PauseMenu", "CloseButton"),
    ("UUI_PauseMenu", "QuitButton"),
    ("UUI_PauseMenu", "InventoryButton"),
    ("UUI_PauseMenu", "OptionsButton"),
    ("UUI_Spawn", "RespawnButton"),
    ("UUI_Spawn", "CreateNewPlayerButton"),
    ("UUI_Spawn", "DoCreateNewPlayerButton"),
    ("UUI_Spawn", "CloseButton"),
    ("UUI_Spawn", "CharacterNameBox"),
    ("UUI_Inventory", "ViewingInventoryComp"),
    ("UUI_Inventory", "bHasRemoteInventory"),
    ("UUI_Inventory", "PlayerCharacterPanel"),
    ("UUI_Inventory", "PlayerInventoryPanel"),
    ("UUI_Inventory", "RemoteInventoryPanel"),
    ("UUI_Inventory", "StatsPanel"),
    ("UUI_Hub", "InventoryUITemplate"),
    ("UUI_Hub", "TribeManagerUITemplate"),
    ("UUI_Hub", "EngramsMenuUITemplate"),
    ("UUI_Hub", "CloseHubButton"),
    ("UUI_Hub", "InventoryMenuButton"),
    ("UUI_Hub", "EngramsMenuButton"),
    ("UUI_Hub", "TribeManagerMenuButton"),
    ("UUI_Hub", "OptionsMenuButton"),
    ("UUI_OptionsMenu", "CancelButton"),
    ("UUI_OptionsMenu", "ApplyButton"),
    ("UUI_OptionsMenu", "SaveButton"),
    ("UUI_MapMarkersEntry", "ColorSetMarkers"),
    ("UUI_MapMarkersEntry", "MaxOpenTime"),

    // --- Networking ---
    ("UNetDriver", "ServerConnection"),
    ("UNetDriver", "ClientConnections"),
    ("UNetDriver", "World"),
    ("UNetDriver", "NetDriverName"),
    ("UNetDriver", "NetServerMaxTickRate"),
    ("UNetDriver", "Time"),
    ("UNetDriver", "InBytesPerSecond"),
    ("UNetDriver", "OutBytesPerSecond"),
    ("UNetDriver", "InPacketsLost"),
    ("UNetConnection", "Driver"),
    ("UNetConnection", "PackageMap"),
    ("UNetConnection", "OpenChannels"),
    ("UNetConnection", "Viewer"),
    ("UNetConnection", "OwningActor"),
    ("UNetConnection", "State"),
    ("UNetConnection", "PlayerId"),
    ("UNetConnection", "LastReceiveTime"),
    ("UNetConnection", "LastSendTime"),
    ("UNetConnection", "QueuedBytes"),
];

/// Virtual methods resolved from `ShooterGame.pdb` for the ASE Rust Vulkan renderer bridge.
pub const RENDERER_VIRTUALS: &[(&str, &str)] = &[
    ("IRendererModule", "BeginRenderingViewFamily"),
    ("FSceneRenderer", "Render"),
    ("USceneComponent", "IsVisible"),
    ("UPrimitiveComponent", "CreateSceneProxy"),
    ("ULightComponent", "GetLightType"),
    ("UMaterialInterface", "GetBlendMode_Internal"),
    ("UMaterialInterface", "IsTwoSided_Internal"),
    ("UMaterialInterface", "GetOpacityMaskClipValue_Internal"),
];

/// ASE UE 4.5 renderer, world, mesh, landscape, material, texture, Slate, and D3D11 class sizes
/// generated from `ShooterGame.pdb` into `renderer_bridge::size::<Class>`.
pub const RENDERER_SIZES: &[&str] = &[
    "UObjectBase",
    "UStruct",
    "UWorldProxy",
    "UWorld",
    "ULevelBase",
    "ULevel",
    "AActor",
    "UActorComponent",
    "USceneComponent",
    "UPrimitiveComponent",
    "UMeshComponent",
    "UStaticMeshComponent",
    "UInstancedStaticMeshComponent",
    "FInstancedStaticMeshInstanceData",
    "USkinnedMeshComponent",
    "USkeletalMeshComponent",
    "USkeletalMesh",
    "TSharedPtr<FSkeletalMeshResource,0>",
    "FSkeletalMeshResource",
    "FStaticLODModel",
    "FSkeletalMeshVertexBuffer",
    "FMultiSizeIndexContainer",
    "FRawStaticIndexBuffer16or32<unsigned short>",
    "FRawStaticIndexBuffer16or32<unsigned int>",
    "FSkelMeshSection",
    "FSkelMeshChunk",
    "FSoftSkinVertex",
    "FRigidSkinVertex",
    "FSkeletalMaterial",
    "FReferenceSkeleton",
    "FMeshBoneInfo",
    "TGPUSkinVertexBase<0>",
    "TGPUSkinVertexBase<1>",
    "TGPUSkinVertexFloat16Uvs<1,0>",
    "TGPUSkinVertexFloat32Uvs<1,0>",
    "TGPUSkinVertexFloat16Uvs<1,1>",
    "TGPUSkinVertexFloat32Uvs<1,1>",
    "FSkeletalMeshObject",
    "FSkeletalMeshObjectGPUSkin",
    "FDynamicSkelMeshObjectDataGPUSkin",
    "ALandscapeProxy",
    "ULandscapeComponent",
    "FWeightmapLayerAllocationInfo",
    "ULandscapeLayerInfoObject",
    "FIntPoint",
    "ULightComponentBase",
    "ULightComponent",
    "UPointLightComponent",
    "USpotLightComponent",
    "UDirectionalLightComponent",
    "USkyLightComponent",
    "UExponentialHeightFogComponent",
    "UStaticMesh",
    "FStaticMeshRenderData",
    "FStaticMeshLODResources",
    "FStaticMeshSection",
    "FPositionVertexBuffer",
    "FPositionVertex",
    "FStaticMeshVertexBuffer",
    "FRawStaticIndexBuffer",
    "FResourceArrayInterface",
    "UMaterialInterface",
    "UMaterial",
    "UMaterialInstance",
    "FMaterialInstanceBasePropertyOverrides",
    "FScalarParameterValue",
    "FVectorParameterValue",
    "FTextureParameterValue",
    "FStaticParameterSet",
    "FStaticSwitchParameter",
    "UTexture",
    "UTexture2D",
    "FTexturePlatformData",
    "FTexture2DMipMap",
    "FUntypedBulkData",
    "FTexture2DResource",
    "FName",
    "FNameEntry",
    "TStaticIndirectArrayThreadSafeRead<FNameEntry,4194304,16384>",
    "FWeakObjectPtr",
    "FUObjectArray",
    "FChunkedFixedUObjectArray",
    "FUObjectItem",
    "FSceneViewFamily",
    "FSceneView",
    "FViewMatrices",
    "FTransform",
    "FBoxSphereBounds",
    "FScene",
    "FSceneRenderer",
    "FDeferredShadingSceneRenderer",
    "FSlateRHIRenderer",
    "FSlateRHIRenderer::FViewportInfo",
    "FSlateDrawBuffer",
    "FD3D11Viewport",
    "FD3D11TextureBase",
    "TD3D11Texture2D<FD3D11BaseTexture2D>",
    "FD3D11DynamicRHI",
    "FColor",
    "FLinearColor",
    "FVector4",
    "FMatrix",
];

/// ASE UE 4.5 renderer & scene-extraction fields resolved from `ShooterGame.pdb` at build time
/// into `renderer_bridge::field::<Class>_<Field>` (plus `_MASK` for bitfields). Zero hand-coded offsets.
pub const RENDERER_FIELDS: &[(&str, &str)] = &[
    // --- UObject / UStruct RTTI ---
    ("UObjectBase", "ObjectFlags"),
    ("UObjectBase", "InternalIndex"),
    ("UObjectBase", "Class"),
    ("UObjectBase", "Name"),
    ("UObjectBase", "Outer"),
    ("UStruct", "SuperStruct"),
    ("UStruct", "PropertiesSize"),
    // --- UWorld / ULevel / AActor ---
    ("UWorldProxy", "World"),
    ("UWorld", "PersistentLevel"),
    ("UWorld", "NetDriver"),
    ("UWorld", "Levels"),
    ("UWorld", "OwningGameInstance"),
    ("UWorld", "FrameCounter"),
    ("UWorld", "Scene"),
    ("UWorld", "PhysicsScene"),
    ("UWorld", "ComponentsThatNeedEndOfFrameUpdate"),
    ("UWorld", "ComponentsThatNeedEndOfFrameUpdate_OnGameThread"),
    ("UWorld", "TimeSeconds"),
    ("UWorld", "RealTimeSeconds"),
    ("UWorld", "DeltaTimeSeconds"),
    ("ULevelBase", "Actors"),
    ("ULevel", "Actors"),
    ("ULevel", "OwningWorld"),
    ("ULevel", "bAreComponentsCurrentlyRegistered"),
    ("ULevel", "bIsVisible"),
    ("AActor", "bHidden"),
    ("AActor", "Owner"),
    ("AActor", "RootComponent"),
    ("AActor", "OwnedComponents"),
    // --- Component hierarchy ---
    ("UActorComponent", "bRegistered"),
    ("UActorComponent", "bRenderStateDirty"),
    ("UActorComponent", "bRenderTransformDirty"),
    ("UActorComponent", "bRenderDynamicDataDirty"),
    ("USceneComponent", "ComponentToWorld"),
    ("USceneComponent", "bVisible"),
    ("USceneComponent", "bHiddenInGame"),
    ("USceneComponent", "Mobility"),
    ("USceneComponent", "Bounds"),
    ("USceneComponent", "AttachParent"),
    ("USceneComponent", "AttachChildren"),
    ("USceneComponent", "RelativeLocation"),
    ("USceneComponent", "RelativeRotation"),
    ("USceneComponent", "RelativeScale3D"),
    ("UPrimitiveComponent", "MinDrawDistance"),
    ("UPrimitiveComponent", "LDMaxDrawDistance"),
    ("UPrimitiveComponent", "CachedMaxDrawDistance"),
    ("UPrimitiveComponent", "bRenderInMainPass"),
    ("UPrimitiveComponent", "bOwnerNoSee"),
    ("UPrimitiveComponent", "bOnlyOwnerSee"),
    ("UPrimitiveComponent", "CastShadow"),
    ("UPrimitiveComponent", "VisibilityId"),
    ("UPrimitiveComponent", "ComponentId"),
    ("UPrimitiveComponent", "BoundsScale"),
    ("UPrimitiveComponent", "SceneProxy"),
    ("UMeshComponent", "Materials"),
    // --- Static & Instanced Static Mesh ---
    ("UStaticMeshComponent", "ForcedLodModel"),
    ("UStaticMeshComponent", "PreviousLODLevel"),
    ("UStaticMeshComponent", "StaticMesh"),
    ("UStaticMeshComponent", "LODData"),
    ("UInstancedStaticMeshComponent", "PerInstanceSMData"),
    ("UInstancedStaticMeshComponent", "InstanceStartCullDistance"),
    ("UInstancedStaticMeshComponent", "InstanceEndCullDistance"),
    ("UInstancedStaticMeshComponent", "InstanceReorderTable"),
    ("UInstancedStaticMeshComponent", "RemovedInstances"),
    ("UInstancedStaticMeshComponent", "InstancesVisibility"),
    ("FInstancedStaticMeshInstanceData", "Transform"),
    ("FInstancedStaticMeshInstanceData", "LightmapUVBias"),
    ("FInstancedStaticMeshInstanceData", "ShadowmapUVBias"),
    // --- Skeletal Mesh ---
    ("USkinnedMeshComponent", "SkeletalMesh"),
    ("USkinnedMeshComponent", "SpaceBases"),
    ("USkinnedMeshComponent", "MasterPoseComponent"),
    ("USkinnedMeshComponent", "MasterBoneMap"),
    ("USkinnedMeshComponent", "BoneVisibilityStates"),
    ("USkinnedMeshComponent", "ForcedLodModel"),
    ("USkinnedMeshComponent", "PredictedLODLevel"),
    ("USkinnedMeshComponent", "MeshComponentUpdateFlag"),
    ("USkinnedMeshComponent", "bRecentlyRendered"),
    ("USkinnedMeshComponent", "MeshObject"),
    ("USkinnedMeshComponent", "CachedLocalBounds"),
    ("USkeletalMeshComponent", "SkeletalMesh"),
    ("USkeletalMeshComponent", "SpaceBases"),
    ("USkeletalMeshComponent", "MasterPoseComponent"),
    ("USkeletalMeshComponent", "MasterBoneMap"),
    ("USkeletalMeshComponent", "MeshComponentUpdateFlag"),
    ("USkeletalMeshComponent", "MeshObject"),
    ("USkeletalMeshComponent", "AnimationMode"),
    ("USkeletalMeshComponent", "AnimScriptInstance"),
    ("USkeletalMeshComponent", "LocalAtoms"),
    ("USkeletalMeshComponent", "CachedLocalAtoms"),
    ("USkeletalMeshComponent", "CachedSpaceBases"),
    ("USkeletalMeshComponent", "RequiredBones"),
    ("USkeletalMeshComponent", "GlobalAnimRateScale"),
    ("USkeletalMesh", "ImportedResource"),
    ("USkeletalMesh", "Skeleton"),
    ("USkeletalMesh", "Bounds"),
    ("USkeletalMesh", "Materials"),
    ("USkeletalMesh", "RefSkeleton"),
    ("USkeletalMesh", "RefBasesInvMatrix"),
    ("USkeletalMesh", "bUseFullPrecisionUVs"),
    ("TSharedPtr<FSkeletalMeshResource,0>", "Object"),
    ("FSkeletalMeshResource", "LODModels"),
    ("FSkeletalMeshResource", "bInitialized"),
    ("FStaticLODModel", "Sections"),
    ("FStaticLODModel", "Chunks"),
    ("FStaticLODModel", "ActiveBoneIndices"),
    ("FStaticLODModel", "RequiredBones"),
    ("FStaticLODModel", "MultiSizeIndexContainer"),
    ("FStaticLODModel", "NumVertices"),
    ("FStaticLODModel", "NumTexCoords"),
    ("FStaticLODModel", "VertexBufferGPUSkin"),
    ("FSkeletalMeshVertexBuffer", "bInfluencesByteSwapped"),
    ("FSkeletalMeshVertexBuffer", "bUseFullPrecisionUVs"),
    ("FSkeletalMeshVertexBuffer", "bNeedsCPUAccess"),
    ("FSkeletalMeshVertexBuffer", "bProcessedPackedPositions"),
    ("FSkeletalMeshVertexBuffer", "bExtraBoneInfluences"),
    ("FSkeletalMeshVertexBuffer", "VertexData"),
    ("FSkeletalMeshVertexBuffer", "Data"),
    ("FSkeletalMeshVertexBuffer", "Stride"),
    ("FSkeletalMeshVertexBuffer", "NumVertices"),
    ("FSkeletalMeshVertexBuffer", "NumTexCoords"),
    ("FSkeletalMeshVertexBuffer", "MeshOrigin"),
    ("FSkeletalMeshVertexBuffer", "MeshExtension"),
    ("FMultiSizeIndexContainer", "DataTypeSize"),
    ("FMultiSizeIndexContainer", "IndexBuffer"),
    ("FRawStaticIndexBuffer16or32<unsigned short>", "Indices"),
    ("FRawStaticIndexBuffer16or32<unsigned int>", "Indices"),
    ("FSkelMeshSection", "MaterialIndex"),
    ("FSkelMeshSection", "ChunkIndex"),
    ("FSkelMeshSection", "BaseIndex"),
    ("FSkelMeshSection", "NumTriangles"),
    ("FSkelMeshSection", "bDisabled"),
    ("FSkelMeshChunk", "BaseVertexIndex"),
    ("FSkelMeshChunk", "RigidVertices"),
    ("FSkelMeshChunk", "SoftVertices"),
    ("FSkelMeshChunk", "BoneMap"),
    ("FSkelMeshChunk", "NumRigidVertices"),
    ("FSkelMeshChunk", "NumSoftVertices"),
    ("FSkelMeshChunk", "MaxBoneInfluences"),
    ("FSoftSkinVertex", "Position"),
    ("FSoftSkinVertex", "TangentX"),
    ("FSoftSkinVertex", "TangentZ"),
    ("FSoftSkinVertex", "UVs"),
    ("FSoftSkinVertex", "Color"),
    ("FSoftSkinVertex", "InfluenceBones"),
    ("FSoftSkinVertex", "InfluenceWeights"),
    ("FRigidSkinVertex", "Position"),
    ("FRigidSkinVertex", "TangentX"),
    ("FRigidSkinVertex", "TangentZ"),
    ("FRigidSkinVertex", "UVs"),
    ("FRigidSkinVertex", "Color"),
    ("FRigidSkinVertex", "Bone"),
    ("TGPUSkinVertexBase<0>", "TangentX"),
    ("TGPUSkinVertexBase<0>", "TangentZ"),
    ("TGPUSkinVertexBase<0>", "InfluenceBones"),
    ("TGPUSkinVertexBase<0>", "InfluenceWeights"),
    ("TGPUSkinVertexBase<1>", "TangentX"),
    ("TGPUSkinVertexBase<1>", "TangentZ"),
    ("TGPUSkinVertexBase<1>", "InfluenceBones"),
    ("TGPUSkinVertexBase<1>", "InfluenceWeights"),
    ("TGPUSkinVertexFloat16Uvs<1,0>", "Position"),
    ("TGPUSkinVertexFloat16Uvs<1,0>", "UVs"),
    ("TGPUSkinVertexFloat32Uvs<1,0>", "Position"),
    ("TGPUSkinVertexFloat32Uvs<1,0>", "UVs"),
    ("TGPUSkinVertexFloat16Uvs<1,1>", "Position"),
    ("TGPUSkinVertexFloat16Uvs<1,1>", "UVs"),
    ("TGPUSkinVertexFloat32Uvs<1,1>", "Position"),
    ("TGPUSkinVertexFloat32Uvs<1,1>", "UVs"),
    ("FSkeletalMaterial", "MaterialInterface"),
    ("FSkeletalMaterial", "bEnableShadowCasting"),
    ("FReferenceSkeleton", "RefBoneInfo"),
    ("FReferenceSkeleton", "RefBonePose"),
    ("FMeshBoneInfo", "Name"),
    ("FMeshBoneInfo", "ParentIndex"),
    ("FSkeletalMeshObject", "SkeletalMeshResource"),
    ("FSkeletalMeshObjectGPUSkin", "DynamicData"),
    ("FDynamicSkelMeshObjectDataGPUSkin", "ReferenceToLocal"),
    ("FDynamicSkelMeshObjectDataGPUSkin", "LODIndex"),
    // --- Landscape ---
    ("ALandscapeProxy", "LandscapeSectionOffset"),
    ("ALandscapeProxy", "LandscapeMaterial"),
    ("ALandscapeProxy", "LandscapeHoleMaterial"),
    ("ALandscapeProxy", "LandscapeComponents"),
    ("ALandscapeProxy", "CollisionComponents"),
    ("ALandscapeProxy", "ComponentSizeQuads"),
    ("ALandscapeProxy", "SubsectionSizeQuads"),
    ("ALandscapeProxy", "NumSubsections"),
    ("ALandscapeProxy", "MaxPaintedLayersPerComponent"),
    ("ULandscapeComponent", "SectionBaseX"),
    ("ULandscapeComponent", "SectionBaseY"),
    ("ULandscapeComponent", "ComponentSizeQuads"),
    ("ULandscapeComponent", "SubsectionSizeQuads"),
    ("ULandscapeComponent", "NumSubsections"),
    ("ULandscapeComponent", "OverrideMaterial"),
    ("ULandscapeComponent", "OverrideHoleMaterial"),
    ("ULandscapeComponent", "MaterialInstance"),
    ("ULandscapeComponent", "WeightmapLayerAllocations"),
    ("ULandscapeComponent", "WeightmapTextures"),
    ("ULandscapeComponent", "XYOffsetmapTexture"),
    ("ULandscapeComponent", "WeightmapScaleBias"),
    ("ULandscapeComponent", "WeightmapSubsectionOffset"),
    ("ULandscapeComponent", "HeightmapScaleBias"),
    ("ULandscapeComponent", "HeightmapTexture"),
    ("ULandscapeComponent", "CachedLocalBox"),
    ("ULandscapeComponent", "CollisionComponent"),
    ("ULandscapeComponent", "ForcedLOD"),
    ("ULandscapeComponent", "LODBias"),
    ("FWeightmapLayerAllocationInfo", "LayerName_DEPRECATED"),
    ("FWeightmapLayerAllocationInfo", "LayerInfo"),
    ("FWeightmapLayerAllocationInfo", "WeightmapTextureIndex"),
    ("FWeightmapLayerAllocationInfo", "WeightmapTextureChannel"),
    ("ULandscapeLayerInfoObject", "LayerName"),
    ("ULandscapeLayerInfoObject", "Hardness"),
    ("ULandscapeLayerInfoObject", "bNoWeightBlend"),
    ("ULandscapeLayerInfoObject", "LayerUsageDebugColor"),
    ("FIntPoint", "X"),
    ("FIntPoint", "Y"),
    // --- Lights ---
    ("ULightComponentBase", "Intensity"),
    ("ULightComponentBase", "LightColor"),
    ("ULightComponentBase", "bAffectsWorld"),
    ("ULightComponentBase", "CastShadows"),
    ("ULightComponentBase", "CastStaticShadows"),
    ("ULightComponentBase", "CastDynamicShadows"),
    ("ULightComponentBase", "IndirectLightingIntensity"),
    ("ULightComponent", "Intensity"),
    ("ULightComponent", "LightColor"),
    ("ULightComponent", "CastShadows"),
    ("ULightComponent", "ShadowMapChannel"),
    ("ULightComponent", "MinRoughness"),
    ("ULightComponent", "ShadowBias"),
    ("ULightComponent", "LightFunctionMaterial"),
    ("ULightComponent", "SceneProxy"),
    ("UPointLightComponent", "AttenuationRadius"),
    ("UPointLightComponent", "MaxDrawDistance"),
    ("UPointLightComponent", "bUseInverseSquaredFalloff"),
    ("UPointLightComponent", "LightFalloffExponent"),
    ("UPointLightComponent", "SourceRadius"),
    ("UPointLightComponent", "SourceLength"),
    ("USpotLightComponent", "AttenuationRadius"),
    ("USpotLightComponent", "InnerConeAngle"),
    ("USpotLightComponent", "OuterConeAngle"),
    ("UDirectionalLightComponent", "Intensity"),
    ("UDirectionalLightComponent", "LightColor"),
    ("UDirectionalLightComponent", "ComponentToWorld"),
    ("UDirectionalLightComponent", "bAffectsWorld"),
    ("UDirectionalLightComponent", "DynamicShadowDistanceMovableLight"),
    ("UDirectionalLightComponent", "DynamicShadowCascades"),
    ("UDirectionalLightComponent", "LightSourceAngle"),
    ("UDirectionalLightComponent", "bUsedAsAtmosphereSunLight"),
    ("USkyLightComponent", "Intensity"),
    ("USkyLightComponent", "LightColor"),
    ("USkyLightComponent", "bAffectsWorld"),
    ("USkyLightComponent", "bLowerHemisphereIsBlack"),
    ("USkyLightComponent", "TrueSkyBrightness"),
    ("USkyLightComponent", "TrueSkyColorMultiplier"),
    ("UExponentialHeightFogComponent", "Priority"),
    ("UExponentialHeightFogComponent", "FogDensity"),
    ("UExponentialHeightFogComponent", "FogInscatteringColor"),
    ("UExponentialHeightFogComponent", "FogHeightFalloff"),
    ("UExponentialHeightFogComponent", "FogMaxOpacity"),
    ("UExponentialHeightFogComponent", "StartDistance"),
    // --- Static Mesh Geometry & Vertex/Index Buffers ---
    ("UStaticMesh", "RenderData"),
    ("UStaticMesh", "Materials"),
    ("UStaticMesh", "bRequiresCPUAccess"),
    ("UStaticMesh", "BodySetup"),
    ("FStaticMeshRenderData", "LODResources"),
    ("FStaticMeshRenderData", "ScreenSize"),
    ("FStaticMeshRenderData", "Bounds"),
    ("FStaticMeshLODResources", "VertexBuffer"),
    ("FStaticMeshLODResources", "PositionVertexBuffer"),
    ("FStaticMeshLODResources", "ColorVertexBuffer"),
    ("FStaticMeshLODResources", "IndexBuffer"),
    ("FStaticMeshLODResources", "DepthOnlyIndexBuffer"),
    ("FStaticMeshLODResources", "Sections"),
    ("FStaticMeshLODResources", "MaxDeviation"),
    ("FStaticMeshSection", "MaterialIndex"),
    ("FStaticMeshSection", "FirstIndex"),
    ("FStaticMeshSection", "NumTriangles"),
    ("FStaticMeshSection", "MinVertexIndex"),
    ("FStaticMeshSection", "MaxVertexIndex"),
    ("FStaticMeshSection", "bEnableCollision"),
    ("FStaticMeshSection", "bCastShadow"),
    ("FPositionVertexBuffer", "VertexData"),
    ("FPositionVertexBuffer", "Data"),
    ("FPositionVertexBuffer", "Stride"),
    ("FPositionVertexBuffer", "NumVertices"),
    ("FPositionVertex", "Position"),
    ("FStaticMeshVertexBuffer", "VertexData"),
    ("FStaticMeshVertexBuffer", "NumTexCoords"),
    ("FStaticMeshVertexBuffer", "Data"),
    ("FStaticMeshVertexBuffer", "Stride"),
    ("FStaticMeshVertexBuffer", "NumVertices"),
    ("FStaticMeshVertexBuffer", "bUseFullPrecisionUVs"),
    ("FRawStaticIndexBuffer", "IndexStorage"),
    ("FRawStaticIndexBuffer", "b32Bit"),
    // --- Materials & Textures ---
    ("UMaterialInterface", "SubsurfaceProfile"),
    ("UMaterialInterface", "FeatureLevelsToForceCompile"),
    ("UMaterial", "MaterialDomain"),
    ("UMaterial", "BlendMode"),
    ("UMaterial", "ShadingModel"),
    ("UMaterial", "OpacityMaskClipValue"),
    ("UMaterial", "TwoSided"),
    ("UMaterial", "ExpressionTextureReferences"),
    ("UMaterialInstance", "Parent"),
    ("UMaterialInstance", "ScalarParameterValues"),
    ("UMaterialInstance", "TextureParameterValues"),
    ("UMaterialInstance", "VectorParameterValues"),
    ("UMaterialInstance", "bOverrideBaseProperties"),
    ("UMaterialInstance", "BasePropertyOverrides"),
    ("UMaterialInstance", "StaticParameters"),
    ("FMaterialInstanceBasePropertyOverrides", "bOverride_OpacityMaskClipValue"),
    ("FMaterialInstanceBasePropertyOverrides", "bOverride_BlendMode"),
    ("FMaterialInstanceBasePropertyOverrides", "bOverride_ShadingModel"),
    ("FMaterialInstanceBasePropertyOverrides", "bOverride_TwoSided"),
    ("FMaterialInstanceBasePropertyOverrides", "OpacityMaskClipValue"),
    ("FMaterialInstanceBasePropertyOverrides", "BlendMode"),
    ("FMaterialInstanceBasePropertyOverrides", "ShadingModel"),
    ("FMaterialInstanceBasePropertyOverrides", "TwoSided"),
    ("FScalarParameterValue", "ParameterName"),
    ("FScalarParameterValue", "ParameterValue"),
    ("FVectorParameterValue", "ParameterName"),
    ("FVectorParameterValue", "ParameterValue"),
    ("FTextureParameterValue", "ParameterName"),
    ("FTextureParameterValue", "ParameterValue"),
    ("FStaticParameterSet", "StaticSwitchParameters"),
    ("FStaticSwitchParameter", "ParameterName"),
    ("FStaticSwitchParameter", "Value"),
    ("FStaticSwitchParameter", "bOverride"),
    ("UTexture", "SRGB"),
    ("UTexture", "CompressionSettings"),
    ("UTexture", "Filter"),
    ("UTexture", "LODGroup"),
    ("UTexture", "Resource"),
    ("UTexture2D", "SRGB"),
    ("UTexture2D", "CompressionSettings"),
    ("UTexture2D", "Filter"),
    ("UTexture2D", "LODGroup"),
    ("UTexture2D", "Resource"),
    ("UTexture2D", "RequestedMips"),
    ("UTexture2D", "ResidentMips"),
    ("UTexture2D", "ImportedSize"),
    ("UTexture2D", "AddressX"),
    ("UTexture2D", "AddressY"),
    ("UTexture2D", "bIsTerrainTexture"),
    ("UTexture2D", "PlatformData"),
    ("UTexture2D", "ResourceMem"),
    ("FTexturePlatformData", "SizeX"),
    ("FTexturePlatformData", "SizeY"),
    ("FTexturePlatformData", "NumSlices"),
    ("FTexturePlatformData", "PixelFormat"),
    ("FTexturePlatformData", "Mips"),
    ("FTexture2DMipMap", "SizeX"),
    ("FTexture2DMipMap", "SizeY"),
    ("FTexture2DMipMap", "BulkData"),
    ("FUntypedBulkData", "BulkDataFlags"),
    ("FUntypedBulkData", "ElementCount"),
    ("FUntypedBulkData", "BulkDataOffsetInFile"),
    ("FUntypedBulkData", "BulkDataSizeOnDisk"),
    ("FUntypedBulkData", "BulkData"),
    ("FTexture2DResource", "Owner"),
    ("FTexture2DResource", "PendingFirstMip"),
    ("FTexture2DResource", "CurrentFirstMip"),
    ("FTexture2DResource", "MipData"),
    // --- FName / WeakObjectPtr / GUObjectArray ---
    ("FName", "ComparisonIndex"),
    ("FName", "Number"),
    ("FNameEntry", "Index"),
    ("FNameEntry", "AnsiName"),
    ("FNameEntry", "WideName"),
    ("TStaticIndirectArrayThreadSafeRead<FNameEntry,4194304,16384>", "Chunks"),
    ("TStaticIndirectArrayThreadSafeRead<FNameEntry,4194304,16384>", "NumElements"),
    ("TStaticIndirectArrayThreadSafeRead<FNameEntry,4194304,16384>", "NumChunks"),
    ("FWeakObjectPtr", "ObjectIndex"),
    ("FWeakObjectPtr", "ObjectSerialNumber"),
    ("FUObjectArray", "ObjObjects"),
    ("FChunkedFixedUObjectArray", "Objects"),
    ("FChunkedFixedUObjectArray", "MaxElements"),
    ("FChunkedFixedUObjectArray", "NumElements"),
    ("FChunkedFixedUObjectArray", "MaxChunks"),
    ("FChunkedFixedUObjectArray", "NumChunks"),
    ("FUObjectItem", "Object"),
    ("FUObjectItem", "SerialNumber"),
    // --- View / Camera / Scene / Math ---
    ("FSceneViewFamily", "Views"),
    ("FSceneViewFamily", "FamilySizeX"),
    ("FSceneViewFamily", "FamilySizeY"),
    ("FSceneViewFamily", "RenderTarget"),
    ("FSceneViewFamily", "Scene"),
    ("FSceneViewFamily", "CurrentWorldTime"),
    ("FSceneViewFamily", "DeltaWorldTime"),
    ("FSceneViewFamily", "CurrentRealTime"),
    ("FSceneViewFamily", "bResolveScene"),
    ("FSceneView", "Family"),
    ("FSceneView", "ViewRect"),
    ("FSceneView", "FrameNumber"),
    ("FSceneView", "ViewMatrices"),
    ("FSceneView", "ViewLocation"),
    ("FSceneView", "ViewRotation"),
    ("FSceneView", "ViewProjectionMatrix"),
    ("FSceneView", "InvViewMatrix"),
    ("FSceneView", "bIsGameView"),
    ("FSceneView", "bIsSceneCapture"),
    ("FViewMatrices", "ProjMatrix"),
    ("FViewMatrices", "ViewMatrix"),
    ("FViewMatrices", "TranslatedViewProjectionMatrix"),
    ("FViewMatrices", "InvTranslatedViewProjectionMatrix"),
    ("FViewMatrices", "PreViewTranslation"),
    ("FViewMatrices", "ViewOrigin"),
    ("FTransform", "Rotation"),
    ("FTransform", "Translation"),
    ("FTransform", "Scale3D"),
    ("FBoxSphereBounds", "Origin"),
    ("FBoxSphereBounds", "BoxExtent"),
    ("FBoxSphereBounds", "SphereRadius"),
    ("FScene", "World"),
    ("FScene", "bReleased"),
    ("FScene", "bHasSkyLight"),
    ("FScene", "FeatureLevel"),
    ("FSceneRenderer", "Scene"),
    ("FSceneRenderer", "ViewFamily"),
    ("FSceneRenderer", "Views"),
    ("FSceneRenderer", "FrameNumber"),
    ("FSceneRenderer", "FeatureLevel"),
    // --- Slate & D3D11 SwapChain / Shared-Handle Handoff ---
    ("FSlateRHIRenderer", "WindowToViewportInfo"),
    ("FSlateRHIRenderer", "ViewMatrix"),
    ("FSlateRHIRenderer", "EnqueuedWindowDrawBuffer"),
    ("FSlateRHIRenderer", "DrawBuffers"),
    ("FSlateRHIRenderer::FViewportInfo", "ViewportRHI"),
    ("FSlateRHIRenderer::FViewportInfo", "DepthStencil"),
    ("FSlateRHIRenderer::FViewportInfo", "RenderTargetTexture"),
    ("FSlateRHIRenderer::FViewportInfo", "OSWindow"),
    ("FSlateRHIRenderer::FViewportInfo", "Width"),
    ("FSlateRHIRenderer::FViewportInfo", "Height"),
    ("FSlateRHIRenderer::FViewportInfo", "bFullscreen"),
    ("FSlateDrawBuffer", "WindowElementLists"),
    ("FSlateDrawBuffer", "Locked"),
    ("FD3D11Viewport", "D3DRHI"),
    ("FD3D11Viewport", "WindowHandle"),
    ("FD3D11Viewport", "SizeX"),
    ("FD3D11Viewport", "SizeY"),
    ("FD3D11Viewport", "bIsFullscreen"),
    ("FD3D11Viewport", "PixelFormat"),
    ("FD3D11Viewport", "SwapChain"),
    ("FD3D11Viewport", "BackBuffer"),
    ("FD3D11Viewport", "CustomPresent"),
    ("FD3D11TextureBase", "D3DRHI"),
    ("FD3D11TextureBase", "Resource"),
    ("TD3D11Texture2D<FD3D11BaseTexture2D>", "Resource"),
    ("FD3D11TextureBase", "ShaderResourceView"),
    ("FD3D11TextureBase", "RenderTargetViews"),
    ("FD3D11DynamicRHI", "Direct3DDeviceIMContext"),
    ("FD3D11DynamicRHI", "Direct3DDevice"),
    ("FD3D11DynamicRHI", "Viewports"),
    ("FD3D11DynamicRHI", "DrawingViewport"),
    ("FColor", "B"),
    ("FColor", "G"),
    ("FColor", "R"),
    ("FColor", "A"),
    ("FLinearColor", "R"),
    ("FLinearColor", "G"),
    ("FLinearColor", "B"),
    ("FLinearColor", "A"),
    ("FVector4", "X"),
    ("FVector4", "Y"),
    ("FVector4", "Z"),
    ("FVector4", "W"),
    ("FMatrix", "M"),
];

/// ASE UE 4.5 render, Slate, D3D11 present, global, and `UClass` public symbol RVAs resolved
/// from `ShooterGame.pdb` at build time into `renderer_bridge::rva::<NAME>` and `sym::<NAME>`.
pub const RENDERER_SYMBOLS: &[(&str, &str)] = &[
    // --- 3D Render & ViewFamily entry points ---
    (
        "FRendererModule_BeginRenderingViewFamily",
        "?BeginRenderingViewFamily@FRendererModule@@UEAAXPEAVFCanvas@@PEBVFSceneViewFamily@@@Z",
    ),
    (
        "FDeferredShadingSceneRenderer_Render",
        "?Render@FDeferredShadingSceneRenderer@@UEAAXAEAVFRHICommandListImmediate@@@Z",
    ),
    (
        "UGameViewportClient_Draw",
        "?Draw@UGameViewportClient@@UEAAXPEAVFViewport@@PEAVFCanvas@@@Z",
    ),
    // --- Slate UI & D3D11 Present / Backbuffer Handoff ---
    (
        "FSlateRHIRenderer_DrawWindows",
        "?DrawWindows@FSlateRHIRenderer@@UEAAXAEAVFSlateDrawBuffer@@@Z",
    ),
    (
        "FSlateRHIRenderer_DrawWindows_NoArg",
        "?DrawWindows@FSlateRHIRenderer@@UEAAXXZ",
    ),
    (
        "FSlateRHIRenderer_DrawWindows_Private",
        "?DrawWindows_Private@FSlateRHIRenderer@@AEAAXAEAVFSlateDrawBuffer@@@Z",
    ),
    (
        "FD3D11Viewport_Present",
        "?Present@FD3D11Viewport@@QEAA_N_N@Z",
    ),
    (
        "FD3D11Viewport_PresentChecked",
        "?PresentChecked@FD3D11Viewport@@AEAA_NH@Z",
    ),
    (
        "FD3D11DynamicRHI_RHIEndDrawingViewport",
        "?RHIEndDrawingViewport@FD3D11DynamicRHI@@UEAAXPEAVFRHIViewport@@_N1@Z",
    ),
    // --- Globals & VTables ---
    ("GetRendererModule", "?GetRendererModule@@YAAEAVIRendererModule@@XZ"),
    ("GWorld", "?GWorld@@3VUWorldProxy@@A"),
    ("GEngine", "?GEngine@@3PEAVUEngine@@EA"),
    ("GDynamicRHI", "?GDynamicRHI@@3PEAVFDynamicRHI@@EA"),
    ("GUObjectArray", "?GUObjectArray@@3VFUObjectArray@@A"),
    (
        "FName_GetNames",
        "?GetNames@FName@@CAAEAV?$TStaticIndirectArrayThreadSafeRead@UFNameEntry@@$0EAAAAA@$0EAAA@@@XZ",
    ),
    ("FRendererModule_VTable", "??_7FRendererModule@@6B@"),
    ("FSlateRHIRenderer_VTable", "??_7FSlateRHIRenderer@@6B@"),
    ("FD3D11Viewport_VTable", "??_7FD3D11Viewport@@6B@"),
    // --- UClass StaticClass / Z_Construct_UClass getters for zero-guess component classification ---
    (
        "USceneComponent_StaticClass",
        "?StaticClass@USceneComponent@@SAPEAVUClass@@XZ",
    ),
    (
        "UPrimitiveComponent_StaticClass",
        "?StaticClass@UPrimitiveComponent@@SAPEAVUClass@@XZ",
    ),
    (
        "UStaticMeshComponent_StaticClass",
        "?StaticClass@UStaticMeshComponent@@SAPEAVUClass@@XZ",
    ),
    (
        "UInstancedStaticMeshComponent_StaticClass",
        "?StaticClass@UInstancedStaticMeshComponent@@SAPEAVUClass@@XZ",
    ),
    (
        "USkeletalMeshComponent_StaticClass",
        "?StaticClass@USkeletalMeshComponent@@SAPEAVUClass@@XZ",
    ),
    (
        "ULightComponent_StaticClass",
        "?StaticClass@ULightComponent@@SAPEAVUClass@@XZ",
    ),
    (
        "UDirectionalLightComponent_StaticClass",
        "?StaticClass@UDirectionalLightComponent@@SAPEAVUClass@@XZ",
    ),
    (
        "USkyLightComponent_StaticClass",
        "?StaticClass@USkyLightComponent@@SAPEAVUClass@@XZ",
    ),
    (
        "UExponentialHeightFogComponent_StaticClass",
        "?StaticClass@UExponentialHeightFogComponent@@SAPEAVUClass@@XZ",
    ),
    (
        "USpotLightComponent_StaticClass",
        "?StaticClass@USpotLightComponent@@SAPEAVUClass@@XZ",
    ),
    (
        "UPointLightComponent_ZConstructClass",
        "?Z_Construct_UClass_UPointLightComponent@@YAPEAVUClass@@XZ",
    ),
    (
        "ULandscapeComponent_ZConstructClass",
        "?Z_Construct_UClass_ULandscapeComponent@@YAPEAVUClass@@XZ",
    ),
    (
        "ALandscapeProxy_ZConstructClass",
        "?Z_Construct_UClass_ALandscapeProxy@@YAPEAVUClass@@XZ",
    ),
    (
        "UStaticMesh_ZConstructClass",
        "?Z_Construct_UClass_UStaticMesh@@YAPEAVUClass@@XZ",
    ),
    (
        "USkeletalMesh_StaticClass",
        "?StaticClass@USkeletalMesh@@SAPEAVUClass@@XZ",
    ),
    (
        "UMaterialInterface_ZConstructClass",
        "?Z_Construct_UClass_UMaterialInterface@@YAPEAVUClass@@XZ",
    ),
    (
        "UMaterialInterface_StaticClass",
        "?StaticClass@UMaterialInterface@@SAPEAVUClass@@XZ",
    ),
    (
        "UMaterial_ZConstructClass",
        "?Z_Construct_UClass_UMaterial@@YAPEAVUClass@@XZ",
    ),
    (
        "UMaterial_StaticClass",
        "?StaticClass@UMaterial@@SAPEAVUClass@@XZ",
    ),
    (
        "UMaterialInstance_ZConstructClass",
        "?Z_Construct_UClass_UMaterialInstance@@YAPEAVUClass@@XZ",
    ),
    (
        "UTexture2D_ZConstructClass",
        "?Z_Construct_UClass_UTexture2D@@YAPEAVUClass@@XZ",
    ),
    (
        "UTexture2D_StaticClass",
        "?StaticClass@UTexture2D@@SAPEAVUClass@@XZ",
    ),
];

/// Field descriptor used by [`generate_game_with`] so multi-error diagnostics and fuzzy
/// suggestions can be tested offline without loading a 400 MB PDB.
#[derive(Clone, Debug)]
pub struct CatalogField {
    pub name: String,
    pub offset: u64,
    pub bitfield: Option<(u8, u8)>,
}

/// Minimal class/field/virtual lookup interface backing [`generate_game`].
pub trait GameTypeCatalog {
    fn has_class(&self, class: &str) -> bool;
    fn all_class_names(&self) -> Vec<&str>;
    fn class_size(&self, class: &str) -> Option<u64>;
    fn introduced_virtuals(&self, class: &str) -> Vec<(String, u32)>;
    fn direct_fields(&self, class: &str) -> Vec<CatalogField>;
    fn all_fields(&self, class: &str) -> Vec<CatalogField>;
}

impl GameTypeCatalog for Types<'_> {
    fn has_class(&self, class: &str) -> bool {
        self.def(class).is_some()
    }

    fn all_class_names(&self) -> Vec<&str> {
        self.defs().keys().map(String::as_str).collect()
    }

    fn class_size(&self, class: &str) -> Option<u64> {
        let c = self.def(class)?;
        self.size(c)
    }

    fn introduced_virtuals(&self, class: &str) -> Vec<(String, u32)> {
        let Some(c) = self.def(class) else { return Vec::new() };
        Types::introduced_virtuals(self, c)
            .into_iter()
            .map(|m| (m.name, m.slot))
            .collect()
    }

    fn direct_fields(&self, class: &str) -> Vec<CatalogField> {
        let Some(c) = self.def(class) else { return Vec::new() };
        self.fields(c)
            .into_iter()
            .map(|f| CatalogField {
                name: f.name,
                offset: f.offset,
                bitfield: self.bitfield_info(f.ty),
            })
            .collect()
    }

    fn all_fields(&self, class: &str) -> Vec<CatalogField> {
        let Some(c) = self.def(class) else { return Vec::new() };
        Types::all_fields(self, c)
            .into_iter()
            .map(|f| CatalogField {
                name: f.name,
                offset: f.offset,
                bitfield: f.bitfield,
            })
            .collect()
    }
}

fn format_did_you_mean(suggestions: &[String]) -> String {
    if suggestions.is_empty() {
        String::new()
    } else {
        format!(" (did you mean: {}?)", suggestions.join(", "))
    }
}

/// Vtable slots of the game classes (`slot::Class_Method`), curated SDK field offsets
/// (`field::Class_Field` + `_MASK` for bitfields), and class sizes (`size::Class`).
/// Free of other generated code so offline checks can include it.
///
/// Accumulates ALL missing classes, virtual methods, sizes, and fields in a single pass
/// and reports top-3 fuzzy/case-insensitive candidate names for each error.
pub fn generate_game(t: &Types) -> Result<String, String> {
    generate_game_with(t, GAME_VIRTUALS, GAME_SIZES, GAME_FIELDS)
}

/// Parameterized core of [`generate_game`] accepting any [`GameTypeCatalog`] and custom tables.
pub fn generate_game_with<C: GameTypeCatalog>(
    catalog: &C,
    virtuals: &[(&str, &str)],
    sizes: &[&str],
    fields: &[(&str, &str)],
) -> Result<String, String> {
    let mut o = String::from("// Generated by arkpdb from ShooterGame.pdb. Do not edit.\n#[allow(non_upper_case_globals)]\npub mod slot {\n");
    let mut errors: Vec<String> = Vec::new();

    // Lazily cached class-name list + per-missing-class suggestion cache so repeated missing
    // class entries don't re-scan the entire PDB type table.
    let mut cached_classes: Option<Vec<&str>> = None;
    let mut missing_class_hint_cache: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();
    let mut missing_class_hint = |class: &str| -> String {
        if let Some(h) = missing_class_hint_cache.get(class) {
            return h.clone();
        }
        let all = cached_classes.get_or_insert_with(|| catalog.all_class_names());
        let sugg = crate::filter::suggest_similar(class, all.iter().copied(), 3);
        let hint = format_did_you_mean(&sugg);
        missing_class_hint_cache.insert(class.to_string(), hint.clone());
        hint
    };

    for &(class, name) in virtuals {
        if !catalog.has_class(class) {
            let hint = missing_class_hint(class);
            errors.push(format!("slot {class}::{name}: class {class} not in PDB{hint}"));
            continue;
        }
        let all_v = catalog.introduced_virtuals(class);
        let matched: Vec<u32> = all_v
            .iter()
            .filter(|(mname, _)| mname == name)
            .map(|(_, slot)| *slot)
            .collect();
        match matched.as_slice() {
            [slot] => {
                let c_id = rust_ident(class);
                writeln!(o, "    pub const {c_id}_{name}: usize = {slot};").unwrap();
            }
            [] => {
                let sugg = crate::filter::suggest_similar(
                    name,
                    all_v.iter().map(|(m, _)| m.as_str()),
                    3,
                );
                let hint = format_did_you_mean(&sugg);
                errors.push(format!(
                    "slot {class}::{name}: 0 virtual declarations, want 1{hint}"
                ));
            }
            many => {
                errors.push(format!(
                    "slot {class}::{name}: {} virtual declarations, want 1",
                    many.len()
                ));
            }
        }
    }

    o += "}\n#[allow(non_upper_case_globals)]\npub mod size {\n";
    let mut seen_sizes = std::collections::HashSet::new();
    for &class in sizes {
        if !seen_sizes.insert(class) {
            continue;
        }
        if !catalog.has_class(class) {
            let hint = missing_class_hint(class);
            errors.push(format!("size {class}: class {class} not in PDB{hint}"));
            continue;
        }
        match catalog.class_size(class) {
            Some(sz) => {
                let c_id = rust_ident(class);
                writeln!(o, "    pub const {c_id}: usize = {sz};").unwrap();
            }
            None => errors.push(format!("size {class}: class {class} has no size in PDB")),
        }
    }

    o += "}\n#[allow(non_upper_case_globals)]\npub mod field {\n";
    let mut seen_fields = std::collections::HashSet::new();
    let mut direct_cache: std::collections::HashMap<&str, Vec<CatalogField>> =
        std::collections::HashMap::new();
    let mut inherited_cache: std::collections::HashMap<&str, Vec<CatalogField>> =
        std::collections::HashMap::new();
    for &(class, name) in fields {
        if !seen_fields.insert((class, name)) {
            continue;
        }
        if !catalog.has_class(class) {
            let hint = missing_class_hint(class);
            errors.push(format!("field {class}::{name}: class {class} not in PDB{hint}"));
            continue;
        }
        let direct = direct_cache
            .entry(class)
            .or_insert_with(|| catalog.direct_fields(class));
        let found = direct
            .iter()
            .find(|f| f.name == name)
            .map(|f| (f.offset, f.bitfield))
            .or_else(|| {
                let all = inherited_cache
                    .entry(class)
                    .or_insert_with(|| catalog.all_fields(class));
                all.iter()
                    .rev()
                    .find(|f| f.name == name)
                    .map(|f| (f.offset, f.bitfield))
            });
        let Some((offset, bitfield)) = found else {
            let all = inherited_cache
                .entry(class)
                .or_insert_with(|| catalog.all_fields(class));
            let sugg = crate::filter::suggest_similar(
                name,
                all.iter().map(|f| f.name.as_str()),
                3,
            );
            let hint = format_did_you_mean(&sugg);
            errors.push(format!("field {class}::{name}: not found{hint}"));
            continue;
        };
        let c_id = rust_ident(class);
        writeln!(o, "    pub const {c_id}_{name}: usize = {offset};").unwrap();
        // A bitfield also gets its mask within the 32-bit word at that offset.
        if let Some((position, length)) = bitfield {
            writeln!(o, "    pub const {c_id}_{name}_MASK: u32 = {:#x};", ((1u64 << length) - 1) << position).unwrap();
        }
    }
    o += "}\n";

    if !errors.is_empty() {
        let mut msg = format!("generate_game failed with {} error(s):\n", errors.len());
        for (idx, err) in errors.iter().enumerate() {
            writeln!(msg, "  {}. {err}", idx + 1).unwrap();
        }
        return Err(msg);
    }
    Ok(o)
}

/// Minimal public symbol RVA lookup interface backing [`generate_renderer_bridge_with`].
pub trait SymbolRvaCatalog {
    fn symbol_rva(&self, mangled_name: &str) -> Option<u32>;
}

impl SymbolRvaCatalog for std::collections::HashMap<String, u32> {
    fn symbol_rva(&self, mangled_name: &str) -> Option<u32> {
        self.get(mangled_name).copied()
    }
}

/// Scans `pdb`'s global public symbol stream once and collects RVAs for only the requested
/// mangled names, stopping early as soon as every requested symbol is resolved.
pub fn extract_selected_symbol_rvas<'s, S: pdb::Source<'s> + 's>(
    pdb: &mut pdb::PDB<'s, S>,
    wanted: &[(&str, &str)],
) -> Result<std::collections::HashMap<String, u32>, String> {
    use pdb::FallibleIterator;
    let map = pdb.address_map().map_err(|e| format!("pdb address_map: {e}"))?;
    let syms = pdb.global_symbols().map_err(|e| format!("pdb global_symbols: {e}"))?;
    let mut need: std::collections::HashSet<&str> = wanted.iter().map(|&(_, s)| s).collect();
    let mut found = std::collections::HashMap::with_capacity(need.len());
    let mut it = syms.iter();
    while let Some(sym) = it.next().map_err(|e| format!("pdb symbol iter: {e}"))? {
        if need.is_empty() {
            break;
        }
        if let Ok(pdb::SymbolData::Public(p)) = sym.parse() {
            let name = p.name.to_string();
            if need.contains(name.as_ref())
                && let Some(rva) = p.offset.to_rva(&map) {
                    need.remove(name.as_ref());
                    found.insert(name.into_owned(), rva.0);
                }
        }
    }
    Ok(found)
}

/// Generates `renderer_bridge.rs` containing every ASE UE 4.5 renderer/scene class size,
/// field offset (+ bitfield masks), virtual slot, and public function/global RVA directly
/// from `ShooterGame.pdb`. Zero hand-coded offsets or magic numbers.
pub fn generate_renderer_bridge<'s, S: pdb::Source<'s> + 's>(
    types: &Types<'_>,
    pdb: &mut pdb::PDB<'s, S>,
) -> Result<String, String> {
    let rvas = extract_selected_symbol_rvas(pdb, RENDERER_SYMBOLS)?;
    generate_renderer_bridge_with(
        types,
        &rvas,
        RENDERER_VIRTUALS,
        RENDERER_SIZES,
        RENDERER_FIELDS,
        RENDERER_SYMBOLS,
    )
}

/// Parameterized core of [`generate_renderer_bridge`] for both build-time PDB generation
/// and millisecond offline unit tests.
pub fn generate_renderer_bridge_with<C: GameTypeCatalog, S: SymbolRvaCatalog>(
    catalog: &C,
    symbols: &S,
    virtuals: &[(&str, &str)],
    sizes: &[&str],
    fields: &[(&str, &str)],
    symbol_rvas: &[(&str, &str)],
) -> Result<String, String> {
    let mut o = generate_game_with(catalog, virtuals, sizes, fields)?;
    let mut sym_errors: Vec<String> = Vec::new();
    let mut seen_syms = std::collections::HashSet::new();

    writeln!(o, "pub const GENERATED_VIRTUAL_COUNT: usize = {};", virtuals.len()).unwrap();
    writeln!(o, "pub const GENERATED_CLASS_COUNT: usize = {};", sizes.len()).unwrap();
    writeln!(o, "pub const GENERATED_FIELD_COUNT: usize = {};", fields.len()).unwrap();
    writeln!(o, "pub const GENERATED_SYMBOL_RVA_COUNT: usize = {};", symbol_rvas.len()).unwrap();

    o += "#[allow(non_upper_case_globals)]\npub mod rva {\n";
    let mut sym_mod = String::from("#[allow(non_upper_case_globals)]\npub mod sym {\n");
    for &(const_name, mangled) in symbol_rvas {
        if !seen_syms.insert(const_name) {
            continue;
        }
        match symbols.symbol_rva(mangled) {
            Some(rva) if rva != 0 => {
                writeln!(o, "    pub const {const_name}: u32 = {rva:#010x};").unwrap();
                writeln!(sym_mod, "    pub const {const_name}: &str = {mangled:?};").unwrap();
            }
            Some(_) => sym_errors.push(format!("symbol {const_name} ({mangled}): resolved to RVA 0")),
            None => sym_errors.push(format!("symbol {const_name} ({mangled}): not found in PDB")),
        }
    }
    o += "}\n";
    sym_mod += "}\n";
    o += &sym_mod;

    if !sym_errors.is_empty() {
        let mut msg = format!("generate_renderer_bridge failed with {} symbol error(s):\n", sym_errors.len());
        for (idx, err) in sym_errors.iter().enumerate() {
            writeln!(msg, "  {}. {err}", idx + 1).unwrap();
        }
        return Err(msg);
    }
    Ok(o)
}

pub fn generate(t: &Types) -> Result<String, String> {
    let mut o = String::new();
    let w = &mut o;
    writeln!(w, "// Generated by arkpdb from ShooterGame.pdb. Do not edit.").unwrap();
    writeln!(w, "use core::ffi::c_void;").unwrap();
    writeln!(w, "pub struct Slot {{ pub index: usize, pub name: &'static str, pub signature: &'static str }}").unwrap();
    let rhi = t.def(RHI_CLASS).ok_or("RHI class missing")?;
    let bases = t.bases(rhi);
    for table in &TABLES {
        let s = slots(t, table)?;
        let base_class = t.def(table.classes[0]).unwrap();
        let offset = bases
            .iter()
            .find(|(_, b)| *b == base_class || t.bases(*b).iter().any(|(_, bb)| *bb == base_class))
            .map(|(o, _)| *o)
            .unwrap_or(0);
        writeln!(w, "\npub mod {} {{", table.rust_name).unwrap();
        writeln!(w, "    use super::*;").unwrap();
        writeln!(w, "    /// Byte offset of this table's vptr inside the RHI object.").unwrap();
        writeln!(w, "    pub const VPTR_OFFSET: usize = {offset};").unwrap();
        writeln!(w, "    pub const SLOTS: usize = {};", s.len()).unwrap();
        let mut seen = std::collections::HashMap::<String, u32>::new();
        let mut names = vec![];
        for m in &s {
            let base = ident(&m.name);
            let n = seen.entry(base.clone()).or_default();
            *n += 1;
            names.push(if *n == 1 { base } else { format!("{base}_{}", n) });
        }
        writeln!(w, "    pub static TABLE: [Slot; SLOTS] = [").unwrap();
        for (m, n) in s.iter().zip(&names) {
            let args: Vec<String> = m.args.iter().map(|&a| t.name(a)).collect();
            let sig = format!("{} {}({})", t.name(m.ret), m.name, args.join(", "));
            writeln!(w, "        Slot {{ index: {}, name: {n:?}, signature: {sig:?} }},", m.slot).unwrap();
        }
        writeln!(w, "    ];").unwrap();
        writeln!(w, "    pub mod slot {{").unwrap();
        for (m, n) in s.iter().zip(&names) {
            writeln!(w, "        #[allow(non_upper_case_globals)] pub const {n}: usize = {};", m.slot).unwrap();
        }
        writeln!(w, "    }}").unwrap();
        writeln!(w, "    /// Win64 function types: `this` first, then the hidden return pointer when").unwrap();
        writeln!(w, "    /// the method returns a class by value, then the arguments.").unwrap();
        writeln!(w, "    pub mod sig {{").unwrap();
        writeln!(w, "        use super::super::*;").unwrap();
        for (m, n) in s.iter().zip(&names) {
            let mut params = vec!["this: *mut c_void".to_string()];
            let ret = if is_udt(t, m.ret) {
                params.push("ret: *mut c_void".into());
                " -> *mut c_void".to_string()
            } else {
                match abi(t, m.ret).as_str() {
                    "()" => String::new(),
                    r => format!(" -> {r}"),
                }
            };
            for (k, &a) in m.args.iter().enumerate() {
                params.push(format!("a{k}: {}", abi(t, a)));
            }
            writeln!(
                w,
                "        #[allow(non_camel_case_types)] pub type {n} = unsafe extern \"system\" fn({}){ret};",
                params.join(", ")
            )
            .unwrap();
        }
        writeln!(w, "    }}").unwrap();
        // One wrapper per slot with the slot's exact signature: tells the hooks layer a
        // call started and ended, and forwards to whatever the slot holds underneath.
        writeln!(w, "    pub mod wrap {{").unwrap();
        writeln!(w, "        use super::super::*;").unwrap();
        writeln!(w, "        const TABLE: usize = {};", if table.rust_name == "dynamic_rhi" { 0 } else { 1 }).unwrap();
        for (m, n) in s.iter().zip(&names) {
            let mut params = vec!["this: *mut c_void".to_string()];
            let mut call = vec!["this".to_string()];
            let ret = if is_udt(t, m.ret) {
                params.push("ret: *mut c_void".into());
                call.push("ret".into());
                " -> *mut c_void".to_string()
            } else {
                match abi(t, m.ret).as_str() {
                    "()" => String::new(),
                    r => format!(" -> {r}"),
                }
            };
            for (k, &a) in m.args.iter().enumerate() {
                params.push(format!("a{k}: {}", abi(t, a)));
                call.push(format!("a{k}"));
            }
            let first = if m.args.is_empty() { "core::ptr::null_mut()".to_string() } else { "a0 as *mut c_void".to_string() };
            let first = if m.args.first().is_some_and(|&a| !abi(t, a).starts_with('*')) { "core::ptr::null_mut()".into() } else { first };
            writeln!(
                w,
                "        #[allow(non_snake_case)] pub unsafe extern \"system\" fn {n}({}){ret} {{\n            let t = crate::hooks::enter(TABLE, {slot}, {first});\n            let f: super::sig::{n} = unsafe {{ core::mem::transmute(crate::hooks::original(TABLE, {slot})) }};\n            let r = unsafe {{ f({}) }};\n            crate::hooks::leave(TABLE, {slot}, t);\n            r\n        }}",
                params.join(", "),
                call.join(", "),
                slot = m.slot
            )
            .unwrap();
        }
        writeln!(w, "        pub fn all() -> [usize; super::SLOTS] {{ [").unwrap();
        for n in &names {
            writeln!(w, "            {n} as *const () as usize,").unwrap();
        }
        writeln!(w, "        ] }}").unwrap();
        writeln!(w, "    }}").unwrap();
        writeln!(w, "}}").unwrap();
    }
    Ok(o)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn curated_sdk_tables_have_no_duplicates_and_valid_idents() {
        let mut fields = HashSet::new();
        for &(class, field) in GAME_FIELDS {
            assert!(
                fields.insert((class, field)),
                "duplicate GAME_FIELDS entry: {class}::{field}"
            );
            assert!(!class.is_empty() && class.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
            assert!(!field.is_empty() && field.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
        }
        let mut virtuals = HashSet::new();
        for &(class, method) in GAME_VIRTUALS {
            assert!(
                virtuals.insert((class, method)),
                "duplicate GAME_VIRTUALS entry: {class}::{method}"
            );
        }
        let mut sizes = HashSet::new();
        for &class in GAME_SIZES {
            assert!(sizes.insert(class), "duplicate GAME_SIZES entry: {class}");
        }
        // Core classes requested by the SDK generator must all be represented.
        for required in [
            "UPrimalCharacterStatusComponent",
            "UPrimalInventoryComponent",
            "UPrimalItem",
            "APrimalDinoCharacter",
            "AShooterCharacter",
            "UPrimalGameData",
            "UUI_Inventory",
            "UPreviewImage",
            "UCanvas",
            "AShooterHUD",
            "UNetDriver",
            "UNetConnection",
            "APrimalWorldSettings",
            "ANPCZoneManager",
        ] {
            assert!(
                GAME_FIELDS.iter().any(|&(c, _)| c == required),
                "missing curated fields for {required}"
            );
            assert!(sizes.contains(required), "missing GAME_SIZES entry for {required}");
        }
    }

    struct MockClass {
        size: Option<u64>,
        virtuals: Vec<(String, u32)>,
        direct_fields: Vec<CatalogField>,
        all_fields: Vec<CatalogField>,
    }

    struct MockCatalog {
        classes: std::collections::HashMap<String, MockClass>,
    }

    impl GameTypeCatalog for MockCatalog {
        fn has_class(&self, class: &str) -> bool {
            self.classes.contains_key(class)
        }
        fn all_class_names(&self) -> Vec<&str> {
            self.classes.keys().map(String::as_str).collect()
        }
        fn class_size(&self, class: &str) -> Option<u64> {
            self.classes.get(class).and_then(|c| c.size)
        }
        fn introduced_virtuals(&self, class: &str) -> Vec<(String, u32)> {
            self.classes
                .get(class)
                .map(|c| c.virtuals.clone())
                .unwrap_or_default()
        }
        fn direct_fields(&self, class: &str) -> Vec<CatalogField> {
            self.classes
                .get(class)
                .map(|c| c.direct_fields.clone())
                .unwrap_or_default()
        }
        fn all_fields(&self, class: &str) -> Vec<CatalogField> {
            self.classes
                .get(class)
                .map(|c| c.all_fields.clone())
                .unwrap_or_default()
        }
    }

    fn mock_catalog() -> MockCatalog {
        let mut classes = std::collections::HashMap::new();
        let item_fields = vec![
            CatalogField { name: "ItemID".into(), offset: 0x100, bitfield: None },
            CatalogField { name: "ItemIcon".into(), offset: 0x120, bitfield: None },
            CatalogField { name: "bEquippedItem".into(), offset: 0x180, bitfield: Some((2, 1)) },
            CatalogField { name: "bIsBlueprint".into(), offset: 0x180, bitfield: Some((3, 1)) },
            CatalogField { name: "bIsEngram".into(), offset: 0x180, bitfield: Some((4, 1)) },
        ];
        classes.insert(
            "UPrimalItem".into(),
            MockClass {
                size: Some(0x3a0),
                virtuals: vec![("GetItemDescription".into(), 50), ("CanUse".into(), 51)],
                direct_fields: item_fields.clone(),
                all_fields: item_fields,
            },
        );
        let hud_fields = vec![
            CatalogField { name: "Canvas".into(), offset: 0x200, bitfield: None },
            CatalogField { name: "BigFont".into(), offset: 0x410, bitfield: None },
            CatalogField { name: "SmallFont".into(), offset: 0x420, bitfield: None },
        ];
        classes.insert(
            "AShooterHUD".into(),
            MockClass {
                size: Some(0x900),
                virtuals: vec![("DrawHUD".into(), 110)],
                direct_fields: hud_fields[1..].to_vec(),
                all_fields: hud_fields,
            },
        );
        MockCatalog { classes }
    }

    #[test]
    fn generate_game_collects_all_errors_with_fuzzy_suggestions() {
        let cat = mock_catalog();
        let err = generate_game_with(
            &cat,
            &[
                ("AShooterHUD", "DrawHud"),       // case-insensitive virtual typo
                ("AShooterHUDX", "DrawHUD"),      // missing class in virtuals
            ],
            &[
                "UPrimalItem",                    // ok
                "AShooterHD",                     // missing class in sizes
            ],
            &[
                ("UPrimalItem", "bIsEquipped"),   // ARK spelling difference -> bEquippedItem
                ("AShooterHUD", "Canvs"),         // typo on inherited field -> Canvas
                ("UPrimalItem", "ItemIcon"),      // ok
                ("UPrimalItm", "ItemID"),         // missing class in fields
            ],
        )
        .expect_err("expected multi-error diagnostic");

        assert!(err.contains("generate_game failed with 6 error(s):"), "err:\n{err}");
        assert!(err.contains("slot AShooterHUD::DrawHud") && err.contains("did you mean: DrawHUD"), "err:\n{err}");
        assert!(err.contains("slot AShooterHUDX::DrawHUD") && err.contains("did you mean: AShooterHUD"), "err:\n{err}");
        assert!(err.contains("size AShooterHD") && err.contains("did you mean: AShooterHUD"), "err:\n{err}");
        assert!(
            err.contains("field UPrimalItem::bIsEquipped") && err.contains("did you mean: bEquippedItem"),
            "err:\n{err}"
        );
        assert!(err.contains("field AShooterHUD::Canvs") && err.contains("did you mean: Canvas"), "err:\n{err}");
        assert!(err.contains("field UPrimalItm::ItemID") && err.contains("did you mean: UPrimalItem"), "err:\n{err}");
    }

    #[test]
    fn generate_game_emits_valid_rust_when_all_symbols_resolve() {
        let cat = mock_catalog();
        let out = generate_game_with(
            &cat,
            &[("AShooterHUD", "DrawHUD")],
            &["UPrimalItem", "AShooterHUD"],
            &[("UPrimalItem", "bEquippedItem"), ("AShooterHUD", "Canvas")],
        )
        .expect("should succeed");
        assert!(out.contains("pub const AShooterHUD_DrawHUD: usize = 110;"));
        assert!(out.contains("pub const UPrimalItem: usize = 928;"));
        assert!(out.contains("pub const UPrimalItem_bEquippedItem: usize = 384;"));
        assert!(out.contains("pub const UPrimalItem_bEquippedItem_MASK: u32 = 0x4;"));
        assert!(out.contains("pub const AShooterHUD_Canvas: usize = 512;"));
    }

    #[test]
    fn renderer_bridge_tables_have_no_duplicates_and_required_classes() {
        let mut fields = HashSet::new();
        for &(class, field) in RENDERER_FIELDS {
            assert!(
                fields.insert((class, field)),
                "duplicate RENDERER_FIELDS entry: {class}::{field}"
            );
            assert!(!class.is_empty());
            assert!(!field.is_empty() && field.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
        }
        let mut virtuals = HashSet::new();
        for &(class, method) in RENDERER_VIRTUALS {
            assert!(
                virtuals.insert((class, method)),
                "duplicate RENDERER_VIRTUALS entry: {class}::{method}"
            );
        }
        let mut sizes = HashSet::new();
        for &class in RENDERER_SIZES {
            assert!(sizes.insert(class), "duplicate RENDERER_SIZES entry: {class}");
        }
        let mut syms = HashSet::new();
        for &(const_name, mangled) in RENDERER_SYMBOLS {
            assert!(syms.insert(const_name), "duplicate RENDERER_SYMBOLS entry: {const_name}");
            assert!(!const_name.is_empty() && const_name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
            assert!(mangled.starts_with('?'), "expected MSVC mangled symbol for {const_name}: {mangled}");
        }
        for required in [
            "UWorld",
            "ULevel",
            "AActor",
            "USceneComponent",
            "UPrimitiveComponent",
            "UStaticMeshComponent",
            "UInstancedStaticMeshComponent",
            "USkeletalMeshComponent",
            "USkeletalMesh",
            "FSkeletalMeshResource",
            "FStaticLODModel",
            "FSkeletalMeshVertexBuffer",
            "FSkelMeshChunk",
            "FSkelMeshSection",
            "ALandscapeProxy",
            "ULandscapeComponent",
            "FWeightmapLayerAllocationInfo",
            "ULandscapeLayerInfoObject",
            "ULightComponent",
            "UDirectionalLightComponent",
            "USkyLightComponent",
            "UExponentialHeightFogComponent",
            "UStaticMesh",
            "FStaticMeshLODResources",
            "FPositionVertexBuffer",
            "FStaticMeshVertexBuffer",
            "FRawStaticIndexBuffer",
            "UMaterialInterface",
            "UMaterialInstance",
            "FScalarParameterValue",
            "FVectorParameterValue",
            "FTextureParameterValue",
            "UTexture2D",
            "FTexturePlatformData",
            "FTexture2DMipMap",
            "FUntypedBulkData",
            "FName",
            "FNameEntry",
            "FUObjectArray",
            "FSceneViewFamily",
            "FSceneView",
            "FViewMatrices",
            "FSlateRHIRenderer",
            "FD3D11Viewport",
            "FD3D11TextureBase",
        ] {
            assert!(sizes.contains(required), "missing RENDERER_SIZES entry for {required}");
            assert!(
                RENDERER_FIELDS.iter().any(|&(c, _)| c == required),
                "missing RENDERER_FIELDS entry for {required}"
            );
        }
    }

    #[test]
    fn generate_renderer_bridge_emits_rvas_and_reports_missing_symbols() {
        let cat = mock_catalog();
        let mut syms = std::collections::HashMap::new();
        syms.insert("?BeginRenderingViewFamily@FRendererModule@@UEAAXXZ".into(), 0x0391_2710);
        let ok = generate_renderer_bridge_with(
            &cat,
            &syms,
            &[("AShooterHUD", "DrawHUD")],
            &["UPrimalItem"],
            &[("UPrimalItem", "bEquippedItem")],
            &[("BeginRendering", "?BeginRenderingViewFamily@FRendererModule@@UEAAXXZ")],
        )
        .expect("should emit bridge");
        assert!(ok.contains("pub const GENERATED_SYMBOL_RVA_COUNT: usize = 1;"));
        assert!(ok.contains("pub const BeginRendering: u32 = 0x03912710;"));
        assert!(ok.contains("pub const BeginRendering: &str = \"?BeginRenderingViewFamily@FRendererModule@@UEAAXXZ\";"));

        let err = generate_renderer_bridge_with(
            &cat,
            &syms,
            &[("AShooterHUD", "DrawHUD")],
            &["UPrimalItem"],
            &[("UPrimalItem", "bEquippedItem")],
            &[("MissingHook", "?Missing@Foo@@UEAAXXZ")],
        )
        .expect_err("missing symbol must fail closed");
        assert!(err.contains("symbol MissingHook"), "err:\n{err}");
    }

    #[test]
    fn verify_ase_renderer_bridge_against_shootergame_pdb() {
        let candidates = [
            std::env::var("ARK_DIR").ok(),
            Some("/srv/ark/winclient/game".to_string()),
            Some(r"C:\Program Files (x86)\Steam\steamapps\common\ARK".to_string()),
            std::env::var("USERPROFILE").ok().map(|h| format!(r"{h}\.openark\ase-dev\ARK")), // Steam-CDN dev copy
        ];
        let pdb_path = candidates
            .into_iter()
            .flatten()
            .map(|root| std::path::PathBuf::from(root).join("ShooterGame/Binaries/Win64/ShooterGame.pdb"))
            .find(|p| p.is_file());
        let Some(pdb_path) = pdb_path else {
            eprintln!("skipping ShooterGame.pdb verification: PDB not present in this environment");
            return;
        };
        let file = std::fs::File::open(&pdb_path).expect("open ShooterGame.pdb");
        let mut pdb = pdb::PDB::open(file).expect("parse ShooterGame.pdb");
        let raw_tpi = crate::types::read_raw_tpi(&mut pdb).expect("raw TPI stream");
        let info = pdb.type_information().expect("type stream");
        let types = Types::new(&info, raw_tpi).expect("build Types");
        let generated = generate_renderer_bridge(&types, &mut pdb)
            .expect("every ASE renderer class, field, virtual slot, and symbol RVA must resolve");
        assert!(generated.contains(&format!("pub const GENERATED_CLASS_COUNT: usize = {};", RENDERER_SIZES.len())));
        assert!(generated.contains(&format!("pub const GENERATED_FIELD_COUNT: usize = {};", RENDERER_FIELDS.len())));
        assert!(generated.contains(&format!("pub const GENERATED_VIRTUAL_COUNT: usize = {};", RENDERER_VIRTUALS.len())));
        assert!(generated.contains(&format!("pub const GENERATED_SYMBOL_RVA_COUNT: usize = {};", RENDERER_SYMBOLS.len())));
        assert!(generated.contains("pub const FRendererModule_BeginRenderingViewFamily: u32 = "));
        assert!(generated.contains("pub const FDeferredShadingSceneRenderer_Render: u32 = "));
        assert!(generated.contains("pub const FSlateRHIRenderer_DrawWindows_Private: u32 = "));
        assert!(generated.contains("pub const FD3D11Viewport_Present: u32 = "));
        assert!(generated.contains("pub const FSlateRHIRenderer_FViewportInfo_ViewportRHI: usize = "));
        assert!(generated.contains("pub const TD3D11Texture2D_FD3D11BaseTexture2D__Resource: usize = "));
        assert!(generated.contains("pub const UDirectionalLightComponent_Intensity: usize = "));
        assert!(generated.contains("pub const UDirectionalLightComponent_LightColor: usize = "));
        assert!(generated.contains("pub const UDirectionalLightComponent_ComponentToWorld: usize = "));
        assert!(generated.contains("pub const USkyLightComponent_Intensity: usize = "));
        assert!(generated.contains("pub const USkyLightComponent_LightColor: usize = "));
        assert!(generated.contains("pub const UExponentialHeightFogComponent_FogDensity: usize = "));
        assert!(generated.contains("pub const UExponentialHeightFogComponent_FogHeightFalloff: usize = "));
        assert!(generated.contains("pub const UExponentialHeightFogComponent_FogInscatteringColor: usize = "));
        assert!(generated.contains("pub const UExponentialHeightFogComponent_StartDistance: usize = "));
        assert!(generated.contains("pub const USkyLightComponent_StaticClass: u32 = "));
        assert!(generated.contains("pub const UExponentialHeightFogComponent_StaticClass: u32 = "));
        assert!(generated.contains("pub const UMaterialInstance_ScalarParameterValues: usize = "));
        assert!(generated.contains("pub const UMaterialInstance_VectorParameterValues: usize = "));
        assert!(generated.contains("pub const UMaterialInstance_TextureParameterValues: usize = "));
        assert!(generated.contains("pub const FScalarParameterValue_ParameterValue: usize = "));
        assert!(generated.contains("pub const FVectorParameterValue_ParameterValue: usize = "));
        assert!(generated.contains("pub const FTextureParameterValue_ParameterValue: usize = "));
        assert!(generated.contains("pub const UTexture2D_PlatformData: usize = "));
        assert!(generated.contains("pub const UTexture2D_SRGB_MASK: u32 = "));
        assert!(generated.contains("pub const ALandscapeProxy_LandscapeComponents: usize = "));
        assert!(generated.contains("pub const ULandscapeComponent_WeightmapLayerAllocations: usize = "));
        assert!(generated.contains("pub const FWeightmapLayerAllocationInfo_WeightmapTextureChannel: usize = "));
        assert!(generated.contains("pub const ULandscapeLayerInfoObject_LayerName: usize = "));
        assert!(generated.contains("pub const USkeletalMesh_ImportedResource: usize = "));
        assert!(generated.contains("pub const USkeletalMesh_RefBasesInvMatrix: usize = "));
        assert!(generated.contains("pub const FSkeletalMeshResource_LODModels: usize = "));
        assert!(generated.contains("pub const FStaticLODModel_VertexBufferGPUSkin: usize = "));
        assert!(generated.contains("pub const FSkeletalMeshVertexBuffer_bExtraBoneInfluences: usize = "));
        assert!(generated.contains("pub const FSkelMeshChunk_BoneMap: usize = "));
        assert!(generated.contains("pub const FDynamicSkelMeshObjectDataGPUSkin_ReferenceToLocal: usize = "));
        assert!(generated.contains("pub const FName_GetNames: u32 = "));
        assert!(generated.contains("pub const GUObjectArray: u32 = "));
        assert!(generated.contains("pub const ALandscapeProxy_ZConstructClass: u32 = "));
    }
}
