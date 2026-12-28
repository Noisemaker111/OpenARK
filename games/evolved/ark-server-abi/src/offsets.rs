//! Verified Linux ShooterGameServer (v361.7) binary addresses, prologues, vtable slots, and UE4 struct field offsets.
//!
//! Everything here is the **Linux** server. The Windows `ShooterGameServer.pdb` that
//! `openark pdb server ...` reads is a different build: its addresses are PE RVAs (never Linux
//! addresses) and its field offsets differ (MSVC vs GCC layout: `AActor` is 8 bytes smaller on
//! Linux from `+0x88` on, `UWorld::TimeSeconds` sits `0x20` lower, `AShooterPlayerController`
//! fields `0xc0` lower). [`WINDOWS_PDB_VS_LINUX`] holds measured pairs. The Linux exe has no
//! DWARF, so Linux truth comes from: the consts in this file, `openark pdb server-linux sym|disasm`
//! (the box pdbscan maps Windows names onto the stripped ELF), `openark pdb server-linux fields
//! <Class>` (the runtime reflection dump, UPROPERTY fields only), and `reflect::get` by name at
//! runtime. Never copy an offset from `openark pdb server fields` into Linux code.

/// Measured `(field, Windows ShooterGameServer.pdb offset, Linux offset)` pairs: the same field
/// moves between the two builds, so a Windows PDB offset is never a Linux offset.
/// Windows side: `openark pdb server fields <Class> --match <Field>` (Dec 14 2026); Linux side: the
/// const named in the comment, verified in the Linux disassembly cited there.
pub const WINDOWS_PDB_VS_LINUX: &[(&str, usize, usize)] = &[
    ("AActor::bPendingNetUpdate (byte)", 0x91, ACTOR_NET_DIRTY_BYTE),
    ("AActor::Owner", 0x98, ACTOR_OWNER),
    ("AActor::Instigator", 0x220, ACTOR_INSTIGATOR),
    ("AActor::RootComponent", 0x250, ACTOR_ROOT_COMPONENT),
    ("UWorld::TimeSeconds", 0xaf0, WORLD_TIME_SECONDS),
    // Linux 0xaa0: AShooterPlayerController::ServerViewRemoteInventory disassembly (Dec 14 2026).
    ("AShooterPlayerController::RemoteViewingInventories", 0xb60, 0xaa0),
];

/// Linux ShooterGameServer is non-PIE (loaded at 0x400000); executable text ends below this address.
pub const EXE_END: usize = 0x0600_0000;

/// Wild creatures belong to teams < 50_000; players and tribes start at 50_000.
pub const WILD_TEAM_MAX: i32 = 50_000;

/// Full-rate combat/hitbox radius around each player (150 m). Shared by arkfix adaptive tick,
/// livemods netrate replication/animation, and livemods arrow hitreg.
pub const COMBAT_RADIUS_CM: f32 = 15_000.0;

// ---------------------------------------------------------------------------
// Global engine pointers and counters (Linux ShooterGameServer v361.7)
// ---------------------------------------------------------------------------
pub const GENGINE: usize = 0x59958f8;
pub const GWARN: usize = 0x59202c8;
pub const NAMES_PTR: usize = 0x5956f30;
pub const GFRAME_COUNTER: usize = 0x5938be8;
pub const GUNSTASIS_FRAME_COUNTER: usize = 0x58257e0;
pub const GUOBJECT_CHUNKS: usize = 0x595b7f0;
pub const GUOBJECT_NUM: usize = 0x595b804;
pub const ACTIVE_MODS: usize = 0x5957488;
pub const TICK_MANAGER: usize = 0x5996c08;
pub const HEARTBEAT_RUN_FLAG: usize = 0x597b624;
pub const EXIT_SAVE_PENDING: usize = 0x5938b27;
pub const REQUESTING_EXIT: usize = 0x5938b26;
pub const SYSCALL_PLT: usize = 0x6471f0;
pub const SYSCALL_GOT: usize = 0x5824780;
/// `R_X86_64_JUMP_SLOT` GOT entries of the exe's own libc imports used by `FSocketBSD::RecvFrom` /
/// `SendTo` (`readelf -r ShooterGameServer`; lazy binding, no RELRO, so the slots are writable).
pub const RECVFROM_GOT: usize = 0x5824c18;
pub const SENDTO_GOT: usize = 0x5824960;
/// Linux ASE game transport also sends scatter/gather UDP messages (readelf -rW, sendmsg@GLIBC_2.2.5).
pub const SENDMSG_GOT: usize = 0x5824d50;
/// `UNetDriver::TickFlush(float)` (pdbscan MAP EXACT via `UIpNetDriver` vtable[82]): every connection's
/// `LowLevelSend` for the frame happens inside it.
pub const NET_DRIVER_TICK_FLUSH: usize = 0x2733500;
pub const NET_DRIVER_TICK_FLUSH_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x53];

/// `FRepLayout::RebuildConditionalProperties(FRepState&, const FRepChangedPropertyTracker&, const FReplicationFlags&)`,
/// called from `FRepLayout::ReplicateProperties` (`0x27cbb20`) when a connection's `RepFlags` or its tracker's
/// `ActiveStatusChanged` differ from the last send.
pub const REP_LAYOUT_REBUILD_CONDITIONAL: usize = 0x27cc200;
pub const REP_LAYOUT_REBUILD_CONDITIONAL_PROLOGUE: &[u8] = &[
    0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x48, 0x83, 0xec, 0x28, 0x48, 0x89, 0x4d, 0xb8,
    0x49, 0x89, 0xd4, 0x49, 0x89, 0xf6, 0x48, 0x89, 0xfb,
];
/// Its loop: `ConditionalLifetime` at `[layout+30h]`, 8 bytes each, the condition at `+4` indexing a table whose first
/// entry (`COND_None`) is always true; the tracker's `Parents` at `[tracker+18h]`, 24 bytes each, `Active` at `+10h`.
pub const REP_LAYOUT_REBUILD_LOOP: usize = 0x27cc2e0;
pub const REP_LAYOUT_REBUILD_LOOP_BYTES: &[u8] = &[
    0x4c, 0x8b, 0x7b, 0x30, 0x43, 0x8b, 0x44, 0xf7, 0x04, 0x80, 0x7c, 0x05, 0xc7, 0x00, 0x74, 0x3d, 0x43, 0x0f, 0xb7, 0x04, 0xf7,
    0x49, 0x8b, 0x4c, 0x24, 0x18, 0x48, 0x8d, 0x04, 0x40, 0xf6, 0x44, 0xc1, 0x10, 0x01,
];

pub const GPHYSX_SCENE_MAP_DATA: usize = 0x59a6480;
pub const GPHYSX_SCENE_MAP_INLINE_HASH: usize = 0x59a64b8;
pub const GPHYSX_SCENE_MAP_SEC_HASH: usize = 0x59a64c0;
pub const GPHYSX_SCENE_MAP_HASH_SIZE: usize = 0x59a64c8;

// ---------------------------------------------------------------------------
// UE4 UObject / UStruct / UClass / UProperty / FFrame offsets
// ---------------------------------------------------------------------------
pub const OBJ_FLAGS: usize = 0x08;
pub const OBJ_INDEX: usize = 0x0c;
pub const OBJ_CLASS: usize = 0x10;
pub const OBJ_NAME: usize = 0x18;
pub const OBJ_OUTER: usize = 0x20;

/// `RF_PendingKill` bit inside `UObjectBase::ObjectFlags`.
pub const RF_PENDING_KILL: u32 = 0x4000;
/// `RF_Unreachable | RF_PendingKill` — the bits `FWeakObjectPtr::Get` (0x1d56c00) rejects.
pub const DEAD_FLAGS: u32 = 0x100 | RF_PENDING_KILL;
/// `RF_ClassDefaultObject | RF_Unreachable | RF_PendingKill | RF_BeginDestroyed | RF_FinishDestroyed`.
pub const INVALID_OBJ_FLAGS: u32 = 0x1c110;

pub const FIELD_NAME: usize = 0x18;
pub const FIELD_NEXT: usize = 0x28;
pub const STRUCT_SUPER: usize = 0x30;
pub const STRUCT_CHILDREN: usize = 0x38;
pub const STRUCT_PROPERTIES_SIZE: usize = 0x40;
pub const STRUCT_SCRIPT: usize = 0x48;
pub const STRUCT_PROPERTY_LINK: usize = 0x60;
pub const CLASS_CDO: usize = 0xf8;
/// `UWorld::NetDriver` and `UNetDriver::ClientConnections.Num` (`UWorld::Tick` `0x270084e`/`0x270086a`).
pub const WORLD_NET_DRIVER: usize = 0x108;
pub const NET_DRIVER_CLIENTS_NUM: usize = 0x88;
/// `UNetDriver::InitialConnectTimeout` (`f32`) and `UNetDriver::ConnectionTimeout` (`f32`), read every
/// tick by `UNetConnection::Tick` (`0x2730f20`: `0x2731160 lea rdx,[rax+64h]` and `0x27311cb movss xmm2,[rax+68h]`
/// when `Driver->ServerConnection == null`). Runtime code reflects them by property name via
/// [`PROP_INITIAL_CONNECT_TIMEOUT`] / [`PROP_CONNECTION_TIMEOUT`].
pub const NET_DRIVER_INITIAL_CONNECT_TIMEOUT: usize = 0x64;
pub const NET_DRIVER_CONNECTION_TIMEOUT: usize = 0x68;
pub const PROP_NET_DRIVER: &str = "NetDriver";
pub const PROP_INITIAL_CONNECT_TIMEOUT: &str = "InitialConnectTimeout";
pub const PROP_CONNECTION_TIMEOUT: &str = "ConnectionTimeout";
pub const UFUNCTION_NUM_PARMS: usize = 0x96;
pub const UFUNCTION_PARMS_SIZE: usize = 0x98;
pub const UFUNCTION_RETURN_VALUE_OFFSET: usize = 0x9a;
/// `UFunction::Func` (GCC pointer-to-member: address + this-adjust).
pub const FUNCTION_FUNC: usize = 0xa8;

pub const PROP_ARRAY_DIM: usize = 0x30;
pub const PROP_ELEM_SIZE: usize = 0x34;
pub const PROP_FLAGS: usize = 0x38;
pub const PROP_OFFSET: usize = 0x4c;
pub const PROP_LINK_NEXT: usize = 0x50;
pub const CPF_PARM: u64 = 0x0000_0000_0000_0080;
pub const CPF_OUT_PARM: u64 = 0x0000_0000_0000_0100;
pub const CPF_RETURN_PARM: u64 = 0x0000_0000_0000_0400;
/// Neither a world save nor a dino's save bytes have it (`UProperty::ShouldSerializeValue`).
pub const CPF_TRANSIENT: u64 = 0x0000_0000_0000_2000;
/// Written to a world save.
pub const CPF_SAVE_GAME: u64 = 0x0000_0000_0100_0000;
/// Written to the save bytes `GetDinoData` makes.
pub const CPF_SAVE_DATA: u64 = 0x0010_0000_0000_0000;
pub const CPF_REFERENCE_PARM: u64 = 0x0000_0000_0800_0000;
pub const ARRAY_INNER: usize = 0x70;
pub const STRUCT_PROP_STRUCT: usize = 0x70;
pub const BOOL_BYTE_OFFSET: usize = 0x71;
pub const BOOL_BYTE_MASK: usize = 0x72;
/// `UProperty::ImportText_Internal` vtable offset (verified from Linux `UObject::LoadConfig`).
pub const PROP_IMPORT_TEXT_VTABLE: usize = 0x278;

/// `FFrame::Node`, `FFrame::Code`, `FFrame::Locals`.
pub const FRAME_NODE: usize = 0x10;
pub const FRAME_CODE: usize = 0x20;
pub const FRAME_LOCALS: usize = 0x28;

// ---------------------------------------------------------------------------
// UWorld / ULevel / AActor / Component / Movement / Mesh / Zone / BT offsets
// ---------------------------------------------------------------------------
pub const WORLD_PERSISTENT_LEVEL: usize = 0xf8;
pub const WORLD_GAME_STATE: usize = 0x128;
pub const WORLD_AUTH_GAME_MODE: usize = 0x250;
pub const WORLD_LEVELS: usize = 0x270;
pub const WORLD_TIME_SECONDS: usize = 0xad0;
pub const WORLD_LOADED_AT_TIME: usize = 0xad8;
pub const WORLD_FLAGS: usize = 0xbf0;
pub const LEVEL_ACTORS: usize = 0x88;

pub const ACTOR_STASIS_OFF: usize = 0x88;
pub const ACTOR_STASIS_BIT: u8 = 0x40;
/// `AActor::bPendingNetUpdate` (+0x89 bit 0 on Linux).
pub const ACTOR_NET_DIRTY_BYTE: usize = 0x89;
/// `AActor::Owner` (+0x90, verified in `AActor::SetOwner` 0x2519467).
pub const ACTOR_OWNER: usize = 0x90;
pub const ACTOR_STASIS_CHECK_COMPONENT: usize = 0x150;
pub const ACTOR_LAST_UNSTASIS_FRAME: usize = 0x1b8;
pub const ACTOR_TEAM: usize = 0x210;
/// `AActor::Instigator` (+0x218, verified in `APrimalBuff::Tick` 0x9b4ac5).
pub const ACTOR_INSTIGATOR: usize = 0x218;
pub const ACTOR_ROOT_COMPONENT: usize = 0x248;
/// Verified Linux `AActor::OwnedComponents` `TArray<UActorComponent*>` (from `AActor::GetComponentsByClass` 0x251ef20: Data +0x430, Num +0x438).
pub const ACTOR_OWNED_COMPONENTS: usize = 0x430;
/// Verified Linux `ACharacter::CharacterMovement` (`TSubobjectPtr<UCharacterMovementComponent>`, from `ACharacter::DoJump` 0x2563fb0: `[rbx+0x500]`).
pub const CHAR_MOVEMENT_COMP: usize = 0x500;

pub const SCENE_COMP_QUAT: usize = 0xd0;
pub const SCENE_COMP_LOC: usize = 0xe0;
pub const SCENE_COMP_CUSTOM_LOC_BYTE: usize = 0x100;

/// `UActorComponent::GetOwner` (0x2519f00) cached owner flags and pointer.
pub const COMP_HAS_CACHED_OWNER: usize = 0xb0;
pub const COMP_CACHED_OWNER: usize = 0xb8;

/// `UCharacterMovementComponent` offsets (`CalcVelocity` 0x25767c0, `IsFalling` 0x2576710,
/// `ApplyAccumulatedForces` 0x2594f10, `HandlePendingLaunch` 0x256c2e0).
pub const MOVE_VELOCITY: usize = 0xdc;
pub const MOVE_MODE: usize = 0x178;
pub const MOVE_PENDING_FORCE: usize = 0x2bc;
pub const MOVE_PENDING_IMPULSE: usize = 0x2c8;
pub const MOVE_ACCEL: usize = 0x2d4;
pub const MOVE_PENDING_LAUNCH: usize = 0x438;

/// `USkeletalMeshComponent` Linux bitfields and tick flags.
pub const MESH_TICK_FLAGS_39: usize = 0x39;
pub const TICK_BIT_CAN_EVER_TICK: u16 = 1 << 1;
pub const TICK_BIT_REGISTERED: u16 = 1 << 7;
pub const TICK_BIT_ENABLED: u16 = 1 << 8;

pub const MESH_FLAGS_874: usize = 0x874;
pub const BIT_ONLY_TICK_DONT_DISABLE_DEDI: u32 = 1 << 12;
pub const BIT_NEVER_TICK_DEDI: u32 = 1 << 15;
pub const BIT_FORCE_DISABLE_PHYSICS_DEDI: u32 = 1 << 17;
pub const BIT_ALWAYS_FORCE_KINEMATICS_DEDI: u32 = 1 << 22;

pub const MESH_FLAGS_A10: usize = 0xa10;
pub const BIT_UPDATED_KINEMATICS: u32 = 1 << 7;
pub const BIT_KINEMATICS_SLEEPING: u32 = 1 << 9;
pub const BIT_DEDI_FORCE_EVERY_FRAME: u32 = 1 << 10;

/// `USkeletalMeshComponent::LastMeshGameplayRelevantTime` (`f64`, checked against `World->TimeSeconds < 6.0`).
pub const MESH_LAST_GAMEPLAY_RELEVANT_TIME_9A8: usize = 0x9a8;
pub const MESH_GAMEPLAY_RELEVANT_WINDOW_S: f64 = 6.0;

/// Verified `UWorld::TimeSince` and `USkeletalMeshComponent::LastMeshGameplayRelevantTime` load sites.
pub const WORLD_TIME_SINCE_SITE: usize = 0x2987400;
pub const WORLD_TIME_SINCE_BYTES: &[u8] = &[0xf2, 0x0f, 0x10, 0x8f, 0xd0, 0x0a, 0x00, 0x00];
pub const MESH_RELEVANT_LOAD_SITE: usize = 0xa39eba;
pub const MESH_RELEVANT_LOAD_BYTES: &[u8] = &[0xf2, 0x0f, 0x10, 0x81, 0xa8, 0x09, 0x00, 0x00];

/// `UPrimalItem::ItemID` (`+0x254`) and `ANPCZoneManager::UseDesiredNumberOfNPC` offset from `DesiredNumberOfNPC`.
pub const PRIMAL_ITEM_ID: usize = 0x254;
pub const ZONE_USE_DESIRED_DELTA: usize = 0xb4;

/// `UPrimalGameData` Linux/PDB offsets for item remapping, AppID spawn items, and Genesis Season Pass items.
pub const PGD_APP_ID_ITEMS: usize = 0x0ac8;
pub const PGD_REMAP_ENGRAMS: usize = 0x19e0;
pub const PGD_REMAP_ITEMS: usize = 0x19f0;
/// `UPrimalGameData::SkeletalPhysCustomBodyAdditionalIgnores` (`TArray<TEnumAsByte<ECollisionChannel>>`, verified in `0xe0d210`).
pub const PGD_SKEL_CUSTOM_IGNORES: usize = 0x1f10;
pub const PGD_GENESIS_SEASON_PASS_ITEMS: usize = 0x1fa0;

// ---------------------------------------------------------------------------
// Collision channels, responses, and Linux PhysX/BodyInstance/BodySetup offsets
// ---------------------------------------------------------------------------
/// `ECC_GameTraceChannel7` (`PlayerPawn` in `DefaultEngine.ini`).
pub const ECC_PLAYER_PAWN: u8 = 11;
/// `ECollisionResponse::ECR_Ignore`.
pub const ECR_IGNORE: u8 = 0;
/// `ECollisionResponse::ECR_Overlap`.
pub const ECR_OVERLAP: u8 = 1;
/// `ECollisionResponse::ECR_Block`.
pub const ECR_BLOCK: u8 = 2;

/// `UPrimitiveComponent::BodyInstance` (`+0x360`, verified in `0x27b2bc0`).
pub const PRIM_COMP_BODY_INSTANCE: usize = 0x360;
/// `FBodyInstance::CollisionResponses.ResponseToChannels` (`+0x68`, verified in `0x2c518a6`: `0x360 + 0x68 = 0x3c8`).
pub const BODY_INST_COLLISION_RESPONSES: usize = 0x68;
/// `FBodyInstance::BodySetup` (`TWeakObjectPtr<UBodySetup>`, verified in `0x2c513ff`/`0x2c51619`).
pub const BODY_INST_BODY_SETUP: usize = 0x138;
/// `USkeletalMeshComponent::Bodies` (`TArray<FBodyInstance*>`, verified in `0x2850c25`/`0x2850c40`).
pub const SKEL_MESH_BODIES: usize = 0x0a50;
/// `UBodySetup` flags dword holding `bUsesSkelCustomIgnore` at bit 3 (`0x08`, verified in `0x2c51837`).
pub const BODY_SETUP_FLAGS_1F0: usize = 0x1f0;
pub const BIT_USES_SKEL_CUSTOM_IGNORE: u32 = 1 << 3;
/// `UPrimitiveComponent::OnComponentCollisionSettingsChanged` Linux vtable byte offset (verified in `0x27b2be1`).
pub const VOFF_ON_COMP_COLLISION_SETTINGS_CHANGED: usize = 0x780;

/// `FClassRemapping` (`FromClass` +0x00, `ToClass` +0x08).
pub const FCLASS_REMAPPING_SIZE: usize = 0x10;

/// `FAppIDItem` (size `0x60`) inside `UPrimalGameData::AppIDItems`.
pub const FAPPID_ITEM_SIZE: usize = 0x60;
pub const FAPPID_ACHIEVEMENT_ID: usize = 0x00;
pub const FAPPID_ACHIEVEMENT_IDS: usize = 0x10;
pub const FAPPID_EMOTE_NAME: usize = 0x20;
pub const FAPPID_APP_ID: usize = 0x28;
pub const FAPPID_FORCE_NEW_COSMETIC: usize = 0x30;
pub const FAPPID_PLAYER_ID_STRINGS: usize = 0x38;
pub const FAPPID_ITEM_CLASS: usize = 0x48;
pub const FAPPID_ITEM_CLASSES: usize = 0x50;

/// Verified Linux `AShooterPlayerController`, `AShooterPlayerState`, `AShooterCharacter`,
/// `UPrimalInventoryComponent`, and `UPrimalItem` field offsets (v361.7).
pub const LINUX_PC_PLAYER_STATE: usize = 0x0488;
pub const LINUX_PC_UNLOCKED_ACHIEVEMENTS: usize = 0x0e98;
pub const LINUX_PC_PREVENT_DEFAULT_ITEMS: usize = 0x1040;
pub const LINUX_PS_MY_PLAYER_DATA: usize = 0x0520;
pub const LINUX_CHAR_MY_INVENTORY: usize = 0x0cf0;
pub const LINUX_INV_ITEMS: usize = 0x0110;
pub const LINUX_INV_EQUIPPED_ITEMS: usize = 0x0120;

pub const PRIMAL_ITEM_FLAGS_50: usize = 0x0050;
pub const PRIMAL_ITEM_FLAGS_54: usize = 0x0054;
pub const PRIMAL_ITEM_FLAGS_58: usize = 0x0058;
pub const PRIMAL_ITEM_SKIN_USE_ON: usize = 0x00e8;
pub const PRIMAL_ITEM_TYPE: usize = 0x0198;
pub const PRIMAL_ITEM_EQUIP_TYPE: usize = 0x019a;

/// Native `ANPCZoneVolume` fields (`ANPCZoneManager::Report` 0x972ef2..0x973110).
pub const VOL_HIBERNATED_WEIGHTS: usize = 0x4e0;
pub const VOL_OVERLAPPED_DINOS: usize = 0x4e8;
pub const VOL_COUNT_WEIGHTS: usize = 0x4f8;

/// `UBehaviorTree` / `UBTNode` / `UBTCompositeNode` / `FBTCompositeChild` layout.
pub const BT_ROOT: usize = 0x28;
pub const BTNODE_NAME: usize = 0x28;
pub const BTCOMP_CHILDREN: usize = 0x50;
pub const BTCOMP_SERVICES: usize = 0x60;
pub const BTCHILD_SIZE: usize = 0x30;

// ---------------------------------------------------------------------------
// Verified Linux function addresses, prologues, and vtable slots
// ---------------------------------------------------------------------------
pub const CALL_BY_NAME: usize = 0x1d33bc0;
pub const CALL_BY_NAME_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53];

pub const FNAME_INIT_ANSI: usize = 0x1c89460;
pub const FNAME_INIT_ANSI_PROLOGUE: &[u8] = &[0x89, 0xd0, 0x31, 0xd2, 0x41, 0xb8, 0x01, 0x00, 0x00, 0x00];

pub const FMEMORY_FREE: usize = 0x1af8e30;
pub const FMEMORY_FREE_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x53, 0x50, 0x48, 0x89, 0xfb];

/// `FMemory::Realloc(void*, SIZE_T, uint32)` (verified in `0x1affe70`).
pub const FMEMORY_REALLOC: usize = 0x1affe70;
pub const FMEMORY_REALLOC_PROLOGUE: &[u8] = &[
    0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x53, 0x50, 0x41, 0x89, 0xd6, 0x49, 0x89, 0xf7,
];

/// `UPrimitiveComponent::SetCollisionResponseToChannel(ECollisionChannel, ECollisionResponse)` (verified in `0x27b2bc0`).
pub const PRIM_SET_COLLISION_RESPONSE_TO_CHANNEL: usize = 0x27b2bc0;
pub const PRIM_SET_COLLISION_RESPONSE_TO_CHANNEL_PROLOGUE: &[u8] = &[
    0x55, 0x48, 0x89, 0xe5, 0x53, 0x50, 0x48, 0x89, 0xfb, 0x48, 0x8d, 0xbb, 0x60, 0x03, 0x00, 0x00,
];

/// `UShooterGameInstance::GetSkeletalPhysCustomBodyAdditionalIgnores()` (verified in `0xe0d210`).
pub const GET_SKEL_CUSTOM_IGNORES: usize = 0xe0d210;
pub const GET_SKEL_CUSTOM_IGNORES_PROLOGUE: &[u8] = &[
    0x48, 0x8b, 0x05, 0xe1, 0x86, 0xb8, 0x04, 0x48, 0x8b, 0x88, 0xd0, 0x01, 0x00, 0x00,
];

pub const WEAK_PTR_GET: usize = 0x1d56c00;
pub const WEAK_PTR_GET_PROLOGUE: &[u8] = &[0x8b, 0x4f, 0x04, 0x31, 0xc0, 0x85, 0xc9, 0x74, 0x60];

pub const WEAK_PTR_ASSIGN: usize = 0x1d56970;
pub const WEAK_PTR_ASSIGN_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x53, 0x50, 0x49, 0x89, 0xfe, 0x48, 0x85, 0xf6];

pub const GET_GAME_WORLD: usize = 0x2630050;
pub const GET_GAME_WORLD_PROLOGUE: &[u8] = &[0x8b, 0x8f, 0x28, 0x09, 0x00, 0x00, 0x31, 0xd2, 0xeb, 0x09];

pub const PROCESS_EVENT: usize = 0x1d34e20;
pub const PROCESS_EVENT_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x53, 0x48, 0x81, 0xec, 0xa0, 0x00];
/// Itanium vtable slot for `UObject::ProcessEvent` (Windows slot 60 + second destructor).
pub const SLOT_PROCESS_EVENT: usize = 61;

pub const STATIC_FIND_OBJECT: usize = 0x1d4b6f0;
/// `LoadPackage`, `GetObjectsWithOuter`, `GetObjectsOfClass` (`arkfix` detours the last one).
pub const LOAD_PACKAGE: usize = 0x1d4d2c0;
pub const LOAD_PACKAGE_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x48, 0x81, 0xec];
pub const GET_OBJECTS_WITH_OUTER: usize = 0x1d53ae0;
pub const GET_OBJECTS_WITH_OUTER_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x48, 0x81, 0xec];
pub const GET_OBJECTS_OF_CLASS: usize = 0x1d54520;
pub const GET_OBJECTS_OF_CLASS_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57];
pub const STATIC_LOAD_CLASS: usize = 0x1d4e950;
pub const STATIC_EXEC: usize = 0x1d155d0;
pub const RESET_LOADERS: usize = 0x1cdf710;
pub const UOBJECT_RENAME: usize = 0x1d0e920;

pub const SPAWN_ACTOR: usize = 0x26f4d40;
/// `FArchive::FArchive()`
pub const ARCHIVE_CTOR: usize = 0x1c0ac30;
pub const ARCHIVE_CTOR_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x53, 0x50, 0x48, 0x89, 0xfb, 0x48, 0xc7, 0x03, 0xa0, 0xa0, 0x2d, 0x04];
/// `FArchive::~FArchive()`
pub const ARCHIVE_DTOR: usize = 0x1c8bd00;
pub const ARCHIVE_DTOR_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x53, 0x49, 0x89, 0xfe, 0x49, 0xc7];
/// `UObjectSerializer::DeSerializeObject(FObjectReader, UWorld*, UObject*, FString, UObject*)`; the caller destroys the reader and the string.
pub const DESERIALIZE_OBJECT: usize = 0x97b3c0;
pub const DESERIALIZE_OBJECT_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x48, 0x81, 0xec, 0xa8, 0x01, 0x00, 0x00, 0x4c, 0x89, 0x85, 0xe8];
/// `AActor::UpdateOverlaps(bool)`, as `UWorld::LoadFromFile` calls it.
pub const ACTOR_UPDATE_OVERLAPS: usize = 0x2518d40;
pub const ACTOR_UPDATE_OVERLAPS_PROLOGUE: &[u8] = &[0x48, 0x8b, 0xbf, 0x48, 0x02, 0x00, 0x00, 0x48, 0x85, 0xff, 0x74, 0x14, 0x48, 0x8b, 0x07, 0x48, 0x8b, 0x80, 0x98, 0x04, 0x00, 0x00, 0x40, 0x0f];
pub const SPAWN_ACTOR_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x48, 0x81, 0xec, 0x88, 0x00, 0x00, 0x00];
/// `FObjectReader`, as `APrimalDinoCharacter::SpawnFromDinoDataEx` (`SaveData`) and `UWorld::LoadFromFile`
/// (`SaveGame`) set one up after the `FArchive` constructor.
pub const OBJECT_READER_VTABLE: usize = 0x4303a50;
pub const READER_SIZE: usize = 0x80;
pub const READER_IS_LOADING: usize = 0x38;
pub const READER_IS_ERROR: usize = 0x3e;
pub const READER_IS_SAVE_GAME: usize = 0x4e;
pub const READER_IS_SAVE_DATA: usize = 0x4f;
/// `ArIgnoreArchetypeRef`, `ArIgnoreClassRef`, `ArNoDelta`: the constructor's `false` arguments.
pub const READER_CLEARED: [usize; 3] = [0x3d, 0x44, 0x47];
pub const READER_OFFSET: usize = 0x70;
pub const READER_BYTES: usize = 0x78;
/// `GWorldIsSaveGame` and `GWorldIsLoadingSaveGame`: set while `UWorld::LoadFromFile` runs.
pub const WORLD_IS_SAVE_GAME: usize = 0x59974a8;
pub const WORLD_IS_LOADING_SAVE_GAME: usize = 0x59974a9;
/// Byte offsets of the virtuals `UWorld::LoadFromFile` calls on what it loaded.
pub const SLOT_ALL_OUTERS_VALID: usize = 0x1d0;
pub const SLOT_LOADED_FROM_SAVE_GAME: usize = 0x1d8;
pub const SLOT_STASIS: usize = 0x360;
pub const SLOT_UNSTASIS: usize = 0x368;
pub const SLOT_FINAL_LOADED_FROM_SAVE_GAME: usize = 0x380;
pub const SLOT_BEGIN_PLAY: usize = 0x478;
pub const ACTOR_FLAGS_208: usize = 0x208;
pub const ACTOR_LOADED_FROM_SAVE_GAME: u64 = 0x1000;
pub const DESTROY_ACTOR: usize = 0x26f5310;
pub const ACTOR_DESTROY: usize = 0x2521550;
pub const ACTOR_DESTROY_SLOT: usize = 163;
pub const TELEPORT_TO: usize = 0x25172a0;
pub const SET_ACTOR_TICK_ENABLED: usize = 0x2517ff0;
pub const SET_COMP_TICK_ENABLED: usize = 0x252afc0;
pub const SET_COMP_TICK_ENABLED_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x56, 0x53, 0x41];
pub const UPDATE_PHYSICS_VOLUME: usize = 0x27ded30;
/// Static `AShooterPlayerController::TickStasisForCharacter(UWorld*, AShooterCharacter*, FVector)`:
/// the call a player's character makes every tick to keep the world around it awake. arkfix
/// hooks it (`stasis.rs`), so its first byte is then a `jmp` (0xE9) instead of the prologue.
pub const TICK_STASIS_FOR_CHARACTER: usize = 0xf4e8c0;
/// `AShooterCharacter::IsValidUnStasisCaster` (Linux, vtable slot 281; Windows 0xb2cc80).
pub const SHOOTER_CHAR_IS_VALID_UNSTASIS_CASTER: usize = 0xd512f0;
/// `AShooterCharacter::TimeSinceLastController` (f64 world time; Windows +0x17b8): the caster check
/// above reads it at `subsd xmm0,[rbx+1738h]`; `LastController` is the weak pointer at +0x1740.
pub const SHOOTER_CHAR_TIME_SINCE_LAST_CONTROLLER: usize = 0x1738;
pub const TICK_STASIS_FOR_CHARACTER_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57];
/// `GAllowDedicatedServerToLowerMaxFPSWhenNoneConnected` (u8): the server's own empty-map
/// 3 Hz switch that `-nitradotest2` sets at boot (same address `tools/bench/arkbench.c` writes).
pub const ALLOW_LOWER_FPS_WHEN_EMPTY: usize = 0x59389ec;
pub const VSLOT_ACTOR_UNSTASIS: usize = 0x368;
pub const DINO_UNSTASIS: usize = 0xa9a710;
pub const GET_TARGETING_DESIRE: usize = 0xa71ca0;
pub const FIND_TARGET: usize = 0xa741f0;
pub const SORT_ACTOR_LIST: usize = 0x26edea0;

pub const RESCALE_ALL_STATS: usize = 0xa5df10;
pub const RESCALE_ALL_STATS_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x53, 0x50, 0x48, 0x89, 0xfb];
pub const RECALC_SPOILING_TIME: usize = 0xb82350;
pub const RECALC_SPOILING_TIME_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x53, 0x48, 0x83, 0xec, 0x18];
pub const GET_MAX_ITEM_QUANTITY: usize = 0xb781c0;
pub const GET_MAX_ITEM_QUANTITY_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x53];
pub const SERVER_SPLIT_ITEM_STACK: usize = 0xb5e3b0;
pub const SERVER_SPLIT_ITEM_STACK_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x53];

// Verified Linux item, inventory, remap, and wardrobe RPC addresses & prologues (v361.7).
pub const PRIMAL_GAME_DATA_GET_REMAPPED_CLASS: usize = 0x00b272d0;
pub const PRIMAL_GAME_DATA_GET_REMAPPED_CLASS_PROLOGUE: &[u8] = &[
    0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x48, 0x83, 0xec, 0x18,
];
pub const PRIMAL_ITEM_ADD_NEW_ITEM: usize = 0x00b790d0;
pub const PRIMAL_ITEM_ADD_NEW_ITEM_PROLOGUE: &[u8] = &[
    0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x48, 0x81, 0xec, 0x18, 0x02, 0x00, 0x00,
];
pub const PRIMAL_INV_REMOVE_ITEM: usize = 0x00b43a50;
pub const PRIMAL_INV_REMOVE_ITEM_PROLOGUE: &[u8] = &[
    0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x48, 0x81, 0xec, 0xb8, 0x03, 0x00, 0x00,
];
pub const PRIMAL_INV_FIND_ITEM: usize = 0x00b43d70;
pub const PRIMAL_INV_SERVER_REQUEST_ITEMS: usize = 0x00b47f80;
pub const PRIMAL_INV_SERVER_REQUEST_ITEMS_PROLOGUE: &[u8] = &[
    0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x48, 0x81, 0xec, 0x78, 0x05, 0x00, 0x00,
];
pub const TSET_FSTRING_FIND_ID: usize = 0x0084d2c0;
pub const TSET_FSTRING_FIND_ID_PROLOGUE: &[u8] = &[
    0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x48, 0x83, 0xec, 0x18,
];
pub const SERVER_SET_SUBSCRIBED_APP_IMPL: usize = 0x00f99900;
pub const SERVER_ADD_ACHIEVEMENT_ID_IMPL: usize = 0x00f9eb70;
pub const SERVER_TRANSFER_FROM_REMOTE_INV_IMPL: usize = 0x00f5dfc0;
/// `(this, inventoryComp, FItemNetID itemID (rdx), int requestedQuantity, int ToSlotIndex, bool bEquipItem)`.
pub const SERVER_TRANSFER_FROM_REMOTE_INV_IMPL_PROLOGUE: &[u8] = &[
    0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x48, 0x81, 0xec, 0xe8, 0x03, 0x00, 0x00,
];
/// `AShooterPlayerController::ServerTransferToRemoteInventory_Implementation` (pdbscan MAP EXACT, vtable[599]):
/// `(this, inventoryComp, FItemNetID itemID (rdx), bool bAlsoTryToEqup, int requestedQuantity)`.
pub const SERVER_TRANSFER_TO_REMOTE_INV_IMPL: usize = 0x00f61240;
pub const SERVER_TRANSFER_TO_REMOTE_INV_IMPL_PROLOGUE: &[u8] = &[
    0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x48, 0x81, 0xec, 0xd8, 0x03, 0x00, 0x00,
];
/// `UPrimalInventoryComponent::GetItemTemplateQuantity` (pdbscan MAP EXACT): `(this, TSubclassOf (rsi),
/// IgnoreItem, bIgnoreBlueprints, bCheckValidForCrafting, bRequireExactClassMatch, bool [rsp]) -> i32`.
/// `UPrimalItem::MeetBlueprintCraftingRequirements` counts crafting resources with `(.., null, true, true, exact, false)`.
pub const PRIMAL_INV_GET_ITEM_TEMPLATE_QUANTITY: usize = 0x00b414c0;
pub const PRIMAL_INV_GET_ITEM_TEMPLATE_QUANTITY_PROLOGUE: &[u8] =
    &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x48, 0x83, 0xec, 0x38];

pub const UPDATE_ZONE: usize = 0x970e30;
pub const UPDATE_ZONE_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x50];
pub const APPLY_DAMAGE: usize = 0x263a100;
pub const APPLY_DAMAGE_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x48, 0x83, 0xec, 0x58];

// Live-mod mounting addresses & vtable slots (`UEngine::LoadMap` sequence).
pub const FMODINFO_SIZE: usize = 0x30;
pub const SUBSYSTEM_GET: usize = 0x827230;
pub const SUBSYSTEM_GET_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x56, 0x53, 0x49, 0x89, 0xf6];
pub const SET_MODS: usize = 0x1caeeb0;
pub const SET_MODS_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x53];
pub const LOAD_GAME_MODS: usize = 0xe015a0;
pub const LOAD_GAME_MODS_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55];
pub const STEAM_CONVERT_IDS: usize = 0x351b6b0;
pub const LOAD_INSTALLED_MODS: usize = 0x3527b30;
pub const LOAD_INSTALLED_MODS_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53];
pub const SUBSYSTEM_WORKSHOP: usize = 0x108;
pub const SLOT_LOAD_GAME_MODS: usize = 0x238;
pub const SLOT_POST_LOADED_MODS: usize = 0x240;
pub const SLOT_CONVERT_IDS: usize = 0x18;
/// `UWorld::ForceGarbageCollection(UWorld*, bool bFullPurge)` (`0x2701420`) writes
/// `world->TimeUntilResetGC (+0xa90)` and ORs `bFullPurge` into `world->bFullPurgeNextGC (+0xa94)`.
pub const FORCE_GC_ADDR: usize = 0x2701420;
pub const FORCE_GC_PROLOGUE: &[u8] = &[0x48, 0x8b, 0x05, 0xd1, 0x44, 0x29, 0x03, 0xf3, 0x0f, 0x10, 0x80, 0xd4, 0x05, 0x00, 0x00];
pub const WORLD_GC_TIMER_OFF: usize = 0xa90;
pub const WORLD_GC_FULL_PURGE_OFF: usize = 0xa94;

// Zero-restart live mod removal (`APrimalBuff::Deactivate`, Steam session refresh).
pub const PRIMAL_BUFF_DEACTIVATE: usize = 0x9b0cf0;
/// Linux Itanium vtable slot for `APrimalBuff::Deactivate()` (`+0xa58`, slot 331).
pub const SLOT_PRIMAL_BUFF_DEACTIVATE: usize = 331;
/// `AShooterGameSession::UpdatePublishedSession` (`FOnlineSessionSteam::UpdateSession` -> `UpdatePublishedSettings`).
pub const UPDATE_PUBLISHED_SESSION: usize = 0xec2600;
pub const UPDATE_PUBLISHED_SESSION_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5];
/// `FOnlineSessionSteam::UpdatePublishedSettings` (calls `ClearAllKeyValues` + re-publishes `MOD*_s` from `ActiveMods`).
pub const UPDATE_PUBLISHED_SETTINGS: usize = 0x34fd7e0;
/// `ISteamGameServer012::ClearAllKeyValues` vtable slot (`+0x98`).
pub const STEAM_CLEAR_ALL_KEY_VALUES_SLOT: usize = 19;
/// `ISteamGameServer012::SetKeyValue` vtable slot (`+0xa0`).
pub const STEAM_SET_KEY_VALUE_SLOT: usize = 20;

// Server tick manager & session addresses shared across arkfix / offpc.
pub const END_FRAME_ADDR: usize = 0x296f410;
pub const END_FRAME_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x56];
pub const SESSION_TICK_ADDR: usize = 0xec4960;
pub const SESSION_TICK_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57];
pub const FAILED_AUTH_CONNECTIONS_NUM: usize = 0x4d0;
pub const FAILED_AUTH_IDS_NUM: usize = 0x4e0;

// Verified Linux RAM optimization addresses, prologues, and struct offsets (`crates/arkfix/src/ram/`).
pub const GMALLOC_PTR: usize = 0x59208c8;
pub const FMALLOC_ANSI_MALLOC: usize = 0x1b54180;
pub const FMALLOC_ANSI_MALLOC_PROLOGUE: [u8; 12] = [0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x53, 0x50, 0x41, 0x89];
pub const FMALLOC_ANSI_REALLOC: usize = 0x1b54200;
pub const FMALLOC_ANSI_REALLOC_PROLOGUE: [u8; 12] = [0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54];
pub const FMALLOC_ANSI_FREE: usize = 0x1b542e0;
pub const FMALLOC_ANSI_FREE_PROLOGUE: [u8; 12] = [0x48, 0x85, 0xf6, 0x74, 0x09, 0x48, 0x8b, 0x7e, 0xf8, 0xe9, 0xb2, 0x37];
pub const COLLECT_GARBAGE: usize = 0x1cdb910;
pub const DINO_STASIS: usize = 0xa9a170;
pub const DINO_STASIS_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x53];
pub const SET_ANIM_INSTANCE_CLASS: usize = 0x2849e70;
pub const ANIM_SEQ_SERIALIZE: usize = 0x2a7cf20;
pub const ANIM_SEQ_SERIALIZE_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x53];
pub const PHYSX_HF_LOAD: usize = 0x3c3a180;
pub const PHYSX_HF_LOAD_PROLOGUE: &[u8] = &[0x55, 0x41, 0x57, 0x41, 0x56, 0x53];
pub const HISM_SERIALIZE_TREE: usize = 0x2660ae0;
pub const HISM_SERIALIZE_TREE_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56];
pub const ISM_SERIALIZE: usize = 0x2699490;
pub const ISM_SERIALIZE_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x53, 0x50];
pub const TELEMETRY_STARTUP: usize = 0x3e09a80;
pub const TELEMETRY_STARTUP_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56];
/// Verified Linux `AShooterGameMode::SaveWorld` (0xe64830): updates `[gm + 0xbc0]` (`GetRealTimeSeconds`)
/// and `[GameState + 0x6a0]` (`LastServerSaveTime`) on every RCON, cheat, autosave, and handover save.
pub const GAMEMODE_LAST_SAVE_TIME: usize = 0xbc0;
pub const GAMESTATE_LAST_SERVER_SAVE_TIME: usize = 0x6a0;
/// Verified Linux PhysX mesh loaders for Wave 4 `ArkCas` cross-server sharing.
pub const PHYSX_RTREE_LOAD: usize = 0x3c64080;
pub const PHYSX_RTREE_LOAD_PROLOGUE: &[u8] = &[0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x53];
pub const PHYSX_CREATE_TRIANGLE_MESH: usize = 0x3c00620;
pub const PHYSX_CREATE_TRIANGLE_MESH_PROLOGUE: &[u8] = &[0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x53, 0x48, 0x83, 0xec, 0x18];
pub const PHYSX_CONVEX_MESH_LOAD: usize = 0x3c2ee20;
pub const PHYSX_CONVEX_MESH_LOAD_PROLOGUE: &[u8] = &[0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53];
/// Verified Linux Wave 5 RAM hooks: `FPImplRecastNavMesh::Serialize` (0x29de5e0), Detour `sFreeFunc`
/// pointer (0x5829d00), `UInstancedStaticMeshComponent::CreateAllInstanceBodies` (0x2698930), and
/// `GObjLinkerArray` (`TArray<FObjectLinkerInfo>`, stride 16 B, at 0x595dfd8).
pub const RECAST_NAV_SERIALIZE: usize = 0x29de5e0;
pub const RECAST_NAV_SERIALIZE_PROLOGUE: &[u8] = &[
    0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x48, 0x83, 0xec, 0x78,
];
pub const DT_ALLOC_FUNC_PTR: usize = 0x5829cf8;
pub const DT_FREE_FUNC_PTR: usize = 0x5829d00;
pub const ISM_CREATE_ALL_INSTANCE_BODIES: usize = 0x2698930;
pub const ISM_CREATE_ALL_INSTANCE_BODIES_PROLOGUE: &[u8] = &[
    0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x53, 0x49, 0x89, 0xff,
];
pub const GOBJ_LINKER_ARRAY: usize = 0x595dfd8;
/// Verified Linux Wave 6 RAM sites:
/// - `UWorld::SpawnActor` dead write-only debug `TArray<FString>` leak (`0x598e6d8`, 0 readers in binary!):
///   branch at `0x26f4f89` (`je 0x26f5021`, 6 bytes `0f 84 92 00 00 00`) skips `IsA`+`GetFullName`+`Printf`+append.
/// - `FUObjectHashTables` global tables (`HashObject` `0x1d484f0..0x1d48974`):
///   `Hash` (`0x595e110`, 32 B), `HashOuter` (`0x595e160`, 24 B), `ObjectOuterMap` (`0x595e1b0`, 32 B),
///   `ClassToObjectListMap` (`0x595e200`, 96 B), `ClassToChildListMap` (`0x595e250`, 96 B).
pub const SPAWN_ACTOR_DEBUG_LOG_ARRAY: usize = 0x598e6d8;
pub const SPAWN_ACTOR_DEBUG_LOG_BRANCH: usize = 0x26f4f89;
pub const SPAWN_ACTOR_DEBUG_LOG_BRANCH_ORIG: [u8; 6] = [0x0f, 0x84, 0x92, 0x00, 0x00, 0x00];
pub const SPAWN_ACTOR_DEBUG_LOG_BRANCH_SKIP: [u8; 6] = [0xe9, 0x93, 0x00, 0x00, 0x00, 0x90];
pub const UOBJ_HASH_TABLES_HASH: usize = 0x595e110;
pub const UOBJ_HASH_TABLES_HASH_OUTER: usize = 0x595e160;
pub const UOBJ_HASH_TABLES_OBJECT_OUTER: usize = 0x595e1b0;
pub const UOBJ_HASH_TABLES_CLASS_TO_OBJ: usize = 0x595e200;
pub const UOBJ_HASH_TABLES_CLASS_TO_CHILD: usize = 0x595e250;

/// Verified Linux Wave 7 RAM sites: Lazy Foliage Harvesting (`FAttachedInstancedHarvestingElement`,
/// `UInstancedStaticMeshComponent::InstanceAttachedComponents`, `UWorld::InternalSimpleOctree`).
pub const ISM_ON_REGISTER: usize = 0x269b8c0;
pub const ISM_ON_REGISTER_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x56, 0x53, 0x48, 0x83, 0xec, 0x20];
pub const ISM_REGISTER_ADDED_INSTANCE: usize = 0x2699850;
pub const ISM_REGISTER_ADDED_INSTANCE_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x53, 0x50];
pub const ISM_CONSTRUCT_ATTACHED_COMP: usize = 0x2699950;
pub const ISM_CONSTRUCT_ATTACHED_COMP_PROLOGUE: &[u8] = &[
    0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53,
];
pub const ISM_CLEANUP_ATTACHED_COMPS: usize = 0x2694700;
pub const ISM_CLEANUP_ATTACHED_COMPS_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x53, 0x50];
pub const ISM_GET_HIT_ATTACHED_COMP: usize = 0x269bea0;
pub const ISM_GET_HIT_ATTACHED_COMP_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x53];
pub const ISM_RECEIVE_COMP_DAMAGE: usize = 0x269aea0;
pub const ISM_RECEIVE_COMP_DAMAGE_PROLOGUE: &[u8] = &[
    0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x50,
];
pub const ISM_GET_MULTI_USE_ENTRIES: usize = 0x269b1f0;
pub const ISM_GET_MULTI_USE_ENTRIES_PROLOGUE: &[u8] = &[
    0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x50,
];
pub const ISM_TRY_MULTI_USE: usize = 0x269b350;
pub const ISM_TRY_MULTI_USE_PROLOGUE: &[u8] = &[
    0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x50,
];
pub const ISM_DEAL_DIRECT_DAMAGE: usize = 0x269b4a0;
pub const ISM_DEAL_DIRECT_DAMAGE_PROLOGUE: &[u8] = &[
    0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x50,
];
pub const ISM_LOADED_FROM_SAVE: usize = 0x269bf90;
pub const ISM_LOADED_FROM_SAVE_PROLOGUE: &[u8] = &[
    0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x50,
];
pub const ISM_MULTICAST_HIDE: usize = 0x269b600;
pub const ISM_MULTICAST_HIDE_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x56, 0x53, 0x48, 0x83, 0xec, 0x10];
pub const ISM_MULTICAST_SHOW: usize = 0x269b690;
pub const ISM_MULTICAST_SHOW_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x56, 0x53, 0x89, 0xf3, 0x49, 0x89, 0xfe];
pub const ISM_MULTICAST_SHOW_MANY: usize = 0x269b710;
pub const ISM_MULTICAST_SHOW_MANY_PROLOGUE: &[u8] = &[
    0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x50,
];
pub const WORLD_UPDATE_SIMPLE_OCTREE: usize = 0x2996920;
pub const WORLD_UPDATE_SIMPLE_OCTREE_PROLOGUE: &[u8] = &[
    0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x50,
];
pub const WORLD_OVERLAP_SIMPLE_OCTREE: usize = 0x2996e50;
pub const WORLD_OVERLAP_SIMPLE_OCTREE_PROLOGUE: &[u8] = &[
    0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53,
];
pub const VICTORY_GET_HARVEST_FROM_BODY: usize = 0x12c9fe0;
pub const VICTORY_GET_HARVEST_FROM_BODY_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x53, 0x50];
pub const GRAPPLED_SHOULD_TETHER_BREAK: usize = 0x9e9440;
pub const GRAPPLED_SHOULD_TETHER_BREAK_PROLOGUE: &[u8] = &[
    0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x48, 0x83, 0xec,
];
/// Verified Linux external mid-function `InstanceAttachedComponents` lookup sites (`attach_hook_replace`).
pub const WILD_HARVEST_LOAD_SITE: usize = 0xaf4978;
pub const WILD_HARVEST_LOAD_BYTES: [u8; 14] = [
    0x49, 0x8b, 0x8f, 0xc8, 0x07, 0x00, 0x00, 0x48, 0x8b, 0x1c, 0xc1, 0x48, 0x85, 0xdb,
];
pub const WILD_HARVEST_BOUNDS_SITE: usize = 0xaf4ae6;
pub const WILD_HARVEST_BOUNDS_BYTES: [u8; 15] = [
    0x0f, 0x88, 0x84, 0x00, 0x00, 0x00, 0x41, 0x3b, 0x86, 0xd0, 0x07, 0x00, 0x00, 0x7d, 0x7b,
];
pub const OVERRIDE_WANDER_LOAD_SITE: usize = 0xaf5523;
pub const OVERRIDE_WANDER_LOAD_BYTES: [u8; 24] = [
    0x41, 0x3b, 0x86, 0xd0, 0x07, 0x00, 0x00, 0x0f, 0x8d, 0x10, 0x01, 0x00, 0x00, 0x49, 0x8b, 0x8e, 0xc8, 0x07, 0x00,
    0x00, 0x48, 0x8b, 0x1c, 0xc1,
];
pub const SERVER_SEARCH_FOLIAGE_LOAD_SITE: usize = 0x12ae42a;
pub const SERVER_SEARCH_FOLIAGE_LOAD_BYTES: [u8; 20] = [
    0x44, 0x39, 0xa3, 0xd0, 0x07, 0x00, 0x00, 0x7e, 0x1d, 0x48, 0x8b, 0x83, 0xc8, 0x07, 0x00, 0x00, 0x4a, 0x8b, 0x34,
    0xe0,
];
pub const FORCE_REPOP_BOUNDS_SITE: usize = 0xe7c08e;
pub const FORCE_REPOP_BOUNDS_BYTES: [u8; 15] = [
    0x48, 0x85, 0xc9, 0x78, 0x48, 0x8b, 0x83, 0xd0, 0x07, 0x00, 0x00, 0x39, 0xc8, 0x7e, 0x3e,
];
pub const FORCE_REPOP_LOAD_SITE: usize = 0xe7bf98;
pub const FORCE_REPOP_LOAD_BYTES: [u8; 28] = [
    0x48, 0x85, 0xc9, 0x0f, 0x88, 0x3a, 0x01, 0x00, 0x00, 0x39, 0xc8, 0x0f, 0x8e, 0x32, 0x01, 0x00, 0x00, 0x48, 0x8b,
    0x83, 0xc8, 0x07, 0x00, 0x00, 0x4c, 0x8b, 0x2c, 0xc8,
];
/// Verified Linux helpers called by `foliage.rs`:
/// - `FHitResult::GetComponent` (`0x2a9d650`), `UActorComponent::GetOwner` (`0x2519f00`), `AActor::GetNetMode` (`0x25176c0`),
/// - `FVector::ZeroVector` (`0x59073b0`), `TArray<FOctreeElementSimple*>::AddUninitialized` (`0x29b0750`),
/// - `FHitResult` sentinel `-9999.0f` (`0x442db34`).
pub const FHIT_RESULT_GET_COMPONENT: usize = 0x2a9d650;
pub const UACTOR_COMP_GET_OWNER: usize = 0x2519f00;
pub const AACTOR_GET_NET_MODE: usize = 0x25176c0;
pub const FVECTOR_ZERO: usize = 0x59073b0;
pub const OCTREE_OUT_ADD_UNINIT: usize = 0x29b0750;
pub const DAMAGE_EVENT_SENTINEL_F32: usize = 0x442db34;
pub const UACTOR_COMP_STATIC_CLASS: usize = 0x2d154c0;
pub const UISM_STATIC_CLASS: usize = 0x2d64c80;
pub const UOBJ_ISA_FN: usize = 0x1d4b2c0;
pub const AGAMEMODE_STATIC_CLASS: usize = 0x2d39120;
pub const ENGINE_SCRIPT_STR: usize = 0x3f6302c;

// Verified Linux Wave 10+ CPU optimization hook sites (v361.7, objdump-verified).
/// `physx::Ext::DefaultCpuDispatcher::submitTask(PxBaseTask&)` — inline 0-thread path when `mRunProfiled` (+0x3d) == 0.
pub const PX_DISPATCHER_SUBMIT_TASK: usize = 0x3b36af0;
pub const PX_DISPATCHER_SUBMIT_TASK_PROLOGUE: &[u8] = &[0x55, 0x41, 0x57, 0x41, 0x56, 0x53, 0x50];
pub const PX_DISPATCHER_RUN_PROFILED: usize = 0x3d;
pub const PX_TASK_VSLOT_RUN: usize = 0x10;
pub const PX_TASK_VSLOT_RELEASE: usize = 0x38;

/// `FFrameEndSync::Sync(bool)` — headless server render-thread frame fence (`FEngineLoop::Tick`).
pub const FRAME_END_SYNC: usize = 0x294d5f0;
pub const FRAME_END_SYNC_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56];

/// `FLatentActionManager::ProcessLatentActions(UObject*, float)` — exact O(1) hash probe skipping `FWeakObjectPtr::operator=`.
pub const PROCESS_LATENT_ACTIONS: usize = 0x26eaf40;
pub const PROCESS_LATENT_ACTIONS_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56];
pub const LATENT_ACTIONS_NUM: usize = 0x08;
pub const LATENT_ACTIONS_ALLOC_INLINE: usize = 0x10;
pub const LATENT_ACTIONS_ALLOC_SEC: usize = 0x20;
pub const LATENT_ACTIONS_ALLOC_NUM_BITS: usize = 0x28;
pub const LATENT_ACTIONS_NUM_FREE: usize = 0x34;
pub const LATENT_ACTIONS_INLINE_HASH: usize = 0x38;
pub const LATENT_ACTIONS_SEC_HASH: usize = 0x40;
pub const LATENT_ACTIONS_HASH_SIZE: usize = 0x48;
pub const LATENT_DEAD_OBJECTS_NUM: usize = 0xa8;
pub const LATENT_PAIR_STRIDE: usize = 0x60;
pub const LATENT_PAIR_NEXT_ID: usize = 0x58;

// Verified Linux Wave 17 hook sites (v361.7, objdump/pdbscan-verified).
/// `AWorldSettings::Tick(float DeltaSeconds)` (0x299f020): 10 s perf EMA + stasis timeout sweep.
pub const WORLD_SETTINGS_TICK: usize = 0x299f020;
pub const WORLD_SETTINGS_TICK_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54];
/// `AShooterGameSession::Tick` pending-broadcast flag (`[this+0x640]`, verified in `0xec4afb`).
pub const SESSION_PENDING_BROADCAST: usize = 0x640;
/// `UWorld::ProcessLevelStreamingVolumes(FVector* OverrideViewLocation)` (0x26fd530).
pub const PROCESS_LEVEL_STREAMING_VOLUMES: usize = 0x26fd530;
pub const PROCESS_LEVEL_STREAMING_VOLUMES_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54];

/// `AMatineeActorManager::Tick` (0x26b3be0) and `AMatineeActor::MatineeActorManager` (+0x4e8, verified from `AMatineeActor::Tick` 0x269f810).
pub const MATINEE_MANAGER_TICK: usize = 0x26b3be0;
pub const MATINEE_MANAGER_TICK_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56];
pub const MATINEE_MANAGER_LIST_DATA: usize = 0x470;
pub const MATINEE_MANAGER_LIST_NUM: usize = 0x478;
pub const MATINEE_ACTOR_MANAGER_PTR: usize = 0x4e8;

// Verified Linux Wave 12 hook sites (v361.7, objdump-verified).
/// `FPhysScene::TickPhysScene(uint32 SceneType, FGraphEventRef& InOutCompletionEvent)` (0x2c79ab0).
pub const PHYS_TICK_SCENE: usize = 0x2c79ab0;
pub const PHYS_TICK_SCENE_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56];
/// `FPhysScene::EndFrame()` (0x2c76b90), called from `UWorld::FinishPhysicsSim` (0x2c76b80).
pub const PHYS_END_FRAME: usize = 0x2c76b90;
pub const PHYS_END_FRAME_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x53, 0x50, 0x48, 0x89, 0xfb];
pub const PHYS_SCENE_RUNNING_SYNC: usize = 0x2c;
pub const PHYS_SCENE_FRAME_TIME: usize = 0x58;
pub const PHYS_SCENE_MAX_DELTA: usize = 0x5c;
pub const PHYS_SCENE_COMPLETION_END: usize = 0xa0;

/// `FEventPThread::Wait(uint32 WaitTimeMs, bool bIgnoreThreadIdleStats)` (0x1b10d40).
pub const FEVENT_WAIT: usize = 0x1b10d40;
pub const FEVENT_WAIT_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56];

// Verified Linux Wave 14 hook sites (v361.7, objdump-verified).
/// `URCONServer::Tick(AShooterGameMode*)` (0xd2f450): `[this+0x48]` = `ActiveConnections.Num`.
pub const RCON_SERVER_TICK: usize = 0xd2f450;
pub const RCON_SERVER_TICK_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56];
pub const RCON_ACTIVE_CONNS_NUM: usize = 0x48;

/// `APrimalCharacter::TagFriendlyStructures()` (0xa39f10), called once/tick from `AShooterGameMode::Tick`.
pub const TAG_FRIENDLY_STRUCTURES: usize = 0xa39f10;
pub const TAG_FRIENDLY_STRUCTURES_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56];

/// `AActor::ThrottledTick()` (0x2d1d520), called once/tick from `AShooterGameState::Tick`.
pub const ACTOR_THROTTLED_TICK: usize = 0x2d1d520;
pub const ACTOR_THROTTLED_TICK_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x56, 0x53];

/// `AActor::PerformanceThrottledTick()` (0x2d1cc00), called `max(1, 10.0/dt)` times/tick from
/// `AShooterGameState::Tick` (16x over-ticked at 120 Hz vs stock 30 Hz).
pub const ACTOR_PERF_THROTTLED_TICK: usize = 0x2d1cc00;
pub const ACTOR_PERF_THROTTLED_TICK_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x56, 0x53];
/// `FName` global slot read by `AActor::PerformanceThrottledTick` (0x2d1cc14) for `FindFunctionChecked`.
pub const NAME_PERF_THROTTLED_TICK_SLOT: usize = 0x59a71c0;
/// `UObject::FindFunctionChecked(FName)` (0x1d34e10).
pub const UOBJECT_FIND_FUNCTION_CHECKED: usize = 0x1d34e10;
/// `UFunction::FunctionFlags` offset (+0x90, verified from `UObject::ProcessEvent` 0x1d34e53 `test [r12+91h], 4` = `FUNC_Native 0x400`).
pub const UFUNCTION_FLAGS: usize = 0x90;
pub const FUNC_NATIVE: u32 = 0x0000_0400;

/// `AShooterGameState::Tick(float DeltaSeconds)` (0xed79b0) and `ServerFramerate` (+0x578, verified `ed800e`).
/// Also `AController::Pawn` (+0x490, verified `AController::SetPawn` 0x25b7c20).
pub const SHOOTER_GAME_STATE_TICK: usize = 0xed79b0;
pub const SHOOTER_GAME_STATE_TICK_PROLOGUE: &[u8] = &[
    0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53,
];
pub const GAME_STATE_SERVER_FRAMERATE: usize = 0x578;
pub const CONTROLLER_PAWN: usize = 0x490;

/// `ADayCycleManager::Tick(float DeltaSeconds)` (0x8aca40, verified prologue 15 B).
pub const DAY_CYCLE_MANAGER_TICK: usize = 0x8aca40;
pub const DAY_CYCLE_MANAGER_TICK_PROLOGUE: &[u8] = &[
    0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x53, 0x48, 0x83, 0xec, 0x20,
];

/// `UWorld::Levels` (+0x270 Data, +0x278 Num) and `ULevel::ActiveRuntimeMovieScenePlayers.Num` (+0x328),
/// verified in `UWorld::Tick` (`0x26ffccb..0x26ffcf4`).
pub const WORLD_LEVELS_DATA: usize = 0x270;
pub const WORLD_LEVELS_NUM: usize = 0x278;
pub const LEVEL_ACTIVE_MOVIE_PLAYERS_NUM: usize = 0x328;

// Verified Linux Wave 21 hook sites (v361.7, objdump-verified).
/// `UWorld::RemoveActor(AActor*, bool)` (0x2980d30): replaces O(45k-90k) forward linear scans of
/// `Level->Actors` (+0x88) and `World->NetworkActors` (+0x280) with reverse scans when `GUndo == 0`.
pub const WORLD_REMOVE_ACTOR: usize = 0x2980d30;
pub const WORLD_REMOVE_ACTOR_PROLOGUE: &[u8] = &[
    0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54,
];
pub const GUNDO_PTR: usize = 0x59208b8;
pub const ACTOR_GET_LEVEL: usize = 0x2517140;
pub const WORLD_NETWORK_ACTORS: usize = 0x280;
pub const TARRAY_REMOVE_AT_SWAP: usize = 0x857e20;
pub const ACTOR_FLAGS_78: usize = 0x78;
pub const ACTOR_FLAGS_8A: usize = 0x8a;

// Verified Linux Wave 23 hook sites & offsets (v361.7, objdump-verified).
/// `UWorld::DefaultPhysicsVolume` (+0x180, verified in `UWorld::GetDefaultPhysicsVolume` 0x2987460).
pub const WORLD_DEFAULT_PHYSICS_VOLUME: usize = 0x180;
/// `USceneComponent::Bounds` (`FBoxSphereBounds`: Origin +0x104, BoxExtent +0x110, verified in `UpdateBounds` 0x27dc230).
pub const SCENE_COMP_BOUNDS_ORIGIN: usize = 0x104;
pub const SCENE_COMP_BOUNDS_EXTENT: usize = 0x110;
/// `USceneComponent::bShouldUpdatePhysicsVolume` bit 1 (0x02) at +0x101 (`0x27ded4a`).
pub const SCENE_COMP_FLAGS_101: usize = 0x101;
/// `USceneComponent::PhysicsVolume` raw pointer (+0x198, verified in `GetPhysicsVolume` 0x27decc0 / `SetPhysicsVolume` 0x27df170).
pub const SCENE_COMP_PHYSICS_VOLUME: usize = 0x198;
/// `AVolume::BrushComponent` (+0x488, verified in `UCharacterMovementComponent::ImmersionDepth` 0x2575d2f).
pub const VOLUME_BRUSH_COMPONENT: usize = 0x488;
/// `APrimalCharacter` bitfield byte holding `bIsInUnderwaterBase` at bit 7 (0x80) (`0xa125ed`/`0xa12759`).
pub const PRIMAL_CHAR_FLAGS_8D9: usize = 0x8d9;
/// `AActor::GetActorBounds(bool bOnlyCollidingComponents, FVector& Origin, FVector& BoxExtent)` (0x2521ad0).
pub const ACTOR_GET_ACTOR_BOUNDS: usize = 0x2521ad0;
/// `USceneComponent::SetPhysicsVolume(APhysicsVolume* NewVolume, bool bTriggerNotifiers)` (0x27df170).
pub const SET_PHYSICS_VOLUME: usize = 0x27df170;
/// Global `UClass*` pointers for `APhysicsVolume` (`0x2d1fcb0`), `APrimalStructureUnderwaterBase`
/// (`0x191b532`), `APrimalShip` (`0x13ad870`), and `APrimalStingerShip` (`0x13aec40`).
pub const APHYSICS_VOLUME_STATIC_CLASS_PTR: usize = 0x59a81b8;
pub const UNDERWATER_BASE_STATIC_CLASS_PTR: usize = 0x58fd200;
pub const PRIMAL_SHIP_STATIC_CLASS_PTR: usize = 0x58f09d0;
pub const PRIMAL_STINGER_SHIP_STATIC_CLASS_PTR: usize = 0x58f0a10;

/// `USceneComponent::UpdatePhysicsVolume(bool bTriggerNotifiers)` (`0x27ded30`).
pub const UPDATE_PHYSICS_VOLUME_PROLOGUE: &[u8] = &[
    0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54,
];
/// `APrimalCharacter::CheckIsInUnderwaterBase()` (`0xa123e0`).
pub const PRIMAL_CHAR_CHECK_UNDERWATER_BASE: usize = 0xa123e0;
pub const PRIMAL_CHAR_CHECK_UNDERWATER_BASE_PROLOGUE: &[u8] = &[
    0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54,
];
/// `IsPointInsidePrimalShip(UWorld*, FVector)` (`0x857220`), called per-tick by `APrimalCharacter::IsSubmerged`
/// (`0xa12374`): runs a 300 cm PhysX sphere overlap looking exclusively for `APrimalShip` (not `APrimalStingerShip`).
pub const CHECK_POINT_IN_PRIMAL_SHIP: usize = 0x857220;
pub const CHECK_POINT_IN_PRIMAL_SHIP_PROLOGUE: &[u8] = &[
    0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x53,
];
/// `FUnixPlatformTime::UpdateCPUTime(float)` (`0x1b84690`).
pub const UNIX_UPDATE_CPU_TIME: usize = 0x1b84690;
pub const UNIX_UPDATE_CPU_TIME_PROLOGUE: &[u8] = &[
    0x55, 0x48, 0x89, 0xe5, 0x48, 0x81, 0xec, 0x40, 0x01, 0x00, 0x00,
];
/// `FUnixPlatformMisc::NumberOfCoresIncludingHyperthreads()` (`0x1b7c830`).
pub const UNIX_NUM_CORES_HT: usize = 0x1b7c830;
pub const UNIX_NUM_CORES_HT_PROLOGUE: &[u8] = &[
    0x55, 0x48, 0x89, 0xe5, 0x48, 0x81, 0xec, 0x80, 0x00, 0x00, 0x00,
];

/// Wave 7B verified Linux offsets for headless visual component & editor-only cleanup:
/// - `USceneComponent::DestroyComponent` (0x27dc150, verified from `UParticleSystemComponent` vtable slot +0x3b8)
/// - `USceneComponent::AttachChildren` (+0x130 Data, +0x138 Num; verified by Linux `DestroyComponent` & live reflection)
/// - `UParticleSystemComponent::bPreserveOnDedicatedServer` (+0x679 bit 2 = 0x04; verified from `0x2bc7140`)
/// - `UMaterialExpression::MenuCategories` (+0x58 `TArray<FString>`, stride 0x10; verified from `0x2b4e828..0x2b4e859`)
/// - `UAnimSequence::TrackToSkeletonMapTable` (+0x70 `TArray<FTrackToSkeletonMap>`, stride 8)
pub const SCENE_COMP_DESTROY_COMPONENT: usize = 0x27dc150;
pub const SCENE_COMP_ATTACH_CHILDREN: usize = 0x130;
pub const PSC_PRESERVE_DEDI_BYTE_OFF: usize = 0x679;
pub const PSC_PRESERVE_DEDI_BIT: u8 = 0x04;
pub const MAT_EXPR_MENU_CATEGORIES_OFF: usize = 0x58;
pub const ANIM_TRACK_TO_SKEL_MAP_OFF: usize = 0x70;

/// Wave 8A verified Linux addresses & prologues for Lazy `QueryOnly` ISM PhysX Bodies & Spatial Query Bridge:
/// - `physx::NpSceneQueries::multiQuery<PxRaycastHit / PxOverlapHit / PxSweepHit>`
/// - `physx::PxGeometryQuery::{raycast, overlap, sweep, getWorldBounds}`
/// - `physx::NpScene::{addActor, getNbActors}` & `NpRigidStatic::{getNbShapes, getShapes, setGlobalPose}`
/// - `physx::NpShape::{getGeometryType, getBoxGeometry, getSphereGeometry, getCapsuleGeometry, getConvexMeshGeometry, getTriangleMeshGeometry, getLocalPose, getQueryFilterData, getFlags}`
/// - `UInstancedStaticMeshComponent::{InitInstanceBody, ClearAllInstanceBodies, AddInstance, UpdateInstanceTransform, TickComponent}`
/// - `UHierarchicalInstancedStaticMeshComponent::{ShowInstance, HideInstance, RemoveInstance}`
/// - `FBodyInstance::{ctor, CopyBodyInstancePropertiesFrom, SetCollisionEnabled, InitBody, TermBody}` & `FPhysScene::GetPhysXScene`
pub const PHYSX_MULTIQUERY_RAYCAST: usize = 0x3aeb050;
pub const PHYSX_MULTIQUERY_RAYCAST_PROLOGUE: &[u8] = &[
    0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53,
];
pub const PHYSX_MULTIQUERY_OVERLAP: usize = 0x3aeb3d0;
pub const PHYSX_MULTIQUERY_OVERLAP_PROLOGUE: &[u8] = &[
    0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53,
];
pub const PHYSX_MULTIQUERY_SWEEP: usize = 0x3aeb820;
pub const PHYSX_MULTIQUERY_SWEEP_PROLOGUE: &[u8] = &[
    0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53,
];
pub const PHYSX_NPSCENE_ADD_ACTOR: usize = 0x3adbd60;
pub const PHYSX_NPSCENE_ADD_ACTOR_PROLOGUE: &[u8] = &[
    0x55, 0x41, 0x56, 0x53, 0x48, 0x83, 0xec, 0x10, 0x48, 0x89, 0xf3, 0x49, 0x89, 0xfe,
];
pub const PHYSX_NPSCENE_GET_NB_ACTORS: usize = 0x3ade7c0;
pub const PHYSX_GEOM_QUERY_RAYCAST: usize = 0x3bff2e0;
pub const PHYSX_GEOM_QUERY_OVERLAP: usize = 0x3bff270;
pub const PHYSX_GEOM_QUERY_SWEEP: usize = 0x3bfeee0;
pub const PHYSX_GEOM_QUERY_WORLD_BOUNDS: usize = 0x3bff930;
pub const PHYSX_RIGID_STATIC_GET_NB_SHAPES: usize = 0x3b23df0;
pub const PHYSX_RIGID_STATIC_GET_SHAPES: usize = 0x3b23e00;
pub const PHYSX_RIGID_STATIC_SET_GLOBAL_POSE: usize = 0x3b232e0;
pub const PHYSX_SHAPE_GET_GEOM_TYPE: usize = 0x3aee0e0;
pub const PHYSX_SHAPE_GET_BOX_GEOM: usize = 0x3aee450;
pub const PHYSX_SHAPE_GET_SPHERE_GEOM: usize = 0x3aee4a0;
pub const PHYSX_SHAPE_GET_CAPSULE_GEOM: usize = 0x3aee4d0;
pub const PHYSX_SHAPE_GET_CONVEX_GEOM: usize = 0x3aee540;
pub const PHYSX_SHAPE_GET_TRIMESH_GEOM: usize = 0x3aee5c0;
pub const PHYSX_SHAPE_GET_LOCAL_POSE: usize = 0x3aee8b0;
pub const PHYSX_SHAPE_GET_QUERY_FILTER_DATA: usize = 0x3aee9e0;
pub const PHYSX_SHAPE_GET_FLAGS: usize = 0x3aef6a0;

pub const ISM_INIT_INSTANCE_BODY: usize = 0x26986e0;
pub const ISM_CLEAR_ALL_INSTANCE_BODIES: usize = 0x2698a70;
pub const ISM_CLEAR_ALL_INSTANCE_BODIES_PROLOGUE: &[u8] = &[
    0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x53, 0x49, 0x89, 0xfe,
];
pub const ISM_ADD_INSTANCE: usize = 0x2699f50;
pub const ISM_ADD_INSTANCE_PROLOGUE: &[u8] = &[
    0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x53, 0x50, 0x49, 0x89, 0xf7,
];
pub const ISM_UPDATE_INSTANCE_TRANSFORM: usize = 0x269a420;
pub const ISM_UPDATE_INSTANCE_TRANSFORM_PROLOGUE: &[u8] = &[
    0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53,
];
pub const ISM_TICK_COMPONENT: usize = 0x269ba20;
pub const ISM_TICK_COMPONENT_PROLOGUE: &[u8] = &[
    0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53,
];
pub const HISM_SHOW_INSTANCE: usize = 0x2661f50;
pub const HISM_SHOW_INSTANCE_PROLOGUE: &[u8] = &[
    0x55, 0x48, 0x89, 0xe5, 0x41, 0x56, 0x53, 0x89, 0xf3, 0x49, 0x89, 0xfe,
];
pub const HISM_HIDE_INSTANCE: usize = 0x2661fd0;
pub const HISM_HIDE_INSTANCE_PROLOGUE: &[u8] = &[
    0x55, 0x48, 0x89, 0xe5, 0x41, 0x56, 0x53, 0x41, 0x89, 0xf6, 0x48, 0x89, 0xfb,
];
pub const HISM_REMOVE_INSTANCE: usize = 0x2660dd0;
pub const HISM_REMOVE_INSTANCE_PROLOGUE: &[u8] = &[
    0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53,
];

pub const OPERATOR_NEW: usize = 0xebc2c0;
pub const OPERATOR_DELETE: usize = 0xebc300;
pub const FTRANSFORM_FROM_MATRIX: usize = 0x0a46e10;
pub const FBODY_INSTANCE_CTOR: usize = 0x2c501e0;
pub const FBODY_INSTANCE_COPY_PROPS: usize = 0x2c5aa50;
pub const FBODY_INSTANCE_SET_COLL_ENABLED: usize = 0x2c51cc0;
pub const FBODY_INSTANCE_INIT_BODY: usize = 0x2c53f50;
pub const FBODY_INSTANCE_TERM_BODY: usize = 0x2c57510;
pub const FPHYS_SCENE_GET_PX_SCENE: usize = 0x2c54fe0;
pub const WORLD_PHYS_SCENE: usize = 0x4b8;
pub const FBODY_INSTANCE_SIZE: usize = 0x158;
pub const FBODY_INSTANCE_RIGID_ACTOR_SYNC: usize = 0x108;
pub const FBODY_INSTANCE_IS_SILENCED: usize = 0x140;
pub const FBODY_INSTANCE_PHYSX_USERDATA: usize = 0x148;
pub const WORLD_LINE_TRACE_SINGLE: usize = 0x2aaa2d0;
pub const WORLD_OVERLAP_BLOCKING: usize = 0x2aac6d0;
pub const WORLD_SWEEP_SINGLE: usize = 0x2aabc10;

/// Wave 9 verified Linux addresses, prologues, and offsets for Sleeping Wild Dino Dehydration
/// (`AHibernationManager`, `APrimalDinoCharacter` eligibility, `ANPCZoneVolume` accounting, `DestroyWildDinos`):
/// - `AShooterGameMode::HibernationManager` (`+0x0e28`, verified in `InitGame` 0xe21790, `SerializeForSaveFile` 0xe96ff5,
///   `Tick` 0xe7ea3b, `GetActorSaveGameTypes` 0xe86258, `DestroyWildDinos` 0xdcccac, `Dino::Stasis` 0xa9a5f0, `GameState::Tick` 0xed7f53).
/// - `AShooterGameMode::InitGame` (`0xe217cc`) & `SerializeForSaveFile` (`0xe96fef`) 6-byte `je` skips after `FParse::Param("dedihibernation")`
///   (`-preventhibernation` is checked immediately before both branches and remains respected).
/// - `AHibernationManager::{Hibernate, Awaken, AwakenActorsForPlayers, SerializeForSaveFile, BeginPlay, StaticClass}`
///   and `UShooterCheatManager::DestroyWildDinos` (`0xdcc9c0`).
/// - `HIBERNATE_GC_COUNTER` (`0x586777c`): static `i32` incremented in `AHibernationManager::Hibernate` (`0x8d5a39`)
///   triggering `FORCEGCHEAVY`/`FORCEGC`/`CollectGarbage(4, true)` every 300 hibernations.
pub const GAMEMODE_HIBERNATION_MANAGER: usize = 0x0e28;
pub const INIT_GAME_DEDI_HIBERNATION_BRANCH: usize = 0x0e217cc;
pub const INIT_GAME_DEDI_HIBERNATION_ORIG: [u8; 6] = [0x0f, 0x84, 0xc6, 0x00, 0x00, 0x00];
pub const INIT_GAME_DEDI_HIBERNATION_NOP: [u8; 6] = [0x90; 6];
pub const SERIALIZE_DEDI_HIBERNATION_BRANCH: usize = 0x0e96fef;
pub const SERIALIZE_DEDI_HIBERNATION_ORIG: [u8; 6] = [0x0f, 0x84, 0x33, 0x02, 0x00, 0x00];
pub const SERIALIZE_DEDI_HIBERNATION_NOP: [u8; 6] = [0x90; 6];

pub const HIBERNATION_MANAGER_STATIC_CLASS: usize = 0x137e520;
pub const HIBERNATION_MANAGER_BEGIN_PLAY: usize = 0x08d48c0;
pub const HIBERNATION_MANAGER_HIBERNATE: usize = 0x08d4a50;
pub const HIBERNATION_MANAGER_HIBERNATE_PROLOGUE: &[u8] = &[
    0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53,
];
pub const HIBERNATION_MANAGER_AWAKEN: usize = 0x08d5ea0;
pub const HIBERNATION_MANAGER_AWAKEN_PROLOGUE: &[u8] = &[
    0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53,
];
pub const HIBERNATION_MANAGER_AWAKEN_FOR_PLAYERS: usize = 0x08d6ea0;
pub const HIBERNATION_MANAGER_AWAKEN_FOR_PLAYERS_PROLOGUE: &[u8] = &[
    0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53,
];
pub const HIBERNATION_MANAGER_SERIALIZE: usize = 0x08d74c0;
pub const HIBERNATION_MANAGER_SERIALIZE_PROLOGUE: &[u8] = &[
    0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53,
];
pub const DESTROY_WILD_DINOS: usize = 0x0dcc9c0;
pub const DESTROY_WILD_DINOS_PROLOGUE: &[u8] = &[
    0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53,
];
pub const HIBERNATE_GC_COUNTER: usize = 0x586777c;
pub const HIBERNATION_MGR_ENTITIES: usize = 0x04c0;
pub const HIBERNATION_MGR_OCTREE: usize = 0x0510;
pub const HIBERNATION_ENTITY_BOUNDS: usize = 0x0000;
pub const HIBERNATION_ENTITY_RANGE_MULT: usize = 0x0034;
pub const HIBERNATION_ENTITY_HEADER: usize = 0x0038;
pub const HIBERNATION_ENTITY_RAWDATA: usize = 0x0048;
pub const HIBERNATION_ENTITY_CLASS_ID: usize = 0x005c;
pub const SHOOTER_GAME_SCRIPT_STR: usize = 0x3f63b7c;
pub const WORLD_SETTINGS_PLAYER_CONTROLLERS: usize = 0x05f0;
pub const ACTOR_GET_WORLD_SETTINGS: usize = 0x251b990;

/// Verified Linux `APrimalCharacter` / `APrimalDinoCharacter` eligibility bitfields & functions (v361.7):
/// - `bIsSleeping` (`+0x0894` bit 0, verified in `APrimalCharacter::IsConscious` 0xa25cdc & `Dino::Stasis` 0xa9a297)
/// - `bIsCarried` / `bIsCarriedAsPassenger` (`+0x0897` bits 4..5, Win `+0x08a7 - 0x10`)
/// - `bIsDead` (`+0x08a8` bit 5, verified in `APrimalCharacter::IsConscious` 0xa25cd0)
/// - `bUseBPPreventStasis` (`+0x08da` bit 1) / `bDestroyOnStasis` (`+0x08da` bit 2, verified in `Dino::Stasis` 0xa9a180)
/// - `bPreventStasis` (`+0x14d6` bit 0, verified in `Dino::Stasis` 0xa9a241)
/// - `bPreventHibernation` (`+0x1eea` bit 6, verified in `Dino::Stasis` 0xa9a597)
/// - `bPreventStasisOnDedi` (`+0x1f09` bit 0, verified in `Dino::Stasis` 0xa9a258)
/// - `bUseOceanDinoManager` (`+0x1f0a` bit 4, verified in `Dino::Stasis` 0xa9a5b6 & 0xa9a61c)
pub const PRIMAL_CHAR_SLEEPING_OFF: usize = 0x0894;
pub const PRIMAL_CHAR_SLEEPING_BIT: u8 = 0x01;
pub const PRIMAL_CHAR_CARRIED_OFF: usize = 0x0897;
pub const PRIMAL_CHAR_CARRIED_MASK: u8 = 0x30;
pub const PRIMAL_CHAR_DEAD_OFF: usize = 0x08a8;
pub const PRIMAL_CHAR_DEAD_BIT: u8 = 0x20;
pub const PRIMAL_CHAR_STASIS_FLAGS_8DA: usize = 0x08da;
pub const PRIMAL_CHAR_USE_BP_PREVENT_STASIS_BIT: u8 = 0x02;
pub const PRIMAL_CHAR_DESTROY_ON_STASIS_BIT: u8 = 0x04;
pub const DINO_PREVENT_STASIS_OFF: usize = 0x14d6;
pub const DINO_PREVENT_STASIS_BIT: u8 = 0x01;
pub const DINO_PREVENT_HIBERNATION_OFF: usize = 0x1eea;
pub const DINO_PREVENT_HIBERNATION_BIT: u8 = 0x40;
pub const DINO_PREVENT_STASIS_DEDI_OFF: usize = 0x1f09;
pub const DINO_PREVENT_STASIS_DEDI_BIT: u8 = 0x01;
pub const DINO_OCEAN_MANAGED_OFF: usize = 0x1f0a;
pub const DINO_OCEAN_MANAGED_BIT: u8 = 0x10;
pub const DINO_IS_BOSS_FN: usize = 0x0b06f40;
pub const CHAR_IS_CONSCIOUS_FN: usize = 0x0a25cd0;
pub const VOL_HIBERNATED_ENTITIES: usize = 0x04d0;

/// Every hooked Linux `ShooterGameServer` function address paired with its exact expected
/// machine-code prologue bytes. Checked offline against the real `ShooterGameServer` ELF
/// by `ark gate verify` before any `libarkfix.so` or `liblivemods.so` build can be promoted.
pub const VERIFIED_HOOK_PROLOGUES: &[(&str, usize, &[u8])] = &[
    ("NET_DRIVER_TICK_FLUSH", NET_DRIVER_TICK_FLUSH, NET_DRIVER_TICK_FLUSH_PROLOGUE),
    ("CALL_BY_NAME", CALL_BY_NAME, CALL_BY_NAME_PROLOGUE),
    ("REP_LAYOUT_REBUILD_CONDITIONAL", REP_LAYOUT_REBUILD_CONDITIONAL, REP_LAYOUT_REBUILD_CONDITIONAL_PROLOGUE),
    ("REP_LAYOUT_REBUILD_LOOP", REP_LAYOUT_REBUILD_LOOP, REP_LAYOUT_REBUILD_LOOP_BYTES),
    ("FNAME_INIT_ANSI", FNAME_INIT_ANSI, FNAME_INIT_ANSI_PROLOGUE),
    ("FMEMORY_FREE", FMEMORY_FREE, FMEMORY_FREE_PROLOGUE),
    ("FMEMORY_REALLOC", FMEMORY_REALLOC, FMEMORY_REALLOC_PROLOGUE),
    ("PRIM_SET_COLLISION_RESPONSE_TO_CHANNEL", PRIM_SET_COLLISION_RESPONSE_TO_CHANNEL, PRIM_SET_COLLISION_RESPONSE_TO_CHANNEL_PROLOGUE),
    ("GET_SKEL_CUSTOM_IGNORES", GET_SKEL_CUSTOM_IGNORES, GET_SKEL_CUSTOM_IGNORES_PROLOGUE),
    ("WEAK_PTR_GET", WEAK_PTR_GET, WEAK_PTR_GET_PROLOGUE),
    ("WEAK_PTR_ASSIGN", WEAK_PTR_ASSIGN, WEAK_PTR_ASSIGN_PROLOGUE),
    ("GET_GAME_WORLD", GET_GAME_WORLD, GET_GAME_WORLD_PROLOGUE),
    ("PROCESS_EVENT", PROCESS_EVENT, PROCESS_EVENT_PROLOGUE),
    ("SET_COMP_TICK_ENABLED", SET_COMP_TICK_ENABLED, SET_COMP_TICK_ENABLED_PROLOGUE),
    ("TICK_STASIS_FOR_CHARACTER", TICK_STASIS_FOR_CHARACTER, TICK_STASIS_FOR_CHARACTER_PROLOGUE),
    ("RESCALE_ALL_STATS", RESCALE_ALL_STATS, RESCALE_ALL_STATS_PROLOGUE),
    ("RECALC_SPOILING_TIME", RECALC_SPOILING_TIME, RECALC_SPOILING_TIME_PROLOGUE),
    ("GET_MAX_ITEM_QUANTITY", GET_MAX_ITEM_QUANTITY, GET_MAX_ITEM_QUANTITY_PROLOGUE),
    ("SERVER_SPLIT_ITEM_STACK", SERVER_SPLIT_ITEM_STACK, SERVER_SPLIT_ITEM_STACK_PROLOGUE),
    ("PRIMAL_GAME_DATA_GET_REMAPPED_CLASS", PRIMAL_GAME_DATA_GET_REMAPPED_CLASS, PRIMAL_GAME_DATA_GET_REMAPPED_CLASS_PROLOGUE),
    ("PRIMAL_ITEM_ADD_NEW_ITEM", PRIMAL_ITEM_ADD_NEW_ITEM, PRIMAL_ITEM_ADD_NEW_ITEM_PROLOGUE),
    ("PRIMAL_INV_REMOVE_ITEM", PRIMAL_INV_REMOVE_ITEM, PRIMAL_INV_REMOVE_ITEM_PROLOGUE),
    ("PRIMAL_INV_SERVER_REQUEST_ITEMS", PRIMAL_INV_SERVER_REQUEST_ITEMS, PRIMAL_INV_SERVER_REQUEST_ITEMS_PROLOGUE),
    ("TSET_FSTRING_FIND_ID", TSET_FSTRING_FIND_ID, TSET_FSTRING_FIND_ID_PROLOGUE),
    ("SERVER_TRANSFER_FROM_REMOTE_INV_IMPL", SERVER_TRANSFER_FROM_REMOTE_INV_IMPL, SERVER_TRANSFER_FROM_REMOTE_INV_IMPL_PROLOGUE),
    ("SERVER_TRANSFER_TO_REMOTE_INV_IMPL", SERVER_TRANSFER_TO_REMOTE_INV_IMPL, SERVER_TRANSFER_TO_REMOTE_INV_IMPL_PROLOGUE),
    ("PRIMAL_INV_GET_ITEM_TEMPLATE_QUANTITY", PRIMAL_INV_GET_ITEM_TEMPLATE_QUANTITY, PRIMAL_INV_GET_ITEM_TEMPLATE_QUANTITY_PROLOGUE),
    ("UPDATE_ZONE", UPDATE_ZONE, UPDATE_ZONE_PROLOGUE),
    ("APPLY_DAMAGE", APPLY_DAMAGE, APPLY_DAMAGE_PROLOGUE),
    ("SUBSYSTEM_GET", SUBSYSTEM_GET, SUBSYSTEM_GET_PROLOGUE),
    ("SET_MODS", SET_MODS, SET_MODS_PROLOGUE),
    ("LOAD_PACKAGE", LOAD_PACKAGE, LOAD_PACKAGE_PROLOGUE),
    ("GET_OBJECTS_WITH_OUTER", GET_OBJECTS_WITH_OUTER, GET_OBJECTS_WITH_OUTER_PROLOGUE),
    ("GET_OBJECTS_OF_CLASS", GET_OBJECTS_OF_CLASS, GET_OBJECTS_OF_CLASS_PROLOGUE),
    ("LOAD_GAME_MODS", LOAD_GAME_MODS, LOAD_GAME_MODS_PROLOGUE),
    ("LOAD_INSTALLED_MODS", LOAD_INSTALLED_MODS, LOAD_INSTALLED_MODS_PROLOGUE),
    ("FORCE_GC", FORCE_GC_ADDR, FORCE_GC_PROLOGUE),
    ("UPDATE_PUBLISHED_SESSION", UPDATE_PUBLISHED_SESSION, UPDATE_PUBLISHED_SESSION_PROLOGUE),
    ("END_FRAME", END_FRAME_ADDR, END_FRAME_PROLOGUE),
    ("SESSION_TICK", SESSION_TICK_ADDR, SESSION_TICK_PROLOGUE),
    ("DINO_STASIS", DINO_STASIS, DINO_STASIS_PROLOGUE),
    ("ANIM_SEQ_SERIALIZE", ANIM_SEQ_SERIALIZE, ANIM_SEQ_SERIALIZE_PROLOGUE),
    ("PHYSX_HF_LOAD", PHYSX_HF_LOAD, PHYSX_HF_LOAD_PROLOGUE),
    ("HISM_SERIALIZE_TREE", HISM_SERIALIZE_TREE, HISM_SERIALIZE_TREE_PROLOGUE),
    ("ISM_SERIALIZE", ISM_SERIALIZE, ISM_SERIALIZE_PROLOGUE),
    ("TELEMETRY_STARTUP", TELEMETRY_STARTUP, TELEMETRY_STARTUP_PROLOGUE),
    ("PHYSX_RTREE_LOAD", PHYSX_RTREE_LOAD, PHYSX_RTREE_LOAD_PROLOGUE),
    ("PHYSX_CREATE_TRIANGLE_MESH", PHYSX_CREATE_TRIANGLE_MESH, PHYSX_CREATE_TRIANGLE_MESH_PROLOGUE),
    ("PHYSX_CONVEX_MESH_LOAD", PHYSX_CONVEX_MESH_LOAD, PHYSX_CONVEX_MESH_LOAD_PROLOGUE),
    ("RECAST_NAV_SERIALIZE", RECAST_NAV_SERIALIZE, RECAST_NAV_SERIALIZE_PROLOGUE),
    ("ISM_CREATE_ALL_INSTANCE_BODIES", ISM_CREATE_ALL_INSTANCE_BODIES, ISM_CREATE_ALL_INSTANCE_BODIES_PROLOGUE),
    ("ISM_ON_REGISTER", ISM_ON_REGISTER, ISM_ON_REGISTER_PROLOGUE),
    ("ISM_REGISTER_ADDED_INSTANCE", ISM_REGISTER_ADDED_INSTANCE, ISM_REGISTER_ADDED_INSTANCE_PROLOGUE),
    ("ISM_CONSTRUCT_ATTACHED_COMP", ISM_CONSTRUCT_ATTACHED_COMP, ISM_CONSTRUCT_ATTACHED_COMP_PROLOGUE),
    ("ISM_CLEANUP_ATTACHED_COMPS", ISM_CLEANUP_ATTACHED_COMPS, ISM_CLEANUP_ATTACHED_COMPS_PROLOGUE),
    ("ISM_GET_HIT_ATTACHED_COMP", ISM_GET_HIT_ATTACHED_COMP, ISM_GET_HIT_ATTACHED_COMP_PROLOGUE),
    ("ISM_RECEIVE_COMP_DAMAGE", ISM_RECEIVE_COMP_DAMAGE, ISM_RECEIVE_COMP_DAMAGE_PROLOGUE),
    ("ISM_GET_MULTI_USE_ENTRIES", ISM_GET_MULTI_USE_ENTRIES, ISM_GET_MULTI_USE_ENTRIES_PROLOGUE),
    ("ISM_TRY_MULTI_USE", ISM_TRY_MULTI_USE, ISM_TRY_MULTI_USE_PROLOGUE),
    ("ISM_DEAL_DIRECT_DAMAGE", ISM_DEAL_DIRECT_DAMAGE, ISM_DEAL_DIRECT_DAMAGE_PROLOGUE),
    ("ISM_LOADED_FROM_SAVE", ISM_LOADED_FROM_SAVE, ISM_LOADED_FROM_SAVE_PROLOGUE),
    ("ISM_MULTICAST_HIDE", ISM_MULTICAST_HIDE, ISM_MULTICAST_HIDE_PROLOGUE),
    ("ISM_MULTICAST_SHOW", ISM_MULTICAST_SHOW, ISM_MULTICAST_SHOW_PROLOGUE),
    ("ISM_MULTICAST_SHOW_MANY", ISM_MULTICAST_SHOW_MANY, ISM_MULTICAST_SHOW_MANY_PROLOGUE),
    ("WORLD_UPDATE_SIMPLE_OCTREE", WORLD_UPDATE_SIMPLE_OCTREE, WORLD_UPDATE_SIMPLE_OCTREE_PROLOGUE),
    ("WORLD_OVERLAP_SIMPLE_OCTREE", WORLD_OVERLAP_SIMPLE_OCTREE, WORLD_OVERLAP_SIMPLE_OCTREE_PROLOGUE),
    ("VICTORY_GET_HARVEST_FROM_BODY", VICTORY_GET_HARVEST_FROM_BODY, VICTORY_GET_HARVEST_FROM_BODY_PROLOGUE),
    ("GRAPPLED_SHOULD_TETHER_BREAK", GRAPPLED_SHOULD_TETHER_BREAK, GRAPPLED_SHOULD_TETHER_BREAK_PROLOGUE),
    ("PX_DISPATCHER_SUBMIT_TASK", PX_DISPATCHER_SUBMIT_TASK, PX_DISPATCHER_SUBMIT_TASK_PROLOGUE),
    ("FRAME_END_SYNC", FRAME_END_SYNC, FRAME_END_SYNC_PROLOGUE),
    ("PROCESS_LATENT_ACTIONS", PROCESS_LATENT_ACTIONS, PROCESS_LATENT_ACTIONS_PROLOGUE),
    ("WORLD_SETTINGS_TICK", WORLD_SETTINGS_TICK, WORLD_SETTINGS_TICK_PROLOGUE),
    ("PROCESS_LEVEL_STREAMING_VOLUMES", PROCESS_LEVEL_STREAMING_VOLUMES, PROCESS_LEVEL_STREAMING_VOLUMES_PROLOGUE),
    ("MATINEE_MANAGER_TICK", MATINEE_MANAGER_TICK, MATINEE_MANAGER_TICK_PROLOGUE),
    ("PHYS_TICK_SCENE", PHYS_TICK_SCENE, PHYS_TICK_SCENE_PROLOGUE),
    ("PHYS_END_FRAME", PHYS_END_FRAME, PHYS_END_FRAME_PROLOGUE),
    ("FEVENT_WAIT", FEVENT_WAIT, FEVENT_WAIT_PROLOGUE),
    ("RCON_SERVER_TICK", RCON_SERVER_TICK, RCON_SERVER_TICK_PROLOGUE),
    ("TAG_FRIENDLY_STRUCTURES", TAG_FRIENDLY_STRUCTURES, TAG_FRIENDLY_STRUCTURES_PROLOGUE),
    ("ACTOR_THROTTLED_TICK", ACTOR_THROTTLED_TICK, ACTOR_THROTTLED_TICK_PROLOGUE),
    ("ACTOR_PERF_THROTTLED_TICK", ACTOR_PERF_THROTTLED_TICK, ACTOR_PERF_THROTTLED_TICK_PROLOGUE),
    ("SHOOTER_GAME_STATE_TICK", SHOOTER_GAME_STATE_TICK, SHOOTER_GAME_STATE_TICK_PROLOGUE),
    ("DAY_CYCLE_MANAGER_TICK", DAY_CYCLE_MANAGER_TICK, DAY_CYCLE_MANAGER_TICK_PROLOGUE),
    ("WORLD_REMOVE_ACTOR", WORLD_REMOVE_ACTOR, WORLD_REMOVE_ACTOR_PROLOGUE),
    ("UPDATE_PHYSICS_VOLUME", UPDATE_PHYSICS_VOLUME, UPDATE_PHYSICS_VOLUME_PROLOGUE),
    ("PRIMAL_CHAR_CHECK_UNDERWATER_BASE", PRIMAL_CHAR_CHECK_UNDERWATER_BASE, PRIMAL_CHAR_CHECK_UNDERWATER_BASE_PROLOGUE),
    ("CHECK_POINT_IN_PRIMAL_SHIP", CHECK_POINT_IN_PRIMAL_SHIP, CHECK_POINT_IN_PRIMAL_SHIP_PROLOGUE),
    ("UNIX_UPDATE_CPU_TIME", UNIX_UPDATE_CPU_TIME, UNIX_UPDATE_CPU_TIME_PROLOGUE),
    ("UNIX_NUM_CORES_HT", UNIX_NUM_CORES_HT, UNIX_NUM_CORES_HT_PROLOGUE),
    ("PHYSX_MULTIQUERY_RAYCAST", PHYSX_MULTIQUERY_RAYCAST, PHYSX_MULTIQUERY_RAYCAST_PROLOGUE),
    ("PHYSX_MULTIQUERY_OVERLAP", PHYSX_MULTIQUERY_OVERLAP, PHYSX_MULTIQUERY_OVERLAP_PROLOGUE),
    ("PHYSX_MULTIQUERY_SWEEP", PHYSX_MULTIQUERY_SWEEP, PHYSX_MULTIQUERY_SWEEP_PROLOGUE),
    ("PHYSX_NPSCENE_ADD_ACTOR", PHYSX_NPSCENE_ADD_ACTOR, PHYSX_NPSCENE_ADD_ACTOR_PROLOGUE),
    ("ISM_CLEAR_ALL_INSTANCE_BODIES", ISM_CLEAR_ALL_INSTANCE_BODIES, ISM_CLEAR_ALL_INSTANCE_BODIES_PROLOGUE),
    ("ISM_ADD_INSTANCE", ISM_ADD_INSTANCE, ISM_ADD_INSTANCE_PROLOGUE),
    ("ISM_UPDATE_INSTANCE_TRANSFORM", ISM_UPDATE_INSTANCE_TRANSFORM, ISM_UPDATE_INSTANCE_TRANSFORM_PROLOGUE),
    ("ISM_TICK_COMPONENT", ISM_TICK_COMPONENT, ISM_TICK_COMPONENT_PROLOGUE),
    ("HISM_SHOW_INSTANCE", HISM_SHOW_INSTANCE, HISM_SHOW_INSTANCE_PROLOGUE),
    ("HISM_HIDE_INSTANCE", HISM_HIDE_INSTANCE, HISM_HIDE_INSTANCE_PROLOGUE),
    ("HISM_REMOVE_INSTANCE", HISM_REMOVE_INSTANCE, HISM_REMOVE_INSTANCE_PROLOGUE),
    ("HIBERNATION_MANAGER_HIBERNATE", HIBERNATION_MANAGER_HIBERNATE, HIBERNATION_MANAGER_HIBERNATE_PROLOGUE),
    ("HIBERNATION_MANAGER_AWAKEN", HIBERNATION_MANAGER_AWAKEN, HIBERNATION_MANAGER_AWAKEN_PROLOGUE),
    ("HIBERNATION_MANAGER_AWAKEN_FOR_PLAYERS", HIBERNATION_MANAGER_AWAKEN_FOR_PLAYERS, HIBERNATION_MANAGER_AWAKEN_FOR_PLAYERS_PROLOGUE),
    ("HIBERNATION_MANAGER_SERIALIZE", HIBERNATION_MANAGER_SERIALIZE, HIBERNATION_MANAGER_SERIALIZE_PROLOGUE),
    ("DESTROY_WILD_DINOS", DESTROY_WILD_DINOS, DESTROY_WILD_DINOS_PROLOGUE),
    ("SPAWN_ACTOR", SPAWN_ACTOR, SPAWN_ACTOR_PROLOGUE),
    ("ARCHIVE_CTOR", ARCHIVE_CTOR, ARCHIVE_CTOR_PROLOGUE),
    ("ARCHIVE_DTOR", ARCHIVE_DTOR, ARCHIVE_DTOR_PROLOGUE),
    ("DESERIALIZE_OBJECT", DESERIALIZE_OBJECT, DESERIALIZE_OBJECT_PROLOGUE),
    ("ACTOR_UPDATE_OVERLAPS", ACTOR_UPDATE_OVERLAPS, ACTOR_UPDATE_OVERLAPS_PROLOGUE),
];

/// Writable GOT slots patched by `libarkfix.so` (`R_X86_64_JUMP_SLOT` in `ShooterGameServer`).
pub const VERIFIED_GOT_SLOTS: &[(&str, usize)] = &[
    ("SYSCALL_GOT", SYSCALL_GOT),
    ("RECVFROM_GOT", RECVFROM_GOT),
    ("SENDTO_GOT", SENDTO_GOT),
    ("SENDMSG_GOT", SENDMSG_GOT),
];

/// Global engine pointers/counters read by `libarkfix.so` and `liblivemods.so`.
pub const VERIFIED_GLOBAL_ADDRS: &[(&str, usize)] = &[
    ("GENGINE", GENGINE),
    ("GWARN", GWARN),
    ("NAMES_PTR", NAMES_PTR),
    ("GFRAME_COUNTER", GFRAME_COUNTER),
    ("GUNSTASIS_FRAME_COUNTER", GUNSTASIS_FRAME_COUNTER),
    ("GUOBJECT_CHUNKS", GUOBJECT_CHUNKS),
    ("GUOBJECT_NUM", GUOBJECT_NUM),
    ("WORLD_IS_SAVE_GAME", WORLD_IS_SAVE_GAME),
    ("WORLD_IS_LOADING_SAVE_GAME", WORLD_IS_LOADING_SAVE_GAME),
    ("ACTIVE_MODS", ACTIVE_MODS),
    ("TICK_MANAGER", TICK_MANAGER),
    ("HEARTBEAT_RUN_FLAG", HEARTBEAT_RUN_FLAG),
    ("EXIT_SAVE_PENDING", EXIT_SAVE_PENDING),
    ("REQUESTING_EXIT", REQUESTING_EXIT),
    ("GPHYSX_SCENE_MAP_DATA", GPHYSX_SCENE_MAP_DATA),
];

/// Checks whether the live server binary bytes at `addr` match `expected`.
///
/// # Safety
/// `addr` must point to mapped executable memory of at least `expected.len()` bytes.
#[inline]
pub unsafe fn prologue_ok(addr: usize, expected: &[u8]) -> bool {
    unsafe { std::slice::from_raw_parts(addr as *const u8, expected.len()) == expected }
}

/// Reads `UActorComponent::PrimaryComponentTick` flags at odd offset `+0x39` without UB.
///
/// # Safety
/// `mesh` must point to a valid `UActorComponent` with at least `0x3b` readable bytes.
#[inline]
pub unsafe fn read_tick_flags(mesh: usize) -> u16 {
    unsafe { ((mesh + MESH_TICK_FLAGS_39) as *const u16).read_unaligned() }
}

/// Writes `UActorComponent::PrimaryComponentTick` flags at odd offset `+0x39` without UB.
///
/// # Safety
/// `mesh` must point to a valid `UActorComponent` with at least `0x3b` writable bytes.
#[inline]
pub unsafe fn write_tick_flags(mesh: usize, val: u16) {
    unsafe { ((mesh + MESH_TICK_FLAGS_39) as *mut u16).write_unaligned(val) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_pdb_offsets_are_never_linux_offsets() {
        for &(field, win, linux) in WINDOWS_PDB_VS_LINUX {
            assert_ne!(win, linux, "{field}: a pair that matches is not a layout fact");
            assert!(win > linux, "{field}: the Linux layout is the smaller one in every measured case");
        }
        // AActor from +0x88 on: Linux = Windows - 8.
        for &(field, win, linux) in WINDOWS_PDB_VS_LINUX.iter().filter(|p| p.0.starts_with("AActor::")) {
            assert_eq!(win - linux, 8, "{field}");
        }
    }
}
