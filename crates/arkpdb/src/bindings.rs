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

/// Virtual methods resolved from `ShooterGame.pdb` into `slot::Class_Method`.
/// Field offsets for server builds are still read at runtime from `ShooterGameServer.pdb`,
/// because the client DLL isn't compiled against the server PDB.
pub const GAME_VIRTUALS: &[(&str, &str)] = &[
    ("UEngine", "Tick"),
    ("APlayerController", "ConsoleCommand"),
    ("AController", "SetControlRotation"),
    ("AHUD", "DrawHUD"),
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
    "UUI_Inventory",
    "UUI_Hub",
    "UUI_MapMarkersEntry",
    "APrimalCharacter",
    "APrimalDinoCharacter",
    "AShooterCharacter",
    "AShooterPlayerController",
    "AShooterPlayerState",
    "AShooterGameState",
    "AShooterWeapon",
    "UPrimalCharacterStatusComponent",
    "UPrimalInventoryComponent",
    "UPrimalItem",
    "UPrimalGameData",
    "FPrimalItemQuality",
    "APrimalStructure",
    "APrimalStructureItemContainer",
    "APrimalStructureBed",
    "APrimalWorldSettings",
    "ANPCZoneManager",
    "UNetDriver",
    "UNetConnection",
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
    ("ACharacter", "Mesh"),
    ("ACharacter", "CapsuleComponent"),
    ("ACharacter", "CharacterMovement"),
    ("USkinnedMeshComponent", "SpaceBases"),
    ("UCapsuleComponent", "CapsuleRadius"),
    ("UCapsuleComponent", "CapsuleHalfHeight"),
    ("UCharacterMovementComponent", "MovementMode"),

    // --- Controllers, PlayerState & Tribe ---
    ("AController", "Pawn"),
    ("AController", "ControlRotation"),
    ("AController", "PlayerState"),
    ("APlayerController", "Player"),
    ("APlayerController", "NetConnection"),
    ("APlayerController", "bShowMouseCursor"),
    ("APlayerController", "PlayerCameraManager"),
    ("ABasePlayerController", "bCheatEnabled"),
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
    ("FPrimalPlayerCharacterConfigStructReplicated", "PlayerCharacterName"),
    ("FUniqueNetIdSteamOrEOS", "UniqueIdAsUint64"),
    ("FTribeData", "TribeID"),

    // --- World Settings, GameState, DayCycle, Biomes & Spawners ---
    ("AShooterGameState", "DayNumber"),
    ("AShooterGameState", "NetworkTime"),
    ("AShooterGameState", "bDisableStructurePlacementCollision"),
    ("AShooterGameState", "bPreventFloatingFoundationsInAir"),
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
    ("AShooterCharacter", "PlayerName"),
    ("AShooterCharacter", "bIsRiding"),
    ("AShooterCharacter", "bIsFemale"),
    ("AShooterCharacter", "RidingDino"),
    ("AShooterCharacter", "MountedDino"),
    ("AShooterCharacter", "CurrentWeapon"),
    ("AShooterCharacter", "MyCharacterStatusComponent"),
    ("AShooterCharacter", "MyInventoryComponent"),
    ("AShooterCharacter", "TribeName"),
    ("AShooterCharacter", "TargetingTeam"),
    ("AShooterCharacter", "LinkedPlayerDataID"),

    // --- Primal Dino Character (requires LF_INDEX fieldlist support in arkpdb::types) ---
    ("APrimalDinoCharacter", "DinoNameTag"),
    ("APrimalDinoCharacter", "TamedName"),
    ("APrimalDinoCharacter", "TamerString"),
    ("APrimalDinoCharacter", "ColorSetIndices"),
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
    ("UPrimalItem", "MyEquipmentType"),
    ("UPrimalItem", "SlotIndex"),
    ("UPrimalItem", "ItemQuantity"),
    ("UPrimalItem", "bEquippedItem"),
    ("UPrimalItem", "bIsBlueprint"),
    ("UPrimalItem", "bIsEngram"),
    ("UPrimalGameData", "ItemQualityDefinitions"),
    ("UPrimalGameData", "StatusValueModifierDescriptions"),
    ("UPrimalGameData", "EngramBlueprintClasses"),
    ("UPrimalGameData", "MasterItemList"),
    ("FPrimalItemQuality", "QualityColor"),
    ("FPrimalItemQuality", "QualityName"),
    ("FPrimalItemQuality", "QualityRandomMultiplierThreshold"),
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

    // --- Structures & Beds ---
    ("APrimalStructurePlacer", "CurrentPlacingStructure"),
    ("APrimalStructurePlacer", "PlaceableStructures"),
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
    ("APrimalStructureBed", "BedName"),
    ("APrimalStructureBed", "LinkedPlayerID"),
    ("APrimalStructureBed", "LinkedPlayerName"),
    ("APrimalStructureBed", "UseCooldownTime"),
    ("APrimalStructureBed", "NextAllowedUseTime"),
    ("APrimalStructureBed", "bDestroyAfterRespawnUse"),

    // --- HUD, Canvas, Textures, Preview & UI Widgets ---
    ("AHUD", "Canvas"),
    ("AHUD", "PlayerOwner"),
    ("AShooterHUD", "BigFont"),
    ("AShooterHUD", "NormalFont"),
    ("AShooterHUD", "SmallFont"),
    ("AShooterHUD", "ShadowedFont"),
    ("AShooterHUD", "CurrentOpenedInventory"),
    ("AShooterHUD", "CurrentlyOpenedHubUI"),
    ("AShooterHUD", "bChatVisible"),
    ("AShooterHUD", "CurrentRadialSelector"),
    ("AShooterHUD", "DeathIcon"),
    ("AShooterHUD", "MyPlayerHUD"),
    ("AShooterHUD", "ChatBoxUI"),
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
    ("UUI_Inventory", "ViewingInventoryComp"),
    ("UUI_Inventory", "bHasRemoteInventory"),
    ("UUI_Inventory", "PlayerCharacterPanel"),
    ("UUI_Inventory", "PlayerInventoryPanel"),
    ("UUI_Inventory", "RemoteInventoryPanel"),
    ("UUI_Inventory", "StatsPanel"),
    ("UUI_Hub", "InventoryUITemplate"),
    ("UUI_Hub", "TribeManagerUITemplate"),
    ("UUI_Hub", "EngramsMenuUITemplate"),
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
                writeln!(o, "    pub const {class}_{name}: usize = {slot};").unwrap();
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
            Some(sz) => writeln!(o, "    pub const {class}: usize = {sz};").unwrap(),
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
        writeln!(o, "    pub const {class}_{name}: usize = {offset};").unwrap();
        // A bitfield also gets its mask within the 32-bit word at that offset.
        if let Some((position, length)) = bitfield {
            writeln!(o, "    pub const {class}_{name}_MASK: u32 = {:#x};", ((1u64 << length) - 1) << position).unwrap();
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
}
