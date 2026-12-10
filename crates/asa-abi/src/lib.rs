// lib.rs — Compiler-checked ABI between VERSION.dll (asa-loader) and asa_payload.dll, plus verified ArkAscendedServer.exe target RVAs.

use std::sync::atomic::AtomicUsize;

pub const ABI_VERSION: u32 = 1;

/// Verified PE64 identity of ArkAscendedServer.exe (Steam AppID 2430930, BuildID 27074209, ARK 98.28, UE 5.8.3).
pub const EXPECTED_TIMESTAMP: u32 = 0x374BDDC8;
pub const EXPECTED_IMAGE_SIZE: u32 = 0x0D24_7000;
pub const EXPECTED_ENTRY_RVA: u32 = 0x08E9_20DC;

/// Known verified data globals (RVAs relative to ArkAscendedServer.exe ImageBase).
pub mod globals {
    /// Historically labelled `GWorld`, but this slot holds **`GEngine`**: `UGameplayStatics::GetTimeSeconds`
    /// (`0x02A71842`) loads it into `rcx` and calls `UEngine::GetWorldFromContextObject` (`0x0328CAC0`).
    /// Use `GENGINE`; reach the world via `UEngine::WorldList` (`layout::ENGINE_WORLD_LIST_*`).
    pub const GWORLD: u32 = 0x0C39_4688;
    pub const GENGINE: u32 = 0x0C39_4688;
    pub const GCONFIG: u32 = 0x0C20_1310;
    pub const GUOBJECT_ARRAY: u32 = 0x0C2E_CD80;
    pub const FNAME_POOL: u32 = 0x0C21_6000;
    pub const FNAME_POOL_INITIALIZED: u32 = 0x0C21_5DD9;
    pub const FTICK_TASK_MANAGER: u32 = 0x0C38_E500;
    pub const ARK_SERVER_FPS_SCALAR: u32 = 0x0C4D_6BC0;
    pub const CHAOS_ITER_POSITION: u32 = 0x0BF0_40B4;
    pub const CHAOS_ITER_VELOCITY: u32 = 0x0BF0_40B8;
    pub const CHAOS_ITER_PROJECTION: u32 = 0x0BF0_40BC;
    pub const TASKGRAPH_OVERSUBSCRIPTION_RATIO: u32 = 0x0BEC_C00C;
    pub const IODISPATCHER_CACHE_SIZE_MB: u32 = 0x0BEC_C01C;
    pub const G_HIBERNATION_ENABLED: u32 = 0x0C4D_8194;
    /// `ControlRig.DisableExecutionInAnimNode` `TAutoConsoleVariable<int32>` -> `+0x08` is `IConsoleVariable*`.
    pub const CONTROLRIG_DISABLE_EXEC_CVAR_PTR: u32 = 0x0C4F_8308;
    /// Cached `APrimalDinoCharacter::StaticClass()` `UClass*` pointer (`0x04EF59BF`).
    pub const CLASS_PRIMAL_DINO_CHAR: u32 = 0x0C4B_6C28;
    /// Cached `UPrimalCharacterStatusComponent::StaticClass()` `UClass*` pointer (`0x04EBDE4F`).
    pub const CLASS_PRIMAL_STATUS_COMP: u32 = 0x0C4B_5B60;
    /// Cached `ANPCZoneManager::StaticClass()` `UClass*` pointer (`0x04E7006F`).
    pub const CLASS_NPC_ZONE_MANAGER: u32 = 0x0C4B_2990;
    /// `AHibernationManager::Serialize` version flag byte (`0x05A1929C`) & last written version (`0x05A192B8`).
    pub const HIBERNATION_SAVE_VER_FLAG: u32 = 0x0C20_B46D;
    pub const HIBERNATION_LAST_VER: u32 = 0x0C4D_DD38;
    /// `FPrimalSaveArchive` vtable RVA (`0x051A0D6C`), whose `TArray<u8>* Bytes` lives at `+0x98`.
    pub const PRIMAL_SAVE_ARCHIVE_VT: u32 = 0x0A70_11E0;
    /// `FAtlasSaveManager` singleton pointer (`0x051A689E`), whose `SavedNameTable` lives at `+0x58`.
    pub const ATLAS_SAVE_MANAGER: u32 = 0x0C4D_42A8;
}

/// Verified IAT slot RVAs in ArkAscendedServer.exe (checked against GetProcAddress at runtime).
pub mod iat {
    pub const VIRTUAL_ALLOC: u32 = 0x0904_64D8;
    pub const VIRTUAL_FREE: u32 = 0x0904_64E8;
}

/// Known verified function RVAs in ArkAscendedServer.exe.
pub mod funcs {
    pub const SAVE_WORLD_BEGIN: u32 = 0x0537_ACD0;
    pub const SAVE_WORLD_END: u32 = 0x0537_CE3C;
    pub const TRY_COLLECT_GARBAGE_BEGIN: u32 = 0x0157_BFD1;
    pub const TRY_COLLECT_GARBAGE_END: u32 = 0x0157_C003;
    pub const GUOBJECT_ARRAY_INIT_BEGIN: u32 = 0x0165_0B50;
    pub const GUOBJECT_ARRAY_INIT_END: u32 = 0x0165_0C69;
    pub const FNAME_POOL_INIT_BEGIN: u32 = 0x0144_1520;
    pub const FNAME_POOL_INIT_END: u32 = 0x0144_5163;
    pub const FULL_STARTUP_BEGIN: u32 = 0x0427_0FE3;
    pub const FULL_STARTUP_END: u32 = 0x0427_13D6;
    pub const INIT_GAME_BEGIN: u32 = 0x0551_04A0;
    pub const INIT_GAME_END: u32 = 0x0551_9C99;
    pub const RESIZE_INLINE4_ALLOC: u32 = 0x012A_8260;
    pub const CUSTOM_BP_DATA_DTOR: u32 = 0x04E0_D120;
    pub const PREFILTER_IGNORE_ACTORS_CONT: u32 = 0x02DF_6D6A;
    pub const GET_CURRENT_NUM_NPC: u32 = 0x05A1_E890;
    pub const ACTOR_GET_CUSTOM_LIST_OWNER: u32 = 0x0260_93E0;
    pub const GET_NUM_CUSTOM_ACTORS: u32 = 0x0264_A220;
    pub const ACTOR_GET_WORLD: u32 = 0x0260_9350;
    pub const GET_SHOOTER_GAME_MODE: u32 = 0x051A_B220;
    pub const WP_HASHSET_FOR_EACH_STREAMING_DATA: u32 = 0x0321_1B30;
    pub const IS_NPC_SPAWN_ALLOWED_CONT: u32 = 0x05A2_2D5C;
    pub const IS_NPC_SPAWN_ALLOWED_SKIP: u32 = 0x05A2_2FD3;
    pub const IS_NPC_SPAWN_ALLOWED_DONE: u32 = 0x05A2_2FE3;
    pub const CONTROLRIG_INIT_CONT: u32 = 0x063C_8726;
    pub const CONTROLRIG_INIT_SKIP: u32 = 0x063C_88B2;
    pub const CONTROLRIG_CACHE_CONT: u32 = 0x063C_89D7;
    pub const CONTROLRIG_CACHE_SKIP: u32 = 0x063C_8B6C;
    pub const SAVE_SQL_VACUUM_AFTER: u32 = 0x051A_A122;
    pub const SAVE_SQL_COPY_DONE: u32 = 0x051A_A18A;
    pub const SAVE_PFOR4_ALLOC_CONT: u32 = 0x0537_6E2F;
    pub const SAVE_PFOR4_SER_START: u32 = 0x0537_6E50;
    pub const SAVE_PFOR4_UNCHANGED_NEXT: u32 = 0x0537_6E9A;
    pub const NAMETABLE_COPY_ASSIGN: u32 = 0x018D_DDE0;
    pub const SQLITE3_EXEC: u32 = 0x04BF_0A80;
    /// `UGameEngine::GetMaxTickRate(float DeltaTime, bool bAllowFrameRateSmoothing)` (`0x02A4A860`):
    /// walks `WorldList` (`+0x1298`/`+0x12A0`), returns `clamp(World->NetDriver->NetServerMaxTickRate, 1, 1000)`
    /// for `NM_DedicatedServer`, unless `UEngine::GetMaxTickRate` (`0x0328BC90`, `t.MaxFPS`) is non-zero.
    pub const GAME_ENGINE_GET_MAX_TICK_RATE: u32 = 0x02A4_A860;
    /// `FDinoDB::FindEntry(dinodb, &TSoftClassPtr)` (`0x0534D590`): returns `entry*` (`[entry+0x58]` = `f32 NPCCountWeight`).
    pub const DINO_DB_FIND_ENTRY: u32 = 0x0534_D590;
    /// `FSoftObjectPath::SetPath(FSoftObjectPath* this, const FStringView* path)` (`0x01620940`).
    pub const SOFT_OBJECT_PATH_SET_PATH: u32 = 0x0162_0940;
    /// `FMemory::Free(void* ptr)` (`0x012F6730`).
    pub const FMEMORY_FREE: u32 = 0x012F_6730;
    /// `FUObjectItem::ThisThreadAtomicallyClearedFlags(FUObjectItem* item, int32 flags) -> bool` (`0x01562C70`).
    /// Used by Wave 11 to clear `EInternalObjectFlags::RootSet` (`0x4000_0000`) on temporary cold-boot
    /// direct-link dino classes once initial world population settles.
    pub const UOBJECT_ITEM_CLEAR_FLAGS: u32 = 0x0156_2C70;
    /// `UEngine::CollectGarbageAndTrim()` (`0x0329DAD0`, called by `0x054DEEF0` `"Attempted GC & Defrag"`):
    /// runs `CollectGarbage(0, true)`, flushes deferred deletes, and trims allocator pools.
    pub const ENGINE_COLLECT_GARBAGE_AND_TRIM: u32 = 0x0329_DAD0;
}

/// Verified vtable entry RVAs (the 8-byte slot itself, not the vtable base).
pub mod vtables {
    /// `UGameEngine` vtable slot `+0x338` holding `GetMaxTickRate` (`asatool ptr-xref server 0x02A4A860`).
    pub const GAME_ENGINE_GET_MAX_TICK_RATE_ENTRY: u32 = 0x0970_0F88;
    /// `UShooterGameEngine` vtable slot `+0x338` holding the inherited `GetMaxTickRate` (same ptr-xref).
    pub const SHOOTER_ENGINE_GET_MAX_TICK_RATE_ENTRY: u32 = 0x0A5A_4C58;
    /// Byte offset of `GetMaxTickRate` inside both vtables (`call [rax+338h]` at `0x0329E02F` & `0x02A4225C`).
    pub const GET_MAX_TICK_RATE_SLOT_OFFSET: u32 = 0x338;
}

/// Reflected UE 5.8.3 layouts not generated into `asa-sdk` (`asatool field server <Class::Field>`),
/// cross-checked against disassembly where noted.
pub mod layout {
    /// `UEngine::WorldList` `TArray<FWorldContext*>` data / num (`GetMaxTickRate` `0x02A4A864`/`0x02A4A89F`).
    pub const ENGINE_WORLD_LIST_DATA: usize = 0x1298;
    pub const ENGINE_WORLD_LIST_NUM: usize = 0x12A0;
    /// `FWorldContext::WorldType` byte (`EWorldType::Game == 1`, `cmp byte ptr [r8],1` at `0x02A4A8B4`).
    pub const WORLD_CONTEXT_WORLD_TYPE: usize = 0x0;
    pub const WORLD_TYPE_GAME: u8 = 1;
    /// `FWorldContext::ThisCurrentWorld` (`mov rbx,[r8+2C0h]` at `0x02A4A8C8`).
    pub const WORLD_CONTEXT_CURRENT_WORLD: usize = 0x2C0;
    /// `UWorld::TimeSeconds` (double, clamped/dilated gameplay clock; `UGameplayStatics::GetTimeSeconds` `0x02A71853`).
    pub const WORLD_TIME_SECONDS: usize = 0xB38;
    /// `UWorld::RealTimeSeconds` (double, raw frame deltas; `UGameplayStatics::GetRealTimeSeconds` `0x02A71393`).
    pub const WORLD_REAL_TIME_SECONDS: usize = 0xB48;
    /// `UWorld::NetDriver` (`+0x308`; also read by `GetMaxTickRate` at `0x02A4A8D4`).
    pub const WORLD_NET_DRIVER: usize = 0x308;
    /// `UWorld::AuthorityGameMode` (`+0x478`).
    pub const WORLD_AUTHORITY_GAME_MODE: usize = 0x478;
    /// `UWorld::GameState` (`+0x480`).
    pub const WORLD_GAME_STATE: usize = 0x480;
    /// `UWorld::PersistentLevel` (`+0x300`).
    pub const WORLD_PERSISTENT_LEVEL: usize = 0x300;
    /// `ULevel::WorldSettings` (`+0x398`).
    pub const LEVEL_WORLD_SETTINGS: usize = 0x398;
    /// `UNetDriver::ClientConnections` `TArray<UNetConnection*>` (`+0x108`).
    pub const NET_DRIVER_CLIENT_CONNECTIONS: usize = 0x108;
    /// `UNetDriver::NetServerMaxTickRate` (`+0xB0`; also read by `GetMaxTickRate` at `0x02A4A903`).
    pub const NET_DRIVER_NET_SERVER_MAX_TICK_RATE: usize = 0xB0;
}

/// A verified hook/patch target checked offline by `asatool verify` and at runtime before patching.
#[derive(Debug, Clone, Copy)]
pub struct TargetSpec {
    pub name: &'static str,
    pub rva: u32,
    pub expected_bytes: &'static [u8],
}

/// Verified prologue specifications for active hooks/patches (checked by `asatool verify` and runtime).
pub mod hooks {
    use super::TargetSpec;

    /// `OverlappingActorsTraceBP` C++ impl (calls `UWorld::OverlapMultiByChannel` with Sphere).
    /// 15 RIP-independent bytes: mov [rsp+20h],rbx; push rbp,rsi,rdi; sub rsp,120h
    pub const OVERLAPPING_ACTORS_TRACE_BP: TargetSpec = TargetSpec {
        name: "OverlappingActorsTraceBP",
        rva: 0x0578_3CD0,
        expected_bytes: &[
            0x48, 0x89, 0x5C, 0x24, 0x20, 0x55, 0x56, 0x57, 0x48, 0x81, 0xEC, 0x20, 0x01, 0x00,
            0x00,
        ],
    };

    /// `APrimalDinoCharacter::Destroy` (checks AIController/BehaviorTree, delegates to `AActor::Destroy`).
    /// 16 RIP-independent bytes: push rbp,rbx,rsi,rdi,r12,r14,r15; lea rbp,[rsp-27h]
    pub const PRIMAL_DINO_DESTROY: TargetSpec = TargetSpec {
        name: "APrimalDinoCharacter::Destroy",
        rva: 0x05A5_3FF0,
        expected_bytes: &[
            0x40, 0x55, 0x53, 0x56, 0x57, 0x41, 0x54, 0x41, 0x56, 0x41, 0x57, 0x48, 0x8D, 0x6C,
            0x24, 0xD9,
        ],
    };

    /// `FChaosQueryFilterCallback::PreFilter` (O(N) linear scans IgnoredActors & IgnoredComponents).
    /// 16 RIP-independent bytes: push rbx,rbp,rsi,rdi,r14,r15; sub rsp,28h; mov rsi,rcx
    pub const CHAOS_PREFILTER: TargetSpec = TargetSpec {
        name: "FChaosQueryFilterCallback::PreFilter",
        rva: 0x02DF_6C60,
        expected_bytes: &[
            0x40, 0x53, 0x55, 0x56, 0x57, 0x41, 0x56, 0x41, 0x57, 0x48, 0x83, 0xEC, 0x28, 0x48,
            0x8B, 0xF1,
        ],
    };

    /// `ANPCZoneManager::CheckIncreaseNPC` (periodic spawner tick).
    /// 18 RIP-independent bytes: mov rax,rsp; mov [rax+18h],rbx; push rbp,rsi,rdi,r12..r15
    pub const CHECK_INCREASE_NPC: TargetSpec = TargetSpec {
        name: "ANPCZoneManager::CheckIncreaseNPC",
        rva: 0x05A2_7F30,
        expected_bytes: &[
            0x48, 0x8B, 0xC4, 0x48, 0x89, 0x58, 0x18, 0x55, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55,
            0x41, 0x56, 0x41, 0x57,
        ],
    };

    /// `ANPCZoneManager::SpawnNPC` (8x AddIgnoredActor loops + placement traces).
    /// 18 RIP-independent bytes: mov rax,rsp; mov [rax+18h],rbx; push rbp,rsi,rdi,r12..r15
    pub const SPAWN_NPC: TargetSpec = TargetSpec {
        name: "ANPCZoneManager::SpawnNPC",
        rva: 0x05A1_FA00,
        expected_bytes: &[
            0x48, 0x8B, 0xC4, 0x48, 0x89, 0x58, 0x18, 0x55, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55,
            0x41, 0x56, 0x41, 0x57,
        ],
    };

    /// `AShooterGameMode::BPGetCustomBlueprintData` (GeneTraits BlueprintNativeEvent thunk).
    /// 20 RIP-independent bytes: mov [rsp+8],rbx; mov [rsp+20h],rbp; mov [rsp+18h],r8; mov [rsp+10h],rdx
    pub const GAMEMODE_BP_CUSTOM_DATA: TargetSpec = TargetSpec {
        name: "AShooterGameMode::BPGetCustomBlueprintData",
        rva: 0x04E4_0180,
        expected_bytes: &[
            0x48, 0x89, 0x5C, 0x24, 0x08, 0x48, 0x89, 0x6C, 0x24, 0x20, 0x4C, 0x89, 0x44, 0x24,
            0x18, 0x48, 0x89, 0x54, 0x24, 0x10,
        ],
    };

    /// `APrimalDinoCharacter::BPGetCustomBlueprintData` (GeneTraits BlueprintNativeEvent thunk).
    /// 20 RIP-independent bytes: mov [rsp+8],rbx; mov [rsp+20h],rbp; mov [rsp+18h],r8; mov [rsp+10h],rdx
    pub const DINO_BP_CUSTOM_DATA: TargetSpec = TargetSpec {
        name: "APrimalDinoCharacter::BPGetCustomBlueprintData",
        rva: 0x04E4_0040,
        expected_bytes: &[
            0x48, 0x89, 0x5C, 0x24, 0x08, 0x48, 0x89, 0x6C, 0x24, 0x20, 0x4C, 0x89, 0x44, 0x24,
            0x18, 0x48, 0x89, 0x54, 0x24, 0x10,
        ],
    };

    /// Interior O(N) IgnoreActors linear scan inside `FChaosQueryFilterCallback::PreFilter` (42B).
    /// Replaces [0x02DF6D40..0x02DF6D6A] with inline <=16 scan + O(1) cached hash lookup.
    pub const PREFILTER_IGNORE_ACTORS_LOOP: TargetSpec = TargetSpec {
        name: "PreFilter::IgnoreActors_Loop",
        rva: 0x02DF_6D40,
        expected_bytes: &[
            0x48, 0x8B, 0x53, 0x10, 0x48, 0x63, 0x4B, 0x18, 0x48, 0x85, 0xD2, 0x48, 0x0F, 0x44,
            0xD3, 0x4C, 0x8D, 0x04, 0x8A, 0x49, 0x3B, 0xD0, 0x74, 0x12, 0x39, 0x02, 0x74, 0x0B,
            0x48, 0x83, 0xC2, 0x04, 0x49, 0x3B, 0xD0, 0x75, 0xF3, 0xEB, 0x03, 0x40, 0x32, 0xFF,
        ],
    };

    /// `FCollisionQueryParams::AddIgnoredActor` body after null check (18 RIP-independent bytes).
    pub const ADD_IGNORED_ACTOR_BODY: TargetSpec = TargetSpec {
        name: "FCollisionQueryParams::AddIgnoredActor_Body",
        rva: 0x0282_D52A,
        expected_bytes: &[
            0x48, 0x89, 0x74, 0x24, 0x30, 0x4C, 0x8D, 0x41, 0x74, 0x8B, 0x72, 0x0C, 0x48, 0x8B,
            0xD9, 0x8B, 0x51, 0x70,
        ],
    };

    /// 8x `AddIgnoredActor` loops inside `ANPCZoneManager::SpawnNPC` (sites 1..5 use [rbp-68h], 6..8 use [rbp-70h]).
    pub const SPAWN_NPC_IGN_LOOP_1: TargetSpec = TargetSpec {
        name: "SpawnNPC::IgnoreLoop1",
        rva: 0x05A2_0106,
        expected_bytes: &[
            0x48, 0x8B, 0x45, 0x98, 0x48, 0x85, 0xC0, 0x74, 0x4D, 0xC7, 0x45, 0x84, 0x00, 0x00,
            0x00, 0x00, 0x83, 0x78, 0x08, 0x00, 0x7E, 0x40, 0x8B, 0x5D, 0x84, 0x4C, 0x8B, 0xF0,
            0x0F, 0x1F, 0x40, 0x00, 0x66, 0x66, 0x0F, 0x1F, 0x84, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x48, 0x63, 0xCB, 0x49, 0x8B, 0x06, 0x48, 0x8B, 0x14, 0xC8, 0x48, 0x85, 0xD2, 0x74,
            0x0C, 0x48, 0x8D, 0x8D, 0x90, 0x06, 0x00, 0x00, 0xE8, 0xD5, 0xD3, 0xE0, 0xFC, 0xFF,
            0xC3, 0x41, 0x3B, 0x5E, 0x08, 0x7C, 0xDD, 0x0F, 0xB6, 0x5D, 0x80, 0x44, 0x0F, 0xB6,
            0x75, 0x82,
        ],
    };

    pub const SPAWN_NPC_IGN_LOOP_2: TargetSpec = TargetSpec {
        name: "SpawnNPC::IgnoreLoop2",
        rva: 0x05A2_0388,
        expected_bytes: &[
            0x48, 0x8B, 0x45, 0x98, 0x48, 0x85, 0xC0, 0x74, 0x4C, 0xC7, 0x45, 0x84, 0x00, 0x00,
            0x00, 0x00, 0x83, 0x78, 0x08, 0x00, 0x7E, 0x3F, 0x8B, 0x5D, 0x84, 0x4C, 0x8B, 0xE8,
            0x0F, 0x1F, 0x40, 0x00, 0x0F, 0x1F, 0x84, 0x00, 0x00, 0x00, 0x00, 0x00, 0x48, 0x63,
            0xCB, 0x49, 0x8B, 0x45, 0x00, 0x48, 0x8B, 0x14, 0xC8, 0x48, 0x85, 0xD2, 0x74, 0x0C,
            0x48, 0x8D, 0x8D, 0x90, 0x06, 0x00, 0x00, 0xE8, 0x54, 0xD1, 0xE0, 0xFC, 0xFF, 0xC3,
            0x41, 0x3B, 0x5D, 0x08, 0x7C, 0xDC, 0x0F, 0xB6, 0x5D, 0x80, 0x44, 0x0F, 0xB6, 0x6D,
            0x82,
        ],
    };

    pub const SPAWN_NPC_IGN_LOOP_3: TargetSpec = TargetSpec {
        name: "SpawnNPC::IgnoreLoop3",
        rva: 0x05A2_06A1,
        expected_bytes: &[
            0x48, 0x8B, 0x45, 0x98, 0x48, 0x85, 0xC0, 0x74, 0x43, 0xC7, 0x45, 0x84, 0x00, 0x00,
            0x00, 0x00, 0x83, 0x78, 0x08, 0x00, 0x7E, 0x36, 0x44, 0x8B, 0x7D, 0x84, 0x48, 0x8B,
            0xD8, 0x66, 0x90, 0x49, 0x63, 0xCF, 0x48, 0x8B, 0x03, 0x48, 0x8B, 0x14, 0xC8, 0x48,
            0x85, 0xD2, 0x74, 0x0C, 0x48, 0x8D, 0x8D, 0x90, 0x06, 0x00, 0x00, 0xE8, 0x45, 0xCE,
            0xE0, 0xFC, 0x41, 0xFF, 0xC7, 0x44, 0x3B, 0x7B, 0x08, 0x7C, 0xDC, 0x0F, 0xB6, 0x5D,
            0x80, 0x44, 0x0F, 0xB6, 0x7D, 0x82,
        ],
    };

    pub const SPAWN_NPC_IGN_LOOP_4: TargetSpec = TargetSpec {
        name: "SpawnNPC::IgnoreLoop4",
        rva: 0x05A2_09C1,
        expected_bytes: &[
            0x48, 0x8B, 0x45, 0x98, 0x48, 0x85, 0xC0, 0x74, 0x42, 0xC7, 0x45, 0x84, 0x00, 0x00,
            0x00, 0x00, 0x83, 0x78, 0x08, 0x00, 0x7E, 0x35, 0x8B, 0x7D, 0x84, 0x4C, 0x8B, 0xF0,
            0x0F, 0x1F, 0x00, 0x48, 0x63, 0xCF, 0x49, 0x8B, 0x06, 0x48, 0x8B, 0x14, 0xC8, 0x48,
            0x85, 0xD2, 0x74, 0x0C, 0x48, 0x8D, 0x8D, 0x90, 0x06, 0x00, 0x00, 0xE8, 0x25, 0xCB,
            0xE0, 0xFC, 0xFF, 0xC7, 0x41, 0x3B, 0x7E, 0x08, 0x7C, 0xDD, 0x0F, 0xB6, 0x7D, 0x82,
            0x44, 0x0F, 0xB6, 0x75, 0x82,
        ],
    };

    pub const SPAWN_NPC_IGN_LOOP_5: TargetSpec = TargetSpec {
        name: "SpawnNPC::IgnoreLoop5",
        rva: 0x05A2_0D61,
        expected_bytes: &[
            0x48, 0x8B, 0x45, 0x98, 0x48, 0x85, 0xC0, 0x74, 0x43, 0xC7, 0x45, 0x84, 0x00, 0x00,
            0x00, 0x00, 0x83, 0x78, 0x08, 0x00, 0x7E, 0x36, 0x44, 0x8B, 0x7D, 0x84, 0x48, 0x8B,
            0xD8, 0x66, 0x90, 0x49, 0x63, 0xCF, 0x48, 0x8B, 0x03, 0x48, 0x8B, 0x14, 0xC8, 0x48,
            0x85, 0xD2, 0x74, 0x0C, 0x48, 0x8D, 0x8D, 0x90, 0x06, 0x00, 0x00, 0xE8, 0x85, 0xC7,
            0xE0, 0xFC, 0x41, 0xFF, 0xC7, 0x44, 0x3B, 0x7B, 0x08, 0x7C, 0xDC, 0x0F, 0xB6, 0x5D,
            0x80, 0x44, 0x0F, 0xB6, 0x7D, 0x82,
        ],
    };

    pub const SPAWN_NPC_IGN_LOOP_6: TargetSpec = TargetSpec {
        name: "SpawnNPC::IgnoreLoop6",
        rva: 0x05A2_10F5,
        expected_bytes: &[
            0x48, 0x8B, 0x45, 0x90, 0x48, 0x85, 0xC0, 0x74, 0x4F, 0xC7, 0x45, 0xA0, 0x00, 0x00,
            0x00, 0x00, 0x83, 0x78, 0x08, 0x00, 0x7E, 0x42, 0x8B, 0x7D, 0xA0, 0x4C, 0x8B, 0xE8,
            0x0F, 0x1F, 0x40, 0x00, 0x66, 0x66, 0x66, 0x0F, 0x1F, 0x84, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x48, 0x63, 0xCF, 0x49, 0x8B, 0x45, 0x00, 0x48, 0x8B, 0x14, 0xC8, 0x48, 0x85,
            0xD2, 0x74, 0x0C, 0x48, 0x8D, 0x8D, 0x90, 0x06, 0x00, 0x00, 0xE8, 0xE4, 0xC3, 0xE0,
            0xFC, 0xFF, 0xC7, 0x41, 0x3B, 0x7D, 0x08, 0x7C, 0xDC, 0x0F, 0xB6, 0x7D, 0x82, 0x44,
            0x0F, 0xB6, 0x6D, 0x82,
        ],
    };

    pub const SPAWN_NPC_IGN_LOOP_7: TargetSpec = TargetSpec {
        name: "SpawnNPC::IgnoreLoop7",
        rva: 0x05A2_14A1,
        expected_bytes: &[
            0x48, 0x8B, 0x45, 0x90, 0x48, 0x85, 0xC0, 0x74, 0x42, 0xC7, 0x45, 0xA0, 0x00, 0x00,
            0x00, 0x00, 0x83, 0x78, 0x08, 0x00, 0x7E, 0x35, 0x8B, 0x75, 0xA0, 0x4C, 0x8B, 0xF8,
            0x0F, 0x1F, 0x00, 0x48, 0x63, 0xCE, 0x49, 0x8B, 0x07, 0x48, 0x8B, 0x14, 0xC8, 0x48,
            0x85, 0xD2, 0x74, 0x0C, 0x48, 0x8D, 0x8D, 0x90, 0x06, 0x00, 0x00, 0xE8, 0x45, 0xC0,
            0xE0, 0xFC, 0xFF, 0xC6, 0x41, 0x3B, 0x77, 0x08, 0x7C, 0xDD, 0x0F, 0xB6, 0x75, 0x81,
            0x44, 0x0F, 0xB6, 0x7D, 0x82,
        ],
    };

    pub const SPAWN_NPC_IGN_LOOP_8: TargetSpec = TargetSpec {
        name: "SpawnNPC::IgnoreLoop8",
        rva: 0x05A2_1844,
        expected_bytes: &[
            0x48, 0x8B, 0x45, 0x90, 0x48, 0x85, 0xC0, 0x74, 0x41, 0xC7, 0x45, 0xA0, 0x00, 0x00,
            0x00, 0x00, 0x83, 0x78, 0x08, 0x00, 0x7E, 0x34, 0x8B, 0x5D, 0xA0, 0x4C, 0x8B, 0xE0,
            0x48, 0x63, 0xCB, 0x49, 0x8B, 0x04, 0x24, 0x48, 0x8B, 0x14, 0xC8, 0x48, 0x85, 0xD2,
            0x74, 0x0C, 0x48, 0x8D, 0x8D, 0x90, 0x06, 0x00, 0x00, 0xE8, 0xA4, 0xBC, 0xE0, 0xFC,
            0xFF, 0xC3, 0x41, 0x3B, 0x5C, 0x24, 0x08, 0x7C, 0xDB, 0x0F, 0xB6, 0x5D, 0x80, 0x44,
            0x0F, 0xB6, 0x65, 0x81,
        ],
    };
    /// `FWindowsPlatformMemory::BaseAllocator` default allocator assignment (`AllocatorToUse = 5` = FMallocBinned2).
    /// Patching immediate byte `0x05 -> 0x09` switches to compiled-in `FMallocMimalloc`.
    pub const BASE_ALLOCATOR_DEFAULT: TargetSpec = TargetSpec {
        name: "FWindowsPlatformMemory::BaseAllocator_Default",
        rva: 0x0145_4429,
        expected_bytes: &[0xC7, 0x05, 0x1D, 0x80, 0xA7, 0x0A, 0x05, 0x00, 0x00, 0x00],
    };

    /// `UGeneTraitDefinitions::GeneTraits_CanTraitBeAdded_Implementation`.
    /// 16 RIP-independent bytes: mov [rsp+18h],rbx; push rbp,rsi,rdi,r12,r13,r14,r15
    pub const GENE_TRAITS_CAN_ADD: TargetSpec = TargetSpec {
        name: "UGeneTraitDefinitions::CanTraitBeAdded",
        rva: 0x059D_0190,
        expected_bytes: &[
            0x48, 0x89, 0x5C, 0x24, 0x18, 0x55, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56,
            0x41, 0x57,
        ],
    };

    /// `AShooterGameMode::InitGame` dedicated-server hibernation gate (`test eax, eax; jne +0x2A`).
    /// Patching `75 2A -> 90 90` allows dedicated servers (`NM_DedicatedServer=1`) to use compiled-in
    /// `AHibernationManager` for wild dinos (`Team < 50000`), while still honoring `-preventhibernation`.
    pub const INIT_GAME_HIBERNATION_GATE: TargetSpec = TargetSpec {
        name: "AShooterGameMode::InitGame_HibernationGate",
        rva: 0x0551_0D09,
        expected_bytes: &[0x85, 0xC0, 0x75, 0x2A],
    };

    /// `UWorldPartition::IsServerStreamingEnabled` mode check (`movzx eax, [rbx+39h]; test al, al; jne +0x45`).
    /// Patching to `mov al, 2; nop; nop; test al, al; jne +0x45` forces `ServerStreamingMode::Enabled`
    /// after `IsGameWorld()` succeeds so dedicated servers only stream cells around active players.
    pub const WP_SERVER_STREAMING_GATE: TargetSpec = TargetSpec {
        name: "UWorldPartition::IsServerStreamingEnabled_Gate",
        rva: 0x0321_3D75,
        expected_bytes: &[0x0F, 0xB6, 0x43, 0x39, 0x84, 0xC0, 0x75, 0x45],
    };

    /// `UWorldPartition::IsServerStreamingOutEnabled` mode check (`cmp [rbx+39h], dil; jne +0x28`).
    /// Patching to `mov dil, 1; jmp +0x31; nop` enables server streaming-out after `IsServerStreamingEnabled()`.
    pub const WP_SERVER_STREAMING_OUT_GATE: TargetSpec = TargetSpec {
        name: "UWorldPartition::IsServerStreamingOutEnabled_Gate",
        rva: 0x0321_3E61,
        expected_bytes: &[0x40, 0x38, 0x7B, 0x39, 0x75, 0x28],
    };

    /// `AActor::GetCustomActorListOwner` (calls `GetWorld` -> `0x31CEF20(world, 0, 1)`).
    pub const ACTOR_GET_CUSTOM_LIST_OWNER_FN: TargetSpec = TargetSpec {
        name: "AActor::GetCustomActorListOwner",
        rva: 0x0260_93E0,
        expected_bytes: &[0x48, 0x83, 0xEC, 0x28, 0xE8, 0x67, 0xFF, 0xFF, 0xFF, 0x48, 0x85, 0xC0],
    };

    /// `GetNumCustomActors(owner, EActorListType)` (`type=8` returns live connected player count).
    pub const GET_NUM_CUSTOM_ACTORS_FN: TargetSpec = TargetSpec {
        name: "GetNumCustomActors",
        rva: 0x0264_A220,
        expected_bytes: &[
            0x83, 0xFA, 0x2A, 0x73, 0x10, 0x48, 0x63, 0xC2, 0x48, 0x05, 0x4B, 0x01, 0x00, 0x00,
        ],
    };

    /// `AShooterGameMode::InitGame` dedicated-server eager asset preload timer (`0x054F9AE0`).
    /// ListenServer/Singleplayer never run this preload (`TSoftClassPtr` loads on demand).
    /// Replacing `mov [rbp+5F0h], r13` (7B) with `jmp short +0x4E` -> `0x055198E4` skips `SetTimer`.
    pub const INIT_GAME_PRELOAD_TIMER: TargetSpec = TargetSpec {
        name: "AShooterGameMode::InitGame_PreloadTimer",
        rva: 0x0551_9894,
        expected_bytes: &[0x4C, 0x89, 0xAD, 0xF0, 0x05, 0x00, 0x00],
    };

    /// `IsStructureHibernationEnabled` (`0x05B47BB0`) CLI check `call FParse::Param(cmdline, L"structurehibernation")`.
    /// Patching `E8 E4 78 8C FB -> B0 01 90 90 90` (`mov al, 1; nop*3`) unlocks Wildcard's compiled-in
    /// multiplayer `StructureHibernation` (while still honoring `-preventhibernation` / `-preventstructurehibernation`).
    pub const STRUCTURE_HIBERNATION_GATE: TargetSpec = TargetSpec {
        name: "IsStructureHibernationEnabled_Gate",
        rva: 0x05B4_7C07,
        expected_bytes: &[0xE8, 0xE4, 0x78, 0x8C, 0xFB],
    };

    /// `AShooterGameState::UpdatePlayerHeatMap` (`0x0558CEB0`, called 30 Hz from `AShooterGameState::Tick`).
    /// 14 RIP-independent bytes: mov [rsp+10h],rbx; mov [rsp+18h],rbp; push rsi,rdi,r14
    pub const UPDATE_PLAYER_HEATMAP: TargetSpec = TargetSpec {
        name: "AShooterGameState::UpdatePlayerHeatMap",
        rva: 0x0558_CEB0,
        expected_bytes: &[
            0x48, 0x89, 0x5C, 0x24, 0x10, 0x48, 0x89, 0x6C, 0x24, 0x18, 0x56, 0x57, 0x41, 0x56,
        ],
    };

    /// `FNiagaraWorldManager::Tick` (`0x04959840`, invoked across tick groups via `ExecuteTick` `0x049441A0`).
    /// 15 RIP-independent bytes: mov [rsp+10h],edx; mov [rsp+8],rcx; push rbx,rdi,r12,r15
    pub const NIAGARA_WORLD_MANAGER_TICK: TargetSpec = TargetSpec {
        name: "FNiagaraWorldManager::Tick",
        rva: 0x0495_9840,
        expected_bytes: &[
            0x89, 0x54, 0x24, 0x10, 0x48, 0x89, 0x4C, 0x24, 0x08, 0x53, 0x57, 0x41, 0x54, 0x41,
            0x57,
        ],
    };

    /// `dtNavMesh::init(dtNavMesh* this, const dtNavMeshParams* params)` (`0x04329A70`).
    /// Stock `ARecastNavMesh` pre-allocates 4 × 524,288 empty `dtMeshTile` slots (340 MB!) at boot.
    /// 19 RIP-independent bytes: mov [rsp+20h],rbx; push rdi; sub rsp,20h; movups xmm0,[rdx]; mov rbx,rcx; mov rdi,rdx
    pub const DT_NAVMESH_INIT: TargetSpec = TargetSpec {
        name: "dtNavMesh::init",
        rva: 0x0432_9A70,
        expected_bytes: &[
            0x48, 0x89, 0x5C, 0x24, 0x20, 0x57, 0x48, 0x83, 0xEC, 0x20, 0x0F, 0x10, 0x02, 0x48,
            0x8B, 0xD9, 0x48, 0x8B, 0xFA,
        ],
    };

    /// `FGenericPlatformMemory::SetupMemoryPools` (`0x012C9170`) `BackupOOMMemoryPool` size (`mov ecx, 64MB`).
    /// Only ever read in `OnOutOfMemory` (`0x012B8C60`); shrinking 64 MB -> 1 MB saves 63 MB PrivateBytes.
    pub const BACKUP_OOM_POOL_SIZE: TargetSpec = TargetSpec {
        name: "BackupOOMMemoryPool_Size",
        rva: 0x012C_9174,
        expected_bytes: &[0xB9, 0x00, 0x00, 0x00, 0x04],
    };

    /// `AShooterWorldSettings` UnStasis ParallelFor scratch array initial count (`0x02646B16`: `mov r8d, 5_000_000`).
    /// Bounds-checked at `0x02637140` (`cmp edx, [rax+6E0h]`); normal batch is 35 actors/tick (131,072 = 3,700x headroom).
    pub const STASIS_SCRATCH_COUNT: TargetSpec = TargetSpec {
        name: "StasisUnstasisScratch_Count",
        rva: 0x0264_6B16,
        expected_bytes: &[0x41, 0xB8, 0x40, 0x4B, 0x4C, 0x00],
    };

    /// `AShooterWorldSettings` UnStasis ParallelFor scratch array `memset` size (`0x02646B33`: `mov r8d, 40_000_000`).
    pub const STASIS_SCRATCH_MEMSET: TargetSpec = TargetSpec {
        name: "StasisUnstasisScratch_Memset",
        rva: 0x0264_6B33,
        expected_bytes: &[0x41, 0xB8, 0x00, 0x5A, 0x62, 0x02],
    };

    /// `FNNERuntimeORTModule::StartupModule` (`0x08084DA8`): `test al,al; je 0x0808546B`.
    /// Skipping ONNX/DirectML DLL loading on headless dedicated server avoids 44.5 MB of GPU/ML DLLs.
    pub const NNE_ORT_SKIP_LOAD: TargetSpec = TargetSpec {
        name: "FNNERuntimeORTModule::SkipLoad",
        rva: 0x0808_4DA8,
        expected_bytes: &[0x84, 0xC0, 0x0F, 0x84, 0xBB, 0x06, 0x00, 0x00],
    };

    /// `FDiscordPartnerSDKModule::StartupModule` (`0x042D21D4`): `call FPlatformProcess::GetDllHandle`.
    pub const DISCORD_SDK_SKIP_LOAD: TargetSpec = TargetSpec {
        name: "FDiscordPartnerSDKModule::SkipLoad",
        rva: 0x042D_21D4,
        expected_bytes: &[0xE8, 0x77, 0x61, 0x18, 0xFD],
    };

    /// `FDiscordPartnerSDKModule::StartupModule` (`0x042D21E6`): `jle 0x042D2228` (skip error dialog on null handle).
    pub const DISCORD_SDK_SKIP_DIALOG: TargetSpec = TargetSpec {
        name: "FDiscordPartnerSDKModule::SkipDialog",
        rva: 0x042D_21E6,
        expected_bytes: &[0x7E, 0x40],
    };

    /// `FMallocBinned2::MallocExternalLarge` (`0x012E34F5`): `mov r8d, 0x04000000` (CachedOSPageAllocator 64 MB cap).
    pub const CACHED_OS_PAGE_ALLOC_LARGE: TargetSpec = TargetSpec {
        name: "FMallocBinned2::CachedOSPage_AllocLarge",
        rva: 0x012E_34F5,
        expected_bytes: &[0x41, 0xB8, 0x00, 0x00, 0x00, 0x04],
    };

    /// `FMallocBinned2::AllocateBlockFromOS` (`0x012E4069`): `mov r8d, 0x04000000` (CachedOSPageAllocator 64 MB cap).
    pub const CACHED_OS_PAGE_ALLOC_SMALL: TargetSpec = TargetSpec {
        name: "FMallocBinned2::CachedOSPage_AllocSmall",
        rva: 0x012E_4069,
        expected_bytes: &[0x41, 0xB8, 0x00, 0x00, 0x00, 0x04],
    };

    /// `FMallocBinned2::FreeExternalLarge` (`0x012E0634`): `mov dword ptr [rsp+20h], 0x04000000` (64 MB cap).
    pub const CACHED_OS_PAGE_FREE_LARGE: TargetSpec = TargetSpec {
        name: "FMallocBinned2::CachedOSPage_FreeLarge",
        rva: 0x012E_0634,
        expected_bytes: &[0xC7, 0x44, 0x24, 0x20, 0x00, 0x00, 0x00, 0x04],
    };

    /// `FMallocBinned2::FreeBlockToOS` (`0x012E08BA`): `mov dword ptr [rsp+20h], 0x04000000` (64 MB cap).
    pub const CACHED_OS_PAGE_FREE_SMALL: TargetSpec = TargetSpec {
        name: "FMallocBinned2::CachedOSPage_FreeSmall",
        rva: 0x012E_08BA,
        expected_bytes: &[0xC7, 0x44, 0x24, 0x20, 0x00, 0x00, 0x00, 0x04],
    };

    /// `LowLevelTasks::FScheduler::StartWorkers` (`0x012844AA`): `addss xmm4, xmm4` (2x standby worker doubling).
    /// NOPing removes redundant 2x multiplier so `TaskGraph.OversubscriptionRatio=1.0` spawns 11 standby queues (-6.9 MB).
    pub const TASKGRAPH_OVERSUB_DOUBLE: TargetSpec = TargetSpec {
        name: "LowLevelTasks::OversubDouble",
        rva: 0x0128_44AA,
        expected_bytes: &[0xF3, 0x0F, 0x58, 0xE4],
    };

    /// `r.StaticMesh.StripDistanceFieldDataDuringLoad` CVar static initializer (`0x010B87FB`: default `0`).
    /// GPU-only mesh distance fields are never read by Chaos collision; setting default `1` discards them on load.
    pub const STATIC_MESH_STRIP_DF_DEFAULT: TargetSpec = TargetSpec {
        name: "StaticMesh::StripDistanceFieldDefault",
        rva: 0x010B_87FB,
        expected_bytes: &[0xC7, 0x44, 0x24, 0x40, 0x00, 0x00, 0x00, 0x00],
    };

    /// `FWorldPartitionUpdateStreamingCurrentState::UpdateStreamingStateInternal` (`0x0323D4F0`).
    /// Dispatches `RuntimeHash->ForEachStreamingCellsSources` (`vtable + 0x2F8`) regardless of whether
    /// the map uses `UWorldPartitionRuntimeSpatialHash` or `UWorldPartitionRuntimeHashSet`.
    /// 19 RIP-independent bytes: push rbp,rdi,r13,r14; lea rbp,[rsp-58h]; sub rsp,158h
    pub const WP_UPDATE_STREAMING_STATE_INTERNAL: TargetSpec = TargetSpec {
        name: "WP::UpdateStreamingStateInternal",
        rva: 0x0323_D4F0,
        expected_bytes: &[
            0x40, 0x55, 0x57, 0x41, 0x55, 0x41, 0x56, 0x48, 0x8D, 0x6C, 0x24, 0xA8, 0x48, 0x81,
            0xEC, 0x58, 0x01, 0x00, 0x00,
        ],
    };

    /// `UWorldPartitionRuntimeHashSet::ForEachStreamingData` (`0x03211B30`).
    /// Iterates every `FRuntimePartitionStreamingData` (`+0x00` FName GridName, `+0x10` SpatiallyLoadedCells,
    /// `+0x20` NonSpatiallyLoadedCells) across built-in and injected streaming objects.
    pub const WP_HASHSET_FOR_EACH_STREAMING_DATA_FN: TargetSpec = TargetSpec {
        name: "UWorldPartitionRuntimeHashSet::ForEachStreamingData",
        rva: 0x0321_1B30,
        expected_bytes: &[
            0x40, 0x53, 0x55, 0x56, 0x57, 0x48, 0x83, 0xEC, 0x58, 0x48, 0x8B, 0x99, 0x90, 0x00,
            0x00, 0x00,
        ],
    };

    /// `AActor::GetWorld` (`0x02609350`).
    pub const ACTOR_GET_WORLD_FN: TargetSpec = TargetSpec {
        name: "AActor::GetWorld",
        rva: 0x0260_9350,
        expected_bytes: &[
            0x40, 0x53, 0x48, 0x83, 0xEC, 0x20, 0x8B, 0x41, 0x08, 0x48, 0x8B, 0xD9, 0xA8, 0x10,
            0x75, 0x70,
        ],
    };

    /// `GetShooterGameMode(UWorld*)` (`0x051AB220`, Cast<AShooterGameMode>(world + 0x478)).
    pub const GET_SHOOTER_GAME_MODE_FN: TargetSpec = TargetSpec {
        name: "GetShooterGameMode",
        rva: 0x051A_B220,
        expected_bytes: &[
            0x40, 0x53, 0x48, 0x83, 0xEC, 0x20, 0x48, 0x8D, 0x99, 0x78, 0x04, 0x00, 0x00, 0x48,
            0x83, 0x3B, 0x00,
        ],
    };

    /// `AShooterGameMode::Tick` (`0x055473F0`, decrements `StartupAdvertiseDelayFrames` at `+0x4338`).
    /// 18 RIP-independent bytes: mov rax,rsp; mov [rax+10h],rbx; push rbp,rsi,rdi,r12..r15
    pub const SHOOTER_GAMEMODE_TICK: TargetSpec = TargetSpec {
        name: "AShooterGameMode::Tick",
        rva: 0x0554_73F0,
        expected_bytes: &[
            0x48, 0x8B, 0xC4, 0x48, 0x89, 0x58, 0x10, 0x55, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55,
            0x41, 0x56, 0x41, 0x57,
        ],
    };

    /// `ANPCZoneManager::IsNPCSpawnEntryAllowed` (`0x05A22CB0`) outer `NPCSpawnLimits` loop head (`0x05A22D47`, 21B).
    /// Skips entries with `CurrentCount ([rdx+0x3C]) <= 0` (always `< max(1, ...)`!) and breaks immediately once `r13b == 0`.
    pub const IS_NPC_SPAWN_ALLOWED_LOOP: TargetSpec = TargetSpec {
        name: "ANPCZoneManager::IsNPCSpawnEntryAllowed_Loop",
        rva: 0x05A2_2D47,
        expected_bytes: &[
            0x49, 0x8B, 0x97, 0x00, 0x06, 0x00, 0x00, 0x49, 0x03, 0xD6, 0x48, 0x83, 0x7A, 0x08,
            0x00, 0x0F, 0x84, 0x77, 0x02, 0x00, 0x00,
        ],
    };

    /// `FAnimNode_ControlRig::Initialize_AnyThread` (`0x063C8660`) `GetControlRig()` check (`0x063C870E`, 24B).
    /// Respects `ControlRig.DisableExecutionInAnimNode` (default `1` on server) to skip unused `URigVM::Execute`.
    pub const CONTROLRIG_INIT_GET: TargetSpec = TargetSpec {
        name: "FAnimNode_ControlRig::Initialize_GetControlRig",
        rva: 0x063C_870E,
        expected_bytes: &[
            0x48, 0x8B, 0x07, 0x48, 0x8B, 0xCF, 0xFF, 0x90, 0xA0, 0x00, 0x00, 0x00, 0x48, 0x8B,
            0xF0, 0x48, 0x85, 0xC0, 0x0F, 0x84, 0x8C, 0x01, 0x00, 0x00,
        ],
    };

    /// `FAnimNode_ControlRig::CacheBones_AnyThread` (`0x063C89A0`) `GetControlRig()` check (`0x063C89BF`, 24B).
    pub const CONTROLRIG_CACHE_GET: TargetSpec = TargetSpec {
        name: "FAnimNode_ControlRig::CacheBones_GetControlRig",
        rva: 0x063C_89BF,
        expected_bytes: &[
            0x48, 0x8B, 0x07, 0x48, 0x8B, 0xCF, 0xFF, 0x90, 0xA0, 0x00, 0x00, 0x00, 0x48, 0x8B,
            0xF0, 0x48, 0x85, 0xC0, 0x0F, 0x84, 0x95, 0x01, 0x00, 0x00,
        ],
    };

    /// `PrimalSaveWorld::SaveToFile` (`0x0537ACD0`) prologue (18 RIP-independent bytes).
    pub const SAVE_TO_FILE: TargetSpec = TargetSpec {
        name: "PrimalSaveWorld::SaveToFile",
        rva: 0x0537_ACD0,
        expected_bytes: &[
            0x48, 0x8B, 0xC4, 0x48, 0x89, 0x58, 0x20, 0x55, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55,
            0x41, 0x56, 0x41, 0x57,
        ],
    };

    /// `FAtlasSaveManager::SaveOperationSql` (`0x051A99A0`) prologue (21 RIP-independent bytes).
    pub const SAVE_OPERATION_SQL: TargetSpec = TargetSpec {
        name: "FAtlasSaveManager::SaveOperationSql",
        rva: 0x051A_99A0,
        expected_bytes: &[
            0x48, 0x89, 0x5C, 0x24, 0x08, 0x48, 0x89, 0x54, 0x24, 0x10, 0x55, 0x56, 0x57, 0x41,
            0x54, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57,
        ],
    };

    /// `FAtlasSaveManager::SaveOperationSql` unconditional post-COMMIT `VACUUM;` (`0x051AA0C6`, 16B).
    /// Replaced with `jmp 0x051AA122` so saves skip full-DB rewrite while preserving SQLite integrity.
    pub const SAVE_SQL_VACUUM: TargetSpec = TargetSpec {
        name: "FAtlasSaveManager::SaveOperationSql_Vacuum",
        rva: 0x051A_A0C6,
        expected_bytes: &[
            0x48, 0x8D, 0x45, 0x77, 0x48, 0x89, 0x44, 0x24, 0x20, 0x45, 0x33, 0xC9, 0x45, 0x33,
            0xC0, 0x48,
        ],
    };

    /// `FAtlasSaveManager::SaveOperationSql` synchronous `IFileManager::Copy(.ark -> backup)` (`0x051AA134`, 86B).
    /// Offloaded to serialized background worker after `CloseDatabase` (`0x051AA12F`) finishes.
    pub const SAVE_SQL_COPY_BACKUP: TargetSpec = TargetSpec {
        name: "FAtlasSaveManager::SaveOperationSql_CopyBackup",
        rva: 0x051A_A134,
        expected_bytes: &[
            0xE8, 0xD7, 0x6F, 0x13, 0xFC, 0x48, 0x8B, 0x08, 0x4C, 0x8B, 0x51, 0x38, 0x41, 0x83,
            0xBD, 0x18, 0x01, 0x00, 0x00, 0x00, 0x74, 0x09, 0x4D, 0x8B, 0x85, 0x10, 0x01, 0x00,
            0x00, 0xEB, 0x03, 0x4D, 0x8B, 0xC4, 0x41, 0x83, 0xBF, 0x88, 0x00, 0x00, 0x00, 0x00,
            0x74, 0x07, 0x4D, 0x8B, 0xA7, 0x80, 0x00, 0x00, 0x00, 0x33, 0xC9, 0x89, 0x4C, 0x24,
            0x40, 0x89, 0x4C, 0x24, 0x38, 0x48, 0x89, 0x4C, 0x24, 0x30, 0x88, 0x4C, 0x24, 0x28,
            0x88, 0x4C, 0x24, 0x20, 0x41, 0xB1, 0x01, 0x49, 0x8B, 0xD4, 0x48, 0x8B, 0xC8, 0x41,
            0xFF, 0xD2,
        ],
    };

    /// `SaveOperationSql` `sqlite3_bind_blob(StmtDeleteGameKey, SQLITE_TRANSIENT)` (`0x051A9B6C`, 9B).
    /// Buffers live for the whole transaction; patching to `SQLITE_STATIC` (`0`) avoids per-row copy.
    pub const SAVE_SQL_BIND_DEL_TRANSIENT: TargetSpec = TargetSpec {
        name: "FAtlasSaveManager::SaveSql_BindDelTransient",
        rva: 0x051A_9B6C,
        expected_bytes: &[0x48, 0xC7, 0x44, 0x24, 0x20, 0xFF, 0xFF, 0xFF, 0xFF],
    };

    /// `SaveOperationSql` `sqlite3_bind_blob(StmtGameUpsert key, SQLITE_TRANSIENT)` (`0x051A9CBB`, 9B).
    pub const SAVE_SQL_BIND_UPS_TRANSIENT: TargetSpec = TargetSpec {
        name: "FAtlasSaveManager::SaveSql_BindUpsTransient",
        rva: 0x051A_9CBB,
        expected_bytes: &[0x48, 0xC7, 0x44, 0x24, 0x20, 0xFF, 0xFF, 0xFF, 0xFF],
    };

    /// `FAtlasSaveManager::SetupSqlitePragmas` (`0x051AA1A0`) prologue (17 RIP-independent bytes).
    pub const SETUP_SQLITE_PRAGMAS: TargetSpec = TargetSpec {
        name: "FAtlasSaveManager::SetupSqlitePragmas",
        rva: 0x051A_A1A0,
        expected_bytes: &[
            0x48, 0x89, 0x5C, 0x24, 0x08, 0x48, 0x89, 0x74, 0x24, 0x10, 0x55, 0x57, 0x41, 0x56,
            0x48, 0x8B, 0xEC,
        ],
    };

    /// `AShooterGameMode::SaveWorld` async completion wait sleep duration (`0x0553C80D`: `movss xmm6, [0.01f]`, 8B).
    /// Patching to `xorps xmm6, xmm6; nop*5` calls `FPlatformProcess::Sleep(0.0f)` -> `SwitchToThread` instead of 15.6 ms timer sleep.
    pub const SAVE_WORLD_WAIT_SLEEP: TargetSpec = TargetSpec {
        name: "AShooterGameMode::SaveWorld_WaitSleep",
        rva: 0x0553_C80D,
        expected_bytes: &[0xF3, 0x0F, 0x10, 0x35, 0xFB, 0x77, 0xB5, 0x03],
    };

    /// `FAtlasSaveManager::CreateOrOpenDatabase` (`0x051A5B70..0x051A643E`, 2254B).
    /// Hooked so `PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;` is applied *after* schema
    /// creation (so SQLite persists WAL in the DB header bytes `[18..19] = 2, 2`).
    pub const CREATE_OR_OPEN_DB: TargetSpec = TargetSpec {
        name: "FAtlasSaveManager::CreateOrOpenDatabase",
        rva: 0x051A_5B70,
        expected_bytes: &[
            0x48, 0x89, 0x5C, 0x24, 0x18, 0x55, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56,
            0x41, 0x57,
        ],
    };

    /// `PrimalSaveWorld` prepare-batches helper (`0x051A2BA0..0x051A2BD8`, 56B), called right
    /// after actor scan and before `ParallelFor #1` (`SaveObject`).
    pub const SAVE_PREPARE_BATCHES: TargetSpec = TargetSpec {
        name: "PrimalSaveWorld::PrepareBatches",
        rva: 0x051A_2BA0,
        expected_bytes: &[
            0x48, 0x8B, 0xC4, 0x55, 0x41, 0x54, 0x41, 0x55, 0x41, 0x57, 0x48, 0x83, 0xEC, 0x78,
        ],
    };

    /// `PrimalSaveWorld` batch-loop predicate (`0x051A3790..0x051A37E0`, 80B), called right
    /// after `ParallelFor #1` (`SaveObject`).
    pub const SAVE_HAS_MORE_BATCHES: TargetSpec = TargetSpec {
        name: "PrimalSaveWorld::HasMoreBatches",
        rva: 0x051A_3790,
        expected_bytes: &[
            0x40, 0x55, 0x48, 0x83, 0xEC, 0x40, 0x48, 0x8B, 0x91, 0x60, 0x01, 0x00, 0x00, 0x48,
            0x8B, 0xE9,
        ],
    };

    /// `PrimalSaveWorld` stage-3 setup (`0x053770C0..0x0537726F`, 431B), called right after
    /// `ParallelFor #2` and before `ParallelFor #3/#4` + `SaveGameModeCustomBytes`.
    pub const SAVE_STAGE3_SETUP: TargetSpec = TargetSpec {
        name: "PrimalSaveWorld::Stage3Setup",
        rva: 0x0537_70C0,
        expected_bytes: &[
            0x48, 0x89, 0x54, 0x24, 0x10, 0x53, 0x55, 0x56, 0x57, 0x41, 0x56, 0x41, 0x57, 0x48,
            0x83, 0xEC, 0x78,
        ],
    };

    /// `FAtlasSaveManager::PushSaveOperation` (`0x051A9440..0x051A94D0`, 144B), called right
    /// before `SaveToFile` cleanup and `"World Save Complete"`.
    pub const SAVE_PUSH_OP: TargetSpec = TargetSpec {
        name: "FAtlasSaveManager::PushSaveOperation",
        rva: 0x051A_9440,
        expected_bytes: &[
            0x40, 0x53, 0x55, 0x56, 0x57, 0x48, 0x83, 0xEC, 0x28, 0x41, 0x8B, 0xF8, 0x48, 0x8B,
            0xEA, 0x48, 0x8B, 0xD9,
        ],
    };

    /// `FAtlasSaveManager::CreateOrOpenDatabase` conditional `VACUUM;` branch (`0x051A603D`, 6B:
    /// `je 0x051A60CA`). Patching to unconditional `jmp 0x051A60CA; nop` skips the warm-boot open VACUUM.
    pub const SAVE_OPEN_DB_VACUUM: TargetSpec = TargetSpec {
        name: "FAtlasSaveManager::CreateOrOpenDatabase_Vacuum",
        rva: 0x051A_603D,
        expected_bytes: &[0x0F, 0x84, 0x87, 0x00, 0x00, 0x00],
    };

    /// `PrimalSaveWorld` `ParallelFor #4` (`0x05376CB0`) atomic work-stealing chunk size (`0x05376D87`:
    /// `mov ebx, 0x400`). Reducing 1024 -> 64 lets all CPU cores work in parallel instead of 6 chunks.
    pub const SAVE_PFOR4_CHUNK_1: TargetSpec = TargetSpec {
        name: "PrimalSaveWorld::PFor4_ChunkAlloc",
        rva: 0x0537_6D87,
        expected_bytes: &[0xBB, 0x00, 0x04, 0x00, 0x00],
    };

    /// `PrimalSaveWorld` `ParallelFor #4` (`0x05376CB0`) chunk end bound (`0x05376DA0`:
    /// `lea r13d, [rbx + 0x400]`). Must match `SAVE_PFOR4_CHUNK_1` (`0x40`).
    pub const SAVE_PFOR4_CHUNK_2: TargetSpec = TargetSpec {
        name: "PrimalSaveWorld::PFor4_ChunkEnd",
        rva: 0x0537_6DA0,
        expected_bytes: &[0x44, 0x8D, 0xAB, 0x00, 0x04, 0x00, 0x00],
    };

    /// `PrimalSaveWorld` `ParallelFor #4` (`0x05376CB0`) bottom-of-loop atomic work-stealing chunk
    /// increment (`0x05376F71`: `mov ebx, 0x400`). Must match `SAVE_PFOR4_CHUNK_1` & `_2` (`0x40`).
    pub const SAVE_PFOR4_CHUNK_3: TargetSpec = TargetSpec {
        name: "PrimalSaveWorld::PFor4_ChunkNext",
        rva: 0x0537_6F71,
        expected_bytes: &[0xBB, 0x00, 0x04, 0x00, 0x00],
    };

    /// `FPrimalSaveArchive` deleting destructor (`0x05377020..0x05377054`, 52B).
    /// Pure thread-safe `FMemory::Free` cleanup (`0x053766C0` + `operator delete`).
    pub const SAVE_ARCHIVE_DTOR: TargetSpec = TargetSpec {
        name: "PrimalSaveWorld::FPrimalSaveArchive_Dtor",
        rva: 0x0537_7020,
        expected_bytes: &[
            0x48, 0x89, 0x5C, 0x24, 0x08, 0x57, 0x48, 0x83, 0xEC, 0x20, 0x8B, 0xDA, 0x48, 0x8B,
            0xF9,
        ],
    };

    /// `FSaveContext` vector/scalar deleting destructor (`0x05376FC0..0x0537701D`, 93B).
    /// Pure thread-safe `FMemory::Free` cleanup; offloading when `(flags & 1) != 0` removes ~13-35 ms
    /// from GameThread `SaveToFile` after `PushSaveOperation` has already moved all save data.
    pub const SAVE_CONTEXT_DTOR: TargetSpec = TargetSpec {
        name: "PrimalSaveWorld::FSaveContext_Dtor",
        rva: 0x0537_6FC0,
        expected_bytes: &[
            0x48, 0x89, 0x5C, 0x24, 0x08, 0x57, 0x48, 0x83, 0xEC, 0x20, 0x8B, 0xFA, 0x48, 0x8B,
            0xD9,
        ],
    };

    /// `AShooterGameMode::SaveGameModeCustomBytes` (`0x0553E710..0x0553FFAA`, 6298B),
    /// vtable slot `+0x11E0` called inside `SaveToFile` (`0x0537BBC1`).
    pub const SAVE_GAMEMODE_CUSTOM_BYTES: TargetSpec = TargetSpec {
        name: "AShooterGameMode::SaveGameModeCustomBytes",
        rva: 0x0553_E710,
        expected_bytes: &[
            0x48, 0x89, 0x5C, 0x24, 0x10, 0x55, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56,
            0x41, 0x57,
        ],
    };

    /// `AShooterGameSession::RegisterServer` `1.0f` retry timer rate load+store (`0x0555B8FE..0x0555B90C`, 14B).
    /// When `StartupAdvertiseDelayFrames > 0`, ASA schedules a 1.0 s retry timer; patching `1.0f -> 0.05f`
    /// eliminates ~1.0 s of dead wait after `StartupAdvertiseDelayFrames` reaches 0 on both cold and warm boots.
    pub const REGISTER_SERVER_RETRY_RATE: TargetSpec = TargetSpec {
        name: "AShooterGameSession::RegisterServer_RetryRate",
        rva: 0x0555_B8FE,
        expected_bytes: &[
            0xF3, 0x0F, 0x10, 0x0D, 0x7A, 0x87, 0xB3, 0x03, 0xF3, 0x0F, 0x11, 0x4C, 0x24, 0x20,
        ],
    };

    /// `AShooterGameMode::AddServerGameLog` (`0x05532C40`) synchronous `ServerGameLog.Flush()` call
    /// (`0x05532D36..0x05532D47`, 17B: `mov rax,[rsi+1D00h]; lea rcx,[rsi+1D00h]; call [rax+20h]`).
    /// Runs inside `SaveToFile` after `"World Save Complete"` stops its timer, stalling GameThread ~11 ms.
    pub const ADD_SERVER_GAME_LOG_FLUSH: TargetSpec = TargetSpec {
        name: "AShooterGameMode::AddServerGameLog_Flush",
        rva: 0x0553_2D36,
        expected_bytes: &[
            0x48, 0x8B, 0x86, 0x00, 0x1D, 0x00, 0x00, 0x48, 0x8D, 0x8E, 0x00, 0x1D, 0x00, 0x00,
            0xFF, 0x50, 0x20,
        ],
    };

    /// `PrimalSaveWorld` `ParallelFor #4` (`0x05376CB0`) pre-serialize buffer check (`0x05376E1E..0x05376E2F`, 17B):
    /// `lea rbp,[rdi+10h]; lea r14,[rbp+0Ch]; cmp dword ptr [r14],200h; jge 0x05376E50`.
    /// Replaced with a check that marks unchanged wild stasised dinos + their StatusComponents as `status=3`
    /// without re-serializing or re-hashing them.
    pub const SAVE_PFOR4_PRE_SERIALIZE: TargetSpec = TargetSpec {
        name: "PrimalSaveWorld::PFor4_PreSerialize",
        rva: 0x0537_6E1E,
        expected_bytes: &[
            0x48, 0x8D, 0x6F, 0x10, 0x4C, 0x8D, 0x75, 0x0C, 0x41, 0x81, 0x3E, 0x00, 0x02, 0x00,
            0x00, 0x7D, 0x21,
        ],
    };

    /// `AHibernationManager::Serialize` (`0x05A17D80..0x05A19620`, 6304B), called from
    /// `AShooterGameMode::SaveGameModeCustomBytes` (`0x0553FB21` / `0x0553FB31`).
    pub const HIBERNATION_MGR_SERIALIZE: TargetSpec = TargetSpec {
        name: "AHibernationManager::Serialize",
        rva: 0x05A1_7D80,
        expected_bytes: &[
            0x48, 0x8B, 0xC4, 0x48, 0x89, 0x58, 0x18, 0x55, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55,
            0x41, 0x56, 0x41, 0x57,
        ],
    };

    /// `FNetworkVersion::IsNetworkCompatible(uint32 LocalVer, uint32 RemoteVer)` (`0x0140CB00`, 99B).
    /// Opt-in (`ASA_ALLOW_LOCAL_MP=1`) local LAN/direct-IP bridge allowing ARK `98.15` slim client
    /// to join `98.28` Wave 9 dedicated server without silent `ClosedConnectionsDueToIncompatibleVersion`.
    pub const IS_NETWORK_COMPATIBLE: TargetSpec = TargetSpec {
        name: "FNetworkVersion::IsNetworkCompatible",
        rva: 0x0140_CB00,
        expected_bytes: &[
            0x48, 0x89, 0x5C, 0x24, 0x08, 0x57, 0x48, 0x83, 0xEC, 0x20, 0x83, 0x3D, 0x27, 0xFA,
            0xDF, 0x0A, 0x00,
        ],
    };

    /// `GetMinorVersion` (`0x0146D2D0`, 6B: `mov eax, 0x1C; ret` -> `28`).
    /// Optional (`ASA_LOCAL_MP_MINOR=<N>`) minor-version override for local client/server minor parity.
    pub const GET_MINOR_VERSION: TargetSpec = TargetSpec {
        name: "GetMinorVersion",
        rva: 0x0146_D2D0,
        expected_bytes: &[0xB8, 0x1C, 0x00, 0x00, 0x00, 0xC3],
    };

    /// `UWorld::NotifyControlMessage(UNetConnection*, uint8 MessageType, FInBunch&)` (`0x031D2880`).
    /// 17 RIP-independent bytes: push rbp,rbx,rsi,rdi,r14,r15; lea rbp,[rsp-448h].
    pub const WORLD_NOTIFY_CONTROL_MESSAGE: TargetSpec = TargetSpec {
        name: "UWorld::NotifyControlMessage",
        rva: 0x031D_2880,
        expected_bytes: &[
            0x40, 0x55, 0x53, 0x56, 0x57, 0x41, 0x56, 0x41, 0x57, 0x48, 0x8D, 0xAC, 0x24, 0xB8,
            0xFB, 0xFF, 0xFF,
        ],
    };

    /// `AShooterGameMode::PreLogin` (`0x055324D0`, 1198B).
    /// 17 RIP-independent bytes: push rbx,rbp,rsi,rdi,r12..r15; sub rsp,78h.
    pub const SHOOTER_GAMEMODE_PRELOGIN: TargetSpec = TargetSpec {
        name: "AShooterGameMode::PreLogin",
        rva: 0x0553_24D0,
        expected_bytes: &[
            0x40, 0x53, 0x55, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57, 0x48,
            0x83, 0xEC, 0x78,
        ],
    };

    /// `AShooterGameMode::PostLogin` / `HandleNewPlayer` (`0x05544090`, 1295B, logs `"joined this ARK!"`).
    /// 16 RIP-independent bytes: mov [rsp+18h],rbx; push rbp,rsi,rdi,r12..r15.
    pub const SHOOTER_GAMEMODE_POSTLOGIN: TargetSpec = TargetSpec {
        name: "AShooterGameMode::PostLogin",
        rva: 0x0554_4090,
        expected_bytes: &[
            0x48, 0x89, 0x5C, 0x24, 0x18, 0x55, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56,
            0x41, 0x57,
        ],
    };

    /// `UEOSIpNetConnection::InitRemoteConnection` (`0x049E8980` + `0x12F` = `0x049E8AAF`, 10B):
    /// `jne +8; mov rcx,rdi; call UNetConnection::Close(14)`.
    /// Opt-in (`ASA_ALLOW_LOCAL_MP=1`) patches `75 08` -> `EB 08` so direct IPv4 clients aren't closed.
    pub const EOS_IP_CONN_SKIP_CLOSE: TargetSpec = TargetSpec {
        name: "UEOSIpNetConnection::InitRemoteConnection_SkipClose",
        rva: 0x049E_8AAF,
        expected_bytes: &[0x75, 0x08, 0x48, 0x8B, 0xCF, 0xE8, 0xC7, 0x35, 0xDB, 0xFD],
    };

    /// `FEOSNetConnectionAuth` (`0x049EEE00` + `0xADA` = `0x049EF8DA`, 11B):
    /// `jne +0x0B ("Missing user ID during connection."); mov rcx,[rdi]; mov rax,[rcx]; call [rax+10h]`.
    /// Opt-in (`ASA_ALLOW_LOCAL_MP=1`) patches `75 0B` -> `90 90` so direct IPv4 clients pass auth cleanly.
    pub const EOS_AUTH_SKIP_MISSING_UID: TargetSpec = TargetSpec {
        name: "FEOSNetConnectionAuth::SkipMissingUserId",
        rva: 0x049E_F8DA,
        expected_bytes: &[
            0x75, 0x0B, 0x48, 0x8B, 0x0F, 0x48, 0x8B, 0x01, 0xFF, 0x50, 0x10,
        ],
    };

    /// `UGameEngine::GetMaxTickRate` (`0x02A4A860`) prologue (19 RIP-independent bytes):
    /// `sub rsp,58h; mov r9d,[rcx+12A0h]; movaps [rsp+40h],xmm6; xorps xmm6,xmm6`.
    /// Wave 10 hooks its two vtable slots (not this code); the bytes pin the function identity.
    pub const GAME_ENGINE_GET_MAX_TICK_RATE: TargetSpec = TargetSpec {
        name: "UGameEngine::GetMaxTickRate",
        rva: 0x02A4_A860,
        expected_bytes: &[
            0x48, 0x83, 0xEC, 0x58, 0x44, 0x8B, 0x89, 0xA0, 0x12, 0x00, 0x00, 0x0F, 0x29, 0x74,
            0x24, 0x40, 0x0F, 0x57, 0xF6,
        ],
    };

    /// `UEngine::UpdateTimeAndHandleMaxTickRate` call site (`0x0329E022`, 19B):
    /// `mov rax,[rdi]; mov r8b,1; movaps xmm1,xmm10; mov rcx,rdi; call [rax+338h]` —
    /// `GetMaxTickRate(DeltaTime, bAllowFrameRateSmoothing=true)` right before `WaitTime = max(1/Rate - DeltaTime, 0)`.
    /// Wave 10 only idles inside calls with `bAllowFrameRateSmoothing == true` (this site).
    pub const UPDATE_TIME_GET_MAX_TICK_RATE_CALL: TargetSpec = TargetSpec {
        name: "UEngine::UpdateTimeAndHandleMaxTickRate_GetMaxTickRateCall",
        rva: 0x0329_E022,
        expected_bytes: &[
            0x48, 0x8B, 0x07, 0x41, 0xB0, 0x01, 0x41, 0x0F, 0x28, 0xCA, 0x48, 0x8B, 0xCF, 0xFF,
            0x90, 0x38, 0x03, 0x00, 0x00,
        ],
    };

    /// `UEngine::UpdateTimeAndHandleMaxTickRate` wait + clock re-read (`0x0329E18A`, 19B):
    /// `movaps xmm0,xmm8; call FPlatformProcess::SleepNoStats(WaitTime); lea rcx,[rbp+50h]; call [QueryPerformanceCounter]`.
    /// Proves the engine re-reads the clock after any `WaitTime > 0` wait, so `DeltaSeconds` includes
    /// time spent in the Wave 10 idle wait (world clock rate stays exactly `1.0`).
    pub const UPDATE_TIME_WAIT_AND_REREAD: TargetSpec = TargetSpec {
        name: "UEngine::UpdateTimeAndHandleMaxTickRate_WaitReread",
        rva: 0x0329_E18A,
        expected_bytes: &[
            0x41, 0x0F, 0x28, 0xC0, 0xE8, 0x0D, 0xA9, 0x1C, 0xFE, 0x48, 0x8D, 0x4D, 0x50, 0xFF,
            0x15, 0xEB, 0x88, 0xDA, 0x05,
        ],
    };

    /// `ANPCZoneManager::SpawnEntry` (`0x05A27537`, 9B): `cmp byte ptr [rdi+5ECh], 0; jne +0x34`.
    /// Wave 11 patches `75 34 -> 90 90` so `bDirectlyLinkDinoCount` cave/water managers can spawn
    /// directly into `AHibernationManager` (with exact `DirectLinkDinoCount` accounting via hooks).
    pub const SPAWN_ENTRY_DIRECT_LINK_GATE: TargetSpec = TargetSpec {
        name: "ANPCZoneManager::SpawnEntry_DirectLinkGate",
        rva: 0x05A2_7537,
        expected_bytes: &[0x80, 0xBF, 0xEC, 0x05, 0x00, 0x00, 0x00, 0x75, 0x34],
    };

    /// Soft class resolver from the live SpawnEntry route at `0x05A258B0`.
    pub const SPAWN_GET_CLASS_FN: TargetSpec = TargetSpec {
        name: "SpawnEntry::GetLoadedDinoClass",
        rva: 0x051D_70C0,
        expected_bytes: &[
            0x40, 0x53, 0x48, 0x83, 0xEC, 0x20, 0xE8, 0x45, 0x4D, 0x42, 0xFC, 0x48, 0x8B, 0xD8,
        ],
    };

    /// Retain the resolved class using the stock live-spawn asset manager at `0x05A25945`.
    pub const SPAWN_RETAIN_CLASS_FN: TargetSpec = TargetSpec {
        name: "SpawnAssetManager::RetainClass",
        rva: 0x0525_9130,
        expected_bytes: &[
            0x48, 0x89, 0x54, 0x24, 0x10, 0x48, 0x83, 0xEC, 0x48, 0x4C, 0x8D, 0x91, 0x70, 0x01,
            0x00, 0x00,
        ],
    };

    /// ARK asset manager synchronous resolve used by the live SpawnEntry route at `0x05A2595F`.
    pub const SPAWN_LOAD_CLASS_FN: TargetSpec = TargetSpec {
        name: "SpawnAssetManager::LoadSynchronous",
        rva: 0x0525_9260,
        expected_bytes: &[
            0x40, 0x53, 0x55, 0x56, 0x57, 0x48, 0x83, 0xEC, 0x78, 0x0F, 0x29, 0x74, 0x24, 0x60,
        ],
    };

    /// `AHibernationManager::AddSpawnedDinoToHibernation(this, spawnData, zoneMgr, zoneInfo)` (`0x05A15A50`).
    /// 17 RIP-independent bytes: mov [rsp+20h],r9; push rbp,rbx,rsi,rdi,r12,r13,r14,r15.
    pub const HIBER_ADD_SPAWNED_DINO: TargetSpec = TargetSpec {
        name: "AHibernationManager::AddSpawnedDinoToHibernation",
        rva: 0x05A1_5A50,
        expected_bytes: &[
            0x4C, 0x89, 0x4C, 0x24, 0x20, 0x55, 0x53, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41,
            0x56, 0x41, 0x57,
        ],
    };

    /// `AHibernationManager::AwakenSpawnData(this, entity)` (`0x05A11FA0`).
    /// 21 RIP-independent bytes: push rbp,rbx,rsi,rdi,r12..r15; lea rbp,[rsp-0B8h].
    pub const HIBER_AWAKEN_SPAWN_DATA: TargetSpec = TargetSpec {
        name: "AHibernationManager::AwakenSpawnData",
        rva: 0x05A1_1FA0,
        expected_bytes: &[
            0x40, 0x55, 0x53, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57, 0x48,
            0x8D, 0xAC, 0x24, 0x48, 0xFF, 0xFF, 0xFF,
        ],
    };

    /// `APrimalDinoCharacter::Stasis(this)` (`0x05AB63A0`).
    /// 24 RIP-independent bytes: mov rax,rsp; push rbp,rbx,rsi,rdi,r12,r14,r15; lea rbp,[rax-5Fh]; sub rsp,0B0h.
    pub const PRIMAL_DINO_STASIS: TargetSpec = TargetSpec {
        name: "APrimalDinoCharacter::Stasis",
        rva: 0x05AB_63A0,
        expected_bytes: &[
            0x48, 0x8B, 0xC4, 0x55, 0x53, 0x56, 0x57, 0x41, 0x54, 0x41, 0x56, 0x41, 0x57, 0x48,
            0x8D, 0x68, 0xA1, 0x48, 0x81, 0xEC, 0xB0, 0x00, 0x00, 0x00,
        ],
    };

    /// `AShooterGameMode::ResyncZoneVolumesWithHibernationManager(this, world)` (`0x05539620`).
    /// 21 RIP-independent bytes: mov [rsp+8],rbx; mov [rsp+10h],rsi; push rdi; sub rsp,30h; mov rsi,rdx; mov rbx,rcx.
    pub const RESYNC_ZONE_VOLUMES_HIBER: TargetSpec = TargetSpec {
        name: "AShooterGameMode::ResyncZoneVolumesWithHibernationManager",
        rva: 0x0553_9620,
        expected_bytes: &[
            0x48, 0x89, 0x5C, 0x24, 0x08, 0x48, 0x89, 0x74, 0x24, 0x10, 0x57, 0x48, 0x83, 0xEC,
            0x30, 0x48, 0x8B, 0xF2, 0x48, 0x8B, 0xD9,
        ],
    };

    /// `FDinoDB::FindEntry` (`0x0534D590`) verification spec.
    pub const DINO_DB_FIND_ENTRY_FN: TargetSpec = TargetSpec {
        name: "FDinoDB::FindEntry",
        rva: 0x0534_D590,
        expected_bytes: &[
            0x48, 0x89, 0x5C, 0x24, 0x18, 0x56, 0x57, 0x41, 0x56, 0x48, 0x81, 0xEC, 0x10, 0x01,
            0x00, 0x00,
        ],
    };

    /// `FSoftObjectPath::SetPath` (`0x01620940`) verification spec.
    pub const SOFT_OBJECT_PATH_SET_PATH_FN: TargetSpec = TargetSpec {
        name: "FSoftObjectPath::SetPath",
        rva: 0x0162_0940,
        expected_bytes: &[
            0x40, 0x55, 0x53, 0x57, 0x41, 0x54, 0x41, 0x56, 0x41, 0x57, 0x48, 0x8B, 0xEC, 0x48,
            0x83, 0xEC, 0x58,
        ],
    };

    /// `FMemory::Free` (`0x012F6730`) verification spec.
    pub const FMEMORY_FREE_FN: TargetSpec = TargetSpec {
        name: "FMemory::Free",
        rva: 0x012F_6730,
        expected_bytes: &[
            0x48, 0x85, 0xC9, 0x74, 0x2E, 0x53, 0x48, 0x83, 0xEC, 0x20, 0x48, 0x8B, 0xD9,
        ],
    };

    /// `FUObjectItem::ThisThreadAtomicallyClearedFlags` (`0x01562C70`) verification spec.
    pub const UOBJECT_ITEM_CLEAR_FLAGS_FN: TargetSpec = TargetSpec {
        name: "FUObjectItem::ThisThreadAtomicallyClearedFlags",
        rva: 0x0156_2C70,
        expected_bytes: &[
            0x48, 0x89, 0x5C, 0x24, 0x10, 0x48, 0x89, 0x74, 0x24, 0x18, 0x57, 0x48, 0x83, 0xEC,
            0x20, 0x4C, 0x8B, 0x01,
        ],
    };

    /// `UEngine::CollectGarbageAndTrim` (`0x0329DAD0`) verification spec.
    pub const ENGINE_COLLECT_GARBAGE_AND_TRIM_FN: TargetSpec = TargetSpec {
        name: "UEngine::CollectGarbageAndTrim",
        rva: 0x0329_DAD0,
        expected_bytes: &[
            0x48, 0x83, 0xEC, 0x68, 0x48, 0x8B, 0x05, 0x25, 0xDC, 0xEE, 0x08, 0x48, 0x33, 0xC4,
            0x48, 0x89, 0x44, 0x24, 0x50,
        ],
    };
}

/// All active binary targets verified by `asatool verify`.
pub const VERIFIED_TARGETS: &[TargetSpec] = &[
    hooks::OVERLAPPING_ACTORS_TRACE_BP,
    hooks::PRIMAL_DINO_DESTROY,
    hooks::CHAOS_PREFILTER,
    hooks::CHECK_INCREASE_NPC,
    hooks::SPAWN_NPC,
    hooks::GAMEMODE_BP_CUSTOM_DATA,
    hooks::DINO_BP_CUSTOM_DATA,
    hooks::PREFILTER_IGNORE_ACTORS_LOOP,
    hooks::ADD_IGNORED_ACTOR_BODY,
    hooks::SPAWN_NPC_IGN_LOOP_1,
    hooks::SPAWN_NPC_IGN_LOOP_2,
    hooks::SPAWN_NPC_IGN_LOOP_3,
    hooks::SPAWN_NPC_IGN_LOOP_4,
    hooks::SPAWN_NPC_IGN_LOOP_5,
    hooks::SPAWN_NPC_IGN_LOOP_6,
    hooks::SPAWN_NPC_IGN_LOOP_7,
    hooks::SPAWN_NPC_IGN_LOOP_8,
    hooks::BASE_ALLOCATOR_DEFAULT,
    hooks::GENE_TRAITS_CAN_ADD,
    hooks::INIT_GAME_HIBERNATION_GATE,
    hooks::WP_SERVER_STREAMING_GATE,
    hooks::WP_SERVER_STREAMING_OUT_GATE,
    hooks::ACTOR_GET_CUSTOM_LIST_OWNER_FN,
    hooks::GET_NUM_CUSTOM_ACTORS_FN,
    hooks::INIT_GAME_PRELOAD_TIMER,
    hooks::STRUCTURE_HIBERNATION_GATE,
    hooks::UPDATE_PLAYER_HEATMAP,
    hooks::NIAGARA_WORLD_MANAGER_TICK,
    hooks::DT_NAVMESH_INIT,
    hooks::BACKUP_OOM_POOL_SIZE,
    hooks::STASIS_SCRATCH_COUNT,
    hooks::STASIS_SCRATCH_MEMSET,
    hooks::NNE_ORT_SKIP_LOAD,
    hooks::DISCORD_SDK_SKIP_LOAD,
    hooks::DISCORD_SDK_SKIP_DIALOG,
    hooks::CACHED_OS_PAGE_ALLOC_LARGE,
    hooks::CACHED_OS_PAGE_ALLOC_SMALL,
    hooks::CACHED_OS_PAGE_FREE_LARGE,
    hooks::CACHED_OS_PAGE_FREE_SMALL,
    hooks::TASKGRAPH_OVERSUB_DOUBLE,
    hooks::STATIC_MESH_STRIP_DF_DEFAULT,
    hooks::WP_UPDATE_STREAMING_STATE_INTERNAL,
    hooks::WP_HASHSET_FOR_EACH_STREAMING_DATA_FN,
    hooks::ACTOR_GET_WORLD_FN,
    hooks::GET_SHOOTER_GAME_MODE_FN,
    hooks::SHOOTER_GAMEMODE_TICK,
    hooks::IS_NPC_SPAWN_ALLOWED_LOOP,
    hooks::CONTROLRIG_INIT_GET,
    hooks::CONTROLRIG_CACHE_GET,
    hooks::SAVE_TO_FILE,
    hooks::SAVE_OPERATION_SQL,
    hooks::SAVE_SQL_VACUUM,
    hooks::SAVE_SQL_COPY_BACKUP,
    hooks::SAVE_SQL_BIND_DEL_TRANSIENT,
    hooks::SAVE_SQL_BIND_UPS_TRANSIENT,
    hooks::SETUP_SQLITE_PRAGMAS,
    hooks::SAVE_WORLD_WAIT_SLEEP,
    hooks::CREATE_OR_OPEN_DB,
    hooks::SAVE_PREPARE_BATCHES,
    hooks::SAVE_HAS_MORE_BATCHES,
    hooks::SAVE_STAGE3_SETUP,
    hooks::SAVE_PUSH_OP,
    hooks::SAVE_OPEN_DB_VACUUM,
    hooks::SAVE_PFOR4_CHUNK_1,
    hooks::SAVE_PFOR4_CHUNK_2,
    hooks::SAVE_PFOR4_CHUNK_3,
    hooks::SAVE_CONTEXT_DTOR,
    hooks::SAVE_ARCHIVE_DTOR,
    hooks::SAVE_GAMEMODE_CUSTOM_BYTES,
    hooks::REGISTER_SERVER_RETRY_RATE,
    hooks::ADD_SERVER_GAME_LOG_FLUSH,
    hooks::SAVE_PFOR4_PRE_SERIALIZE,
    hooks::HIBERNATION_MGR_SERIALIZE,
    hooks::IS_NETWORK_COMPATIBLE,
    hooks::GET_MINOR_VERSION,
    hooks::WORLD_NOTIFY_CONTROL_MESSAGE,
    hooks::SHOOTER_GAMEMODE_PRELOGIN,
    hooks::SHOOTER_GAMEMODE_POSTLOGIN,
    hooks::EOS_IP_CONN_SKIP_CLOSE,
    hooks::EOS_AUTH_SKIP_MISSING_UID,
    hooks::GAME_ENGINE_GET_MAX_TICK_RATE,
    hooks::UPDATE_TIME_GET_MAX_TICK_RATE_CALL,
    hooks::UPDATE_TIME_WAIT_AND_REREAD,
    hooks::SPAWN_ENTRY_DIRECT_LINK_GATE,
    hooks::SPAWN_GET_CLASS_FN,
    hooks::SPAWN_RETAIN_CLASS_FN,
    hooks::SPAWN_LOAD_CLASS_FN,
    hooks::HIBER_ADD_SPAWNED_DINO,
    hooks::HIBER_AWAKEN_SPAWN_DATA,
    hooks::PRIMAL_DINO_STASIS,
    hooks::RESYNC_ZONE_VOLUMES_HIBER,
    hooks::DINO_DB_FIND_ENTRY_FN,
    hooks::SOFT_OBJECT_PATH_SET_PATH_FN,
    hooks::FMEMORY_FREE_FN,
    hooks::UOBJECT_ITEM_CLEAR_FLAGS_FN,
    hooks::ENGINE_COLLECT_GARBAGE_AND_TRIM_FN,
];

/// Runtime `.pdata` function range returned by `HostApi::resolve_rva_fn`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FnRange {
    pub begin_rva: u32,
    pub end_rva: u32,
}

/// Function table passed from `VERSION.dll` (`asa-loader`) into `asa_payload_init`.
#[repr(C)]
pub struct HostApi {
    pub abi_version: u32,
    pub exe_size: u32,
    pub exe_timestamp: u32,
    pub _pad: u32,
    pub exe_base: usize,
    pub main_tid: u32,
    pub _pad2: u32,
    pub log: extern "C" fn(ptr: *const u8, len: usize),
    pub diag_event: extern "C" fn(
        kind_ptr: *const u8,
        kind_len: usize,
        msg_ptr: *const u8,
        msg_len: usize,
        extra_ptr: *const u8,
        extra_len: usize,
    ),
    pub hook_detour: unsafe extern "C" fn(
        addr: usize,
        expected_ptr: *const u8,
        expected_len: usize,
        replacement: usize,
        orig_slot: *const AtomicUsize,
    ) -> i32,
    pub hook_detour_rip: unsafe extern "C" fn(
        addr: usize,
        expected_ptr: *const u8,
        expected_len: usize,
        rip_disp_off: usize,
        rip_insn_end: usize,
        replacement: usize,
        orig_slot: *const AtomicUsize,
    ) -> i32,
    pub hook_replace: unsafe extern "C" fn(
        addr: usize,
        expected_ptr: *const u8,
        expected_len: usize,
        replacement: usize,
    ) -> i32,
    pub hook_vtable: unsafe extern "C" fn(
        vt_addr: usize,
        max_slots: usize,
        orig_fn: usize,
        replacement: usize,
        orig_slot: *const AtomicUsize,
    ) -> i32,
    pub hook_vtable_slot: unsafe extern "C" fn(
        vt_addr: usize,
        slot: usize,
        replacement: usize,
        orig_slot: *const AtomicUsize,
    ) -> i32,
    pub patch_bytes_once: unsafe extern "C" fn(
        addr: usize,
        expected_ptr: *const u8,
        expected_len: usize,
        repl_ptr: *const u8,
        repl_len: usize,
    ) -> i32,
    pub detach_all: extern "C" fn() -> usize,
    pub resolve_rva_fn: extern "C" fn(rva: u32) -> FnRange,
}

pub type PayloadInitFn = unsafe extern "C" fn(host: *const HostApi) -> i32;
pub type PayloadShutdownFn = unsafe extern "C" fn() -> i32;

/// Classify process executable path; returns true if this is an ASA binary we should attach to.
pub fn is_asa_exe_path(path: &str) -> bool {
    let fname = path
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(path)
        .to_ascii_lowercase();
    fname == "arkascendedserver.exe" || fname == "arkascended.exe"
}

pub fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_asa_exes_only() {
        assert!(is_asa_exe_path(
            r"C:\Users\Jk101\asa-server\server\ShooterGame\Binaries\Win64\ArkAscendedServer.exe"
        ));
        assert!(is_asa_exe_path("arkascended.exe"));
        assert!(!is_asa_exe_path("CrashReportClient.exe"));
        assert!(!is_asa_exe_path("ShooterGameServer.exe"));
        assert!(!is_asa_exe_path("ArkAscended_BE.exe"));
    }

    #[test]
    fn json_escapes_special_chars() {
        assert_eq!(json_escape("a\"b\\c\nd"), "a\\\"b\\\\c\\nd");
    }
}
