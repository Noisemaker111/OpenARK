//! Verified stock ARK: Survival Evolved v361.7 (UE 4.5, Linux `ShooterGameServer`)
//! `FRepLayout` handle tables, `FClassNetCache` RPC indices & checksums, and UE 4.5 `NetGUID`
//! outer-chain registries.
//!
//! Extracted directly from live in-memory `FRepLayout::InitFromObjectClass` (`0x27d1440`),
//! `FRepLayout::InitFromFunction` (`0x27d1950`), and `FClassNetCacheMgr::GetClassNetCache`
//! (`0x1cd7630`) on the off-box test server for all 10 core replicated classes plus
//! `UCharacterMovementComponent`:
//! 1. `AWorldSettings` (`/Script/Engine.WorldSettings`, 21 handles, `MaxIndex = 34`)
//! 2. `AShooterGameState` (`/Script/ShooterGame.ShooterGameState`, 194 handles, `MaxIndex = 210`)
//! 3. `ADayCycleManager` (`/Script/ShooterGame.DayCycleManager`, 17 handles, `MaxIndex = 30`)
//! 4. `AShooterPlayerController` (`/Script/ShooterGame.ShooterPlayerController`, 20 handles, `MaxIndex = 362`)
//! 5. `AShooterPlayerState` (`/Script/ShooterGame.ShooterPlayerState`, 99 handles, `MaxIndex = 106`)
//! 6. `AShooterCharacter` (`/Script/ShooterGame.ShooterCharacter`, 146 handles, `MaxIndex = 208`)
//! 7. `APrimalDinoCharacter` (`/Script/ShooterGame.PrimalDinoCharacter`, 165 handles, `MaxIndex = 243`)
//! 8. `APrimalStructure` (`/Script/ShooterGame.PrimalStructure`, 45 handles, `MaxIndex = 73`)
//! 9. `UPrimalCharacterStatusComponent` (`/Script/ShooterGame.PrimalCharacterStatusComponent`, 94 handles, `MaxIndex = 19`)
//! 10. `UPrimalInventoryComponent` (`/Script/ShooterGame.PrimalInventoryComponent`, 3 handles, `MaxIndex = 16`)
//! 11. `UCharacterMovementComponent` (`/Script/Engine.CharacterMovementComponent`, 2 handles, `MaxIndex = 16`)

use crate::bitstream::{Guid, VectorQuantize};
use crate::netguid::{NetGuidCache, NetworkGuid};
use crate::replayout::{
    ClassNetCache, LifetimeCondition, PropType, RepLayout, RpcFunctionDef,
    compute_class_net_cache_checksum,
};
use std::fmt::Write as _;

/// One verified stock v361.7 `FRepLayout` top-level command entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StockRepCmd {
    /// 1-based wire `RelativeHandle` written by `FRepLayout::SendProperties`.
    pub handle: u16,
    /// `FRepLayoutCmd::Type` (0 = DynamicArray, 1 = Return, 3 = Bool, 4 = Float, 5 = Int, 6 = Byte, etc.).
    pub kind: u8,
    /// `UProperty::ElementSize`.
    pub elem_size: u16,
    /// Property name (with `.Field` suffix for flattened structs and `[i]` for static arrays).
    pub name: &'static str,
    /// UE 4.5 `UProperty` class name (`BoolProperty`, `ByteProperty`, `StructProperty`, etc.).
    pub prop_class: &'static str,
    /// Enum detail (`"5:ENetRole"`), struct name (`"RepMovement"`), or `"-"`.
    pub detail: &'static str,
    /// Static array element index (`FRepParentCmd::ArrayIndex`).
    pub array_index: u32,
    /// UE 4.5 `ELifetimeCondition` integer (`FRepParentCmd::Condition`).
    pub condition: i32,
    /// `FRepParentCmd::Flags`.
    pub flags: u32,
    /// For `ArrayProperty`: inner element property class (or `"-"`).
    pub array_inner_class: &'static str,
    /// For `ArrayProperty`: inner element detail (or `"-"`).
    pub array_inner_detail: &'static str,
    /// For `ArrayProperty`: inner element byte size.
    pub array_inner_size: u16,
}

/// One flattened field inside a struct RPC parameter (such as `FViewTargetTransitionParams`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StockRpcSubField {
    pub name: &'static str,
    pub prop_class: &'static str,
    pub detail: &'static str,
    pub elem_size: u16,
}

/// One parameter of a verified stock RPC `UFunction`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StockRpcParam {
    pub name: &'static str,
    pub prop_class: &'static str,
    pub detail: &'static str,
    pub elem_size: u16,
    pub struct_fields: &'static [StockRpcSubField],
}

/// One verified stock v361.7 `FClassNetCache` RPC entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StockRpcSpec {
    /// Exact stock `FFieldNetCache::FieldNetIndex` (`WriteIntWrapped(index, max_index + 1)`).
    pub field_net_index: u32,
    pub name: &'static str,
    /// Declaring class path (e.g. `"/Script/Engine.PlayerController"`).
    pub owner_class: &'static str,
    /// Stock `UFunction::FunctionFlags`.
    pub flags: u32,
    pub params: &'static [StockRpcParam],
}

/// Complete verified stock v361.7 `FRepLayout` + `FClassNetCache` specification for one class.
#[derive(Clone, Copy, Debug)]
pub struct StockClassSpec {
    pub short_name: &'static str,
    pub class_path: &'static str,
    pub super_class: Option<&'static str>,
    pub fields_base: u32,
    pub field_count: u32,
    pub max_field_index: u32,
    pub cmds: &'static [StockRepCmd],
    pub rpcs: &'static [StockRpcSpec],
}

impl StockClassSpec {
    /// Deterministic UE 4.5 `FClassNetCache::GetChecksum()` over this class's field table.
    pub fn checksum(&self) -> u32 {
        let mut entries: Vec<(u32, &str, u32)> = self
            .rpcs
            .iter()
            .map(|r| (r.field_net_index, r.name, r.flags))
            .collect();
        entries.sort_unstable_by_key(|&(idx, _, _)| idx);
        compute_class_net_cache_checksum(
            self.short_name,
            self.fields_base,
            self.max_field_index,
            &entries,
        )
    }

    /// Builds a live [`RepLayout`] containing every verified stock handle for this class.
    /// When `self.cmds` only lists derived handles (`first.handle > 1`) and `self.super_class`
    /// resolves in [`ALL_CORE_STOCK_CLASSES`], ancestor commands are prepended automatically.
    pub fn build_rep_layout(&self) -> RepLayout {
        let mut b = RepLayout::builder(self.short_name);
        fn append_cmds(spec: &StockClassSpec, b: &mut crate::replayout::RepLayoutBuilder) {
            if spec.cmds.first().is_some_and(|c| c.handle > 1)
                && let Some(super_path) = spec.super_class
                && let Some(parent) = find_stock_class(super_path)
            {
                append_cmds(parent, b);
            }
            for cmd in spec.cmds {
                let ty = prop_type_from_stock(
                    cmd.prop_class,
                    cmd.detail,
                    cmd.array_inner_class,
                    cmd.array_inner_detail,
                );
                b.add_with_handle(
                    cmd.handle,
                    cmd.name,
                    cmd.array_index,
                    ty,
                    LifetimeCondition::from_ue4(cmd.condition),
                    None,
                );
            }
        }
        append_cmds(self, &mut b);
        b.build()
    }

    /// Builds a live [`ClassNetCache`] with exact stock `FieldNetIndex` values and `MaxIndex`.
    pub fn build_class_net_cache(&self) -> ClassNetCache {
        let entries = self
            .rpcs
            .iter()
            .map(|r| {
                let params = r
                    .params
                    .iter()
                    .map(|p| (p.name.to_string(), rpc_param_prop_type(p)))
                    .collect();
                (
                    r.field_net_index,
                    RpcFunctionDef {
                        name: r.name.to_string(),
                        flags: r.flags,
                        params,
                    },
                )
            })
            .collect();
        let mut cache = ClassNetCache::with_stock_indices(
            self.short_name,
            self.fields_base,
            self.max_field_index,
            entries,
        );
        if self.short_name == "ShooterPlayerController"
            && let Some(def) = cache.get_by_index(stock_rpc_indices::SERVER_CHEAT).cloned()
        {
            cache.add_alias_or_rpc("ServerExec", stock_rpc_indices::SERVER_CHEAT, def);
        }
        cache
    }
}

/// The fields of the structs a replicated list holds, flattened as `FRepLayout` does: the server's own `FRepLayoutCmd`s, as a
/// testmap dumps them (`ark_contracts::net_layout`). A struct that is not here is refused, never guessed.
fn flat_struct(name: &str) -> Vec<PropType> {
    use PropType::*;
    match name {
        "ItemMaxItemQuantityOverride" => vec![Object, Int32, Bool],
        "EngramEntryOverride" => vec![Str, Int32, Bool, Int32, Int32, Bool],
        "InventoryComponentDefaultItemsAppend" => vec![DynamicArray(Box::new(Object)), DynamicArray(Box::new(Object)), DynamicArray(Box::new(Object)), Bool],
        "DinoDownloadData" => vec![UInt32, Object],
        "DataSet" => vec![Name, DynamicArray(Box::new(Name)), DynamicArray(Box::new(Str)), DynamicArray(Box::new(Int32)), DynamicArray(Box::new(Float)), DynamicArray(Box::new(Object)), DynamicArray(Box::new(Object))],
        "WorldBuffPersistantData" => vec![Name, Int32, Double],
        "TribeAlliance" => vec![Str, UInt32, DynamicArray(Box::new(Str)), DynamicArray(Box::new(UInt32)), DynamicArray(Box::new(UInt32))],
        "TribeWar" => vec![Int32, Int32, Int32, Float, Float, Bool, Int32, Str],
        "TribeRankGroup" => vec![Str, Byte, Byte, Byte, Byte, Byte, Byte, Byte, Byte, Byte, Byte, Byte, Byte, Bool, Bool, Bool, Bool, Bool, Bool, Bool, Bool, Bool, Byte, Byte, Bool],
        _ => Vec::new(),
    }
}

fn prop_type_from_stock(
    prop_class: &str,
    detail: &str,
    array_inner_class: &str,
    array_inner_detail: &str,
) -> PropType {
    match prop_class {
        "BoolProperty" => PropType::Bool,
        "ByteProperty" => {
            if let Some((num_str, _)) = detail.split_once(':')
                && let Ok(n) = num_str.parse::<u32>()
            {
                PropType::Enum { max_value: n }
            } else if let Ok(n) = detail.parse::<u32>() {
                PropType::Enum { max_value: n }
            } else {
                PropType::Byte
            }
        }
        "Int8Property" => PropType::Int8,
        "Int16Property" => PropType::Int16,
        "IntProperty" => PropType::Int32,
        "Int64Property" => PropType::Int64,
        "UInt16Property" => PropType::UInt16,
        "UInt32Property" => PropType::UInt32,
        "UInt64Property" => PropType::UInt64,
        "FloatProperty" => PropType::Float,
        "DoubleProperty" => PropType::Double,
        "NameProperty" => PropType::Name,
        "StrProperty" | "TextProperty" => PropType::Str,
        "ObjectProperty"
        | "ClassProperty"
        | "WeakObjectProperty"
        | "LazyObjectProperty"
        | "AssetObjectProperty"
        | "AssetClassProperty"
        | "InterfaceProperty" => PropType::Object,
        "StructProperty" => match detail {
            "Vector" => PropType::Vector,
            "Vector2D" => PropType::Vector2D,
            "Vector_NetQuantize" => PropType::QuantizeVector(VectorQuantize::Whole),
            "Vector_NetQuantize10" => PropType::QuantizeVector(VectorQuantize::Tenth),
            "Vector_NetQuantize100" => PropType::QuantizeVector(VectorQuantize::Hundredth),
            "Vector_NetQuantizeLow" => PropType::QuantizeVector(VectorQuantize::Low),
            "Vector_NetQuantizeNormal" => PropType::NormalVector,
            // Verified against `ShooterGame.pdb` (`FRotator::SerializeCompressedShort` @ `0x02234b40`
            // is the only compressed rotator serializer; Stock `ClientSetRotation` writes 16-bit axes).
            "Rotator" | "Rotator_NetQuantize" => PropType::Rotator { short_precision: true },
            "Rotator_NetQuantizeSmartPitch" => PropType::RotatorSmartPitch,
            "RepMovement" => PropType::RepMovement,
            "UniqueNetIdRepl" => PropType::UniqueNetId,
            "NetworkGUID" => PropType::NetworkGuid,
            "ItemNetInfo" => PropType::ItemNetInfo,
            // Stage 142: PDB-verified stock schemas; unknown names stay
            // empty-field and are rejected loudly by the replayout guard.
            _ => crate::gen_layouts::resolve_struct_type(detail)
                .unwrap_or(PropType::Struct { name: detail.to_string(), fields: Vec::new() }),
        },
        "ArrayProperty" => {
            let of = detail.strip_prefix("StructProperty(").and_then(|d| d.strip_suffix(')'));
            let inner = match of {
                Some(name) if array_inner_detail.starts_with("FlattenedStruct") => PropType::Struct {
                    name: format!("{}{name}", crate::replayout::FLAT),
                    fields: flat_struct(name).into_iter().enumerate().map(|(i, t)| (i.to_string(), t)).collect(),
                },
                _ => prop_type_from_stock(array_inner_class, array_inner_detail, "-", "-"),
            };
            PropType::DynamicArray(Box::new(inner))
        }
        _ => PropType::Byte,
    }
}

fn rpc_param_prop_type(p: &StockRpcParam) -> PropType {
    if !p.struct_fields.is_empty() {
        let fields = p
            .struct_fields
            .iter()
            .map(|f| (f.name.to_string(), prop_type_from_stock(f.prop_class, f.detail, "-", "-")))
            .collect();
        return PropType::Struct { name: p.detail.to_string(), fields };
    }
    if p.prop_class == "ArrayProperty" {
        // `detail` carries the inner-element spec (`"IntProperty"` or
        // `"StructProperty(Vector)"`), matching `StockRepCmd` details and the
        // generated tables; passing `"-"` here used to decode every element
        // as a byte.
        let inner = match p.detail.split_once('(') {
            Some((cls, rest)) => prop_type_from_stock(cls, rest.trim_end_matches(')'), "-", "-"),
            None => prop_type_from_stock(p.detail, "-", "-", "-"),
        };
        return PropType::DynamicArray(Box::new(inner));
    }
    prop_type_from_stock(p.prop_class, p.detail, "-", "-")
}

/// Exact stock v361.7 `FRepLayout` handle constants for core gameplay fields.
pub mod stock_handles {
    // Shared `AActor` base handles (identical across every `AActor` subclass).
    pub const ACTOR_B_HIDDEN: u16 = 1;
    pub const ACTOR_B_TEAR_OFF: u16 = 2;
    pub const ACTOR_B_REPLICATE_MOVEMENT: u16 = 3;
    pub const ACTOR_REMOTE_ROLE: u16 = 4;
    pub const ACTOR_OWNER: u16 = 5;
    pub const ACTOR_REPLICATED_MOVEMENT: u16 = 6;
    pub const ACTOR_ROLE: u16 = 13;
    pub const ACTOR_B_CAN_BE_DAMAGED: u16 = 14;
    pub const ACTOR_TARGETING_TEAM: u16 = 15;
    pub const ACTOR_INSTIGATOR: u16 = 16;

    // `AWorldSettings`
    pub const WORLD_SETTINGS_GRAVITY_Z: u16 = 17;
    pub const WORLD_SETTINGS_TIME_DILATION: u16 = 18;
    pub const WORLD_SETTINGS_MATINEE_TIME_DILATION: u16 = 19;
    pub const WORLD_SETTINGS_PAUSER: u16 = 20;
    pub const WORLD_SETTINGS_HIGH_PRIORITY_LOADING: u16 = 21;

    // `ADayCycleManager`
    pub const DAY_CYCLE_B_IS_RAINING: u16 = 17;

    // `AShooterGameState`
    pub const GAME_STATE_GAME_MODE_CLASS: u16 = 17;
    pub const GAME_STATE_ELAPSED_TIME: u16 = 21;
    pub const GAME_STATE_NUM_PLAYER_ACTORS: u16 = 26;
    pub const GAME_STATE_NUM_PLAYER_CONNECTED: u16 = 27;
    pub const GAME_STATE_SERVER_FRAMERATE: u16 = 36;
    pub const GAME_STATE_DAY_NUMBER: u16 = 37;
    pub const GAME_STATE_DAY_TIME: u16 = 38;
    pub const GAME_STATE_NETWORK_TIME: u16 = 39;
    pub const GAME_STATE_TIME_UTC: u16 = 40;
    pub const GAME_STATE_B_IS_DEDI_SERVER: u16 = 43;
    pub const GAME_STATE_B_SERVER_PVE: u16 = 49;
    pub const GAME_STATE_SERVER_SESSION_NAME: u16 = 140;

    // `AShooterPlayerController`
    pub const PC_PLAYER_STATE: u16 = 17;
    pub const PC_PAWN: u16 = 18;
    pub const PC_TARGET_VIEW_ROTATION: u16 = 19;
    pub const PC_CURRENT_PLAYER_CHARACTER_LOCATION: u16 = 20;

    // `AShooterPlayerState`
    pub const PS_SCORE: u16 = 17;
    pub const PS_PING: u16 = 18;
    pub const PS_PLAYER_NAME: u16 = 19;
    pub const PS_PLAYER_ID: u16 = 20;
    pub const PS_START_TIME: u16 = 26;
    pub const PS_UNIQUE_ID: u16 = 27;

    // `AShooterWeapon` (AActor base handles 1..16, then its own 7 replicated fields).
    pub const WEAPON_ASSOCIATED_MISSION: u16 = 17;
    pub const WEAPON_ASSOCIATED_ITEM_NET_INFO: u16 = 18;
    pub const WEAPON_MY_PAWN: u16 = 19;
    pub const WEAPON_CURRENT_AMMO: u16 = 20;
    pub const WEAPON_CURRENT_AMMO_IN_CLIP: u16 = 21;
    pub const WEAPON_B_IS_ACCESSORY_ACTIVE: u16 = 22;
    pub const WEAPON_B_NET_LOOPED_SIMULATING_WEAPON_FIRE: u16 = 23;

    // `AShooterCharacter` / `APrimalDinoCharacter`
    pub const SHOOTER_CHAR_CURRENT_WEAPON: u16 = 90;
    pub const CHAR_PLAYER_STATE: u16 = 17;
    pub const CHAR_REMOTE_VIEW_PITCH: u16 = 18;
    pub const CHAR_CONTROLLER: u16 = 19;
    pub const CHAR_REPLICATED_MOVEMENT_MODE: u16 = 30;
    pub const CHAR_TRIBE_NAME: u16 = 43;
    pub const CHAR_REPLICATED_CURRENT_HEALTH: u16 = 57;
    pub const CHAR_REPLICATED_MAX_HEALTH: u16 = 58;
    pub const CHAR_REPLICATED_CURRENT_TORPOR: u16 = 59;
    pub const CHAR_REPLICATED_MAX_TORPOR: u16 = 60;
    pub const DINO_TAMER_STRING: u16 = 74;
    pub const SHOOTER_CHAR_PLAYER_NAME: u16 = 85;
    pub const DINO_OWNING_PLAYER_NAME: u16 = 114;

    // `APrimalStructure`
    pub const STRUCT_REPLICATED_HEALTH: u16 = 18;
    pub const STRUCT_MAX_HEALTH: u16 = 19;
    pub const STRUCT_OWNING_PLAYER_NAME: u16 = 26;
    pub const STRUCT_OWNER_NAME: u16 = 30;
    pub const STRUCT_STRUCTURE_ID: u16 = 38;

    // `UPrimalCharacterStatusComponent`
    pub const COMP_B_IS_ACTIVE: u16 = 1;
    pub const COMP_B_REPLICATES: u16 = 2;
    pub const STATUS_MAX_HEALTH: u16 = 3;
    pub const STATUS_BASE_CHARACTER_LEVEL: u16 = 16;
    pub const STATUS_EXTRA_CHARACTER_LEVEL: u16 = 17;
    pub const STATUS_REPLICATED_XP: u16 = 18;
    pub const STATUS_CURRENT_HEALTH: u16 = 34;

    // `UPrimalInventoryComponent`
    pub const INV_MAX_INVENTORY_WEIGHT: u16 = 3;
}

/// Exact stock v361.7 `FClassNetCache` RPC `FieldNetIndex` constants.
pub mod stock_rpc_indices {
    // `APlayerController` / `AShooterPlayerController` (`MaxIndex = 362`)
    pub const CLIENT_ENABLE_NETWORK_VOICE: u32 = 38;
    pub const CLIENT_GOTO_STATE: u32 = 42;
    pub const CLIENT_RESTART: u32 = 66;
    pub const CLIENT_RETRY_CLIENT_RESTART: u32 = 67;
    pub const CLIENT_SET_CAMERA_MODE: u32 = 71;
    pub const CLIENT_SET_HUD: u32 = 74;
    pub const CLIENT_SET_VIEW_TARGET: u32 = 75;
    /// `APlayerController::ClientTravelInternal` (`Idx=82`, flags `0x01820cc0`).
    pub const CLIENT_TRAVEL_INTERNAL: u32 = 82;
    pub const SERVER_ACKNOWLEDGE_POSSESSION: u32 = 89;
    pub const SERVER_CHECK_CLIENT_POSSESSION: u32 = 92;
    pub const SERVER_NOTIFY_LOADED_WORLD: u32 = 94;
    pub const SERVER_PAUSE: u32 = 95;
    pub const SERVER_PROCESS_NET_EXEC_COMMAND: u32 = 96;
    pub const SERVER_RECEIVED_PLAYER_CONTROLLER_ACK: u32 = 98;
    pub const SERVER_RESTART_PLAYER: u32 = 99;
    pub const SERVER_SET_SPECTATOR_LOCATION: u32 = 100;
    pub const SERVER_SHORT_TIMEOUT: u32 = 101;
    pub const SERVER_UPDATE_CAMERA: u32 = 104;
    pub const SERVER_UPDATE_LEVEL_VISIBILITY: u32 = 105;
    pub const SERVER_VERIFY_VIEW_TARGET: u32 = 106;
    pub const SERVER_CHEAT: u32 = 116;
    /// ARK's single-string exec/cheat RPC (`ABasePlayerController::ServerCheat`, `idx = 116`).
    pub const SERVER_EXEC: u32 = SERVER_CHEAT;
    pub const CLIENT_ADD_ACTOR_ITEM: u32 = 122;
    pub const CLIENT_CHAT_MESSAGE: u32 = 128;
    pub const CLIENT_FINISHED_RECEIVING_ACTOR_ITEMS: u32 = 141;
    pub const CLIENT_NOTIFY_UNLOCKED_ENGRAM: u32 = 169;
    pub const CLIENT_REMOVE_ACTOR_ITEM: u32 = 190;
    /// `AShooterPlayerController::ClientRunLocalConsoleCommand` (`Idx=195`, flags `0x01020cc0`).
    pub const CLIENT_RUN_LOCAL_CONSOLE_COMMAND: u32 = 195;
    pub const CLIENT_SET_HUD_AND_INIT_UI_SCENES: u32 = 208;
    pub const CLIENT_START_RECEIVING_ACTOR_ITEMS: u32 = 217;
    pub const CLIENT_UPDATE_ITEM_QUANTITY: u32 = 228;
    pub const SERVER_CRAFT_ITEM: u32 = 259;
    pub const SERVER_EQUIP_PAWN_ITEM: u32 = 269;
    /// `AShooterPlayerController::ServerGlobalCommand` (`Idx=273`, flags `0x00220cc0`).
    pub const SERVER_GLOBAL_COMMAND: u32 = 273;
    pub const SERVER_MULTI_USE: u32 = 283;
    pub const SERVER_READ_MESSAGE_OF_THE_DAY: u32 = 289;
    pub const SERVER_REQUEST_ACTOR_ITEMS: u32 = 299;
    pub const SERVER_REQUEST_INVENTORY_USE_ITEM: u32 = 308;
    pub const SERVER_REQUEST_LEVEL_UP: u32 = 312;
    pub const SERVER_REQUEST_PLACE_STRUCTURE: u32 = 314;
    pub const SERVER_REQUEST_RESPAWN_AT_POINT: u32 = 321;
    pub const SERVER_SEND_CHAT_MESSAGE: u32 = 333;
    pub const SERVER_SET_SUPRESS_ADMIN_ICON: u32 = 338;
    pub const SERVER_START_WEAPON_ALT_FIRE: u32 = 342;
    pub const SERVER_START_WEAPON_FIRE: u32 = 343;
    pub const SERVER_STOP_WEAPON_ALT_FIRE: u32 = 346;
    pub const SERVER_STOP_WEAPON_FIRE: u32 = 347;
    pub const SERVER_TRANSFER_ALL_FROM_REMOTE_INVENTORY: u32 = 350;
    pub const SERVER_TRANSFER_ALL_TO_REMOTE_INVENTORY: u32 = 351;
    pub const SERVER_TRANSFER_FROM_REMOTE_INVENTORY: u32 = 352;
    pub const SERVER_TRANSFER_TO_REMOTE_INVENTORY: u32 = 354;
    pub const SERVER_VERIFY_STRUCTURE_PLACEMENT_ITEM_DATA: u32 = 360;

    // `AShooterPlayerState` (`MaxIndex = 106`)
    pub const PS_SERVER_REQUEST_APPLY_ENGRAM_POINTS: u32 = 81;
    pub const PS_SERVER_REQUEST_CREATE_NEW_TRIBE: u32 = 83;
    pub const PS_SERVER_REQUEST_DINO_ORDER_GROUPS: u32 = 85;
    pub const PS_SERVER_REQUEST_LEAVE_TRIBE: u32 = 87;

    // `APrimalCharacter` / `AShooterCharacter` (`MaxIndex = 208`)
    pub const CHAR_SERVER_SET_RUNNING: u32 = 121;
    pub const CHAR_CLIENT_PLAY_HARVEST_ANIM: u32 = 146;
    pub const CHAR_SERVER_CLEAR_SWITCHING_WEAPON: u32 = 178;

    // `APrimalDinoCharacter` (`MaxIndex = 243`)
    pub const DINO_SERVER_CLEAR_RIDER: u32 = 214;

    // `UPrimalInventoryComponent` (`MaxIndex = 16`)
    pub const INV_NET_ADD_ITEM_TO_SLOT: u32 = 6;
    pub const INV_SERVER_ADD_ITEM_TO_SLOT: u32 = 7;
    pub const INV_SERVER_REMOVE_ITEM_FROM_SLOT: u32 = 11;

    // `UCharacterMovementComponent` / `UShooterCharacterMovement` (`MaxIndex = 16`)
    pub const CLIENT_ACK_GOOD_MOVE: u32 = 2;
    pub const CLIENT_ADJUST_POSITION: u32 = 3;
    pub const CLIENT_VERY_SHORT_ADJUST_POSITION: u32 = 6;
    pub const SERVER_MOVE: u32 = 8;
    pub const SERVER_MOVE_DUAL: u32 = 9;
    pub const SERVER_MOVE_DUAL_ONLY_ROTATION: u32 = 10;
    pub const SERVER_MOVE_DUAL_WITH_ROTATION: u32 = 11;
    pub const SERVER_MOVE_OLD: u32 = 12;
    pub const SERVER_MOVE_OLD_WITH_ROTATION: u32 = 13;
    pub const SERVER_MOVE_ONLY_ROTATION: u32 = 14;
    pub const SERVER_MOVE_WITH_ROTATION: u32 = 15;
}


const TRIBE_GOVERNMENT_FIELDS: &[StockRpcSubField] = &[
    StockRpcSubField { name: "TribeGovern_PINCode", prop_class: "IntProperty", detail: "-", elem_size: 4 },
    StockRpcSubField { name: "TribeGovern_DinoOwnership", prop_class: "IntProperty", detail: "-", elem_size: 4 },
    StockRpcSubField { name: "TribeGovern_StructureOwnership", prop_class: "IntProperty", detail: "-", elem_size: 4 },
    StockRpcSubField { name: "TribeGovern_DinoTaming", prop_class: "IntProperty", detail: "-", elem_size: 4 },
    StockRpcSubField { name: "TribeGovern_DinoUnclaimAdminOnly", prop_class: "IntProperty", detail: "-", elem_size: 4 },
];

const RPC_PARAMS_SERVERREQUESTCREATENEWTRIBE: &[StockRpcParam] = &[
    StockRpcParam { name: "TribeName", prop_class: "StrProperty", detail: "-", elem_size: 16, struct_fields: &[] },
    StockRpcParam { name: "TribeGovernment", prop_class: "StructProperty", detail: "TribeGovernment", elem_size: 20, struct_fields: TRIBE_GOVERNMENT_FIELDS },
];

const RPC_PARAMS_SERVERREQUESTLEAVETRIBE: &[StockRpcParam] = &[];

const RPC_PARAMS_SERVERTRANSFERFROMREMOTEINVENTORY: &[StockRpcParam] = &[
    StockRpcParam { name: "inventoryComp", prop_class: "ObjectProperty", detail: "-", elem_size: 8, struct_fields: &[] },
    StockRpcParam { name: "itemID", prop_class: "StructProperty", detail: "ItemNetID", elem_size: 8, struct_fields: ITEM_NET_ID_FIELDS },
    StockRpcParam { name: "requestedQuantity", prop_class: "IntProperty", detail: "-", elem_size: 4, struct_fields: &[] },
    StockRpcParam { name: "ToSlotIndex", prop_class: "IntProperty", detail: "-", elem_size: 4, struct_fields: &[] },
    StockRpcParam { name: "bEquipItem", prop_class: "BoolProperty", detail: "-", elem_size: 1, struct_fields: &[] },
];

const RPC_PARAMS_SERVERTRANSFERTOREMOTEINVENTORY: &[StockRpcParam] = &[
    StockRpcParam { name: "inventoryComp", prop_class: "ObjectProperty", detail: "-", elem_size: 8, struct_fields: &[] },
    StockRpcParam { name: "itemID", prop_class: "StructProperty", detail: "ItemNetID", elem_size: 8, struct_fields: ITEM_NET_ID_FIELDS },
    StockRpcParam { name: "bAlsoTryToEqup", prop_class: "BoolProperty", detail: "-", elem_size: 1, struct_fields: &[] },
    StockRpcParam { name: "requestedQuantity", prop_class: "IntProperty", detail: "-", elem_size: 4, struct_fields: &[] },
];

const RPC_PARAMS_SERVERTRANSFERALLREMOTEINVENTORY: &[StockRpcParam] = &[
    StockRpcParam { name: "inventoryComp", prop_class: "ObjectProperty", detail: "-", elem_size: 8, struct_fields: &[] },
    StockRpcParam { name: "CustomNameFilter", prop_class: "StrProperty", detail: "-", elem_size: 16, struct_fields: &[] },
    StockRpcParam { name: "CustomFolderFilter", prop_class: "StrProperty", detail: "-", elem_size: 16, struct_fields: &[] },
    StockRpcParam { name: "CustomItemFilter", prop_class: "StrProperty", detail: "-", elem_size: 16, struct_fields: &[] },
    StockRpcParam { name: "bIsFromQuickMove", prop_class: "BoolProperty", detail: "-", elem_size: 1, struct_fields: &[] },
];

const RPC_PARAMS_SERVERCLEARRIDER: &[StockRpcParam] = &[
    StockRpcParam { name: "OverrideUnboardDirection", prop_class: "IntProperty", detail: "-", elem_size: 4, struct_fields: &[] },
];

const VIEW_TARGET_TRANSITION_PARAMS_FIELDS: &[StockRpcSubField] = &[
    StockRpcSubField { name: "BlendTime", prop_class: "FloatProperty", detail: "-", elem_size: 4 },
    StockRpcSubField { name: "BlendFunction", prop_class: "ByteProperty", detail: "6:EViewTargetBlendFunction", elem_size: 1 },
    StockRpcSubField { name: "BlendExp", prop_class: "FloatProperty", detail: "-", elem_size: 4 },
    StockRpcSubField { name: "bLockOutgoing", prop_class: "BoolProperty", detail: "-", elem_size: 1 },
];

const NET_EXEC_PARAMS_FIELDS: &[StockRpcSubField] = &[
    StockRpcSubField { name: "IntParam1", prop_class: "IntProperty", detail: "-", elem_size: 4 },
    StockRpcSubField { name: "IntParam2", prop_class: "IntProperty", detail: "-", elem_size: 4 },
    StockRpcSubField { name: "IntParam3", prop_class: "IntProperty", detail: "-", elem_size: 4 },
    StockRpcSubField { name: "FloatParam1", prop_class: "FloatProperty", detail: "-", elem_size: 4 },
    StockRpcSubField { name: "FloatParam2", prop_class: "FloatProperty", detail: "-", elem_size: 4 },
    StockRpcSubField { name: "FloatParam3", prop_class: "FloatProperty", detail: "-", elem_size: 4 },
    StockRpcSubField { name: "ObjParam1", prop_class: "ObjectProperty", detail: "-", elem_size: 8 },
    StockRpcSubField { name: "ObjParam2", prop_class: "ObjectProperty", detail: "-", elem_size: 8 },
    StockRpcSubField { name: "ObjParam3", prop_class: "ObjectProperty", detail: "-", elem_size: 8 },
    StockRpcSubField { name: "StringParam1", prop_class: "StrProperty", detail: "-", elem_size: 16 },
];

const CHAT_MESSAGE_FIELDS: &[StockRpcSubField] = &[
    StockRpcSubField { name: "SenderName", prop_class: "StrProperty", detail: "-", elem_size: 16 },
    StockRpcSubField { name: "SenderSteamName", prop_class: "StrProperty", detail: "-", elem_size: 16 },
    StockRpcSubField { name: "SenderTribeName", prop_class: "StrProperty", detail: "-", elem_size: 16 },
    StockRpcSubField { name: "SenderId", prop_class: "UInt32Property", detail: "-", elem_size: 4 },
    StockRpcSubField { name: "Message", prop_class: "StrProperty", detail: "-", elem_size: 16 },
    StockRpcSubField { name: "Receiver", prop_class: "StrProperty", detail: "-", elem_size: 16 },
    StockRpcSubField { name: "SenderTeamIndex", prop_class: "IntProperty", detail: "-", elem_size: 4 },
    StockRpcSubField { name: "ReceivedTime", prop_class: "DoubleProperty", detail: "-", elem_size: 8 },
    StockRpcSubField { name: "SendMode", prop_class: "ByteProperty", detail: "6:EChatSendMode", elem_size: 1 },
    StockRpcSubField { name: "RadioFrequency", prop_class: "UInt32Property", detail: "-", elem_size: 4 },
    StockRpcSubField { name: "ChatType", prop_class: "ByteProperty", detail: "7:EChatType", elem_size: 1 },
    StockRpcSubField { name: "SenderIcon", prop_class: "ObjectProperty", detail: "-", elem_size: 8 },
    StockRpcSubField { name: "UserId", prop_class: "StrProperty", detail: "-", elem_size: 16 },
];

const ITEM_NET_ID_FIELDS: &[StockRpcSubField] = &[
    StockRpcSubField { name: "ItemID1", prop_class: "UInt32Property", detail: "-", elem_size: 4 },
    StockRpcSubField { name: "ItemID2", prop_class: "UInt32Property", detail: "-", elem_size: 4 },
];

const GUID_FIELDS: &[StockRpcSubField] = &[
    StockRpcSubField { name: "A", prop_class: "IntProperty", detail: "-", elem_size: 4 },
    StockRpcSubField { name: "B", prop_class: "IntProperty", detail: "-", elem_size: 4 },
    StockRpcSubField { name: "C", prop_class: "IntProperty", detail: "-", elem_size: 4 },
    StockRpcSubField { name: "D", prop_class: "IntProperty", detail: "-", elem_size: 4 },
];
const RPC_PARAMS_CLIENTRUNLOCALCONSOLECOMMAND: &[StockRpcParam] = &[
    StockRpcParam { name: "Command", prop_class: "StrProperty", detail: "-", elem_size: 16, struct_fields: &[] },
    StockRpcParam { name: "bWriteToLog", prop_class: "BoolProperty", detail: "-", elem_size: 1, struct_fields: &[] },
];
const RPC_PARAMS_CLIENTTRAVELINTERNAL: &[StockRpcParam] = &[
    StockRpcParam { name: "URL", prop_class: "StrProperty", detail: "-", elem_size: 16, struct_fields: &[] },
    StockRpcParam { name: "TravelType", prop_class: "ByteProperty", detail: "4:ETravelType", elem_size: 1, struct_fields: &[] },
    StockRpcParam { name: "bSeamless", prop_class: "BoolProperty", detail: "-", elem_size: 1, struct_fields: &[] },
    StockRpcParam { name: "MapPackageGuid", prop_class: "StructProperty", detail: "Guid", elem_size: 16, struct_fields: GUID_FIELDS },
];
const RPC_PARAMS_CLIENTSETCAMERAMODE: &[StockRpcParam] = &[
    StockRpcParam { name: "NewCamMode", prop_class: "NameProperty", detail: "-", elem_size: 8, struct_fields: &[] },
];
const RPC_PARAMS_CLIENTSETHUD: &[StockRpcParam] = &[
    StockRpcParam { name: "NewHUDClass", prop_class: "ClassProperty", detail: "-", elem_size: 8, struct_fields: &[] },
];
const RPC_PARAMS_CLIENTCHATMESSAGE: &[StockRpcParam] = &[
    StockRpcParam { name: "Chat", prop_class: "StructProperty", detail: "ChatMessage", elem_size: 0, struct_fields: CHAT_MESSAGE_FIELDS },
];
const RPC_PARAMS_CLIENTFINISHEDRECEIVINGACTORITEMS: &[StockRpcParam] = &[
    StockRpcParam { name: "forInventory", prop_class: "ObjectProperty", detail: "-", elem_size: 8, struct_fields: &[] },
    StockRpcParam { name: "bEquippedItems", prop_class: "BoolProperty", detail: "-", elem_size: 1, struct_fields: &[] },
];
const RPC_PARAMS_CLIENTSETHUDANDINITUISCENES: &[StockRpcParam] = &[
    StockRpcParam { name: "NewHUDClass", prop_class: "ClassProperty", detail: "-", elem_size: 8, struct_fields: &[] },
];
const RPC_PARAMS_SERVERCRAFTITEM: &[StockRpcParam] = &[
    StockRpcParam { name: "InventoryComp", prop_class: "ObjectProperty", detail: "-", elem_size: 8, struct_fields: &[] },
    StockRpcParam { name: "ItemId", prop_class: "StructProperty", detail: "ItemNetID", elem_size: 0, struct_fields: ITEM_NET_ID_FIELDS },
];
const RPC_PARAMS_SERVEREQUIPPAWNITEM: &[StockRpcParam] = &[
    StockRpcParam { name: "ItemId", prop_class: "StructProperty", detail: "ItemNetID", elem_size: 0, struct_fields: ITEM_NET_ID_FIELDS },
];
const RPC_PARAMS_SERVERMULTIUSE: &[StockRpcParam] = &[
    StockRpcParam { name: "ForObject", prop_class: "ObjectProperty", detail: "-", elem_size: 8, struct_fields: &[] },
    StockRpcParam { name: "UseIndex", prop_class: "IntProperty", detail: "-", elem_size: 4, struct_fields: &[] },
];
const RPC_PARAMS_SERVERREADMESSAGEOFTHEDAY: &[StockRpcParam] = &[];
const RPC_PARAMS_SERVERREQUESTACTORITEMS: &[StockRpcParam] = &[
    StockRpcParam { name: "forInventory", prop_class: "ObjectProperty", detail: "-", elem_size: 8, struct_fields: &[] },
    StockRpcParam { name: "bInventoryItems", prop_class: "BoolProperty", detail: "-", elem_size: 1, struct_fields: &[] },
    StockRpcParam { name: "bIsFirstSpawn", prop_class: "BoolProperty", detail: "-", elem_size: 1, struct_fields: &[] },
];
const RPC_PARAMS_SERVERREQUESTLEVELUP: &[StockRpcParam] = &[
    StockRpcParam { name: "forStatusComp", prop_class: "ObjectProperty", detail: "-", elem_size: 8, struct_fields: &[] },
    StockRpcParam { name: "ValueType", prop_class: "ByteProperty", detail: "14:EPrimalCharacterStatusValue", elem_size: 1, struct_fields: &[] },
];
const RPC_PARAMS_SERVERREQUESTDINOORDERGROUPS: &[StockRpcParam] = &[];
const RPC_PARAMS_SERVERSETSUPRESSADMINICON: &[StockRpcParam] = &[
    StockRpcParam { name: "bSuppress", prop_class: "BoolProperty", detail: "-", elem_size: 1, struct_fields: &[] },
];
const RPC_PARAMS_SERVERSETRUNNING: &[StockRpcParam] = &[
    StockRpcParam { name: "bNewRunning", prop_class: "BoolProperty", detail: "-", elem_size: 1, struct_fields: &[] },
];
const RPC_PARAMS_CLIENTSTARTRECEIVINGACTORITEMS: &[StockRpcParam] = &[
    StockRpcParam { name: "forInventory", prop_class: "ObjectProperty", detail: "-", elem_size: 8, struct_fields: &[] },
    StockRpcParam { name: "bEquippedItems", prop_class: "BoolProperty", detail: "-", elem_size: 1, struct_fields: &[] },
];
const RPC_PARAMS_CLIENTADDACTORITEM: &[StockRpcParam] = &[
    StockRpcParam { name: "forInventory", prop_class: "ObjectProperty", detail: "-", elem_size: 8, struct_fields: &[] },
    StockRpcParam { name: "ItemInfo", prop_class: "StructProperty", detail: "ItemNetInfo", elem_size: 432, struct_fields: &[] },
    StockRpcParam { name: "bEquipItem", prop_class: "BoolProperty", detail: "-", elem_size: 1, struct_fields: &[] },
    StockRpcParam { name: "ShowHUDNotification", prop_class: "BoolProperty", detail: "-", elem_size: 1, struct_fields: &[] },
];
const RPC_PARAMS_CLIENTREMOVEACTORITEM: &[StockRpcParam] = &[
    StockRpcParam { name: "forInventory", prop_class: "ObjectProperty", detail: "-", elem_size: 8, struct_fields: &[] },
    StockRpcParam { name: "ItemId", prop_class: "StructProperty", detail: "ItemNetID", elem_size: 0, struct_fields: ITEM_NET_ID_FIELDS },
    StockRpcParam { name: "showHUDMessage", prop_class: "BoolProperty", detail: "-", elem_size: 1, struct_fields: &[] },
];
const RPC_PARAMS_CLIENTUPDATEITEMQUANTITY: &[StockRpcParam] = &[
    StockRpcParam { name: "forInventory", prop_class: "ObjectProperty", detail: "-", elem_size: 8, struct_fields: &[] },
    StockRpcParam { name: "ItemId", prop_class: "StructProperty", detail: "ItemNetID", elem_size: 0, struct_fields: ITEM_NET_ID_FIELDS },
    StockRpcParam { name: "ItemQuantity", prop_class: "IntProperty", detail: "-", elem_size: 4, struct_fields: &[] },
];
const RPC_PARAMS_CLIENTNOTIFYUNLOCKEDENGRAM: &[StockRpcParam] = &[
    StockRpcParam { name: "ItemClass", prop_class: "ClassProperty", detail: "-", elem_size: 8, struct_fields: &[] },
    StockRpcParam { name: "bTekGram", prop_class: "BoolProperty", detail: "-", elem_size: 1, struct_fields: &[] },
];
const RPC_PARAMS_SERVERREQUESTAPPLYENGRAMPOINTS: &[StockRpcParam] = &[
    StockRpcParam { name: "forItemEntry", prop_class: "ClassProperty", detail: "-", elem_size: 8, struct_fields: &[] },
];
const RPC_PARAMS_SERVERREQUESTINVENTORYUSEITEM: &[StockRpcParam] = &[
    StockRpcParam { name: "InventoryComp", prop_class: "ObjectProperty", detail: "-", elem_size: 8, struct_fields: &[] },
    StockRpcParam { name: "ItemId", prop_class: "StructProperty", detail: "ItemNetID", elem_size: 0, struct_fields: ITEM_NET_ID_FIELDS },
];
const RPC_PARAMS_SERVERREQUESTPLACESTRUCTURE: &[StockRpcParam] = &[
    StockRpcParam { name: "StructureIndex", prop_class: "IntProperty", detail: "-", elem_size: 4, struct_fields: &[] },
    StockRpcParam { name: "BuildLocation", prop_class: "StructProperty", detail: "Vector", elem_size: 12, struct_fields: &[] },
    StockRpcParam { name: "BuildRotation", prop_class: "StructProperty", detail: "Rotator", elem_size: 12, struct_fields: &[] },
    StockRpcParam { name: "PlayerViewRotation", prop_class: "StructProperty", detail: "Rotator", elem_size: 12, struct_fields: &[] },
    StockRpcParam { name: "AttachToPawn", prop_class: "ObjectProperty", detail: "-", elem_size: 8, struct_fields: &[] },
    StockRpcParam { name: "DinoCharacter", prop_class: "ObjectProperty", detail: "-", elem_size: 8, struct_fields: &[] },
    StockRpcParam { name: "ParentStructure", prop_class: "ObjectProperty", detail: "-", elem_size: 8, struct_fields: &[] },
    StockRpcParam { name: "BoneName", prop_class: "NameProperty", detail: "-", elem_size: 8, struct_fields: &[] },
    StockRpcParam { name: "PlaceUsingItemID", prop_class: "StructProperty", detail: "ItemNetID", elem_size: 0, struct_fields: ITEM_NET_ID_FIELDS },
    StockRpcParam { name: "bSnapped", prop_class: "BoolProperty", detail: "-", elem_size: 1, struct_fields: &[] },
    StockRpcParam { name: "bIsCheat", prop_class: "BoolProperty", detail: "-", elem_size: 1, struct_fields: &[] },
    StockRpcParam { name: "bIsFlipped", prop_class: "BoolProperty", detail: "-", elem_size: 1, struct_fields: &[] },
    StockRpcParam { name: "SnapPointCycle", prop_class: "IntProperty", detail: "-", elem_size: 4, struct_fields: &[] },
];
const RPC_PARAMS_SERVERWEAPONFIRE: &[StockRpcParam] = &[
    StockRpcParam { name: "weapon", prop_class: "ObjectProperty", detail: "-", elem_size: 8, struct_fields: &[] },
];
const RPC_PARAMS_SERVERVERIFYSTRUCTUREPLACEMENTITEMDATA: &[StockRpcParam] = &[
    StockRpcParam { name: "PlaceUsingItemID", prop_class: "StructProperty", detail: "ItemNetID", elem_size: 0, struct_fields: ITEM_NET_ID_FIELDS },
];
const RPC_PARAMS_NETADDITEMTOSLOT: &[StockRpcParam] = &[
    StockRpcParam { name: "ItemId", prop_class: "StructProperty", detail: "ItemNetID", elem_size: 0, struct_fields: ITEM_NET_ID_FIELDS },
    StockRpcParam { name: "SlotIndex", prop_class: "IntProperty", detail: "-", elem_size: 4, struct_fields: &[] },
    StockRpcParam { name: "bForce", prop_class: "BoolProperty", detail: "-", elem_size: 1, struct_fields: &[] },
];
const RPC_PARAMS_SERVERADDITEMTOSLOT: &[StockRpcParam] = &[
    StockRpcParam { name: "ItemId", prop_class: "StructProperty", detail: "ItemNetID", elem_size: 0, struct_fields: ITEM_NET_ID_FIELDS },
    StockRpcParam { name: "SlotIndex", prop_class: "IntProperty", detail: "-", elem_size: 4, struct_fields: &[] },
];
const RPC_PARAMS_SERVERREMOVEITEMFROMSLOT: &[StockRpcParam] = &[
    StockRpcParam { name: "ItemId", prop_class: "StructProperty", detail: "ItemNetID", elem_size: 0, struct_fields: ITEM_NET_ID_FIELDS },
];
const RPC_PARAMS_CLIENTPLAYHARVESTANIM: &[StockRpcParam] = &[];
const RPC_PARAMS_SERVERCLEARSWITCHINGWEAPON: &[StockRpcParam] = &[
    StockRpcParam { name: "bOnlyIfDefaultWeapon", prop_class: "BoolProperty", detail: "-", elem_size: 1, struct_fields: &[] },
    StockRpcParam { name: "bClientRequestNextWeaponID", prop_class: "BoolProperty", detail: "-", elem_size: 1, struct_fields: &[] },
];

const RPC_PARAMS_CLIENTENABLENETWORKVOICE: &[StockRpcParam] = &[
    StockRpcParam { name: "bEnable", prop_class: "BoolProperty", detail: "-", elem_size: 1, struct_fields: &[] },
];
const RPC_PARAMS_CLIENTGOTOSTATE: &[StockRpcParam] = &[
    StockRpcParam { name: "NewState", prop_class: "NameProperty", detail: "-", elem_size: 8, struct_fields: &[] },
];
const RPC_PARAMS_CLIENTRESTART: &[StockRpcParam] = &[
    StockRpcParam { name: "NewPawn", prop_class: "ObjectProperty", detail: "-", elem_size: 8, struct_fields: &[] },
];
const RPC_PARAMS_CLIENTRETRYCLIENTRESTART: &[StockRpcParam] = &[
    StockRpcParam { name: "NewPawn", prop_class: "ObjectProperty", detail: "-", elem_size: 8, struct_fields: &[] },
];
const RPC_PARAMS_CLIENTSETVIEWTARGET: &[StockRpcParam] = &[
    StockRpcParam { name: "A", prop_class: "ObjectProperty", detail: "-", elem_size: 8, struct_fields: &[] },
    StockRpcParam { name: "TransitionParams", prop_class: "StructProperty", detail: "ViewTargetTransitionParams", elem_size: 0, struct_fields: VIEW_TARGET_TRANSITION_PARAMS_FIELDS },
];
const RPC_PARAMS_SERVERACKNOWLEDGEPOSSESSION: &[StockRpcParam] = &[
    StockRpcParam { name: "P", prop_class: "ObjectProperty", detail: "-", elem_size: 8, struct_fields: &[] },
];
const RPC_PARAMS_SERVERCHECKCLIENTPOSSESSION: &[StockRpcParam] = &[];
const RPC_PARAMS_SERVERNOTIFYLOADEDWORLD: &[StockRpcParam] = &[
    StockRpcParam { name: "WorldPackageName", prop_class: "NameProperty", detail: "-", elem_size: 8, struct_fields: &[] },
];
const RPC_PARAMS_SERVERPAUSE: &[StockRpcParam] = &[
];
const RPC_PARAMS_SERVERPROCESSNETEXECCOMMAND: &[StockRpcParam] = &[
    StockRpcParam { name: "forActor", prop_class: "ObjectProperty", detail: "-", elem_size: 8, struct_fields: &[] },
    StockRpcParam { name: "CommandName", prop_class: "NameProperty", detail: "-", elem_size: 8, struct_fields: &[] },
    StockRpcParam { name: "ExecParams", prop_class: "StructProperty", detail: "ExecParams", elem_size: 0, struct_fields: NET_EXEC_PARAMS_FIELDS },
];
const RPC_PARAMS_SERVERRECEIVEDPLAYERCONTROLLERACK: &[StockRpcParam] = &[];
const RPC_PARAMS_SERVERRESTARTPLAYER: &[StockRpcParam] = &[];
const RPC_PARAMS_SERVERSETSPECTATORLOCATION: &[StockRpcParam] = &[
    StockRpcParam { name: "NewLoc", prop_class: "StructProperty", detail: "Vector", elem_size: 12, struct_fields: &[] },
];
const RPC_PARAMS_SERVERSHORTTIMEOUT: &[StockRpcParam] = &[
];
const RPC_PARAMS_SERVERUPDATECAMERA: &[StockRpcParam] = &[
    StockRpcParam { name: "CamLoc", prop_class: "StructProperty", detail: "Vector_NetQuantize", elem_size: 12, struct_fields: &[] },
    StockRpcParam { name: "CamPitchAndYaw", prop_class: "IntProperty", detail: "-", elem_size: 4, struct_fields: &[] },
];
const RPC_PARAMS_SERVERUPDATELEVELVISIBILITY: &[StockRpcParam] = &[
    StockRpcParam { name: "PackageName", prop_class: "NameProperty", detail: "-", elem_size: 8, struct_fields: &[] },
    StockRpcParam { name: "bIsVisible", prop_class: "BoolProperty", detail: "-", elem_size: 1, struct_fields: &[] },
];
const RPC_PARAMS_SERVERVERIFYVIEWTARGET: &[StockRpcParam] = &[];
const RPC_PARAMS_SERVERCHEAT: &[StockRpcParam] = &[
    StockRpcParam { name: "Msg", prop_class: "StrProperty", detail: "-", elem_size: 16, struct_fields: &[] },
];
const RPC_PARAMS_SERVERGLOBALCOMMAND: &[StockRpcParam] = &[
    StockRpcParam { name: "Msg", prop_class: "StrProperty", detail: "-", elem_size: 16, struct_fields: &[] },
];
const RPC_PARAMS_SERVERREQUESTRESPAWNATPOINT: &[StockRpcParam] = &[
    StockRpcParam { name: "SpawnPointID", prop_class: "IntProperty", detail: "-", elem_size: 4, struct_fields: &[] },
    StockRpcParam { name: "spawnRegionIndex", prop_class: "IntProperty", detail: "-", elem_size: 4, struct_fields: &[] },
];
const RPC_PARAMS_SERVERSENDCHATMESSAGE: &[StockRpcParam] = &[
    StockRpcParam { name: "ChatMessage", prop_class: "StrProperty", detail: "-", elem_size: 16, struct_fields: &[] },
    StockRpcParam { name: "SendMode", prop_class: "ByteProperty", detail: "6:EChatSendMode", elem_size: 1, struct_fields: &[] },
];
const RPC_PARAMS_CLIENTACKGOODMOVE: &[StockRpcParam] = &[
    StockRpcParam { name: "TimeStamp", prop_class: "FloatProperty", detail: "-", elem_size: 4, struct_fields: &[] },
];
const RPC_PARAMS_CLIENTADJUSTPOSITION: &[StockRpcParam] = &[
    StockRpcParam { name: "TimeStamp", prop_class: "FloatProperty", detail: "-", elem_size: 4, struct_fields: &[] },
    StockRpcParam { name: "NewLoc", prop_class: "StructProperty", detail: "Vector", elem_size: 12, struct_fields: &[] },
    StockRpcParam { name: "NewVel", prop_class: "StructProperty", detail: "Vector", elem_size: 12, struct_fields: &[] },
    StockRpcParam { name: "NewBase", prop_class: "ObjectProperty", detail: "-", elem_size: 8, struct_fields: &[] },
    StockRpcParam { name: "NewBaseBoneName", prop_class: "NameProperty", detail: "-", elem_size: 8, struct_fields: &[] },
    StockRpcParam { name: "bHasBase", prop_class: "BoolProperty", detail: "-", elem_size: 1, struct_fields: &[] },
    StockRpcParam { name: "bBaseRelativePosition", prop_class: "BoolProperty", detail: "-", elem_size: 1, struct_fields: &[] },
    StockRpcParam { name: "ServerMovementMode", prop_class: "ByteProperty", detail: "-", elem_size: 1, struct_fields: &[] },
];
const RPC_PARAMS_CLIENTVERYSHORTADJUSTPOSITION: &[StockRpcParam] = &[
    StockRpcParam { name: "TimeStamp", prop_class: "FloatProperty", detail: "-", elem_size: 4, struct_fields: &[] },
    StockRpcParam { name: "NewLoc", prop_class: "StructProperty", detail: "Vector", elem_size: 12, struct_fields: &[] },
    StockRpcParam { name: "NewBase", prop_class: "ObjectProperty", detail: "-", elem_size: 8, struct_fields: &[] },
    StockRpcParam { name: "NewBaseBoneName", prop_class: "NameProperty", detail: "-", elem_size: 8, struct_fields: &[] },
    StockRpcParam { name: "bHasBase", prop_class: "BoolProperty", detail: "-", elem_size: 1, struct_fields: &[] },
    StockRpcParam { name: "bBaseRelativePosition", prop_class: "BoolProperty", detail: "-", elem_size: 1, struct_fields: &[] },
    StockRpcParam { name: "ServerMovementMode", prop_class: "ByteProperty", detail: "-", elem_size: 1, struct_fields: &[] },
];
const RPC_PARAMS_SERVERMOVE: &[StockRpcParam] = &[
    StockRpcParam { name: "TimeStamp", prop_class: "FloatProperty", detail: "-", elem_size: 4, struct_fields: &[] },
    StockRpcParam { name: "InAccel", prop_class: "StructProperty", detail: "Vector_NetQuantize100", elem_size: 12, struct_fields: &[] },
    StockRpcParam { name: "ClientLoc", prop_class: "StructProperty", detail: "Vector_NetQuantize100", elem_size: 12, struct_fields: &[] },
    StockRpcParam { name: "CompressedMoveFlags", prop_class: "ByteProperty", detail: "-", elem_size: 1, struct_fields: &[] },
    StockRpcParam { name: "ClientRoll", prop_class: "ByteProperty", detail: "-", elem_size: 1, struct_fields: &[] },
    StockRpcParam { name: "View", prop_class: "UInt32Property", detail: "-", elem_size: 4, struct_fields: &[] },
    StockRpcParam { name: "ClientMovementBase", prop_class: "ObjectProperty", detail: "-", elem_size: 8, struct_fields: &[] },
    StockRpcParam { name: "ClientBaseBoneName", prop_class: "NameProperty", detail: "-", elem_size: 8, struct_fields: &[] },
    StockRpcParam { name: "ClientMovementMode", prop_class: "ByteProperty", detail: "-", elem_size: 1, struct_fields: &[] },
];
const RPC_PARAMS_SERVERMOVEDUAL: &[StockRpcParam] = &[
    StockRpcParam { name: "TimeStamp0", prop_class: "FloatProperty", detail: "-", elem_size: 4, struct_fields: &[] },
    StockRpcParam { name: "InAccel0", prop_class: "StructProperty", detail: "Vector_NetQuantize100", elem_size: 12, struct_fields: &[] },
    StockRpcParam { name: "PendingFlags", prop_class: "ByteProperty", detail: "-", elem_size: 1, struct_fields: &[] },
    StockRpcParam { name: "View0", prop_class: "UInt32Property", detail: "-", elem_size: 4, struct_fields: &[] },
    StockRpcParam { name: "TimeStamp", prop_class: "FloatProperty", detail: "-", elem_size: 4, struct_fields: &[] },
    StockRpcParam { name: "InAccel", prop_class: "StructProperty", detail: "Vector_NetQuantize100", elem_size: 12, struct_fields: &[] },
    StockRpcParam { name: "ClientLoc", prop_class: "StructProperty", detail: "Vector_NetQuantize100", elem_size: 12, struct_fields: &[] },
    StockRpcParam { name: "NewFlags", prop_class: "ByteProperty", detail: "-", elem_size: 1, struct_fields: &[] },
    StockRpcParam { name: "ClientRoll", prop_class: "ByteProperty", detail: "-", elem_size: 1, struct_fields: &[] },
    StockRpcParam { name: "View", prop_class: "UInt32Property", detail: "-", elem_size: 4, struct_fields: &[] },
    StockRpcParam { name: "ClientMovementBase", prop_class: "ObjectProperty", detail: "-", elem_size: 8, struct_fields: &[] },
    StockRpcParam { name: "ClientBaseBoneName", prop_class: "NameProperty", detail: "-", elem_size: 8, struct_fields: &[] },
    StockRpcParam { name: "ClientMovementMode", prop_class: "ByteProperty", detail: "-", elem_size: 1, struct_fields: &[] },
];
const RPC_PARAMS_SERVERMOVEOLD: &[StockRpcParam] = &[
    StockRpcParam { name: "OldTimeStamp", prop_class: "FloatProperty", detail: "-", elem_size: 4, struct_fields: &[] },
    StockRpcParam { name: "OldAccel", prop_class: "StructProperty", detail: "Vector_NetQuantize100", elem_size: 12, struct_fields: &[] },
    StockRpcParam { name: "OldMoveFlags", prop_class: "ByteProperty", detail: "-", elem_size: 1, struct_fields: &[] },
];
const RPC_PARAMS_SERVERMOVEDUALONLYROTATION: &[StockRpcParam] = &[
    StockRpcParam { name: "TimeStamp0", prop_class: "FloatProperty", detail: "-", elem_size: 4, struct_fields: &[] },
    StockRpcParam { name: "View0", prop_class: "UInt32Property", detail: "-", elem_size: 4, struct_fields: &[] },
    StockRpcParam { name: "TimeStamp", prop_class: "FloatProperty", detail: "-", elem_size: 4, struct_fields: &[] },
    StockRpcParam { name: "ClientRoll", prop_class: "ByteProperty", detail: "-", elem_size: 1, struct_fields: &[] },
    StockRpcParam { name: "View", prop_class: "UInt32Property", detail: "-", elem_size: 4, struct_fields: &[] },
];
const RPC_PARAMS_SERVERMOVEDUALWITHROTATION: &[StockRpcParam] = &[
    StockRpcParam { name: "TimeStamp0", prop_class: "FloatProperty", detail: "-", elem_size: 4, struct_fields: &[] },
    StockRpcParam { name: "InAccel0", prop_class: "StructProperty", detail: "Vector_NetQuantize100", elem_size: 12, struct_fields: &[] },
    StockRpcParam { name: "PendingFlags", prop_class: "ByteProperty", detail: "-", elem_size: 1, struct_fields: &[] },
    StockRpcParam { name: "View0", prop_class: "UInt32Property", detail: "-", elem_size: 4, struct_fields: &[] },
    StockRpcParam { name: "TimeStamp", prop_class: "FloatProperty", detail: "-", elem_size: 4, struct_fields: &[] },
    StockRpcParam { name: "InAccel", prop_class: "StructProperty", detail: "Vector_NetQuantize100", elem_size: 12, struct_fields: &[] },
    StockRpcParam { name: "ClientLoc", prop_class: "StructProperty", detail: "Vector_NetQuantize100", elem_size: 12, struct_fields: &[] },
    StockRpcParam { name: "NewFlags", prop_class: "ByteProperty", detail: "-", elem_size: 1, struct_fields: &[] },
    StockRpcParam { name: "ClientRoll", prop_class: "ByteProperty", detail: "-", elem_size: 1, struct_fields: &[] },
    StockRpcParam { name: "View", prop_class: "UInt32Property", detail: "-", elem_size: 4, struct_fields: &[] },
    StockRpcParam { name: "ClientMovementBase", prop_class: "ObjectProperty", detail: "-", elem_size: 8, struct_fields: &[] },
    StockRpcParam { name: "ClientBaseBoneName", prop_class: "NameProperty", detail: "-", elem_size: 8, struct_fields: &[] },
    StockRpcParam { name: "ClientMovementMode", prop_class: "ByteProperty", detail: "-", elem_size: 1, struct_fields: &[] },
    StockRpcParam { name: "InRotation0", prop_class: "StructProperty", detail: "Rotator", elem_size: 12, struct_fields: &[] },
    StockRpcParam { name: "InRotation", prop_class: "StructProperty", detail: "Rotator", elem_size: 12, struct_fields: &[] },
];
const RPC_PARAMS_SERVERMOVEOLDWITHROTATION: &[StockRpcParam] = &[
    StockRpcParam { name: "OldTimeStamp", prop_class: "FloatProperty", detail: "-", elem_size: 4, struct_fields: &[] },
    StockRpcParam { name: "OldAccel", prop_class: "StructProperty", detail: "Vector_NetQuantize100", elem_size: 12, struct_fields: &[] },
    StockRpcParam { name: "OldMoveFlags", prop_class: "ByteProperty", detail: "-", elem_size: 1, struct_fields: &[] },
    StockRpcParam { name: "OldRotation", prop_class: "StructProperty", detail: "Rotator", elem_size: 12, struct_fields: &[] },
];
const RPC_PARAMS_SERVERMOVEONLYROTATION: &[StockRpcParam] = &[
    StockRpcParam { name: "TimeStamp", prop_class: "FloatProperty", detail: "-", elem_size: 4, struct_fields: &[] },
    StockRpcParam { name: "ClientRoll", prop_class: "ByteProperty", detail: "-", elem_size: 1, struct_fields: &[] },
    StockRpcParam { name: "View", prop_class: "UInt32Property", detail: "-", elem_size: 4, struct_fields: &[] },
];
const RPC_PARAMS_SERVERMOVEWITHROTATION: &[StockRpcParam] = &[
    StockRpcParam { name: "TimeStamp", prop_class: "FloatProperty", detail: "-", elem_size: 4, struct_fields: &[] },
    StockRpcParam { name: "InAccel", prop_class: "StructProperty", detail: "Vector_NetQuantize100", elem_size: 12, struct_fields: &[] },
    StockRpcParam { name: "ClientLoc", prop_class: "StructProperty", detail: "Vector_NetQuantize100", elem_size: 12, struct_fields: &[] },
    StockRpcParam { name: "CompressedMoveFlags", prop_class: "ByteProperty", detail: "-", elem_size: 1, struct_fields: &[] },
    StockRpcParam { name: "ClientRoll", prop_class: "ByteProperty", detail: "-", elem_size: 1, struct_fields: &[] },
    StockRpcParam { name: "View", prop_class: "UInt32Property", detail: "-", elem_size: 4, struct_fields: &[] },
    StockRpcParam { name: "ClientMovementBase", prop_class: "ObjectProperty", detail: "-", elem_size: 8, struct_fields: &[] },
    StockRpcParam { name: "ClientBaseBoneName", prop_class: "NameProperty", detail: "-", elem_size: 8, struct_fields: &[] },
    StockRpcParam { name: "ClientMovementMode", prop_class: "ByteProperty", detail: "-", elem_size: 1, struct_fields: &[] },
    StockRpcParam { name: "ClientRotation", prop_class: "StructProperty", detail: "Rotator", elem_size: 12, struct_fields: &[] },
];

const WORLD_SETTINGS_CMDS: &[StockRepCmd] = &[
    StockRepCmd { handle: 1, kind: 3, elem_size: 1, name: "bHidden", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 2, kind: 3, elem_size: 1, name: "bTearOff", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 3, kind: 3, elem_size: 1, name: "bReplicateMovement", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 4, kind: 6, elem_size: 1, name: "RemoteRole", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 5, kind: 8, elem_size: 8, name: "Owner", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 6, kind: 15, elem_size: 52, name: "ReplicatedMovement", prop_class: "StructProperty", detail: "RepMovement", array_index: 0, condition: 6, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 7, kind: 8, elem_size: 8, name: "AttachmentReplication.AttachParent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 8, kind: 13, elem_size: 12, name: "AttachmentReplication.LocationOffset", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 9, kind: 13, elem_size: 12, name: "AttachmentReplication.RelativeScale3D", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 10, kind: 11, elem_size: 12, name: "AttachmentReplication.RotationOffset", prop_class: "StructProperty", detail: "Rotator", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 11, kind: 7, elem_size: 8, name: "AttachmentReplication.AttachSocket", prop_class: "NameProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 12, kind: 8, elem_size: 8, name: "AttachmentReplication.AttachComponent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 13, kind: 6, elem_size: 1, name: "Role", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 14, kind: 3, elem_size: 1, name: "bCanBeDamaged", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 15, kind: 5, elem_size: 4, name: "TargetingTeam", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 16, kind: 8, elem_size: 8, name: "Instigator", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 17, kind: 4, elem_size: 4, name: "WorldGravityZ", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 18, kind: 4, elem_size: 4, name: "TimeDilation", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 19, kind: 4, elem_size: 4, name: "MatineeTimeDilation", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 20, kind: 8, elem_size: 8, name: "Pauser", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 21, kind: 3, elem_size: 1, name: "bHighPriorityLoading", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
];
const WORLD_SETTINGS_RPCS: &[StockRpcSpec] = &[
];
pub const WORLD_SETTINGS: StockClassSpec = StockClassSpec {
    short_name: "WorldSettings",
    class_path: "/Script/Engine.WorldSettings",
    super_class: Some("/Script/Engine.Info"),
    fields_base: 29,
    field_count: 5,
    max_field_index: 34,
    cmds: WORLD_SETTINGS_CMDS,
    rpcs: WORLD_SETTINGS_RPCS,
};

const SHOOTER_GAME_STATE_CMDS: &[StockRepCmd] = &[
    StockRepCmd { handle: 1, kind: 3, elem_size: 1, name: "bHidden", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 2, kind: 3, elem_size: 1, name: "bTearOff", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 3, kind: 3, elem_size: 1, name: "bReplicateMovement", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 4, kind: 6, elem_size: 1, name: "RemoteRole", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 5, kind: 8, elem_size: 8, name: "Owner", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 6, kind: 15, elem_size: 52, name: "ReplicatedMovement", prop_class: "StructProperty", detail: "RepMovement", array_index: 0, condition: 6, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 7, kind: 8, elem_size: 8, name: "AttachmentReplication.AttachParent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 8, kind: 13, elem_size: 12, name: "AttachmentReplication.LocationOffset", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 9, kind: 13, elem_size: 12, name: "AttachmentReplication.RelativeScale3D", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 10, kind: 11, elem_size: 12, name: "AttachmentReplication.RotationOffset", prop_class: "StructProperty", detail: "Rotator", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 11, kind: 7, elem_size: 8, name: "AttachmentReplication.AttachSocket", prop_class: "NameProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 12, kind: 8, elem_size: 8, name: "AttachmentReplication.AttachComponent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 13, kind: 6, elem_size: 1, name: "Role", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 14, kind: 3, elem_size: 1, name: "bCanBeDamaged", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 15, kind: 5, elem_size: 4, name: "TargetingTeam", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 16, kind: 8, elem_size: 8, name: "Instigator", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 17, kind: 8, elem_size: 8, name: "GameModeClass", prop_class: "ClassProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 18, kind: 8, elem_size: 8, name: "SpectatorClass", prop_class: "ClassProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 19, kind: 3, elem_size: 1, name: "bServerAllowsAnsel", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 20, kind: 7, elem_size: 8, name: "MatchState", prop_class: "NameProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 21, kind: 5, elem_size: 4, name: "ElapsedTime", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 22, kind: 5, elem_size: 4, name: "NumNPC", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 23, kind: 5, elem_size: 4, name: "NumHibernatedNPC", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 24, kind: 5, elem_size: 4, name: "NumActiveNPC", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 25, kind: 5, elem_size: 4, name: "NumDeadNPC", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 26, kind: 5, elem_size: 4, name: "NumPlayerActors", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 27, kind: 5, elem_size: 4, name: "NumPlayerConnected", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 28, kind: 3, elem_size: 1, name: "bServerUseLocalizedChat", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 29, kind: 4, elem_size: 4, name: "LocalizedChatRadius", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 30, kind: 4, elem_size: 4, name: "VoiceSuperRangeRadius", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 31, kind: 4, elem_size: 4, name: "VoiceWhisperRangeRadius", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 32, kind: 4, elem_size: 4, name: "LocalizedChatRadiusUnconsiousScale", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 33, kind: 9, elem_size: 4, name: "VivoxAttenuationModel", prop_class: "UInt32Property", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 34, kind: 4, elem_size: 4, name: "VivoxMinDistance", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 35, kind: 4, elem_size: 4, name: "VivoxRolloff", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 36, kind: 4, elem_size: 4, name: "ServerFramerate", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 37, kind: 5, elem_size: 4, name: "DayNumber", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 38, kind: 4, elem_size: 4, name: "DayTime", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 39, kind: 2, elem_size: 8, name: "NetworkTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 40, kind: 9, elem_size: 4, name: "TimeUTC", prop_class: "UInt32Property", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 41, kind: 3, elem_size: 1, name: "bIsOfficialServer", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 42, kind: 3, elem_size: 1, name: "bIsListenServer", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 43, kind: 3, elem_size: 1, name: "bIsDediServer", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 44, kind: 3, elem_size: 1, name: "bIsServerRunningOnConsole", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 45, kind: 3, elem_size: 1, name: "bIsArkTributeAvailable", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 46, kind: 3, elem_size: 1, name: "bIsArkDownloadsAllowed", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 47, kind: 3, elem_size: 1, name: "bAllowThirdPersonPlayer", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 48, kind: 3, elem_size: 1, name: "bServerHardcore", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 49, kind: 3, elem_size: 1, name: "bServerPVE", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 50, kind: 3, elem_size: 1, name: "bAutoPvE", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 51, kind: 3, elem_size: 1, name: "bServerCrosshair", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 52, kind: 3, elem_size: 1, name: "bServerForceNoHUD", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 53, kind: 3, elem_size: 1, name: "bFlyerPlatformAllowUnalignedDinoBasing", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 54, kind: 3, elem_size: 1, name: "bMapPlayerLocation", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 55, kind: 3, elem_size: 1, name: "bPvEDisableFriendlyFire", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 56, kind: 3, elem_size: 1, name: "bPvEAllowTribeWar", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 57, kind: 3, elem_size: 1, name: "bPvEAllowTribeWarCancel", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 58, kind: 3, elem_size: 1, name: "bEnablePvPGamma", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 59, kind: 3, elem_size: 1, name: "bDisablePvEGamma", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 60, kind: 5, elem_size: 4, name: "NumTamedDinos", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 61, kind: 5, elem_size: 4, name: "MaxStructuresInRange", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 62, kind: 4, elem_size: 4, name: "DayCycleSpeedScale", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 63, kind: 4, elem_size: 4, name: "DayTimeSpeedScale", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 64, kind: 4, elem_size: 4, name: "NightTimeSpeedScale", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 65, kind: 4, elem_size: 4, name: "PvEStructureDecayPeriodMultiplier", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 66, kind: 4, elem_size: 4, name: "PvEDinoDecayPeriodMultiplier", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 67, kind: 4, elem_size: 4, name: "PerPlatformMaxStructuresMultiplier", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 68, kind: 3, elem_size: 1, name: "bDisableStructureDecayPvE", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 69, kind: 3, elem_size: 1, name: "bDisableDinoDecayPvE", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 70, kind: 3, elem_size: 1, name: "bAllowCaveBuildingPvE", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 71, kind: 3, elem_size: 1, name: "bAllowCaveBuildingPvP", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 72, kind: 3, elem_size: 1, name: "bPreventDownloadSurvivors", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 73, kind: 3, elem_size: 1, name: "bReachedPlatformStructureLimit", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 74, kind: 3, elem_size: 1, name: "bAdminLogging", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 75, kind: 3, elem_size: 1, name: "bPvPStructureDecay", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 76, kind: 3, elem_size: 1, name: "bPreventDownloadDinos", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 77, kind: 3, elem_size: 1, name: "bPreventDownloadItems", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 78, kind: 3, elem_size: 1, name: "bPreventUploadDinos", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 79, kind: 3, elem_size: 1, name: "bPreventUploadItems", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 80, kind: 3, elem_size: 1, name: "bPreventUploadSurvivors", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 81, kind: 3, elem_size: 1, name: "bPreventMateBoost", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 82, kind: 3, elem_size: 1, name: "bPreventStructurePainting", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 83, kind: 5, elem_size: 4, name: "MaxTamedDinos", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 84, kind: 19, elem_size: 16, name: "PlayerListString", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 85, kind: 4, elem_size: 4, name: "GlobalSpoilingTimeMultiplier", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 86, kind: 4, elem_size: 4, name: "GlobalItemDecompositionTimeMultiplier", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 87, kind: 5, elem_size: 4, name: "MaxNumberOfPlayersInTribe", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 88, kind: 4, elem_size: 4, name: "TribeSlotReuseCooldown", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 89, kind: 4, elem_size: 4, name: "GlobalCorpseDecompositionTimeMultiplier", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 90, kind: 4, elem_size: 4, name: "EggHatchSpeedMultiplier", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 91, kind: 7, elem_size: 8, name: "ActiveEvent", prop_class: "NameProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 92, kind: 3, elem_size: 1, name: "bAllowPaintingWithoutResources", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 93, kind: 3, elem_size: 1, name: "bEnableExtraStructurePreventionVolumes", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 94, kind: 0, elem_size: 24, name: "OverrideItemCraftingCosts", prop_class: "ArrayProperty", detail: "StructProperty(ItemCraftingCostOverride)", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "StructProperty", array_inner_detail: "FlattenedStruct(4)", array_inner_size: 24 },
    StockRepCmd { handle: 95, kind: 0, elem_size: 16, name: "OverrideItemMaxQuantity", prop_class: "ArrayProperty", detail: "StructProperty(ItemMaxItemQuantityOverride)", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "StructProperty", array_inner_detail: "FlattenedStruct(3)", array_inner_size: 16 },
    StockRepCmd { handle: 96, kind: 2, elem_size: 8, name: "LastServerSaveTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 97, kind: 4, elem_size: 4, name: "ServerSaveInterval", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 98, kind: 4, elem_size: 4, name: "TribeNameChangeCooldown", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 99, kind: 4, elem_size: 4, name: "PlatformSaddleBuildAreaBoundsMultiplier", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 100, kind: 3, elem_size: 1, name: "bAlwaysAllowStructurePickup", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 101, kind: 4, elem_size: 4, name: "StructurePickupTimeAfterPlacement", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 102, kind: 4, elem_size: 4, name: "StructurePickupHoldDuration", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 103, kind: 3, elem_size: 1, name: "bAllowIntegratedSPlusStructures", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 104, kind: 3, elem_size: 1, name: "bAllowHideDamageSourceFromLogs", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 105, kind: 4, elem_size: 4, name: "GreaterRiftActivationMultiplier", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 106, kind: 3, elem_size: 1, name: "ShowAnniversaryContent", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 107, kind: 3, elem_size: 1, name: "bPreventFloatingFoundationsInAir", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 108, kind: 0, elem_size: 16, name: "LevelExperienceRampOverrides", prop_class: "ArrayProperty", detail: "StructProperty(LevelExperienceRamp)", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "StructProperty", array_inner_detail: "FlattenedStruct(3)", array_inner_size: 16 },
    StockRepCmd { handle: 109, kind: 0, elem_size: 40, name: "OverrideEngramEntries", prop_class: "ArrayProperty", detail: "StructProperty(EngramEntryOverride)", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "StructProperty", array_inner_detail: "FlattenedStruct(6)", array_inner_size: 40 },
    StockRepCmd { handle: 110, kind: 0, elem_size: 16, name: "PreventDinoTameClassNames", prop_class: "ArrayProperty", detail: "StrProperty", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "StrProperty", array_inner_detail: "-", array_inner_size: 16 },
    StockRepCmd { handle: 111, kind: 4, elem_size: 4, name: "ListenServerTetherDistanceMultiplier", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 112, kind: 19, elem_size: 16, name: "PGMapName", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 113, kind: 0, elem_size: 4, name: "SupportedSpawnRegions", prop_class: "ArrayProperty", detail: "IntProperty", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "IntProperty", array_inner_detail: "-", array_inner_size: 4 },
    StockRepCmd { handle: 114, kind: 4, elem_size: 4, name: "StructureDamageRepairCooldown", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 115, kind: 3, elem_size: 1, name: "bForceAllStructureLocking", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 116, kind: 3, elem_size: 1, name: "bAllowCustomRecipes", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 117, kind: 3, elem_size: 1, name: "bAllowRaidDinoFeeding", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 118, kind: 4, elem_size: 4, name: "CustomRecipeEffectivenessMultiplier", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 119, kind: 4, elem_size: 4, name: "CustomRecipeSkillMultiplier", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 120, kind: 5, elem_size: 4, name: "ExtinctionEventTimeInterval", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 121, kind: 4, elem_size: 4, name: "RTSModeNumSelectableDinosScale", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 122, kind: 4, elem_size: 4, name: "RTSMaxRangeFromPlayerCharacterScale", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 123, kind: 5, elem_size: 4, name: "ExtinctionEventSecondsRemaining", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 124, kind: 3, elem_size: 1, name: "bDoExtinctionEvent", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 125, kind: 5, elem_size: 4, name: "DestroyTamesOverLevelClamp", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 126, kind: 0, elem_size: 56, name: "InventoryComponentAppends", prop_class: "ArrayProperty", detail: "StructProperty(InventoryComponentDefaultItemsAppend)", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "StructProperty", array_inner_detail: "FlattenedStruct(10)", array_inner_size: 56 },
    StockRepCmd { handle: 127, kind: 3, elem_size: 1, name: "bPreventOfflinePvP", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 128, kind: 3, elem_size: 1, name: "bPvPDinoDecay", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 129, kind: 3, elem_size: 1, name: "bAllowUnclaimDinosConfig", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 130, kind: 3, elem_size: 1, name: "bForceUseInventoryAppends", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 131, kind: 3, elem_size: 1, name: "bOverideStructurePlatformPrevention", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 132, kind: 4, elem_size: 4, name: "ItemStackSizeMultiplier", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 133, kind: 0, elem_size: 4, name: "PreventOfflinePvPLiveTeams", prop_class: "ArrayProperty", detail: "IntProperty", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "IntProperty", array_inner_detail: "-", array_inner_size: 4 },
    StockRepCmd { handle: 134, kind: 0, elem_size: 4, name: "PreventOfflinePvPExpiringTeams", prop_class: "ArrayProperty", detail: "IntProperty", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "IntProperty", array_inner_detail: "-", array_inner_size: 4 },
    StockRepCmd { handle: 135, kind: 0, elem_size: 8, name: "PreventOfflinePvPExpiringTimes", prop_class: "ArrayProperty", detail: "DoubleProperty", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "DoubleProperty", array_inner_detail: "-", array_inner_size: 8 },
    StockRepCmd { handle: 136, kind: 3, elem_size: 1, name: "bAllowAnyoneBabyImprintCuddle", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 137, kind: 3, elem_size: 1, name: "bDisableImprintDinoBuff", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 138, kind: 5, elem_size: 4, name: "MaxPersonalTamedDinos", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 139, kind: 19, elem_size: 16, name: "ClusterId", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 140, kind: 19, elem_size: 16, name: "ServerSessionName", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 141, kind: 3, elem_size: 1, name: "bPreventTribeAlliances", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 142, kind: 3, elem_size: 1, name: "bPvEAllowStructuresAtSupplyDrops", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 143, kind: 4, elem_size: 4, name: "MinimumDinoReuploadInterval", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 144, kind: 4, elem_size: 4, name: "HairGrowthSpeedMultiplier", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 145, kind: 4, elem_size: 4, name: "FastDecayInterval", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 146, kind: 3, elem_size: 1, name: "bAllowMultipleAttachedC4", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 147, kind: 3, elem_size: 1, name: "bCrossARKAllowForeignDinoDownloads", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 148, kind: 3, elem_size: 1, name: "bUseCorpseLocator", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 149, kind: 3, elem_size: 1, name: "bDisableStructurePlacementCollision", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 150, kind: 3, elem_size: 1, name: "bUseSingleplayerSettings", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 151, kind: 3, elem_size: 1, name: "bAllowPlatformSaddleMultiFloors", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 152, kind: 3, elem_size: 1, name: "bPreventSpawnAnimations", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 153, kind: 5, elem_size: 4, name: "MaxAlliancesPerTribe", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 154, kind: 5, elem_size: 4, name: "MaxTribesPerAlliance", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 155, kind: 3, elem_size: 1, name: "bIsLegacyServer", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 156, kind: 3, elem_size: 1, name: "bDisableDinoDecayClaiming", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 157, kind: 7, elem_size: 8, name: "UseStructurePreventionVolumeTag", prop_class: "NameProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 158, kind: 5, elem_size: 4, name: "MaxStructuresInSmallRadius", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 159, kind: 4, elem_size: 4, name: "RadiusStructuresInSmallRadius", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 160, kind: 3, elem_size: 1, name: "bUseTameLimitForStructuresOnly", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 161, kind: 3, elem_size: 1, name: "bLimitTurretsInRange", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 162, kind: 4, elem_size: 4, name: "LimitTurretsRange", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 163, kind: 5, elem_size: 4, name: "LimitTurretsNum", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 164, kind: 3, elem_size: 1, name: "bForceAllowAllStructures", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 165, kind: 3, elem_size: 1, name: "bShowCreativeMode", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 166, kind: 4, elem_size: 4, name: "PassiveTameIntervalMultiplier", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 167, kind: 0, elem_size: 8, name: "UniqueDinos", prop_class: "ArrayProperty", detail: "ClassProperty", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "ClassProperty", array_inner_detail: "-", array_inner_size: 8 },
    StockRepCmd { handle: 168, kind: 9, elem_size: 4, name: "MinimumUniqueDownloadInterval", prop_class: "UInt32Property", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 169, kind: 9, elem_size: 4, name: "MaximumUniqueDownloadInterval", prop_class: "UInt32Property", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 170, kind: 3, elem_size: 1, name: "bIgnoreStructuresPreventionVolumes", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 171, kind: 3, elem_size: 1, name: "bPreventOutOfTribePinCodeUse", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 172, kind: 0, elem_size: 16, name: "UniqueDownloads", prop_class: "ArrayProperty", detail: "StructProperty(DinoDownloadData)", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "StructProperty", array_inner_detail: "FlattenedStruct(2)", array_inner_size: 16 },
    StockRepCmd { handle: 173, kind: 0, elem_size: 120, name: "GameDataSets", prop_class: "ArrayProperty", detail: "StructProperty(DataSet)", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "StructProperty", array_inner_detail: "FlattenedStruct(19)", array_inner_size: 120 },
    StockRepCmd { handle: 174, kind: 3, elem_size: 1, name: "bIgnoreLimitMaxStructuresInRangeTypeFlag", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 175, kind: 3, elem_size: 1, name: "bAllowLowGravitySpin", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 176, kind: 0, elem_size: 24, name: "WorldBuffPersistantDatas", prop_class: "ArrayProperty", detail: "StructProperty(WorldBuffPersistantData)", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "StructProperty", array_inner_detail: "FlattenedStruct(3)", array_inner_size: 24 },
    StockRepCmd { handle: 177, kind: 4, elem_size: 4, name: "TurretCopySettingsCooldown", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 178, kind: 4, elem_size: 4, name: "BaseHexagonRewardMultiplier", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 179, kind: 4, elem_size: 4, name: "HexagonRewardMultiplier", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 180, kind: 4, elem_size: 4, name: "HexagonCostMultiplier", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 181, kind: 3, elem_size: 1, name: "bDisableHexagonStore", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 182, kind: 3, elem_size: 1, name: "bHexStoreAllowOnlyEngramTradeOption", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 183, kind: 3, elem_size: 1, name: "bAllowFlyerSpeedLeveling", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 184, kind: 0, elem_size: 16, name: "PreventBreedingForClassNames", prop_class: "ArrayProperty", detail: "StrProperty", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "StrProperty", array_inner_detail: "-", array_inner_size: 16 },
    StockRepCmd { handle: 185, kind: 0, elem_size: 16, name: "PreventTransferForClassNames", prop_class: "ArrayProperty", detail: "StrProperty", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "StrProperty", array_inner_detail: "-", array_inner_size: 16 },
    StockRepCmd { handle: 186, kind: 0, elem_size: 16, name: "LiveTuningOverloadChunks", prop_class: "ArrayProperty", detail: "StrProperty", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "StrProperty", array_inner_detail: "-", array_inner_size: 16 },
    StockRepCmd { handle: 187, kind: 5, elem_size: 4, name: "EnvironmentIndex", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 188, kind: 5, elem_size: 4, name: "NextEnvironmentIndex", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 189, kind: 2, elem_size: 8, name: "NextMutagenTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 190, kind: 5, elem_size: 4, name: "OverrideMaxExperiencePointsPlayer", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 191, kind: 5, elem_size: 4, name: "OverrideMaxExperiencePointsDino", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 192, kind: 3, elem_size: 1, name: "bDisableCustomFoldersInTributeInventories", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 193, kind: 3, elem_size: 1, name: "bDisableRailgunPVP", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 194, kind: 4, elem_size: 4, name: "MinimumTimebetweeninventoryRetrieval", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
];
const SHOOTER_GAME_STATE_RPCS: &[StockRpcSpec] = &[
];
pub const SHOOTER_GAME_STATE: StockClassSpec = StockClassSpec {
    short_name: "ShooterGameState",
    class_path: "/Script/ShooterGame.ShooterGameState",
    super_class: Some("/Script/Engine.GameState"),
    fields_base: 34,
    field_count: 176,
    max_field_index: 210,
    cmds: SHOOTER_GAME_STATE_CMDS,
    rpcs: SHOOTER_GAME_STATE_RPCS,
};

const DAY_CYCLE_MANAGER_CMDS: &[StockRepCmd] = &[
    StockRepCmd { handle: 1, kind: 3, elem_size: 1, name: "bHidden", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 2, kind: 3, elem_size: 1, name: "bTearOff", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 3, kind: 3, elem_size: 1, name: "bReplicateMovement", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 4, kind: 6, elem_size: 1, name: "RemoteRole", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 5, kind: 8, elem_size: 8, name: "Owner", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 6, kind: 15, elem_size: 52, name: "ReplicatedMovement", prop_class: "StructProperty", detail: "RepMovement", array_index: 0, condition: 6, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 7, kind: 8, elem_size: 8, name: "AttachmentReplication.AttachParent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 8, kind: 13, elem_size: 12, name: "AttachmentReplication.LocationOffset", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 9, kind: 13, elem_size: 12, name: "AttachmentReplication.RelativeScale3D", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 10, kind: 11, elem_size: 12, name: "AttachmentReplication.RotationOffset", prop_class: "StructProperty", detail: "Rotator", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 11, kind: 7, elem_size: 8, name: "AttachmentReplication.AttachSocket", prop_class: "NameProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 12, kind: 8, elem_size: 8, name: "AttachmentReplication.AttachComponent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 13, kind: 6, elem_size: 1, name: "Role", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 14, kind: 3, elem_size: 1, name: "bCanBeDamaged", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 15, kind: 5, elem_size: 4, name: "TargetingTeam", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 16, kind: 8, elem_size: 8, name: "Instigator", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 17, kind: 3, elem_size: 1, name: "bIsRaining", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
];
const DAY_CYCLE_MANAGER_RPCS: &[StockRpcSpec] = &[
];
pub const DAY_CYCLE_MANAGER: StockClassSpec = StockClassSpec {
    short_name: "DayCycleManager",
    class_path: "/Script/ShooterGame.DayCycleManager",
    super_class: Some("/Script/Engine.Info"),
    fields_base: 29,
    field_count: 1,
    max_field_index: 30,
    cmds: DAY_CYCLE_MANAGER_CMDS,
    rpcs: DAY_CYCLE_MANAGER_RPCS,
};

/// `AShooterWeapon` RepLayout: the exact `AActor` prefix (handles 1..16, identical to
/// `WORLD_SETTINGS_CMDS[0..16]` / `SHOOTER_GAME_STATE_CMDS[0..16]`) followed by the 7 own
/// replicated properties (handles 17..23), verified from `AShooterWeapon::GetLifetimeReplicatedProps`
/// and the `Z_Construct_UClass_AShooterWeapon` declaration order (member offsets `+0x630..+0xadc`).
const SHOOTER_WEAPON_CMDS: &[StockRepCmd] = &[
    StockRepCmd { handle: 1, kind: 3, elem_size: 1, name: "bHidden", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 2, kind: 3, elem_size: 1, name: "bTearOff", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 3, kind: 3, elem_size: 1, name: "bReplicateMovement", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 4, kind: 6, elem_size: 1, name: "RemoteRole", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 5, kind: 8, elem_size: 8, name: "Owner", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 6, kind: 15, elem_size: 52, name: "ReplicatedMovement", prop_class: "StructProperty", detail: "RepMovement", array_index: 0, condition: 6, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 7, kind: 8, elem_size: 8, name: "AttachmentReplication.AttachParent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 8, kind: 13, elem_size: 12, name: "AttachmentReplication.LocationOffset", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 9, kind: 13, elem_size: 12, name: "AttachmentReplication.RelativeScale3D", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 10, kind: 11, elem_size: 12, name: "AttachmentReplication.RotationOffset", prop_class: "StructProperty", detail: "Rotator", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 11, kind: 7, elem_size: 8, name: "AttachmentReplication.AttachSocket", prop_class: "NameProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 12, kind: 8, elem_size: 8, name: "AttachmentReplication.AttachComponent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 13, kind: 6, elem_size: 1, name: "Role", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 14, kind: 3, elem_size: 1, name: "bCanBeDamaged", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 15, kind: 5, elem_size: 4, name: "TargetingTeam", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 16, kind: 8, elem_size: 8, name: "Instigator", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 17, kind: 8, elem_size: 8, name: "AssociatedMission", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 18, kind: 14, elem_size: 432, name: "AssociatedItemNetInfo", prop_class: "StructProperty", detail: "ItemNetInfo", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 19, kind: 8, elem_size: 8, name: "MyPawn", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 20, kind: 5, elem_size: 4, name: "CurrentAmmo", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 21, kind: 5, elem_size: 4, name: "CurrentAmmoInClip", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 2, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 22, kind: 3, elem_size: 1, name: "bIsAccessoryActive", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 23, kind: 3, elem_size: 1, name: "bNetLoopedSimulatingWeaponFire", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
];
const SHOOTER_WEAPON_RPCS: &[StockRpcSpec] = &[
];
pub const SHOOTER_WEAPON: StockClassSpec = StockClassSpec {
    short_name: "ShooterWeapon",
    class_path: "/Script/ShooterGame.ShooterWeapon",
    super_class: Some("/Script/Engine.Actor"),
    // The in-world class dump interleaves properties and RPCs, including
    // slots with no local definition. Generated retry needs this exact range.
    fields_base: 29,
    field_count: 27,
    max_field_index: 56,
    cmds: SHOOTER_WEAPON_CMDS,
    rpcs: SHOOTER_WEAPON_RPCS,
};

const SHOOTER_PLAYER_CONTROLLER_CMDS: &[StockRepCmd] = &[
    StockRepCmd { handle: 1, kind: 3, elem_size: 1, name: "bHidden", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 2, kind: 3, elem_size: 1, name: "bTearOff", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 3, kind: 3, elem_size: 1, name: "bReplicateMovement", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 4, kind: 6, elem_size: 1, name: "RemoteRole", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 5, kind: 8, elem_size: 8, name: "Owner", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 6, kind: 15, elem_size: 52, name: "ReplicatedMovement", prop_class: "StructProperty", detail: "RepMovement", array_index: 0, condition: 6, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 7, kind: 8, elem_size: 8, name: "AttachmentReplication.AttachParent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 8, kind: 13, elem_size: 12, name: "AttachmentReplication.LocationOffset", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 9, kind: 13, elem_size: 12, name: "AttachmentReplication.RelativeScale3D", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 10, kind: 11, elem_size: 12, name: "AttachmentReplication.RotationOffset", prop_class: "StructProperty", detail: "Rotator", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 11, kind: 7, elem_size: 8, name: "AttachmentReplication.AttachSocket", prop_class: "NameProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 12, kind: 8, elem_size: 8, name: "AttachmentReplication.AttachComponent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 13, kind: 6, elem_size: 1, name: "Role", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 14, kind: 3, elem_size: 1, name: "bCanBeDamaged", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 15, kind: 5, elem_size: 4, name: "TargetingTeam", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 16, kind: 8, elem_size: 8, name: "Instigator", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 17, kind: 8, elem_size: 8, name: "PlayerState", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 18, kind: 8, elem_size: 8, name: "Pawn", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 19, kind: 11, elem_size: 12, name: "TargetViewRotation", prop_class: "StructProperty", detail: "Rotator", array_index: 0, condition: 2, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 20, kind: 10, elem_size: 12, name: "CurrentPlayerCharacterLocation", prop_class: "StructProperty", detail: "Vector", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
];
const SHOOTER_PLAYER_CONTROLLER_RPCS: &[StockRpcSpec] = &[
    StockRpcSpec { field_net_index: 38, name: "ClientEnableNetworkVoice", owner_class: "/Script/Engine.PlayerController", flags: 0x01020cc0, params: RPC_PARAMS_CLIENTENABLENETWORKVOICE },
    StockRpcSpec { field_net_index: 42, name: "ClientGotoState", owner_class: "/Script/Engine.PlayerController", flags: 0x01020cc0, params: RPC_PARAMS_CLIENTGOTOSTATE },
    StockRpcSpec { field_net_index: 66, name: "ClientRestart", owner_class: "/Script/Engine.PlayerController", flags: 0x01020cc0, params: RPC_PARAMS_CLIENTRESTART },
    StockRpcSpec { field_net_index: 67, name: "ClientRetryClientRestart", owner_class: "/Script/Engine.PlayerController", flags: 0x01020cc0, params: RPC_PARAMS_CLIENTRETRYCLIENTRESTART },
    StockRpcSpec { field_net_index: 71, name: "ClientSetCameraMode", owner_class: "/Script/Engine.PlayerController", flags: 0x01020cc0, params: RPC_PARAMS_CLIENTSETCAMERAMODE },
    StockRpcSpec { field_net_index: 74, name: "ClientSetHUD", owner_class: "/Script/Engine.PlayerController", flags: 0x05020cc0, params: RPC_PARAMS_CLIENTSETHUD },
    StockRpcSpec { field_net_index: 75, name: "ClientSetViewTarget", owner_class: "/Script/Engine.PlayerController", flags: 0x01020cc0, params: RPC_PARAMS_CLIENTSETVIEWTARGET },
    StockRpcSpec { field_net_index: 82, name: "ClientTravelInternal", owner_class: "/Script/Engine.PlayerController", flags: 0x01820cc0, params: RPC_PARAMS_CLIENTTRAVELINTERNAL },
    StockRpcSpec { field_net_index: 89, name: "ServerAcknowledgePossession", owner_class: "/Script/Engine.PlayerController", flags: 0x80220cc0, params: RPC_PARAMS_SERVERACKNOWLEDGEPOSSESSION },
    StockRpcSpec { field_net_index: 92, name: "ServerCheckClientPossession", owner_class: "/Script/Engine.PlayerController", flags: 0x80220c40, params: RPC_PARAMS_SERVERCHECKCLIENTPOSSESSION },
    StockRpcSpec { field_net_index: 94, name: "ServerNotifyLoadedWorld", owner_class: "/Script/Engine.PlayerController", flags: 0x80220cc1, params: RPC_PARAMS_SERVERNOTIFYLOADEDWORLD },
    StockRpcSpec { field_net_index: 95, name: "ServerPause", owner_class: "/Script/Engine.PlayerController", flags: 0x80220cc0, params: RPC_PARAMS_SERVERPAUSE },
    StockRpcSpec { field_net_index: 96, name: "ServerProcessNetExecCommand", owner_class: "/Script/Engine.PlayerController", flags: 0x00220cc0, params: RPC_PARAMS_SERVERPROCESSNETEXECCOMMAND },
    StockRpcSpec { field_net_index: 98, name: "ServerReceivedPlayerControllerAck", owner_class: "/Script/Engine.PlayerController", flags: 0x00220cc0, params: RPC_PARAMS_SERVERRECEIVEDPLAYERCONTROLLERACK },
    StockRpcSpec { field_net_index: 99, name: "ServerRestartPlayer", owner_class: "/Script/Engine.PlayerController", flags: 0x84220cc0, params: RPC_PARAMS_SERVERRESTARTPLAYER },
    StockRpcSpec { field_net_index: 100, name: "ServerSetSpectatorLocation", owner_class: "/Script/Engine.PlayerController", flags: 0x80a20c40, params: RPC_PARAMS_SERVERSETSPECTATORLOCATION },
    StockRpcSpec { field_net_index: 101, name: "ServerShortTimeout", owner_class: "/Script/Engine.PlayerController", flags: 0x80220cc0, params: RPC_PARAMS_SERVERSHORTTIMEOUT },
    StockRpcSpec { field_net_index: 104, name: "ServerUpdateCamera", owner_class: "/Script/Engine.PlayerController", flags: 0x80220c40, params: RPC_PARAMS_SERVERUPDATECAMERA },
    StockRpcSpec { field_net_index: 105, name: "ServerUpdateLevelVisibility", owner_class: "/Script/Engine.PlayerController", flags: 0x80220cc1, params: RPC_PARAMS_SERVERUPDATELEVELVISIBILITY },
    StockRpcSpec { field_net_index: 106, name: "ServerVerifyViewTarget", owner_class: "/Script/Engine.PlayerController", flags: 0x80220cc0, params: RPC_PARAMS_SERVERVERIFYVIEWTARGET },
    StockRpcSpec { field_net_index: 112, name: "ClientGameStarted", owner_class: "/Script/ShooterGame.BasePlayerController", flags: 0x01020cc0, params: &[] },
    StockRpcSpec { field_net_index: 115, name: "ClientStartOnlineGame", owner_class: "/Script/ShooterGame.BasePlayerController", flags: 0x01020cc0, params: &[] },
    StockRpcSpec { field_net_index: 116, name: "ServerCheat", owner_class: "/Script/ShooterGame.BasePlayerController", flags: 0x80220cc0, params: RPC_PARAMS_SERVERCHEAT },
    StockRpcSpec { field_net_index: 122, name: "ClientAddActorItem", owner_class: "/Script/ShooterGame.ShooterPlayerController", flags: 0x01020cc0, params: RPC_PARAMS_CLIENTADDACTORITEM },
    StockRpcSpec { field_net_index: 128, name: "ClientChatMessage", owner_class: "/Script/ShooterGame.ShooterPlayerController", flags: 0x01020cc0, params: RPC_PARAMS_CLIENTCHATMESSAGE },
    StockRpcSpec { field_net_index: 141, name: "ClientFinishedReceivingActorItems", owner_class: "/Script/ShooterGame.ShooterPlayerController", flags: 0x01020cc0, params: RPC_PARAMS_CLIENTFINISHEDRECEIVINGACTORITEMS },
    StockRpcSpec { field_net_index: 169, name: "ClientNotifyUnlockedEngram", owner_class: "/Script/ShooterGame.ShooterPlayerController", flags: 0x01020cc0, params: RPC_PARAMS_CLIENTNOTIFYUNLOCKEDENGRAM },
    StockRpcSpec { field_net_index: 190, name: "ClientRemoveActorItem", owner_class: "/Script/ShooterGame.ShooterPlayerController", flags: 0x01020cc0, params: RPC_PARAMS_CLIENTREMOVEACTORITEM },
    StockRpcSpec { field_net_index: 195, name: "ClientRunLocalConsoleCommand", owner_class: "/Script/ShooterGame.ShooterPlayerController", flags: 0x01020cc0, params: RPC_PARAMS_CLIENTRUNLOCALCONSOLECOMMAND },
    StockRpcSpec { field_net_index: 208, name: "ClientSetHUDAndInitUIScenes", owner_class: "/Script/ShooterGame.ShooterPlayerController", flags: 0x01020cc0, params: RPC_PARAMS_CLIENTSETHUDANDINITUISCENES },
    StockRpcSpec { field_net_index: 217, name: "ClientStartReceivingActorItems", owner_class: "/Script/ShooterGame.ShooterPlayerController", flags: 0x01020cc0, params: RPC_PARAMS_CLIENTSTARTRECEIVINGACTORITEMS },
    StockRpcSpec { field_net_index: 228, name: "ClientUpdateItemQuantity", owner_class: "/Script/ShooterGame.ShooterPlayerController", flags: 0x01020cc0, params: RPC_PARAMS_CLIENTUPDATEITEMQUANTITY },
    StockRpcSpec { field_net_index: 259, name: "ServerCraftItem", owner_class: "/Script/ShooterGame.ShooterPlayerController", flags: 0x00220cc0, params: RPC_PARAMS_SERVERCRAFTITEM },
    StockRpcSpec { field_net_index: 269, name: "ServerEquipPawnItem", owner_class: "/Script/ShooterGame.ShooterPlayerController", flags: 0x00220cc0, params: RPC_PARAMS_SERVEREQUIPPAWNITEM },
    StockRpcSpec { field_net_index: 273, name: "ServerGlobalCommand", owner_class: "/Script/ShooterGame.ShooterPlayerController", flags: 0x00220cc0, params: RPC_PARAMS_SERVERGLOBALCOMMAND },
    StockRpcSpec { field_net_index: 283, name: "ServerMultiUse", owner_class: "/Script/ShooterGame.ShooterPlayerController", flags: 0x00220cc0, params: RPC_PARAMS_SERVERMULTIUSE },
    StockRpcSpec { field_net_index: 289, name: "ServerReadMessageOFTheDay", owner_class: "/Script/ShooterGame.ShooterPlayerController", flags: 0x00220cc0, params: RPC_PARAMS_SERVERREADMESSAGEOFTHEDAY },
    StockRpcSpec { field_net_index: 299, name: "ServerRequestActorItems", owner_class: "/Script/ShooterGame.ShooterPlayerController", flags: 0x00220cc0, params: RPC_PARAMS_SERVERREQUESTACTORITEMS },
    StockRpcSpec { field_net_index: 308, name: "ServerRequestInventoryUseItem", owner_class: "/Script/ShooterGame.ShooterPlayerController", flags: 0x00220cc0, params: RPC_PARAMS_SERVERREQUESTINVENTORYUSEITEM },
    StockRpcSpec { field_net_index: 312, name: "ServerRequestLevelUp", owner_class: "/Script/ShooterGame.ShooterPlayerController", flags: 0x00220cc0, params: RPC_PARAMS_SERVERREQUESTLEVELUP },
    StockRpcSpec { field_net_index: 314, name: "ServerRequestPlaceStructure", owner_class: "/Script/ShooterGame.ShooterPlayerController", flags: 0x04a20cc0, params: RPC_PARAMS_SERVERREQUESTPLACESTRUCTURE },
    StockRpcSpec { field_net_index: 321, name: "ServerRequestRespawnAtPoint", owner_class: "/Script/ShooterGame.ShooterPlayerController", flags: 0x00220cc0, params: RPC_PARAMS_SERVERREQUESTRESPAWNATPOINT },
    StockRpcSpec { field_net_index: 333, name: "ServerSendChatMessage", owner_class: "/Script/ShooterGame.ShooterPlayerController", flags: 0x00220cc0, params: RPC_PARAMS_SERVERSENDCHATMESSAGE },
    StockRpcSpec { field_net_index: 338, name: "ServerSetSupressAdminIcon", owner_class: "/Script/ShooterGame.ShooterPlayerController", flags: 0x00220cc0, params: RPC_PARAMS_SERVERSETSUPRESSADMINICON },
    StockRpcSpec { field_net_index: 342, name: "ServerStartWeaponAltFire", owner_class: "/Script/ShooterGame.ShooterPlayerController", flags: 0x00220cc0, params: RPC_PARAMS_SERVERWEAPONFIRE },
    StockRpcSpec { field_net_index: 343, name: "ServerStartWeaponFire", owner_class: "/Script/ShooterGame.ShooterPlayerController", flags: 0x00220cc0, params: RPC_PARAMS_SERVERWEAPONFIRE },
    StockRpcSpec { field_net_index: 346, name: "ServerStopWeaponAltFire", owner_class: "/Script/ShooterGame.ShooterPlayerController", flags: 0x00220cc0, params: RPC_PARAMS_SERVERWEAPONFIRE },
    StockRpcSpec { field_net_index: 347, name: "ServerStopWeaponFire", owner_class: "/Script/ShooterGame.ShooterPlayerController", flags: 0x00220cc0, params: RPC_PARAMS_SERVERWEAPONFIRE },
    StockRpcSpec { field_net_index: 350, name: "ServerTransferAllFromRemoteInventory", owner_class: "/Script/ShooterGame.ShooterPlayerController", flags: 0x00220cc0, params: RPC_PARAMS_SERVERTRANSFERALLREMOTEINVENTORY },
    StockRpcSpec { field_net_index: 351, name: "ServerTransferAllToRemoteInventory", owner_class: "/Script/ShooterGame.ShooterPlayerController", flags: 0x00220cc0, params: RPC_PARAMS_SERVERTRANSFERALLREMOTEINVENTORY },
    StockRpcSpec { field_net_index: 352, name: "ServerTransferFromRemoteInventory", owner_class: "/Script/ShooterGame.ShooterPlayerController", flags: 0x00220cc0, params: RPC_PARAMS_SERVERTRANSFERFROMREMOTEINVENTORY },
    StockRpcSpec { field_net_index: 354, name: "ServerTransferToRemoteInventory", owner_class: "/Script/ShooterGame.ShooterPlayerController", flags: 0x00220cc0, params: RPC_PARAMS_SERVERTRANSFERTOREMOTEINVENTORY },
    StockRpcSpec { field_net_index: 360, name: "ServerVerifyStructurePlacementItemData", owner_class: "/Script/ShooterGame.ShooterPlayerController", flags: 0x04220cc0, params: RPC_PARAMS_SERVERVERIFYSTRUCTUREPLACEMENTITEMDATA },
];
pub const SHOOTER_PLAYER_CONTROLLER: StockClassSpec = StockClassSpec {
    short_name: "ShooterPlayerController",
    class_path: "/Script/ShooterGame.ShooterPlayerController",
    super_class: Some("/Script/ShooterGame.BasePlayerController"),
    fields_base: 117,
    field_count: 245,
    max_field_index: 362,
    cmds: SHOOTER_PLAYER_CONTROLLER_CMDS,
    rpcs: SHOOTER_PLAYER_CONTROLLER_RPCS,
};

const SHOOTER_PLAYER_STATE_CMDS: &[StockRepCmd] = &[
    StockRepCmd { handle: 1, kind: 3, elem_size: 1, name: "bHidden", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 2, kind: 3, elem_size: 1, name: "bTearOff", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 3, kind: 3, elem_size: 1, name: "bReplicateMovement", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 4, kind: 6, elem_size: 1, name: "RemoteRole", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 5, kind: 8, elem_size: 8, name: "Owner", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 6, kind: 15, elem_size: 52, name: "ReplicatedMovement", prop_class: "StructProperty", detail: "RepMovement", array_index: 0, condition: 6, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 7, kind: 8, elem_size: 8, name: "AttachmentReplication.AttachParent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 8, kind: 13, elem_size: 12, name: "AttachmentReplication.LocationOffset", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 9, kind: 13, elem_size: 12, name: "AttachmentReplication.RelativeScale3D", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 10, kind: 11, elem_size: 12, name: "AttachmentReplication.RotationOffset", prop_class: "StructProperty", detail: "Rotator", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 11, kind: 7, elem_size: 8, name: "AttachmentReplication.AttachSocket", prop_class: "NameProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 12, kind: 8, elem_size: 8, name: "AttachmentReplication.AttachComponent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 13, kind: 6, elem_size: 1, name: "Role", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 14, kind: 3, elem_size: 1, name: "bCanBeDamaged", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 15, kind: 5, elem_size: 4, name: "TargetingTeam", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 16, kind: 8, elem_size: 8, name: "Instigator", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 17, kind: 4, elem_size: 4, name: "Score", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 18, kind: 6, elem_size: 1, name: "Ping", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 3, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 19, kind: 19, elem_size: 16, name: "PlayerName", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 20, kind: 5, elem_size: 4, name: "PlayerId", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 21, kind: 3, elem_size: 1, name: "bIsSpectator", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 22, kind: 3, elem_size: 1, name: "bOnlySpectator", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 23, kind: 3, elem_size: 1, name: "bIsABot", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 24, kind: 3, elem_size: 1, name: "bIsInactive", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 25, kind: 3, elem_size: 1, name: "bFromPreviousLevel", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 26, kind: 5, elem_size: 4, name: "StartTime", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 27, kind: 14, elem_size: 16, name: "UniqueID", prop_class: "StructProperty", detail: "UniqueNetIdRepl", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 28, kind: 20, elem_size: 8, name: "MyPlayerDataStruct.PlayerDataID", prop_class: "UInt64Property", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 29, kind: 14, elem_size: 16, name: "MyPlayerDataStruct.UniqueID", prop_class: "StructProperty", detail: "UniqueNetIdRepl", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 30, kind: 19, elem_size: 16, name: "MyPlayerDataStruct.SavedNetworkAddress", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 31, kind: 19, elem_size: 16, name: "MyPlayerDataStruct.PlayerName", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 32, kind: 9, elem_size: 4, name: "MyPlayerDataStruct.LocalPlayerIndex", prop_class: "UInt32Property", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 33, kind: 3, elem_size: 1, name: "MyPlayerDataStruct.bUseSpectator", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 34, kind: 3, elem_size: 1, name: "MyPlayerDataStruct.bFirstSpawned", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 35, kind: 3, elem_size: 1, name: "MyPlayerDataStruct.bIsFemale", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 36, kind: 19, elem_size: 16, name: "MyPlayerDataStruct.PlayerCharacterName", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 37, kind: 5, elem_size: 4, name: "MyPlayerDataStruct.PlayerSpawnRegionIndex", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 38, kind: 5, elem_size: 4, name: "MyPlayerDataStruct.LastPinCodeUsed", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 39, kind: 2, elem_size: 2, name: "MyPlayerDataStruct.CharacterStatusComponent_ExtraCharacterLevel", prop_class: "UInt16Property", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 40, kind: 4, elem_size: 4, name: "MyPlayerDataStruct.CharacterStatusComponent_ExperiencePoints", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 41, kind: 5, elem_size: 4, name: "MyPlayerDataStruct.PlayerState_TotalEngramPoints", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 42, kind: 5, elem_size: 4, name: "MyPlayerDataStruct.PlayerState_PurchasedEngramPoints", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 43, kind: 5, elem_size: 4, name: "MyPlayerDataStruct.CharacterStatusComponent_HighestExtraCharacterLevel", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 44, kind: 5, elem_size: 4, name: "MyPlayerDataStruct.CharacterStatusComponent_LastRespecAtExtraCharacterLevel", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 45, kind: 2, elem_size: 8, name: "MyPlayerDataStruct.CharacterStatusComponent_LastRespecUtcTimeSeconds", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 46, kind: 0, elem_size: 4, name: "MyPlayerDataStruct", prop_class: "ArrayProperty", detail: "UInt32Property", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "UInt32Property", array_inner_detail: "-", array_inner_size: 4 },
    StockRepCmd { handle: 47, kind: 0, elem_size: 8, name: "MyPlayerDataStruct_1", prop_class: "ArrayProperty", detail: "NameProperty", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "NameProperty", array_inner_detail: "-", array_inner_size: 8 },
    StockRepCmd { handle: 48, kind: 5, elem_size: 4, name: "MyPlayerDataStruct.NumPersonalDinos", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 49, kind: 5, elem_size: 4, name: "MyPlayerDataStruct.TribeId", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 50, kind: 0, elem_size: 4, name: "MyPlayerDataStruct_2", prop_class: "ArrayProperty", detail: "IntProperty", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "IntProperty", array_inner_detail: "-", array_inner_size: 4 },
    StockRepCmd { handle: 51, kind: 4, elem_size: 4, name: "MyPlayerDataStruct.NumOfDeaths", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 52, kind: 5, elem_size: 4, name: "MyPlayerDataStruct.SpawnDayNumber", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 53, kind: 4, elem_size: 4, name: "MyPlayerDataStruct.SpawnDayTime", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 54, kind: 8, elem_size: 8, name: "DefaultItemSlotClasses", prop_class: "ClassProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 55, kind: 8, elem_size: 8, name: "DefaultItemSlotClasses[1]", prop_class: "ClassProperty", detail: "-", array_index: 1, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 56, kind: 8, elem_size: 8, name: "DefaultItemSlotClasses[2]", prop_class: "ClassProperty", detail: "-", array_index: 2, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 57, kind: 8, elem_size: 8, name: "DefaultItemSlotClasses[3]", prop_class: "ClassProperty", detail: "-", array_index: 3, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 58, kind: 8, elem_size: 8, name: "DefaultItemSlotClasses[4]", prop_class: "ClassProperty", detail: "-", array_index: 4, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 59, kind: 8, elem_size: 8, name: "DefaultItemSlotClasses[5]", prop_class: "ClassProperty", detail: "-", array_index: 5, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 60, kind: 8, elem_size: 8, name: "DefaultItemSlotClasses[6]", prop_class: "ClassProperty", detail: "-", array_index: 6, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 61, kind: 8, elem_size: 8, name: "DefaultItemSlotClasses[7]", prop_class: "ClassProperty", detail: "-", array_index: 7, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 62, kind: 8, elem_size: 8, name: "DefaultItemSlotClasses[8]", prop_class: "ClassProperty", detail: "-", array_index: 8, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 63, kind: 8, elem_size: 8, name: "DefaultItemSlotClasses[9]", prop_class: "ClassProperty", detail: "-", array_index: 9, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 64, kind: 6, elem_size: 1, name: "DefaultItemSlotEngrams", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 65, kind: 6, elem_size: 1, name: "DefaultItemSlotEngrams[1]", prop_class: "ByteProperty", detail: "-", array_index: 1, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 66, kind: 6, elem_size: 1, name: "DefaultItemSlotEngrams[2]", prop_class: "ByteProperty", detail: "-", array_index: 2, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 67, kind: 6, elem_size: 1, name: "DefaultItemSlotEngrams[3]", prop_class: "ByteProperty", detail: "-", array_index: 3, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 68, kind: 6, elem_size: 1, name: "DefaultItemSlotEngrams[4]", prop_class: "ByteProperty", detail: "-", array_index: 4, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 69, kind: 6, elem_size: 1, name: "DefaultItemSlotEngrams[5]", prop_class: "ByteProperty", detail: "-", array_index: 5, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 70, kind: 6, elem_size: 1, name: "DefaultItemSlotEngrams[6]", prop_class: "ByteProperty", detail: "-", array_index: 6, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 71, kind: 6, elem_size: 1, name: "DefaultItemSlotEngrams[7]", prop_class: "ByteProperty", detail: "-", array_index: 7, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 72, kind: 6, elem_size: 1, name: "DefaultItemSlotEngrams[8]", prop_class: "ByteProperty", detail: "-", array_index: 8, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 73, kind: 6, elem_size: 1, name: "DefaultItemSlotEngrams[9]", prop_class: "ByteProperty", detail: "-", array_index: 9, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 74, kind: 19, elem_size: 16, name: "MyTribeData.TribeName", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 75, kind: 2, elem_size: 8, name: "MyTribeData.LastNameChangeTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 76, kind: 9, elem_size: 4, name: "MyTribeData.OwnerPlayerDataID", prop_class: "UInt32Property", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 77, kind: 5, elem_size: 4, name: "MyTribeData.TribeId", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 78, kind: 0, elem_size: 16, name: "MyTribeData", prop_class: "ArrayProperty", detail: "StrProperty", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "StrProperty", array_inner_detail: "-", array_inner_size: 16 },
    StockRepCmd { handle: 79, kind: 0, elem_size: 4, name: "MyTribeData_1", prop_class: "ArrayProperty", detail: "UInt32Property", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "UInt32Property", array_inner_detail: "-", array_inner_size: 4 },
    StockRepCmd { handle: 80, kind: 0, elem_size: 1, name: "MyTribeData_2", prop_class: "ArrayProperty", detail: "ByteProperty", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "ByteProperty", array_inner_detail: "-", array_inner_size: 1 },
    StockRepCmd { handle: 81, kind: 0, elem_size: 8, name: "MyTribeData_3", prop_class: "ArrayProperty", detail: "DoubleProperty", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "DoubleProperty", array_inner_detail: "-", array_inner_size: 8 },
    StockRepCmd { handle: 82, kind: 0, elem_size: 4, name: "MyTribeData_4", prop_class: "ArrayProperty", detail: "UInt32Property", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "UInt32Property", array_inner_detail: "-", array_inner_size: 4 },
    StockRepCmd { handle: 83, kind: 0, elem_size: 72, name: "MyTribeData_5", prop_class: "ArrayProperty", detail: "StructProperty(TribeAlliance)", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "StructProperty", array_inner_detail: "FlattenedStruct(11)", array_inner_size: 72 },
    StockRepCmd { handle: 84, kind: 3, elem_size: 1, name: "MyTribeData.bSetGovernment", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 85, kind: 5, elem_size: 4, name: "MyTribeData.TribeGovern_PINCode", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 86, kind: 5, elem_size: 4, name: "MyTribeData.TribeGovern_DinoOwnership", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 87, kind: 5, elem_size: 4, name: "MyTribeData.TribeGovern_StructureOwnership", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 88, kind: 5, elem_size: 4, name: "MyTribeData.TribeGovern_DinoTaming", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 89, kind: 5, elem_size: 4, name: "MyTribeData.TribeGovern_DinoUnclaimAdminOnly", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 90, kind: 0, elem_size: 48, name: "MyTribeData_6", prop_class: "ArrayProperty", detail: "StructProperty(TribeWar)", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "StructProperty", array_inner_detail: "FlattenedStruct(8)", array_inner_size: 48 },
    StockRepCmd { handle: 91, kind: 0, elem_size: 40, name: "MyTribeData_7", prop_class: "ArrayProperty", detail: "StructProperty(TribeRankGroup)", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "StructProperty", array_inner_detail: "FlattenedStruct(25)", array_inner_size: 40 },
    StockRepCmd { handle: 92, kind: 5, elem_size: 4, name: "MyTribeData.NumTribeDinos", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 93, kind: 2, elem_size: 8, name: "MyTribeData.LastMergedTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 94, kind: 5, elem_size: 4, name: "TotalEngramPoints", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 95, kind: 5, elem_size: 4, name: "FreeEngramPoints", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 96, kind: 0, elem_size: 8, name: "EngramItemBlueprints", prop_class: "ArrayProperty", detail: "ClassProperty", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "ClassProperty", array_inner_detail: "-", array_inner_size: 8 },
    StockRepCmd { handle: 97, kind: 2, elem_size: 8, name: "NextAllowedRespawnTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 98, kind: 2, elem_size: 8, name: "LastFlexPipeRefreshConnectionsNetworkTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 99, kind: 2, elem_size: 8, name: "NextAllowTurretCopySettingsTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
];
const SHOOTER_PLAYER_STATE_RPCS: &[StockRpcSpec] = &[
    StockRpcSpec { field_net_index: 81, name: "ServerRequestApplyEngramPoints", owner_class: "/Script/ShooterGame.ShooterPlayerState", flags: 0x00220cc0, params: RPC_PARAMS_SERVERREQUESTAPPLYENGRAMPOINTS },
    StockRpcSpec { field_net_index: 83, name: "ServerRequestCreateNewTribe", owner_class: "/Script/ShooterGame.ShooterPlayerState", flags: 0x00220cc0, params: RPC_PARAMS_SERVERREQUESTCREATENEWTRIBE },
    StockRpcSpec { field_net_index: 85, name: "ServerRequestDinoOrderGroups", owner_class: "/Script/ShooterGame.ShooterPlayerState", flags: 0x00220cc0, params: RPC_PARAMS_SERVERREQUESTDINOORDERGROUPS },
    StockRpcSpec { field_net_index: 87, name: "ServerRequestLeaveTribe", owner_class: "/Script/ShooterGame.ShooterPlayerState", flags: 0x00220cc0, params: RPC_PARAMS_SERVERREQUESTLEAVETRIBE },
];
pub const SHOOTER_PLAYER_STATE: StockClassSpec = StockClassSpec {
    short_name: "ShooterPlayerState",
    class_path: "/Script/ShooterGame.ShooterPlayerState",
    super_class: Some("/Script/Engine.PlayerState"),
    fields_base: 40,
    field_count: 66,
    max_field_index: 106,
    cmds: SHOOTER_PLAYER_STATE_CMDS,
    rpcs: SHOOTER_PLAYER_STATE_RPCS,
};

const SHOOTER_CHARACTER_CMDS: &[StockRepCmd] = &[
    StockRepCmd { handle: 1, kind: 3, elem_size: 1, name: "bHidden", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 2, kind: 3, elem_size: 1, name: "bTearOff", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 3, kind: 3, elem_size: 1, name: "bReplicateMovement", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 4, kind: 6, elem_size: 1, name: "RemoteRole", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 5, kind: 8, elem_size: 8, name: "Owner", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 6, kind: 15, elem_size: 52, name: "ReplicatedMovement", prop_class: "StructProperty", detail: "RepMovement", array_index: 0, condition: 6, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 7, kind: 8, elem_size: 8, name: "AttachmentReplication.AttachParent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 8, kind: 13, elem_size: 12, name: "AttachmentReplication.LocationOffset", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 9, kind: 13, elem_size: 12, name: "AttachmentReplication.RelativeScale3D", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 10, kind: 11, elem_size: 12, name: "AttachmentReplication.RotationOffset", prop_class: "StructProperty", detail: "Rotator", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 11, kind: 7, elem_size: 8, name: "AttachmentReplication.AttachSocket", prop_class: "NameProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 12, kind: 8, elem_size: 8, name: "AttachmentReplication.AttachComponent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 13, kind: 6, elem_size: 1, name: "Role", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 14, kind: 3, elem_size: 1, name: "bCanBeDamaged", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 15, kind: 5, elem_size: 4, name: "TargetingTeam", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 16, kind: 8, elem_size: 8, name: "Instigator", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 17, kind: 8, elem_size: 8, name: "PlayerState", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 18, kind: 6, elem_size: 1, name: "RemoteViewPitch", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 3, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 19, kind: 8, elem_size: 8, name: "Controller", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 20, kind: 8, elem_size: 8, name: "TetherActor", prop_class: "WeakObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 21, kind: 4, elem_size: 4, name: "TetherRadius", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 22, kind: 4, elem_size: 4, name: "TetherHeight", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 23, kind: 8, elem_size: 8, name: "ReplicatedBasedMovement.MovementBase", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 4, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 24, kind: 7, elem_size: 8, name: "ReplicatedBasedMovement.BoneName", prop_class: "NameProperty", detail: "-", array_index: 0, condition: 4, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 25, kind: 13, elem_size: 12, name: "ReplicatedBasedMovement.Location", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 4, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 26, kind: 11, elem_size: 12, name: "ReplicatedBasedMovement.Rotation", prop_class: "StructProperty", detail: "Rotator", array_index: 0, condition: 4, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 27, kind: 3, elem_size: 1, name: "ReplicatedBasedMovement.bServerHasBaseComponent", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 4, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 28, kind: 3, elem_size: 1, name: "ReplicatedBasedMovement.bRelativeRotation", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 4, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 29, kind: 3, elem_size: 1, name: "ReplicatedBasedMovement.bServerHasVelocity", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 4, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 30, kind: 6, elem_size: 1, name: "ReplicatedMovementMode", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 4, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 31, kind: 3, elem_size: 1, name: "bIsProne", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 4, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 32, kind: 3, elem_size: 1, name: "bIsCrouched", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 4, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 33, kind: 4, elem_size: 4, name: "JumpMaxHoldTime", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 34, kind: 25, elem_size: 12, name: "LastMovementDesiredRotation", prop_class: "StructProperty", detail: "Rotator_NetQuantizeSmartPitch", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 35, kind: 8, elem_size: 8, name: "RepRootMotion.AnimMontage", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 36, kind: 4, elem_size: 4, name: "RepRootMotion.Position", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 37, kind: 17, elem_size: 12, name: "RepRootMotion.Location", prop_class: "StructProperty", detail: "Vector_NetQuantize10", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 38, kind: 11, elem_size: 12, name: "RepRootMotion.Rotation", prop_class: "StructProperty", detail: "Rotator", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 39, kind: 8, elem_size: 8, name: "RepRootMotion.MovementBase", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 40, kind: 7, elem_size: 8, name: "RepRootMotion.MovementBaseBoneName", prop_class: "NameProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 41, kind: 3, elem_size: 1, name: "RepRootMotion.bRelativePosition", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 42, kind: 3, elem_size: 1, name: "RepRootMotion.bRelativeRotation", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 43, kind: 19, elem_size: 16, name: "TribeName", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 0, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 44, kind: 8, elem_size: 8, name: "DraggedCharacter", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 45, kind: 8, elem_size: 8, name: "DraggingCharacter", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 46, kind: 3, elem_size: 1, name: "bIsBeingDragged", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 47, kind: 3, elem_size: 1, name: "bIsDragging", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 48, kind: 3, elem_size: 1, name: "bIsDraggingWithGrapHook", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 49, kind: 3, elem_size: 1, name: "bIsSleeping", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 50, kind: 3, elem_size: 1, name: "bRemoteRunning", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 4, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 51, kind: 3, elem_size: 1, name: "bCanIgnoreWater", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 52, kind: 3, elem_size: 1, name: "bIsDead", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 53, kind: 3, elem_size: 1, name: "bIsImmobilized", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 54, kind: 3, elem_size: 1, name: "bHasDynamicBase", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 55, kind: 3, elem_size: 1, name: "bReadyToPoop", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 56, kind: 3, elem_size: 1, name: "bIsAtMaxInventoryItems", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 57, kind: 4, elem_size: 4, name: "ReplicatedCurrentHealth", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 58, kind: 4, elem_size: 4, name: "ReplicatedMaxHealth", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 59, kind: 4, elem_size: 4, name: "ReplicatedCurrentTorpor", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 60, kind: 4, elem_size: 4, name: "ReplicatedMaxTorpor", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 61, kind: 3, elem_size: 1, name: "bSleepingDisableRagdoll", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 62, kind: 4, elem_size: 4, name: "ServerTargetCarriedYaw", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 63, kind: 8, elem_size: 8, name: "NetDynamicMusicSound", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 64, kind: 8, elem_size: 8, name: "MountedDino", prop_class: "WeakObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 65, kind: 0, elem_size: 12, name: "ReplicatedRagdollPositions", prop_class: "ArrayProperty", detail: "StructProperty(Vector_NetQuantize)", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "StructProperty", array_inner_detail: "Vector_NetQuantize", array_inner_size: 12 },
    StockRepCmd { handle: 66, kind: 0, elem_size: 12, name: "ReplicatedRagdollRotations", prop_class: "ArrayProperty", detail: "StructProperty(Rotator_NetQuantize)", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "StructProperty", array_inner_detail: "Rotator_NetQuantize", array_inner_size: 12 },
    StockRepCmd { handle: 67, kind: 2, elem_size: 8, name: "CorpseDestructionTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 68, kind: 8, elem_size: 8, name: "PaintingComponent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 69, kind: 6, elem_size: 1, name: "TribeGroupInventoryRank", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 70, kind: 3, elem_size: 1, name: "bUnderwaterWalkingToggledOn", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 71, kind: 3, elem_size: 1, name: "bUnderwaterWalkingEnabled", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 72, kind: 4, elem_size: 4, name: "CurrentWaterPressureAcclimation", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 73, kind: 5, elem_size: 4, name: "CurrentWaterPressureZone", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 74, kind: 19, elem_size: 16, name: "VivoxUsername", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 75, kind: 9, elem_size: 4, name: "CurrentVoiceModeAsUInt32", prop_class: "UInt32Property", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 76, kind: 9, elem_size: 4, name: "VoiceModeForCullingTests", prop_class: "UInt32Property", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 77, kind: 3, elem_size: 1, name: "bIsTargeting", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 3, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 78, kind: 3, elem_size: 1, name: "bIsCrafting", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 79, kind: 3, elem_size: 1, name: "bIsClimbing", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 80, kind: 3, elem_size: 1, name: "bIsViewingInventory", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 81, kind: 3, elem_size: 1, name: "bUseAlternateFallBlendspace", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 82, kind: 3, elem_size: 1, name: "bPlaySpawnAnim", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 83, kind: 3, elem_size: 1, name: "bPlayFirstSpawnAnim", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 84, kind: 3, elem_size: 1, name: "bNoPhysics", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 85, kind: 19, elem_size: 16, name: "PlayerName", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 86, kind: 19, elem_size: 16, name: "PlatformProfileName", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 87, kind: 14, elem_size: 16, name: "PlatformProfileID", prop_class: "StructProperty", detail: "UniqueNetIdRepl", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 88, kind: 4, elem_size: 4, name: "ServerSeatedViewRotationYaw", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 89, kind: 4, elem_size: 4, name: "ServerSeatedViewRotationPitch", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 90, kind: 8, elem_size: 8, name: "CurrentWeapon", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 91, kind: 20, elem_size: 8, name: "LinkedPlayerDataID", prop_class: "UInt64Property", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 92, kind: 3, elem_size: 1, name: "bHatHidden", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 93, kind: 3, elem_size: 1, name: "bIsConnected", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 94, kind: 3, elem_size: 1, name: "bLockedToSeatingStructure", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 95, kind: 3, elem_size: 1, name: "bForceBuffAimOverride", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 96, kind: 3, elem_size: 1, name: "bPreventAllWeapons", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 97, kind: 4, elem_size: 4, name: "BodyColors.R", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 98, kind: 4, elem_size: 4, name: "BodyColors.G", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 99, kind: 4, elem_size: 4, name: "BodyColors.B", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 100, kind: 4, elem_size: 4, name: "BodyColors.A", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 101, kind: 4, elem_size: 4, name: "BodyColors.R[1]", prop_class: "FloatProperty", detail: "-", array_index: 1, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 102, kind: 4, elem_size: 4, name: "BodyColors.G[1]", prop_class: "FloatProperty", detail: "-", array_index: 1, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 103, kind: 4, elem_size: 4, name: "BodyColors.B[1]", prop_class: "FloatProperty", detail: "-", array_index: 1, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 104, kind: 4, elem_size: 4, name: "BodyColors.A[1]", prop_class: "FloatProperty", detail: "-", array_index: 1, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 105, kind: 4, elem_size: 4, name: "BodyColors.R[2]", prop_class: "FloatProperty", detail: "-", array_index: 2, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 106, kind: 4, elem_size: 4, name: "BodyColors.G[2]", prop_class: "FloatProperty", detail: "-", array_index: 2, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 107, kind: 4, elem_size: 4, name: "BodyColors.B[2]", prop_class: "FloatProperty", detail: "-", array_index: 2, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 108, kind: 4, elem_size: 4, name: "BodyColors.A[2]", prop_class: "FloatProperty", detail: "-", array_index: 2, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 109, kind: 4, elem_size: 4, name: "BodyColors.R[3]", prop_class: "FloatProperty", detail: "-", array_index: 3, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 110, kind: 4, elem_size: 4, name: "BodyColors.G[3]", prop_class: "FloatProperty", detail: "-", array_index: 3, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 111, kind: 4, elem_size: 4, name: "BodyColors.B[3]", prop_class: "FloatProperty", detail: "-", array_index: 3, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 112, kind: 4, elem_size: 4, name: "BodyColors.A[3]", prop_class: "FloatProperty", detail: "-", array_index: 3, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 113, kind: 6, elem_size: 1, name: "FacialHairIndex", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 114, kind: 6, elem_size: 1, name: "HeadHairIndex", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 115, kind: 4, elem_size: 4, name: "RawBoneModifiers", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 116, kind: 4, elem_size: 4, name: "RawBoneModifiers[1]", prop_class: "FloatProperty", detail: "-", array_index: 1, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 117, kind: 4, elem_size: 4, name: "RawBoneModifiers[2]", prop_class: "FloatProperty", detail: "-", array_index: 2, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 118, kind: 4, elem_size: 4, name: "RawBoneModifiers[3]", prop_class: "FloatProperty", detail: "-", array_index: 3, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 119, kind: 4, elem_size: 4, name: "RawBoneModifiers[4]", prop_class: "FloatProperty", detail: "-", array_index: 4, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 120, kind: 4, elem_size: 4, name: "RawBoneModifiers[5]", prop_class: "FloatProperty", detail: "-", array_index: 5, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 121, kind: 4, elem_size: 4, name: "RawBoneModifiers[6]", prop_class: "FloatProperty", detail: "-", array_index: 6, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 122, kind: 4, elem_size: 4, name: "RawBoneModifiers[7]", prop_class: "FloatProperty", detail: "-", array_index: 7, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 123, kind: 4, elem_size: 4, name: "RawBoneModifiers[8]", prop_class: "FloatProperty", detail: "-", array_index: 8, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 124, kind: 4, elem_size: 4, name: "RawBoneModifiers[9]", prop_class: "FloatProperty", detail: "-", array_index: 9, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 125, kind: 4, elem_size: 4, name: "RawBoneModifiers[10]", prop_class: "FloatProperty", detail: "-", array_index: 10, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 126, kind: 4, elem_size: 4, name: "RawBoneModifiers[11]", prop_class: "FloatProperty", detail: "-", array_index: 11, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 127, kind: 4, elem_size: 4, name: "RawBoneModifiers[12]", prop_class: "FloatProperty", detail: "-", array_index: 12, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 128, kind: 4, elem_size: 4, name: "RawBoneModifiers[13]", prop_class: "FloatProperty", detail: "-", array_index: 13, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 129, kind: 4, elem_size: 4, name: "RawBoneModifiers[14]", prop_class: "FloatProperty", detail: "-", array_index: 14, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 130, kind: 4, elem_size: 4, name: "RawBoneModifiers[15]", prop_class: "FloatProperty", detail: "-", array_index: 15, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 131, kind: 4, elem_size: 4, name: "RawBoneModifiers[16]", prop_class: "FloatProperty", detail: "-", array_index: 16, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 132, kind: 4, elem_size: 4, name: "RawBoneModifiers[17]", prop_class: "FloatProperty", detail: "-", array_index: 17, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 133, kind: 4, elem_size: 4, name: "RawBoneModifiers[18]", prop_class: "FloatProperty", detail: "-", array_index: 18, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 134, kind: 4, elem_size: 4, name: "RawBoneModifiers[19]", prop_class: "FloatProperty", detail: "-", array_index: 19, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 135, kind: 4, elem_size: 4, name: "RawBoneModifiers[20]", prop_class: "FloatProperty", detail: "-", array_index: 20, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 136, kind: 4, elem_size: 4, name: "RawBoneModifiers[21]", prop_class: "FloatProperty", detail: "-", array_index: 21, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 137, kind: 9, elem_size: 4, name: "UniqueNetIdTypeHash", prop_class: "UInt32Property", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 138, kind: 3, elem_size: 1, name: "bIsServerAdmin", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 139, kind: 6, elem_size: 1, name: "PlayerBadgeGroup", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 140, kind: 4, elem_size: 4, name: "PercentOfFullFacialHairGrowth", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 141, kind: 4, elem_size: 4, name: "PercentOfFullHeadHairGrowth", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 142, kind: 4, elem_size: 4, name: "ReplicatedWeight", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 143, kind: 2, elem_size: 8, name: "LocalDiedAtTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 144, kind: 2, elem_size: 8, name: "UploadEarliestValidTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 145, kind: 5, elem_size: 4, name: "PlayerHexagonCount", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 146, kind: 4, elem_size: 4, name: "MerpersonAttribute", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
];
const SHOOTER_CHARACTER_RPCS: &[StockRpcSpec] = &[
    StockRpcSpec { field_net_index: 121, name: "ServerSetRunning", owner_class: "/Script/ShooterGame.PrimalCharacter", flags: 0x00280cc0, params: RPC_PARAMS_SERVERSETRUNNING },
    StockRpcSpec { field_net_index: 146, name: "ClientPlayHarvestAnim", owner_class: "/Script/ShooterGame.ShooterCharacter", flags: 0x01020cc0, params: RPC_PARAMS_CLIENTPLAYHARVESTANIM },
    StockRpcSpec { field_net_index: 178, name: "ServerClearSwitchingWeapon", owner_class: "/Script/ShooterGame.ShooterCharacter", flags: 0x00220cc0, params: RPC_PARAMS_SERVERCLEARSWITCHINGWEAPON },
];
pub const SHOOTER_CHARACTER: StockClassSpec = StockClassSpec {
    short_name: "ShooterCharacter",
    class_path: "/Script/ShooterGame.ShooterCharacter",
    super_class: Some("/Script/ShooterGame.PrimalCharacter"),
    fields_base: 126,
    field_count: 82,
    max_field_index: 208,
    cmds: SHOOTER_CHARACTER_CMDS,
    rpcs: SHOOTER_CHARACTER_RPCS,
};

const PRIMAL_DINO_CHARACTER_CMDS: &[StockRepCmd] = &[
    StockRepCmd { handle: 1, kind: 3, elem_size: 1, name: "bHidden", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 2, kind: 3, elem_size: 1, name: "bTearOff", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 3, kind: 3, elem_size: 1, name: "bReplicateMovement", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 4, kind: 6, elem_size: 1, name: "RemoteRole", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 5, kind: 8, elem_size: 8, name: "Owner", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 6, kind: 15, elem_size: 52, name: "ReplicatedMovement", prop_class: "StructProperty", detail: "RepMovement", array_index: 0, condition: 6, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 7, kind: 8, elem_size: 8, name: "AttachmentReplication.AttachParent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 8, kind: 13, elem_size: 12, name: "AttachmentReplication.LocationOffset", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 9, kind: 13, elem_size: 12, name: "AttachmentReplication.RelativeScale3D", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 10, kind: 11, elem_size: 12, name: "AttachmentReplication.RotationOffset", prop_class: "StructProperty", detail: "Rotator", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 11, kind: 7, elem_size: 8, name: "AttachmentReplication.AttachSocket", prop_class: "NameProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 12, kind: 8, elem_size: 8, name: "AttachmentReplication.AttachComponent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 13, kind: 6, elem_size: 1, name: "Role", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 14, kind: 3, elem_size: 1, name: "bCanBeDamaged", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 15, kind: 5, elem_size: 4, name: "TargetingTeam", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 16, kind: 8, elem_size: 8, name: "Instigator", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 17, kind: 8, elem_size: 8, name: "PlayerState", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 18, kind: 6, elem_size: 1, name: "RemoteViewPitch", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 3, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 19, kind: 8, elem_size: 8, name: "Controller", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 20, kind: 8, elem_size: 8, name: "TetherActor", prop_class: "WeakObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 21, kind: 4, elem_size: 4, name: "TetherRadius", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 22, kind: 4, elem_size: 4, name: "TetherHeight", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 23, kind: 8, elem_size: 8, name: "ReplicatedBasedMovement.MovementBase", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 4, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 24, kind: 7, elem_size: 8, name: "ReplicatedBasedMovement.BoneName", prop_class: "NameProperty", detail: "-", array_index: 0, condition: 4, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 25, kind: 13, elem_size: 12, name: "ReplicatedBasedMovement.Location", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 4, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 26, kind: 11, elem_size: 12, name: "ReplicatedBasedMovement.Rotation", prop_class: "StructProperty", detail: "Rotator", array_index: 0, condition: 4, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 27, kind: 3, elem_size: 1, name: "ReplicatedBasedMovement.bServerHasBaseComponent", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 4, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 28, kind: 3, elem_size: 1, name: "ReplicatedBasedMovement.bRelativeRotation", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 4, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 29, kind: 3, elem_size: 1, name: "ReplicatedBasedMovement.bServerHasVelocity", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 4, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 30, kind: 6, elem_size: 1, name: "ReplicatedMovementMode", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 4, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 31, kind: 3, elem_size: 1, name: "bIsProne", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 32, kind: 3, elem_size: 1, name: "bIsCrouched", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 33, kind: 4, elem_size: 4, name: "JumpMaxHoldTime", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 34, kind: 25, elem_size: 12, name: "LastMovementDesiredRotation", prop_class: "StructProperty", detail: "Rotator_NetQuantizeSmartPitch", array_index: 0, condition: 4, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 35, kind: 8, elem_size: 8, name: "RepRootMotion.AnimMontage", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 36, kind: 4, elem_size: 4, name: "RepRootMotion.Position", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 37, kind: 17, elem_size: 12, name: "RepRootMotion.Location", prop_class: "StructProperty", detail: "Vector_NetQuantize10", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 38, kind: 11, elem_size: 12, name: "RepRootMotion.Rotation", prop_class: "StructProperty", detail: "Rotator", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 39, kind: 8, elem_size: 8, name: "RepRootMotion.MovementBase", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 40, kind: 7, elem_size: 8, name: "RepRootMotion.MovementBaseBoneName", prop_class: "NameProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 41, kind: 3, elem_size: 1, name: "RepRootMotion.bRelativePosition", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 42, kind: 3, elem_size: 1, name: "RepRootMotion.bRelativeRotation", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 43, kind: 19, elem_size: 16, name: "TribeName", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 0, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 44, kind: 8, elem_size: 8, name: "DraggedCharacter", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 45, kind: 8, elem_size: 8, name: "DraggingCharacter", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 46, kind: 3, elem_size: 1, name: "bIsBeingDragged", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 47, kind: 3, elem_size: 1, name: "bIsDragging", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 48, kind: 3, elem_size: 1, name: "bIsDraggingWithGrapHook", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 49, kind: 3, elem_size: 1, name: "bIsSleeping", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 50, kind: 3, elem_size: 1, name: "bRemoteRunning", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 51, kind: 3, elem_size: 1, name: "bCanIgnoreWater", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 52, kind: 3, elem_size: 1, name: "bIsDead", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 53, kind: 3, elem_size: 1, name: "bIsImmobilized", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 54, kind: 3, elem_size: 1, name: "bHasDynamicBase", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 55, kind: 3, elem_size: 1, name: "bReadyToPoop", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 56, kind: 3, elem_size: 1, name: "bIsAtMaxInventoryItems", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 57, kind: 4, elem_size: 4, name: "ReplicatedCurrentHealth", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 58, kind: 4, elem_size: 4, name: "ReplicatedMaxHealth", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 59, kind: 4, elem_size: 4, name: "ReplicatedCurrentTorpor", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 60, kind: 4, elem_size: 4, name: "ReplicatedMaxTorpor", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 61, kind: 3, elem_size: 1, name: "bSleepingDisableRagdoll", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 62, kind: 4, elem_size: 4, name: "ServerTargetCarriedYaw", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 63, kind: 8, elem_size: 8, name: "NetDynamicMusicSound", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 64, kind: 8, elem_size: 8, name: "MountedDino", prop_class: "WeakObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 65, kind: 0, elem_size: 12, name: "ReplicatedRagdollPositions", prop_class: "ArrayProperty", detail: "StructProperty(Vector_NetQuantize)", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "StructProperty", array_inner_detail: "Vector_NetQuantize", array_inner_size: 12 },
    StockRepCmd { handle: 66, kind: 0, elem_size: 12, name: "ReplicatedRagdollRotations", prop_class: "ArrayProperty", detail: "StructProperty(Rotator_NetQuantize)", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "StructProperty", array_inner_detail: "Rotator_NetQuantize", array_inner_size: 12 },
    StockRepCmd { handle: 67, kind: 2, elem_size: 8, name: "CorpseDestructionTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 68, kind: 8, elem_size: 8, name: "PaintingComponent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 69, kind: 6, elem_size: 1, name: "TribeGroupInventoryRank", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 70, kind: 3, elem_size: 1, name: "bUnderwaterWalkingToggledOn", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 71, kind: 3, elem_size: 1, name: "bUnderwaterWalkingEnabled", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 72, kind: 4, elem_size: 4, name: "CurrentWaterPressureAcclimation", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 73, kind: 5, elem_size: 4, name: "CurrentWaterPressureZone", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 74, kind: 19, elem_size: 16, name: "TamerString", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 0, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 75, kind: 19, elem_size: 16, name: "TamedName", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 0, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 76, kind: 8, elem_size: 8, name: "Rider", prop_class: "WeakObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 77, kind: 8, elem_size: 8, name: "SaddleItemClass", prop_class: "ClassProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 78, kind: 8, elem_size: 8, name: "CarriedCharacter", prop_class: "WeakObjectProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 79, kind: 0, elem_size: 8, name: "PassengerPerSeat", prop_class: "ArrayProperty", detail: "WeakObjectProperty", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "WeakObjectProperty", array_inner_detail: "-", array_inner_size: 8 },
    StockRepCmd { handle: 80, kind: 3, elem_size: 1, name: "bIsFlying", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 81, kind: 3, elem_size: 1, name: "bIsWakingTame", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 82, kind: 3, elem_size: 1, name: "bIsCharging", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 83, kind: 3, elem_size: 1, name: "bCheatForceTameRide", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 84, kind: 3, elem_size: 1, name: "bIsFemale", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 85, kind: 3, elem_size: 1, name: "bEnableTamedMating", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 86, kind: 3, elem_size: 1, name: "bCollectVictimItems", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 87, kind: 3, elem_size: 1, name: "bEnableTamedWandering", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 88, kind: 3, elem_size: 1, name: "bTamingHasFood", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 89, kind: 3, elem_size: 1, name: "bReachedMaxStructures", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 90, kind: 3, elem_size: 1, name: "bIsRepairing", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 91, kind: 3, elem_size: 1, name: "bIsBaby", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 92, kind: 3, elem_size: 1, name: "bBonesHidden", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 93, kind: 3, elem_size: 1, name: "bEggBoosted", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 94, kind: 3, elem_size: 1, name: "bIsHeldJumpSlowFalling", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 95, kind: 3, elem_size: 1, name: "bIsNursing", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 96, kind: 3, elem_size: 1, name: "bIsImprinting", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 97, kind: 4, elem_size: 4, name: "BabyGestationProgress", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 98, kind: 4, elem_size: 4, name: "BabyAge", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 99, kind: 6, elem_size: 1, name: "ColorSetIndices", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 100, kind: 6, elem_size: 1, name: "ColorSetIndices[1]", prop_class: "ByteProperty", detail: "-", array_index: 1, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 101, kind: 6, elem_size: 1, name: "ColorSetIndices[2]", prop_class: "ByteProperty", detail: "-", array_index: 2, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 102, kind: 6, elem_size: 1, name: "ColorSetIndices[3]", prop_class: "ByteProperty", detail: "-", array_index: 3, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 103, kind: 6, elem_size: 1, name: "ColorSetIndices[4]", prop_class: "ByteProperty", detail: "-", array_index: 4, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 104, kind: 6, elem_size: 1, name: "ColorSetIndices[5]", prop_class: "ByteProperty", detail: "-", array_index: 5, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 105, kind: 8, elem_size: 8, name: "Target", prop_class: "WeakObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 106, kind: 8, elem_size: 8, name: "TamedFollowTarget", prop_class: "WeakObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 107, kind: 8, elem_size: 8, name: "TamedLandTarget", prop_class: "WeakObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 108, kind: 4, elem_size: 4, name: "RequiredTameAffinity", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 109, kind: 6, elem_size: 1, name: "TamedAITargetingRange", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 110, kind: 4, elem_size: 4, name: "CurrentTameAffinity", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 111, kind: 4, elem_size: 4, name: "TameIneffectivenessModifier", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 112, kind: 5, elem_size: 4, name: "TamingTeamID", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 113, kind: 5, elem_size: 4, name: "OwningPlayerID", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 114, kind: 19, elem_size: 16, name: "OwningPlayerName", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 0, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 115, kind: 9, elem_size: 4, name: "DinoID1", prop_class: "UInt32Property", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 116, kind: 9, elem_size: 4, name: "DinoID2", prop_class: "UInt32Property", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 117, kind: 5, elem_size: 4, name: "TamedAggressionLevel", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 118, kind: 2, elem_size: 8, name: "LastInAllyRangeTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 119, kind: 8, elem_size: 8, name: "AttackMyTargetForPlayerController", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 120, kind: 8, elem_size: 8, name: "SaddleStruct.Saddle", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 121, kind: 8, elem_size: 8, name: "SaddleStruct.SkeletalMesh", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 122, kind: 9, elem_size: 4, name: "SaddleStruct.ItemID1", prop_class: "UInt32Property", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 123, kind: 9, elem_size: 4, name: "SaddleStruct.ItemID2", prop_class: "UInt32Property", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 124, kind: 3, elem_size: 1, name: "SaddleStruct.bJustRemoved", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 125, kind: 7, elem_size: 8, name: "RiderSocketName", prop_class: "NameProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 126, kind: 2, elem_size: 8, name: "NextAllowedMatingTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 127, kind: 4, elem_size: 4, name: "MatingProgress", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 128, kind: 2, elem_size: 8, name: "LastMatingNotificationTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 129, kind: 8, elem_size: 8, name: "MatingWithDino", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 130, kind: 5, elem_size: 4, name: "GangCount", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 131, kind: 4, elem_size: 4, name: "WildRandomScale", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 132, kind: 3, elem_size: 1, name: "bAllowPublicSeating", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 133, kind: 6, elem_size: 1, name: "TribeGroupPetOrderingRank", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 134, kind: 6, elem_size: 1, name: "TribeGroupPetRidingRank", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 135, kind: 6, elem_size: 1, name: "FollowStoppingDistance", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 136, kind: 19, elem_size: 16, name: "ImprinterName", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 137, kind: 20, elem_size: 8, name: "ImprinterPlayerDataID", prop_class: "UInt64Property", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 138, kind: 2, elem_size: 8, name: "BabyNextCuddleTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 139, kind: 6, elem_size: 1, name: "BabyCuddleType", prop_class: "ByteProperty", detail: "5:EBabyCuddleType", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 140, kind: 8, elem_size: 8, name: "BabyCuddleFood", prop_class: "ClassProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 141, kind: 3, elem_size: 1, name: "bTamedAIAllowSpecialAttacks", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 142, kind: 3, elem_size: 1, name: "bIgnoreAllWhistles", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 143, kind: 3, elem_size: 1, name: "bNeutered", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 144, kind: 3, elem_size: 1, name: "bDisableHarvesting", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 145, kind: 3, elem_size: 1, name: "bIsCloneDino", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 146, kind: 3, elem_size: 1, name: "bIsInTurretMode", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 147, kind: 3, elem_size: 1, name: "bIgnoreAllyLook", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 148, kind: 3, elem_size: 1, name: "bOnlyTargetConscious", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 149, kind: 3, elem_size: 1, name: "bPassiveFlee", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 150, kind: 3, elem_size: 1, name: "bIsLatched", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 151, kind: 3, elem_size: 1, name: "bIsLatchedDownward", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 152, kind: 3, elem_size: 1, name: "bIsLatching", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 153, kind: 3, elem_size: 1, name: "bRotateToFaceLatchingObject", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 154, kind: 3, elem_size: 1, name: "bIsTemporaryMissionDino", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 155, kind: 3, elem_size: 1, name: "bIsHordeDino", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 156, kind: 3, elem_size: 1, name: "bForcePreventInventoryAccess", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 157, kind: 25, elem_size: 12, name: "LastMovementDesiredRotation_MountedWeaponry", prop_class: "StructProperty", detail: "Rotator_NetQuantizeSmartPitch", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 158, kind: 2, elem_size: 8, name: "DinoDownloadedAtTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 159, kind: 19, elem_size: 16, name: "UploadedFromServerName", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 160, kind: 2, elem_size: 8, name: "UploadEarliestValidTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 161, kind: 5, elem_size: 4, name: "CustomReplicatedData", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 162, kind: 2, elem_size: 8, name: "NextAllowedBedUseTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 163, kind: 3, elem_size: 1, name: "MutagenApplied", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 164, kind: 3, elem_size: 1, name: "bForceDisableClientGravitySim", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 165, kind: 3, elem_size: 1, name: "bHasPlayerController", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
];
const PRIMAL_DINO_CHARACTER_RPCS: &[StockRpcSpec] = &[
    StockRpcSpec { field_net_index: 121, name: "ServerSetRunning", owner_class: "/Script/ShooterGame.PrimalCharacter", flags: 0x00280cc0, params: RPC_PARAMS_SERVERSETRUNNING },
    StockRpcSpec { field_net_index: 214, name: "ServerClearRider", owner_class: "/Script/ShooterGame.PrimalDinoCharacter", flags: 0x00220cc0, params: RPC_PARAMS_SERVERCLEARRIDER },
];
pub const PRIMAL_DINO_CHARACTER: StockClassSpec = StockClassSpec {
    short_name: "PrimalDinoCharacter",
    class_path: "/Script/ShooterGame.PrimalDinoCharacter",
    super_class: Some("/Script/ShooterGame.PrimalCharacter"),
    fields_base: 126,
    field_count: 117,
    max_field_index: 243,
    cmds: PRIMAL_DINO_CHARACTER_CMDS,
    rpcs: PRIMAL_DINO_CHARACTER_RPCS,
};

const PRIMAL_STRUCTURE_CMDS: &[StockRepCmd] = &[
    StockRepCmd { handle: 1, kind: 3, elem_size: 1, name: "bHidden", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 2, kind: 3, elem_size: 1, name: "bTearOff", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 3, kind: 3, elem_size: 1, name: "bReplicateMovement", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 4, kind: 6, elem_size: 1, name: "RemoteRole", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 5, kind: 8, elem_size: 8, name: "Owner", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 6, kind: 15, elem_size: 52, name: "ReplicatedMovement", prop_class: "StructProperty", detail: "RepMovement", array_index: 0, condition: 6, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 7, kind: 8, elem_size: 8, name: "AttachmentReplication.AttachParent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 8, kind: 13, elem_size: 12, name: "AttachmentReplication.LocationOffset", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 9, kind: 13, elem_size: 12, name: "AttachmentReplication.RelativeScale3D", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 10, kind: 11, elem_size: 12, name: "AttachmentReplication.RotationOffset", prop_class: "StructProperty", detail: "Rotator", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 11, kind: 7, elem_size: 8, name: "AttachmentReplication.AttachSocket", prop_class: "NameProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 12, kind: 8, elem_size: 8, name: "AttachmentReplication.AttachComponent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 13, kind: 6, elem_size: 1, name: "Role", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 14, kind: 3, elem_size: 1, name: "bCanBeDamaged", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 15, kind: 5, elem_size: 4, name: "TargetingTeam", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 16, kind: 8, elem_size: 8, name: "Instigator", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 17, kind: 3, elem_size: 1, name: "bWithinPreventionVolume", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 18, kind: 4, elem_size: 4, name: "ReplicatedHealth", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 19, kind: 4, elem_size: 4, name: "MaxHealth", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 20, kind: 5, elem_size: 4, name: "CurrentVariant", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 21, kind: 3, elem_size: 1, name: "bIsRepairing", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 22, kind: 3, elem_size: 1, name: "UseBPOverrideTargetLocation", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 23, kind: 3, elem_size: 1, name: "bIsFoundation", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 24, kind: 3, elem_size: 1, name: "bUsingStructureColors", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 25, kind: 5, elem_size: 4, name: "OwningPlayerID", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 26, kind: 19, elem_size: 16, name: "OwningPlayerName", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 27, kind: 2, elem_size: 8, name: "LastInAllyRangeTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 28, kind: 0, elem_size: 4, name: "LinkedStructuresID", prop_class: "ArrayProperty", detail: "UInt32Property", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "UInt32Property", array_inner_detail: "-", array_inner_size: 4 },
    StockRepCmd { handle: 29, kind: 8, elem_size: 8, name: "PlacedOnFloorStructure", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 30, kind: 19, elem_size: 16, name: "OwnerName", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 31, kind: 2, elem_size: 2, name: "StructureColors", prop_class: "Int16Property", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 32, kind: 2, elem_size: 2, name: "StructureColors[1]", prop_class: "Int16Property", detail: "-", array_index: 1, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 33, kind: 2, elem_size: 2, name: "StructureColors[2]", prop_class: "Int16Property", detail: "-", array_index: 2, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 34, kind: 2, elem_size: 2, name: "StructureColors[3]", prop_class: "Int16Property", detail: "-", array_index: 3, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 35, kind: 2, elem_size: 2, name: "StructureColors[4]", prop_class: "Int16Property", detail: "-", array_index: 4, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 36, kind: 2, elem_size: 2, name: "StructureColors[5]", prop_class: "Int16Property", detail: "-", array_index: 5, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 37, kind: 8, elem_size: 8, name: "AttachedTo", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 38, kind: 9, elem_size: 4, name: "StructureID", prop_class: "UInt32Property", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 39, kind: 9, elem_size: 4, name: "AttachedToDinoID1", prop_class: "UInt32Property", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 40, kind: 6, elem_size: 1, name: "TribeGroupStructureRank", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 41, kind: 5, elem_size: 4, name: "BedID", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 42, kind: 4, elem_size: 4, name: "RuntimeMaxStructuresInRangeRadius", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 43, kind: 9, elem_size: 4, name: "PlaceUsingItemID.ItemID1", prop_class: "UInt32Property", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 44, kind: 9, elem_size: 4, name: "PlaceUsingItemID.ItemID2", prop_class: "UInt32Property", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 45, kind: 3, elem_size: 1, name: "bManualPlacementOnShip", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
];
const PRIMAL_STRUCTURE_RPCS: &[StockRpcSpec] = &[
];
pub const PRIMAL_STRUCTURE: StockClassSpec = StockClassSpec {
    short_name: "PrimalStructure",
    class_path: "/Script/ShooterGame.PrimalStructure",
    super_class: Some("/Script/ShooterGame.PrimalTargetableActor"),
    fields_base: 39,
    field_count: 34,
    max_field_index: 73,
    cmds: PRIMAL_STRUCTURE_CMDS,
    rpcs: PRIMAL_STRUCTURE_RPCS,
};

/// `AMatineeActor` RepLayout (Stage 149-C, PDB-derived): exact `AActor` prefix
/// (handles 1..16) + own replicated properties in member-offset order from
/// `AMatineeActor::GetLifetimeReplicatedProps` disassembly (`GroupActorInfos`
/// conditional on `bReplicateGroupInfos`, others unconditional). Handles are
/// verified by the real-trace redecode gate (`wire_proxy_diff` / `ark-wire-tool`).
const MATINEE_ACTOR_CMDS: &[StockRepCmd] = &[
    StockRepCmd { handle: 1, kind: 3, elem_size: 1, name: "bHidden", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 2, kind: 3, elem_size: 1, name: "bTearOff", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 3, kind: 3, elem_size: 1, name: "bReplicateMovement", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 4, kind: 6, elem_size: 1, name: "RemoteRole", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 5, kind: 8, elem_size: 8, name: "Owner", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 6, kind: 15, elem_size: 52, name: "ReplicatedMovement", prop_class: "StructProperty", detail: "RepMovement", array_index: 0, condition: 6, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 7, kind: 8, elem_size: 8, name: "AttachmentReplication.AttachParent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 8, kind: 13, elem_size: 12, name: "AttachmentReplication.LocationOffset", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 9, kind: 13, elem_size: 12, name: "AttachmentReplication.RelativeScale3D", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 10, kind: 11, elem_size: 12, name: "AttachmentReplication.RotationOffset", prop_class: "StructProperty", detail: "Rotator", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 11, kind: 7, elem_size: 8, name: "AttachmentReplication.AttachSocket", prop_class: "NameProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 12, kind: 8, elem_size: 8, name: "AttachmentReplication.AttachComponent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 13, kind: 6, elem_size: 1, name: "Role", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 14, kind: 3, elem_size: 1, name: "bCanBeDamaged", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 15, kind: 5, elem_size: 4, name: "TargetingTeam", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 16, kind: 8, elem_size: 8, name: "Instigator", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 17, kind: 4, elem_size: 4, name: "PlayRate", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 18, kind: 3, elem_size: 1, name: "bLooping", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 19, kind: 4, elem_size: 4, name: "InterpPosition", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 20, kind: 0, elem_size: 32, name: "GroupActorInfos", prop_class: "ArrayProperty", detail: "StructProperty(InterpGroupActorInfo)", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "StructProperty", array_inner_detail: "InterpGroupActorInfo", array_inner_size: 32 },
    StockRepCmd { handle: 21, kind: 3, elem_size: 1, name: "bIsPlaying", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 22, kind: 3, elem_size: 1, name: "bReversePlayback", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 23, kind: 3, elem_size: 1, name: "bPaused", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 24, kind: 6, elem_size: 1, name: "ReplicationForceIsPlaying", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
];
const MATINEE_ACTOR_RPCS: &[StockRpcSpec] = &[];
pub const MATINEE_ACTOR: StockClassSpec = StockClassSpec {
    short_name: "MatineeActor",
    class_path: "/Script/Engine.MatineeActor",
    super_class: Some("/Script/Engine.Actor"),
    fields_base: 29,
    field_count: 8,
    max_field_index: 37,
    cmds: MATINEE_ACTOR_CMDS,
    rpcs: MATINEE_ACTOR_RPCS,
};

/// `UInstancedStaticMeshComponent` RepLayout (Stage 149-C, PDB-derived): the
/// component chain `UActorComponent` (bIsActive/bReplicates) +
/// `USceneComponent` (9 replicated, offset order) + `UStaticMeshComponent`
/// (`StaticMesh`) + own `InstancesVisibility`. `UPrimitiveComponent`/
/// `UMeshComponent` declare no `GetLifetimeReplicatedProps`. The first
/// `InstancesVisibility` handle (13) is confirmed by the real Stock trace.
const INSTANCED_STATIC_MESH_COMPONENT_CMDS: &[StockRepCmd] = &[
    StockRepCmd { handle: 1, kind: 3, elem_size: 1, name: "bIsActive", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 2, kind: 3, elem_size: 1, name: "bReplicates", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 3, kind: 3, elem_size: 1, name: "bAbsoluteLocation", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 4, kind: 3, elem_size: 1, name: "bAbsoluteRotation", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 5, kind: 3, elem_size: 1, name: "bAbsoluteScale", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 6, kind: 3, elem_size: 1, name: "bVisible", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 7, kind: 8, elem_size: 8, name: "AttachParent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 8, kind: 7, elem_size: 8, name: "AttachSocketName", prop_class: "NameProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 9, kind: 10, elem_size: 12, name: "RelativeLocation", prop_class: "StructProperty", detail: "Vector", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 10, kind: 11, elem_size: 12, name: "RelativeRotation", prop_class: "StructProperty", detail: "Rotator", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 11, kind: 10, elem_size: 12, name: "RelativeScale3D", prop_class: "StructProperty", detail: "Vector", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 12, kind: 8, elem_size: 8, name: "StaticMesh", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 13, kind: 0, elem_size: 4, name: "InstancesVisibility", prop_class: "ArrayProperty", detail: "UInt32Property", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "UInt32Property", array_inner_detail: "-", array_inner_size: 4 },
];
const RPC_PARAMS_MULTICASTSHOWINSTANCE: &[StockRpcParam] = &[
    StockRpcParam { name: "InstanceIndex", prop_class: "IntProperty", detail: "-", elem_size: 4, struct_fields: &[] },
];
const RPC_PARAMS_MULTICASTHIDEINSTANCE: &[StockRpcParam] = &[
    StockRpcParam { name: "InstanceIndex", prop_class: "IntProperty", detail: "-", elem_size: 4, struct_fields: &[] },
    StockRpcParam { name: "HitLocation", prop_class: "StructProperty", detail: "Vector", elem_size: 12, struct_fields: &[] },
];
const RPC_PARAMS_MULTICASTSHOWINSTANCES: &[StockRpcParam] = &[
    StockRpcParam { name: "Indices", prop_class: "ArrayProperty", detail: "IntProperty", elem_size: 16, struct_fields: &[] },
    StockRpcParam { name: "bMarkRenderStateDirty", prop_class: "BoolProperty", detail: "-", elem_size: 1, struct_fields: &[] },
];
/// `UInstancedStaticMeshComponent` net RPCs (PDB `_Implementation` signatures;
/// indices verified by the recorded class tables).
/// `MulticastShowInstances`: client `Z_Construct_UFunction_..._MulticastShowInstances`
/// @0x339f7c0 and server @0x2c9a530 both store flags `0x00024cc0` at
/// `UFunction+0x90` and build Bool `bMarkRenderStateDirty` then
/// `ArrayProperty`/`IntProperty` `Indices` (reverse declaration order; C++
/// `(const TArray<int>&, bool)` gives the wire order below).
const INSTANCED_STATIC_MESH_COMPONENT_RPCS: &[StockRpcSpec] = &[
    StockRpcSpec { field_net_index: 15, name: "MulticastShowInstances", owner_class: "/Script/Engine.InstancedStaticMeshComponent", flags: 0x00024cc0, params: RPC_PARAMS_MULTICASTSHOWINSTANCES },
    StockRpcSpec { field_net_index: 14, name: "MulticastShowInstance", owner_class: "/Script/Engine.InstancedStaticMeshComponent", flags: 0x00024cc0, params: RPC_PARAMS_MULTICASTSHOWINSTANCE },
    StockRpcSpec { field_net_index: 13, name: "MulticastHideInstance", owner_class: "/Script/Engine.InstancedStaticMeshComponent", flags: 0x04824cc0, params: RPC_PARAMS_MULTICASTHIDEINSTANCE },
];
pub const INSTANCED_STATIC_MESH_COMPONENT: StockClassSpec = StockClassSpec {
    short_name: "InstancedStaticMeshComponent",
    class_path: "/Script/Engine.InstancedStaticMeshComponent",
    super_class: Some("/Script/Engine.StaticMeshComponent"),
    fields_base: 12,
    field_count: 4,
    max_field_index: 16,
    cmds: INSTANCED_STATIC_MESH_COMPONENT_CMDS,
    rpcs: INSTANCED_STATIC_MESH_COMPONENT_RPCS,
};

/// `UHierarchicalInstancedStaticMeshComponent`: no own
/// `GetLifetimeReplicatedProps` in `ShooterGame.pdb`; layout and RPC table are
/// inherited verbatim from `UInstancedStaticMeshComponent`.
const HIERARCHICAL_INSTANCED_STATIC_MESH_COMPONENT_CMDS: &[StockRepCmd] = &[
    StockRepCmd { handle: 1, kind: 3, elem_size: 1, name: "bIsActive", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 2, kind: 3, elem_size: 1, name: "bReplicates", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 3, kind: 3, elem_size: 1, name: "bAbsoluteLocation", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 4, kind: 3, elem_size: 1, name: "bAbsoluteRotation", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 5, kind: 3, elem_size: 1, name: "bAbsoluteScale", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 6, kind: 3, elem_size: 1, name: "bVisible", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 7, kind: 8, elem_size: 8, name: "AttachParent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 8, kind: 7, elem_size: 8, name: "AttachSocketName", prop_class: "NameProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 9, kind: 10, elem_size: 12, name: "RelativeLocation", prop_class: "StructProperty", detail: "Vector", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 10, kind: 11, elem_size: 12, name: "RelativeRotation", prop_class: "StructProperty", detail: "Rotator", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 11, kind: 10, elem_size: 12, name: "RelativeScale3D", prop_class: "StructProperty", detail: "Vector", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 12, kind: 8, elem_size: 8, name: "StaticMesh", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 13, kind: 0, elem_size: 4, name: "InstancesVisibility", prop_class: "ArrayProperty", detail: "UInt32Property", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "UInt32Property", array_inner_detail: "-", array_inner_size: 4 },
];
pub const HIERARCHICAL_INSTANCED_STATIC_MESH_COMPONENT: StockClassSpec = StockClassSpec {
    short_name: "HierarchicalInstancedStaticMeshComponent",
    class_path: "/Script/Engine.HierarchicalInstancedStaticMeshComponent",
    super_class: Some("/Script/Engine.InstancedStaticMeshComponent"),
    fields_base: 16,
    field_count: 0,
    max_field_index: 16,
    cmds: HIERARCHICAL_INSTANCED_STATIC_MESH_COMPONENT_CMDS,
    rpcs: INSTANCED_STATIC_MESH_COMPONENT_RPCS,
};

/// `ADroppedItem` RepLayout (Stage 149-C, PDB-derived): `AActor` prefix +
/// own replicated properties in member-offset order from
/// `ADroppedItem::GetLifetimeReplicatedProps` disassembly.
const DROPPED_ITEM_CMDS: &[StockRepCmd] = &[
    StockRepCmd { handle: 1, kind: 3, elem_size: 1, name: "bHidden", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 2, kind: 3, elem_size: 1, name: "bTearOff", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 3, kind: 3, elem_size: 1, name: "bReplicateMovement", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 4, kind: 6, elem_size: 1, name: "RemoteRole", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 5, kind: 8, elem_size: 8, name: "Owner", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 6, kind: 15, elem_size: 52, name: "ReplicatedMovement", prop_class: "StructProperty", detail: "RepMovement", array_index: 0, condition: 6, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 7, kind: 8, elem_size: 8, name: "AttachmentReplication.AttachParent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 8, kind: 13, elem_size: 12, name: "AttachmentReplication.LocationOffset", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 9, kind: 13, elem_size: 12, name: "AttachmentReplication.RelativeScale3D", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 10, kind: 11, elem_size: 12, name: "AttachmentReplication.RotationOffset", prop_class: "StructProperty", detail: "Rotator", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 11, kind: 7, elem_size: 8, name: "AttachmentReplication.AttachSocket", prop_class: "NameProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 12, kind: 8, elem_size: 8, name: "AttachmentReplication.AttachComponent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 13, kind: 6, elem_size: 1, name: "Role", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 14, kind: 3, elem_size: 1, name: "bCanBeDamaged", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 15, kind: 5, elem_size: 4, name: "TargetingTeam", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 16, kind: 8, elem_size: 8, name: "Instigator", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 17, kind: 14, elem_size: 432, name: "MyItemInfo", prop_class: "StructProperty", detail: "ItemNetInfo", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 18, kind: 3, elem_size: 1, name: "bAssignedToTribePickupOnly", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 19, kind: 5, elem_size: 4, name: "AssignedToTribeID", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 20, kind: 19, elem_size: 16, name: "DroppedByName", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 21, kind: 2, elem_size: 8, name: "DroppedItemDestructionTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 22, kind: 8, elem_size: 8, name: "NetDroppedMeshOverride", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 23, kind: 8, elem_size: 8, name: "NetDroppedMeshMaterialOverride", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 24, kind: 10, elem_size: 12, name: "NetDroppedMeshOverrideScale3D", prop_class: "StructProperty", detail: "Vector", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 25, kind: 2, elem_size: 8, name: "SpawnDropSoundTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
];
const DROPPED_ITEM_RPCS: &[StockRpcSpec] = &[];
pub const DROPPED_ITEM: StockClassSpec = StockClassSpec {
    short_name: "DroppedItem",
    class_path: "/Script/ShooterGame.DroppedItem",
    super_class: Some("/Script/Engine.Actor"),
    fields_base: 29,
    field_count: 9,
    max_field_index: 38,
    cmds: DROPPED_ITEM_CMDS,
    rpcs: DROPPED_ITEM_RPCS,
};

const DROPPED_ITEM_EGG_CMDS: &[StockRepCmd] = &[
    StockRepCmd { handle: 1, kind: 3, elem_size: 1, name: "bHidden", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 2, kind: 3, elem_size: 1, name: "bTearOff", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 3, kind: 3, elem_size: 1, name: "bReplicateMovement", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 4, kind: 6, elem_size: 1, name: "RemoteRole", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 5, kind: 8, elem_size: 8, name: "Owner", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 6, kind: 15, elem_size: 52, name: "ReplicatedMovement", prop_class: "StructProperty", detail: "RepMovement", array_index: 0, condition: 6, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 7, kind: 8, elem_size: 8, name: "AttachmentReplication.AttachParent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 8, kind: 13, elem_size: 12, name: "AttachmentReplication.LocationOffset", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 9, kind: 13, elem_size: 12, name: "AttachmentReplication.RelativeScale3D", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 10, kind: 11, elem_size: 12, name: "AttachmentReplication.RotationOffset", prop_class: "StructProperty", detail: "Rotator", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 11, kind: 7, elem_size: 8, name: "AttachmentReplication.AttachSocket", prop_class: "NameProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 12, kind: 8, elem_size: 8, name: "AttachmentReplication.AttachComponent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 13, kind: 6, elem_size: 1, name: "Role", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 14, kind: 3, elem_size: 1, name: "bCanBeDamaged", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 15, kind: 5, elem_size: 4, name: "TargetingTeam", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 16, kind: 8, elem_size: 8, name: "Instigator", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 17, kind: 14, elem_size: 432, name: "MyItemInfo", prop_class: "StructProperty", detail: "ItemNetInfo", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 18, kind: 3, elem_size: 1, name: "bAssignedToTribePickupOnly", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 19, kind: 5, elem_size: 4, name: "AssignedToTribeID", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 20, kind: 19, elem_size: 16, name: "DroppedByName", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 21, kind: 2, elem_size: 8, name: "DroppedItemDestructionTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 22, kind: 8, elem_size: 8, name: "NetDroppedMeshOverride", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 23, kind: 8, elem_size: 8, name: "NetDroppedMeshMaterialOverride", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 24, kind: 10, elem_size: 12, name: "NetDroppedMeshOverrideScale3D", prop_class: "StructProperty", detail: "Vector", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 25, kind: 2, elem_size: 8, name: "SpawnDropSoundTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 26, kind: 3, elem_size: 1, name: "bIsEggTooHot", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 27, kind: 3, elem_size: 1, name: "bIsEggTooCold", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
];
pub const DROPPED_ITEM_EGG: StockClassSpec = StockClassSpec {
    short_name: "DroppedItemEgg",
    class_path: "/Script/ShooterGame.DroppedItemEgg",
    super_class: Some("/Script/ShooterGame.DroppedItem"),
    fields_base: 38,
    field_count: 2,
    max_field_index: 40,
    cmds: DROPPED_ITEM_EGG_CMDS,
    rpcs: DROPPED_ITEM_RPCS,
};

const DROPPED_ITEM_TORCH_CMDS: &[StockRepCmd] = &[
    StockRepCmd { handle: 1, kind: 3, elem_size: 1, name: "bHidden", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 2, kind: 3, elem_size: 1, name: "bTearOff", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 3, kind: 3, elem_size: 1, name: "bReplicateMovement", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 4, kind: 6, elem_size: 1, name: "RemoteRole", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 5, kind: 8, elem_size: 8, name: "Owner", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 6, kind: 15, elem_size: 52, name: "ReplicatedMovement", prop_class: "StructProperty", detail: "RepMovement", array_index: 0, condition: 6, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 7, kind: 8, elem_size: 8, name: "AttachmentReplication.AttachParent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 8, kind: 13, elem_size: 12, name: "AttachmentReplication.LocationOffset", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 9, kind: 13, elem_size: 12, name: "AttachmentReplication.RelativeScale3D", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 10, kind: 11, elem_size: 12, name: "AttachmentReplication.RotationOffset", prop_class: "StructProperty", detail: "Rotator", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 11, kind: 7, elem_size: 8, name: "AttachmentReplication.AttachSocket", prop_class: "NameProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 12, kind: 8, elem_size: 8, name: "AttachmentReplication.AttachComponent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 13, kind: 6, elem_size: 1, name: "Role", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 14, kind: 3, elem_size: 1, name: "bCanBeDamaged", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 15, kind: 5, elem_size: 4, name: "TargetingTeam", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 16, kind: 8, elem_size: 8, name: "Instigator", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 17, kind: 14, elem_size: 432, name: "MyItemInfo", prop_class: "StructProperty", detail: "ItemNetInfo", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 18, kind: 3, elem_size: 1, name: "bAssignedToTribePickupOnly", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 19, kind: 5, elem_size: 4, name: "AssignedToTribeID", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 20, kind: 19, elem_size: 16, name: "DroppedByName", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 21, kind: 2, elem_size: 8, name: "DroppedItemDestructionTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 22, kind: 8, elem_size: 8, name: "NetDroppedMeshOverride", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 23, kind: 8, elem_size: 8, name: "NetDroppedMeshMaterialOverride", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 24, kind: 10, elem_size: 12, name: "NetDroppedMeshOverrideScale3D", prop_class: "StructProperty", detail: "Vector", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 25, kind: 2, elem_size: 8, name: "SpawnDropSoundTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 26, kind: 3, elem_size: 1, name: "FireIsOn", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
];
pub const DROPPED_ITEM_TORCH: StockClassSpec = StockClassSpec {
    short_name: "DroppedItemTorch",
    class_path: "/Script/ShooterGame.DroppedItemTorch",
    super_class: Some("/Script/ShooterGame.DroppedItem"),
    fields_base: 38,
    field_count: 1,
    max_field_index: 39,
    cmds: DROPPED_ITEM_TORCH_CMDS,
    rpcs: DROPPED_ITEM_RPCS,
};

const DROPPED_ITEM_MISSION_CMDS: &[StockRepCmd] = &[
    StockRepCmd { handle: 1, kind: 3, elem_size: 1, name: "bHidden", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 2, kind: 3, elem_size: 1, name: "bTearOff", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 3, kind: 3, elem_size: 1, name: "bReplicateMovement", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 4, kind: 6, elem_size: 1, name: "RemoteRole", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 5, kind: 8, elem_size: 8, name: "Owner", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 6, kind: 15, elem_size: 52, name: "ReplicatedMovement", prop_class: "StructProperty", detail: "RepMovement", array_index: 0, condition: 6, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 7, kind: 8, elem_size: 8, name: "AttachmentReplication.AttachParent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 8, kind: 13, elem_size: 12, name: "AttachmentReplication.LocationOffset", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 9, kind: 13, elem_size: 12, name: "AttachmentReplication.RelativeScale3D", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 10, kind: 11, elem_size: 12, name: "AttachmentReplication.RotationOffset", prop_class: "StructProperty", detail: "Rotator", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 11, kind: 7, elem_size: 8, name: "AttachmentReplication.AttachSocket", prop_class: "NameProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 12, kind: 8, elem_size: 8, name: "AttachmentReplication.AttachComponent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 13, kind: 6, elem_size: 1, name: "Role", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 14, kind: 3, elem_size: 1, name: "bCanBeDamaged", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 15, kind: 5, elem_size: 4, name: "TargetingTeam", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 16, kind: 8, elem_size: 8, name: "Instigator", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 17, kind: 14, elem_size: 432, name: "MyItemInfo", prop_class: "StructProperty", detail: "ItemNetInfo", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 18, kind: 3, elem_size: 1, name: "bAssignedToTribePickupOnly", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 19, kind: 5, elem_size: 4, name: "AssignedToTribeID", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 20, kind: 19, elem_size: 16, name: "DroppedByName", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 21, kind: 2, elem_size: 8, name: "DroppedItemDestructionTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 22, kind: 8, elem_size: 8, name: "NetDroppedMeshOverride", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 23, kind: 8, elem_size: 8, name: "NetDroppedMeshMaterialOverride", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 24, kind: 10, elem_size: 12, name: "NetDroppedMeshOverrideScale3D", prop_class: "StructProperty", detail: "Vector", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 25, kind: 2, elem_size: 8, name: "SpawnDropSoundTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 26, kind: 8, elem_size: 8, name: "OwnerMission", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
];
pub const DROPPED_ITEM_MISSION: StockClassSpec = StockClassSpec {
    short_name: "DroppedItemMission",
    class_path: "/Script/ShooterGame.DroppedItemMission",
    super_class: Some("/Script/ShooterGame.DroppedItem"),
    fields_base: 38,
    field_count: 1,
    max_field_index: 39,
    cmds: DROPPED_ITEM_MISSION_CMDS,
    rpcs: DROPPED_ITEM_RPCS,
};

/// `APrimalStructureItemContainer` RepLayout (Stage 149-C, PDB-derived):
/// verbatim `APrimalStructure` handles 1..45 plus own replicated properties
/// in member-offset order (handles 46..77): the 21 `GetLifetimeReplicatedProps`
/// registrations plus the two CPF_Net reflection extras the live layout also
/// carries but GLRP does not (`bPoweredUsingSolar` and the flattened
/// `FPrimalMapMarkerEntryData MapMarkerLocationInfo`, 10 sub-handles incl.
/// FColor B/G/R/A). PropertyFlags bit 0x20 in `Z_Construct_UClass_*`
/// distinguishes them (validated against the dumped `APrimalStructure`
/// layout, whose two extras match the same pattern). RPCs decode via the
/// generated-cache retry (max 101 == this spec's max).
const PRIMAL_STRUCTURE_ITEM_CONTAINER_CMDS: &[StockRepCmd] = &[
    StockRepCmd { handle: 1, kind: 3, elem_size: 1, name: "bHidden", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 2, kind: 3, elem_size: 1, name: "bTearOff", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 3, kind: 3, elem_size: 1, name: "bReplicateMovement", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 4, kind: 6, elem_size: 1, name: "RemoteRole", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 5, kind: 8, elem_size: 8, name: "Owner", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 6, kind: 15, elem_size: 52, name: "ReplicatedMovement", prop_class: "StructProperty", detail: "RepMovement", array_index: 0, condition: 6, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 7, kind: 8, elem_size: 8, name: "AttachmentReplication.AttachParent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 8, kind: 13, elem_size: 12, name: "AttachmentReplication.LocationOffset", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 9, kind: 13, elem_size: 12, name: "AttachmentReplication.RelativeScale3D", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 10, kind: 11, elem_size: 12, name: "AttachmentReplication.RotationOffset", prop_class: "StructProperty", detail: "Rotator", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 11, kind: 7, elem_size: 8, name: "AttachmentReplication.AttachSocket", prop_class: "NameProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 12, kind: 8, elem_size: 8, name: "AttachmentReplication.AttachComponent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 13, kind: 6, elem_size: 1, name: "Role", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 14, kind: 3, elem_size: 1, name: "bCanBeDamaged", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 15, kind: 5, elem_size: 4, name: "TargetingTeam", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 16, kind: 8, elem_size: 8, name: "Instigator", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 17, kind: 3, elem_size: 1, name: "bWithinPreventionVolume", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 18, kind: 4, elem_size: 4, name: "ReplicatedHealth", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 19, kind: 4, elem_size: 4, name: "MaxHealth", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 20, kind: 5, elem_size: 4, name: "CurrentVariant", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 21, kind: 3, elem_size: 1, name: "bIsRepairing", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 22, kind: 3, elem_size: 1, name: "UseBPOverrideTargetLocation", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 23, kind: 3, elem_size: 1, name: "bIsFoundation", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 24, kind: 3, elem_size: 1, name: "bUsingStructureColors", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 25, kind: 5, elem_size: 4, name: "OwningPlayerID", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 26, kind: 19, elem_size: 16, name: "OwningPlayerName", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 27, kind: 2, elem_size: 8, name: "LastInAllyRangeTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 28, kind: 0, elem_size: 4, name: "LinkedStructuresID", prop_class: "ArrayProperty", detail: "UInt32Property", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "UInt32Property", array_inner_detail: "-", array_inner_size: 4 },
    StockRepCmd { handle: 29, kind: 8, elem_size: 8, name: "PlacedOnFloorStructure", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 30, kind: 19, elem_size: 16, name: "OwnerName", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 31, kind: 2, elem_size: 2, name: "StructureColors", prop_class: "Int16Property", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 32, kind: 2, elem_size: 2, name: "StructureColors[1]", prop_class: "Int16Property", detail: "-", array_index: 1, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 33, kind: 2, elem_size: 2, name: "StructureColors[2]", prop_class: "Int16Property", detail: "-", array_index: 2, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 34, kind: 2, elem_size: 2, name: "StructureColors[3]", prop_class: "Int16Property", detail: "-", array_index: 3, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 35, kind: 2, elem_size: 2, name: "StructureColors[4]", prop_class: "Int16Property", detail: "-", array_index: 4, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 36, kind: 2, elem_size: 2, name: "StructureColors[5]", prop_class: "Int16Property", detail: "-", array_index: 5, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 37, kind: 8, elem_size: 8, name: "AttachedTo", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 38, kind: 9, elem_size: 4, name: "StructureID", prop_class: "UInt32Property", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 39, kind: 9, elem_size: 4, name: "AttachedToDinoID1", prop_class: "UInt32Property", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 40, kind: 6, elem_size: 1, name: "TribeGroupStructureRank", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 41, kind: 5, elem_size: 4, name: "BedID", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 42, kind: 4, elem_size: 4, name: "RuntimeMaxStructuresInRangeRadius", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 43, kind: 9, elem_size: 4, name: "PlaceUsingItemID.ItemID1", prop_class: "UInt32Property", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 44, kind: 9, elem_size: 4, name: "PlaceUsingItemID.ItemID2", prop_class: "UInt32Property", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 45, kind: 3, elem_size: 1, name: "bManualPlacementOnShip", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 46, kind: 3, elem_size: 1, name: "bContainerActivated", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 47, kind: 3, elem_size: 1, name: "bPoweredUsingBattery", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 48, kind: 3, elem_size: 1, name: "bPoweredHasBattery", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 49, kind: 3, elem_size: 1, name: "bPoweredUsingSolar", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 50, kind: 3, elem_size: 1, name: "bIsLocked", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 51, kind: 3, elem_size: 1, name: "bIsPinLocked", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 52, kind: 3, elem_size: 1, name: "bHasFuel", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 53, kind: 19, elem_size: 16, name: "BoxName", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 54, kind: 3, elem_size: 1, name: "bIsPowered", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 55, kind: 3, elem_size: 1, name: "bAutoActivateWhenNoPower", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 56, kind: 2, elem_size: 8, name: "NetDestructionTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 57, kind: 5, elem_size: 4, name: "LinkedPowerJunctionStructureID", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 58, kind: 5, elem_size: 4, name: "CurrentItemCount", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 59, kind: 5, elem_size: 4, name: "MaxItemCount", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 60, kind: 5, elem_size: 4, name: "MapMarkerLocationInfo.coord1", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 61, kind: 5, elem_size: 4, name: "MapMarkerLocationInfo.coord2", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 62, kind: 19, elem_size: 16, name: "MapMarkerLocationInfo.name", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 63, kind: 3, elem_size: 1, name: "MapMarkerLocationInfo.bOverrideMarkerTextColor", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 64, kind: 6, elem_size: 1, name: "MapMarkerLocationInfo.OverrideMarkerTextColor.B", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 65, kind: 6, elem_size: 1, name: "MapMarkerLocationInfo.OverrideMarkerTextColor.G", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 66, kind: 6, elem_size: 1, name: "MapMarkerLocationInfo.OverrideMarkerTextColor.R", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 67, kind: 6, elem_size: 1, name: "MapMarkerLocationInfo.OverrideMarkerTextColor.A", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 68, kind: 4, elem_size: 4, name: "MapMarkerLocationInfo.coord1f", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 69, kind: 4, elem_size: 4, name: "MapMarkerLocationInfo.coord2f", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 70, kind: 2, elem_size: 8, name: "DeathCacheCreationTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 71, kind: 8, elem_size: 8, name: "ReplicatedFuelItemClass", prop_class: "ClassProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 72, kind: 2, elem_size: 2, name: "ReplicatedFuelItemColorIndex", prop_class: "Int16Property", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 73, kind: 6, elem_size: 1, name: "TribeGroupInventoryRank", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 74, kind: 2, elem_size: 8, name: "LastDeactivatedTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 75, kind: 2, elem_size: 8, name: "LastActivatedTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 76, kind: 9, elem_size: 8, name: "DeathCacheCharacterID", prop_class: "UInt64Property", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 77, kind: 3, elem_size: 1, name: "bIsUsingAlternateFuel", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
];
const PRIMAL_STRUCTURE_ITEM_CONTAINER_RPCS: &[StockRpcSpec] = &[];
pub const PRIMAL_STRUCTURE_ITEM_CONTAINER: StockClassSpec = StockClassSpec {
    short_name: "PrimalStructureItemContainer",
    class_path: "/Script/ShooterGame.PrimalStructureItemContainer",
    super_class: Some("/Script/ShooterGame.PrimalStructure"),
    fields_base: 73,
    field_count: 28,
    max_field_index: 101,
    cmds: PRIMAL_STRUCTURE_ITEM_CONTAINER_CMDS,
    rpcs: PRIMAL_STRUCTURE_ITEM_CONTAINER_RPCS,
};

/// `APrimalStructureItemContainer_SupplyCrate` RepLayout (Stage 149-C):
/// item-container handles 1..77 plus `bAppliedBuff` (78, its sole GLRP
/// registration), `LastMatineeUpdatedActorLocation` (79, Vector) and the two
/// following CPF_Net fields `SpawnInInDamageCollisionBoxExtent` (80, Vector)
/// and `bIsUnderWaterCrate` (81, Bool). Handles 79/81 and the exact terminator
/// alignment are confirmed on the real Stock C++ trace (79's value is the
/// crate's spawn location; 81 is set only on underwater crates).
const PRIMAL_STRUCTURE_ITEM_CONTAINER_SUPPLY_CRATE_CMDS: &[StockRepCmd] = &[
    StockRepCmd { handle: 1, kind: 3, elem_size: 1, name: "bHidden", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 2, kind: 3, elem_size: 1, name: "bTearOff", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 3, kind: 3, elem_size: 1, name: "bReplicateMovement", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 4, kind: 6, elem_size: 1, name: "RemoteRole", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 5, kind: 8, elem_size: 8, name: "Owner", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 6, kind: 15, elem_size: 52, name: "ReplicatedMovement", prop_class: "StructProperty", detail: "RepMovement", array_index: 0, condition: 6, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 7, kind: 8, elem_size: 8, name: "AttachmentReplication.AttachParent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 8, kind: 13, elem_size: 12, name: "AttachmentReplication.LocationOffset", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 9, kind: 13, elem_size: 12, name: "AttachmentReplication.RelativeScale3D", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 10, kind: 11, elem_size: 12, name: "AttachmentReplication.RotationOffset", prop_class: "StructProperty", detail: "Rotator", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 11, kind: 7, elem_size: 8, name: "AttachmentReplication.AttachSocket", prop_class: "NameProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 12, kind: 8, elem_size: 8, name: "AttachmentReplication.AttachComponent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 13, kind: 6, elem_size: 1, name: "Role", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 14, kind: 3, elem_size: 1, name: "bCanBeDamaged", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 15, kind: 5, elem_size: 4, name: "TargetingTeam", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 16, kind: 8, elem_size: 8, name: "Instigator", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 17, kind: 3, elem_size: 1, name: "bWithinPreventionVolume", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 18, kind: 4, elem_size: 4, name: "ReplicatedHealth", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 19, kind: 4, elem_size: 4, name: "MaxHealth", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 20, kind: 5, elem_size: 4, name: "CurrentVariant", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 21, kind: 3, elem_size: 1, name: "bIsRepairing", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 22, kind: 3, elem_size: 1, name: "UseBPOverrideTargetLocation", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 23, kind: 3, elem_size: 1, name: "bIsFoundation", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 24, kind: 3, elem_size: 1, name: "bUsingStructureColors", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 25, kind: 5, elem_size: 4, name: "OwningPlayerID", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 26, kind: 19, elem_size: 16, name: "OwningPlayerName", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 27, kind: 2, elem_size: 8, name: "LastInAllyRangeTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 28, kind: 0, elem_size: 4, name: "LinkedStructuresID", prop_class: "ArrayProperty", detail: "UInt32Property", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "UInt32Property", array_inner_detail: "-", array_inner_size: 4 },
    StockRepCmd { handle: 29, kind: 8, elem_size: 8, name: "PlacedOnFloorStructure", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 30, kind: 19, elem_size: 16, name: "OwnerName", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 31, kind: 2, elem_size: 2, name: "StructureColors", prop_class: "Int16Property", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 32, kind: 2, elem_size: 2, name: "StructureColors[1]", prop_class: "Int16Property", detail: "-", array_index: 1, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 33, kind: 2, elem_size: 2, name: "StructureColors[2]", prop_class: "Int16Property", detail: "-", array_index: 2, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 34, kind: 2, elem_size: 2, name: "StructureColors[3]", prop_class: "Int16Property", detail: "-", array_index: 3, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 35, kind: 2, elem_size: 2, name: "StructureColors[4]", prop_class: "Int16Property", detail: "-", array_index: 4, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 36, kind: 2, elem_size: 2, name: "StructureColors[5]", prop_class: "Int16Property", detail: "-", array_index: 5, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 37, kind: 8, elem_size: 8, name: "AttachedTo", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 38, kind: 9, elem_size: 4, name: "StructureID", prop_class: "UInt32Property", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 39, kind: 9, elem_size: 4, name: "AttachedToDinoID1", prop_class: "UInt32Property", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 40, kind: 6, elem_size: 1, name: "TribeGroupStructureRank", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 41, kind: 5, elem_size: 4, name: "BedID", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 42, kind: 4, elem_size: 4, name: "RuntimeMaxStructuresInRangeRadius", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 43, kind: 9, elem_size: 4, name: "PlaceUsingItemID.ItemID1", prop_class: "UInt32Property", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 44, kind: 9, elem_size: 4, name: "PlaceUsingItemID.ItemID2", prop_class: "UInt32Property", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 45, kind: 3, elem_size: 1, name: "bManualPlacementOnShip", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 46, kind: 3, elem_size: 1, name: "bContainerActivated", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 47, kind: 3, elem_size: 1, name: "bPoweredUsingBattery", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 48, kind: 3, elem_size: 1, name: "bPoweredHasBattery", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 49, kind: 3, elem_size: 1, name: "bPoweredUsingSolar", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 50, kind: 3, elem_size: 1, name: "bIsLocked", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 51, kind: 3, elem_size: 1, name: "bIsPinLocked", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 52, kind: 3, elem_size: 1, name: "bHasFuel", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 53, kind: 19, elem_size: 16, name: "BoxName", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 54, kind: 3, elem_size: 1, name: "bIsPowered", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 55, kind: 3, elem_size: 1, name: "bAutoActivateWhenNoPower", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 56, kind: 2, elem_size: 8, name: "NetDestructionTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 57, kind: 5, elem_size: 4, name: "LinkedPowerJunctionStructureID", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 58, kind: 5, elem_size: 4, name: "CurrentItemCount", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 59, kind: 5, elem_size: 4, name: "MaxItemCount", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 60, kind: 5, elem_size: 4, name: "MapMarkerLocationInfo.coord1", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 61, kind: 5, elem_size: 4, name: "MapMarkerLocationInfo.coord2", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 62, kind: 19, elem_size: 16, name: "MapMarkerLocationInfo.name", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 63, kind: 3, elem_size: 1, name: "MapMarkerLocationInfo.bOverrideMarkerTextColor", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 64, kind: 6, elem_size: 1, name: "MapMarkerLocationInfo.OverrideMarkerTextColor.B", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 65, kind: 6, elem_size: 1, name: "MapMarkerLocationInfo.OverrideMarkerTextColor.G", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 66, kind: 6, elem_size: 1, name: "MapMarkerLocationInfo.OverrideMarkerTextColor.R", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 67, kind: 6, elem_size: 1, name: "MapMarkerLocationInfo.OverrideMarkerTextColor.A", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 68, kind: 4, elem_size: 4, name: "MapMarkerLocationInfo.coord1f", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 69, kind: 4, elem_size: 4, name: "MapMarkerLocationInfo.coord2f", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 70, kind: 2, elem_size: 8, name: "DeathCacheCreationTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 71, kind: 8, elem_size: 8, name: "ReplicatedFuelItemClass", prop_class: "ClassProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 72, kind: 2, elem_size: 2, name: "ReplicatedFuelItemColorIndex", prop_class: "Int16Property", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 73, kind: 6, elem_size: 1, name: "TribeGroupInventoryRank", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 74, kind: 2, elem_size: 8, name: "LastDeactivatedTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 75, kind: 2, elem_size: 8, name: "LastActivatedTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 76, kind: 9, elem_size: 8, name: "DeathCacheCharacterID", prop_class: "UInt64Property", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 77, kind: 3, elem_size: 1, name: "bIsUsingAlternateFuel", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 78, kind: 3, elem_size: 1, name: "bAppliedBuff", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 79, kind: 10, elem_size: 12, name: "LastMatineeUpdatedActorLocation", prop_class: "StructProperty", detail: "Vector", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 80, kind: 10, elem_size: 12, name: "SpawnInInDamageCollisionBoxExtent", prop_class: "StructProperty", detail: "Vector", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 81, kind: 3, elem_size: 1, name: "bIsUnderWaterCrate", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
];
pub const PRIMAL_STRUCTURE_ITEM_CONTAINER_SUPPLY_CRATE: StockClassSpec = StockClassSpec {
    short_name: "PrimalStructureItemContainer_SupplyCrate",
    class_path: "/Script/ShooterGame.PrimalStructureItemContainer_SupplyCrate",
    super_class: Some("/Script/ShooterGame.PrimalStructureItemContainer"),
    fields_base: 101,
    field_count: 1,
    max_field_index: 102,
    cmds: PRIMAL_STRUCTURE_ITEM_CONTAINER_SUPPLY_CRATE_CMDS,
    rpcs: PRIMAL_STRUCTURE_ITEM_CONTAINER_RPCS,
};

/// `APrimalStructureDoor` RepLayout (Windows server `GetLifetimeReplicatedProps @ 0x0098cc40` +
/// UHT field offsets: `bIsLocked +0xb3c:4`, `bIsPinLocked +0xb3c:5`,
/// `bAdminOnlyAccess +0xb3c:6`, `DoorOpenState +0xb48`).
/// `UClass::Link` sorts by byte offset alone before assigning RepIndex. Its small-array
/// sort (Windows `0x141fa0e80`) swaps the first maximum to the end on each pass,
/// rotating the three equal-offset flags from locked/PIN/admin to PIN/admin/locked.
const PRIMAL_STRUCTURE_DOOR_CMDS: &[StockRepCmd] = &[
    StockRepCmd { handle: 46, kind: 3, elem_size: 1, name: "bIsPinLocked", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 47, kind: 3, elem_size: 1, name: "bAdminOnlyAccess", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 48, kind: 3, elem_size: 1, name: "bIsLocked", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 49, kind: 2, elem_size: 1, name: "DoorOpenState", prop_class: "Int8Property", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
];
/// `APrimalStructureDoor::NetGotoDoorState` (PDB-verified: client
/// `Z_Construct_UFunction_APrimalStructureDoor_NetGotoDoorState` @0x1f38900 and
/// server @0x1bc1f20 pass flags `0x00024cc0` and build one `UInt8Property`
/// param `DoorState`; C++ `(signed char)`. No enum is attached in the ctor.)
const RPC_PARAMS_NETGOTODOORSTATE: &[StockRpcParam] = &[
    StockRpcParam { name: "DoorState", prop_class: "ByteProperty", detail: "-", elem_size: 1, struct_fields: &[] },
];
const PRIMAL_STRUCTURE_DOOR_RPCS: &[StockRpcSpec] = &[
    StockRpcSpec { field_net_index: 77, name: "NetGotoDoorState", owner_class: "/Script/ShooterGame.PrimalStructureDoor", flags: 0x00024cc0, params: RPC_PARAMS_NETGOTODOORSTATE },
];
pub const PRIMAL_STRUCTURE_DOOR: StockClassSpec = StockClassSpec {
    short_name: "PrimalStructureDoor",
    class_path: "/Script/ShooterGame.PrimalStructureDoor",
    super_class: Some("/Script/ShooterGame.PrimalStructure"),
    fields_base: 73,
    field_count: 5,
    max_field_index: 78,
    cmds: PRIMAL_STRUCTURE_DOOR_CMDS,
    rpcs: PRIMAL_STRUCTURE_DOOR_RPCS,
};

/// `APrimalStructureWaterPipe` RepLayout (PDB base `APrimalStructure` + `bHasWater +0xb18:1`).
const PRIMAL_STRUCTURE_WATER_PIPE_CMDS: &[StockRepCmd] = &[
    StockRepCmd { handle: 46, kind: 3, elem_size: 1, name: "bHasWater", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
];
pub const PRIMAL_STRUCTURE_WATER_PIPE: StockClassSpec = StockClassSpec {
    short_name: "PrimalStructureWaterPipe",
    class_path: "/Script/ShooterGame.PrimalStructureWaterPipe",
    super_class: Some("/Script/ShooterGame.PrimalStructure"),
    fields_base: 74,
    field_count: 1,
    max_field_index: 75,
    cmds: PRIMAL_STRUCTURE_WATER_PIPE_CMDS,
    rpcs: PRIMAL_STRUCTURE_RPCS,
};

/// `APrimalStructureSeating` RepLayout (PDB `GetLifetimeReplicatedProps @ 0x00bd0dc0`,
/// base `APrimalStructureItemContainer` handles 1..77 + `SeatedCharacter +0xec0`,
/// `CharacterPerSeat +0xed8`).
const PRIMAL_STRUCTURE_SEATING_CMDS: &[StockRepCmd] = &[
    StockRepCmd { handle: 78, kind: 8, elem_size: 8, name: "SeatedCharacter", prop_class: "WeakObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 79, kind: 0, elem_size: 8, name: "CharacterPerSeat", prop_class: "ArrayProperty", detail: "WeakObjectProperty", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "WeakObjectProperty", array_inner_detail: "-", array_inner_size: 8 },
];
pub const PRIMAL_STRUCTURE_SEATING: StockClassSpec = StockClassSpec {
    short_name: "PrimalStructureSeating",
    class_path: "/Script/ShooterGame.PrimalStructureSeating",
    super_class: Some("/Script/ShooterGame.PrimalStructureItemContainer"),
    fields_base: 101,
    field_count: 2,
    max_field_index: 103,
    cmds: PRIMAL_STRUCTURE_SEATING_CMDS,
    rpcs: PRIMAL_STRUCTURE_ITEM_CONTAINER_RPCS,
};

/// `APrimalStructureBed` RepLayout (PDB `GetLifetimeReplicatedProps @ 0x00b28510`,
/// base `APrimalStructureSeating` handles 1..79 + `LinkedPlayerID +0xfb4`,
/// `LinkedPlayerName +0xfb8`, `BedName +0xfc8`, `NextAllowedUseTime +0xfe8`).
const PRIMAL_STRUCTURE_BED_CMDS: &[StockRepCmd] = &[
    StockRepCmd { handle: 80, kind: 9, elem_size: 4, name: "LinkedPlayerID", prop_class: "UInt32Property", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 81, kind: 19, elem_size: 16, name: "LinkedPlayerName", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 82, kind: 19, elem_size: 16, name: "BedName", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 83, kind: 2, elem_size: 8, name: "NextAllowedUseTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
];
pub const PRIMAL_STRUCTURE_BED: StockClassSpec = StockClassSpec {
    short_name: "PrimalStructureBed",
    class_path: "/Script/ShooterGame.PrimalStructureBed",
    super_class: Some("/Script/ShooterGame.PrimalStructureSeating"),
    fields_base: 103,
    field_count: 4,
    max_field_index: 107,
    cmds: PRIMAL_STRUCTURE_BED_CMDS,
    rpcs: PRIMAL_STRUCTURE_ITEM_CONTAINER_RPCS,
};

const PRIMAL_CHARACTER_STATUS_COMPONENT_CMDS: &[StockRepCmd] = &[
    StockRepCmd { handle: 1, kind: 3, elem_size: 1, name: "bIsActive", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 2, kind: 3, elem_size: 1, name: "bReplicates", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 3, kind: 4, elem_size: 4, name: "MaxStatusValues", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 4, kind: 4, elem_size: 4, name: "MaxStatusValues[1]", prop_class: "FloatProperty", detail: "-", array_index: 1, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 5, kind: 4, elem_size: 4, name: "MaxStatusValues[2]", prop_class: "FloatProperty", detail: "-", array_index: 2, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 6, kind: 4, elem_size: 4, name: "MaxStatusValues[3]", prop_class: "FloatProperty", detail: "-", array_index: 3, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 7, kind: 4, elem_size: 4, name: "MaxStatusValues[4]", prop_class: "FloatProperty", detail: "-", array_index: 4, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 8, kind: 4, elem_size: 4, name: "MaxStatusValues[5]", prop_class: "FloatProperty", detail: "-", array_index: 5, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 9, kind: 4, elem_size: 4, name: "MaxStatusValues[6]", prop_class: "FloatProperty", detail: "-", array_index: 6, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 10, kind: 4, elem_size: 4, name: "MaxStatusValues[7]", prop_class: "FloatProperty", detail: "-", array_index: 7, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 11, kind: 4, elem_size: 4, name: "MaxStatusValues[8]", prop_class: "FloatProperty", detail: "-", array_index: 8, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 12, kind: 4, elem_size: 4, name: "MaxStatusValues[9]", prop_class: "FloatProperty", detail: "-", array_index: 9, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 13, kind: 4, elem_size: 4, name: "MaxStatusValues[10]", prop_class: "FloatProperty", detail: "-", array_index: 10, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 14, kind: 4, elem_size: 4, name: "MaxStatusValues[11]", prop_class: "FloatProperty", detail: "-", array_index: 11, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 15, kind: 3, elem_size: 1, name: "bAllowLevelUps", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 16, kind: 5, elem_size: 4, name: "BaseCharacterLevel", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 17, kind: 2, elem_size: 2, name: "ExtraCharacterLevel", prop_class: "UInt16Property", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 18, kind: 4, elem_size: 4, name: "ReplicatedExperiencePoints", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 19, kind: 4, elem_size: 4, name: "HypoCharacterInsulationValue", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 20, kind: 4, elem_size: 4, name: "HyperCharacterInsulationValue", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 21, kind: 0, elem_size: 1, name: "StatusValueModifierDescriptionIndices", prop_class: "ArrayProperty", detail: "ByteProperty", array_index: 0, condition: 5, flags: 0x3, array_inner_class: "ByteProperty", array_inner_detail: "-", array_inner_size: 1 },
    StockRepCmd { handle: 22, kind: 4, elem_size: 4, name: "AdditionalStatusValues", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 5, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 23, kind: 4, elem_size: 4, name: "AdditionalStatusValues[1]", prop_class: "FloatProperty", detail: "-", array_index: 1, condition: 5, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 24, kind: 4, elem_size: 4, name: "AdditionalStatusValues[2]", prop_class: "FloatProperty", detail: "-", array_index: 2, condition: 5, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 25, kind: 4, elem_size: 4, name: "AdditionalStatusValues[3]", prop_class: "FloatProperty", detail: "-", array_index: 3, condition: 5, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 26, kind: 4, elem_size: 4, name: "AdditionalStatusValues[4]", prop_class: "FloatProperty", detail: "-", array_index: 4, condition: 5, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 27, kind: 4, elem_size: 4, name: "AdditionalStatusValues[5]", prop_class: "FloatProperty", detail: "-", array_index: 5, condition: 5, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 28, kind: 4, elem_size: 4, name: "AdditionalStatusValues[6]", prop_class: "FloatProperty", detail: "-", array_index: 6, condition: 5, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 29, kind: 4, elem_size: 4, name: "AdditionalStatusValues[7]", prop_class: "FloatProperty", detail: "-", array_index: 7, condition: 5, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 30, kind: 4, elem_size: 4, name: "AdditionalStatusValues[8]", prop_class: "FloatProperty", detail: "-", array_index: 8, condition: 5, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 31, kind: 4, elem_size: 4, name: "AdditionalStatusValues[9]", prop_class: "FloatProperty", detail: "-", array_index: 9, condition: 5, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 32, kind: 4, elem_size: 4, name: "AdditionalStatusValues[10]", prop_class: "FloatProperty", detail: "-", array_index: 10, condition: 5, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 33, kind: 4, elem_size: 4, name: "AdditionalStatusValues[11]", prop_class: "FloatProperty", detail: "-", array_index: 11, condition: 5, flags: 0x3, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 34, kind: 4, elem_size: 4, name: "ReplicatedCurrentStatusValues", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 35, kind: 4, elem_size: 4, name: "ReplicatedCurrentStatusValues[1]", prop_class: "FloatProperty", detail: "-", array_index: 1, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 36, kind: 4, elem_size: 4, name: "ReplicatedCurrentStatusValues[2]", prop_class: "FloatProperty", detail: "-", array_index: 2, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 37, kind: 4, elem_size: 4, name: "ReplicatedCurrentStatusValues[3]", prop_class: "FloatProperty", detail: "-", array_index: 3, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 38, kind: 4, elem_size: 4, name: "ReplicatedCurrentStatusValues[4]", prop_class: "FloatProperty", detail: "-", array_index: 4, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 39, kind: 4, elem_size: 4, name: "ReplicatedCurrentStatusValues[5]", prop_class: "FloatProperty", detail: "-", array_index: 5, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 40, kind: 4, elem_size: 4, name: "ReplicatedCurrentStatusValues[6]", prop_class: "FloatProperty", detail: "-", array_index: 6, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 41, kind: 4, elem_size: 4, name: "ReplicatedCurrentStatusValues[7]", prop_class: "FloatProperty", detail: "-", array_index: 7, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 42, kind: 4, elem_size: 4, name: "ReplicatedCurrentStatusValues[8]", prop_class: "FloatProperty", detail: "-", array_index: 8, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 43, kind: 4, elem_size: 4, name: "ReplicatedCurrentStatusValues[9]", prop_class: "FloatProperty", detail: "-", array_index: 9, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 44, kind: 4, elem_size: 4, name: "ReplicatedCurrentStatusValues[10]", prop_class: "FloatProperty", detail: "-", array_index: 10, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 45, kind: 4, elem_size: 4, name: "ReplicatedCurrentStatusValues[11]", prop_class: "FloatProperty", detail: "-", array_index: 11, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 46, kind: 4, elem_size: 4, name: "ReplicatedGlobalMaxStatusValues", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 47, kind: 4, elem_size: 4, name: "ReplicatedGlobalMaxStatusValues[1]", prop_class: "FloatProperty", detail: "-", array_index: 1, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 48, kind: 4, elem_size: 4, name: "ReplicatedGlobalMaxStatusValues[2]", prop_class: "FloatProperty", detail: "-", array_index: 2, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 49, kind: 4, elem_size: 4, name: "ReplicatedGlobalMaxStatusValues[3]", prop_class: "FloatProperty", detail: "-", array_index: 3, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 50, kind: 4, elem_size: 4, name: "ReplicatedGlobalMaxStatusValues[4]", prop_class: "FloatProperty", detail: "-", array_index: 4, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 51, kind: 4, elem_size: 4, name: "ReplicatedGlobalMaxStatusValues[5]", prop_class: "FloatProperty", detail: "-", array_index: 5, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 52, kind: 4, elem_size: 4, name: "ReplicatedGlobalMaxStatusValues[6]", prop_class: "FloatProperty", detail: "-", array_index: 6, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 53, kind: 4, elem_size: 4, name: "ReplicatedGlobalMaxStatusValues[7]", prop_class: "FloatProperty", detail: "-", array_index: 7, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 54, kind: 4, elem_size: 4, name: "ReplicatedGlobalMaxStatusValues[8]", prop_class: "FloatProperty", detail: "-", array_index: 8, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 55, kind: 4, elem_size: 4, name: "ReplicatedGlobalMaxStatusValues[9]", prop_class: "FloatProperty", detail: "-", array_index: 9, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 56, kind: 4, elem_size: 4, name: "ReplicatedGlobalMaxStatusValues[10]", prop_class: "FloatProperty", detail: "-", array_index: 10, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 57, kind: 4, elem_size: 4, name: "ReplicatedGlobalMaxStatusValues[11]", prop_class: "FloatProperty", detail: "-", array_index: 11, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 58, kind: 4, elem_size: 4, name: "ReplicatedBaseLevelMaxStatusValues", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 59, kind: 4, elem_size: 4, name: "ReplicatedBaseLevelMaxStatusValues[1]", prop_class: "FloatProperty", detail: "-", array_index: 1, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 60, kind: 4, elem_size: 4, name: "ReplicatedBaseLevelMaxStatusValues[2]", prop_class: "FloatProperty", detail: "-", array_index: 2, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 61, kind: 4, elem_size: 4, name: "ReplicatedBaseLevelMaxStatusValues[3]", prop_class: "FloatProperty", detail: "-", array_index: 3, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 62, kind: 4, elem_size: 4, name: "ReplicatedBaseLevelMaxStatusValues[4]", prop_class: "FloatProperty", detail: "-", array_index: 4, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 63, kind: 4, elem_size: 4, name: "ReplicatedBaseLevelMaxStatusValues[5]", prop_class: "FloatProperty", detail: "-", array_index: 5, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 64, kind: 4, elem_size: 4, name: "ReplicatedBaseLevelMaxStatusValues[6]", prop_class: "FloatProperty", detail: "-", array_index: 6, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 65, kind: 4, elem_size: 4, name: "ReplicatedBaseLevelMaxStatusValues[7]", prop_class: "FloatProperty", detail: "-", array_index: 7, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 66, kind: 4, elem_size: 4, name: "ReplicatedBaseLevelMaxStatusValues[8]", prop_class: "FloatProperty", detail: "-", array_index: 8, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 67, kind: 4, elem_size: 4, name: "ReplicatedBaseLevelMaxStatusValues[9]", prop_class: "FloatProperty", detail: "-", array_index: 9, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 68, kind: 4, elem_size: 4, name: "ReplicatedBaseLevelMaxStatusValues[10]", prop_class: "FloatProperty", detail: "-", array_index: 10, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 69, kind: 4, elem_size: 4, name: "ReplicatedBaseLevelMaxStatusValues[11]", prop_class: "FloatProperty", detail: "-", array_index: 11, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 70, kind: 4, elem_size: 4, name: "ReplicatedGlobalCurrentStatusValues", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 71, kind: 4, elem_size: 4, name: "ReplicatedGlobalCurrentStatusValues[1]", prop_class: "FloatProperty", detail: "-", array_index: 1, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 72, kind: 4, elem_size: 4, name: "ReplicatedGlobalCurrentStatusValues[2]", prop_class: "FloatProperty", detail: "-", array_index: 2, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 73, kind: 4, elem_size: 4, name: "ReplicatedGlobalCurrentStatusValues[3]", prop_class: "FloatProperty", detail: "-", array_index: 3, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 74, kind: 4, elem_size: 4, name: "ReplicatedGlobalCurrentStatusValues[4]", prop_class: "FloatProperty", detail: "-", array_index: 4, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 75, kind: 4, elem_size: 4, name: "ReplicatedGlobalCurrentStatusValues[5]", prop_class: "FloatProperty", detail: "-", array_index: 5, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 76, kind: 4, elem_size: 4, name: "ReplicatedGlobalCurrentStatusValues[6]", prop_class: "FloatProperty", detail: "-", array_index: 6, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 77, kind: 4, elem_size: 4, name: "ReplicatedGlobalCurrentStatusValues[7]", prop_class: "FloatProperty", detail: "-", array_index: 7, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 78, kind: 4, elem_size: 4, name: "ReplicatedGlobalCurrentStatusValues[8]", prop_class: "FloatProperty", detail: "-", array_index: 8, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 79, kind: 4, elem_size: 4, name: "ReplicatedGlobalCurrentStatusValues[9]", prop_class: "FloatProperty", detail: "-", array_index: 9, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 80, kind: 4, elem_size: 4, name: "ReplicatedGlobalCurrentStatusValues[10]", prop_class: "FloatProperty", detail: "-", array_index: 10, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 81, kind: 4, elem_size: 4, name: "ReplicatedGlobalCurrentStatusValues[11]", prop_class: "FloatProperty", detail: "-", array_index: 11, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 82, kind: 2, elem_size: 1, name: "CurrentStatusStates", prop_class: "Int8Property", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 83, kind: 2, elem_size: 1, name: "CurrentStatusStates[1]", prop_class: "Int8Property", detail: "-", array_index: 1, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 84, kind: 2, elem_size: 1, name: "CurrentStatusStates[2]", prop_class: "Int8Property", detail: "-", array_index: 2, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 85, kind: 2, elem_size: 1, name: "CurrentStatusStates[3]", prop_class: "Int8Property", detail: "-", array_index: 3, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 86, kind: 2, elem_size: 1, name: "CurrentStatusStates[4]", prop_class: "Int8Property", detail: "-", array_index: 4, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 87, kind: 2, elem_size: 1, name: "CurrentStatusStates[5]", prop_class: "Int8Property", detail: "-", array_index: 5, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 88, kind: 2, elem_size: 1, name: "CurrentStatusStates[6]", prop_class: "Int8Property", detail: "-", array_index: 6, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 89, kind: 2, elem_size: 1, name: "CurrentStatusStates[7]", prop_class: "Int8Property", detail: "-", array_index: 7, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 90, kind: 2, elem_size: 1, name: "CurrentStatusStates[8]", prop_class: "Int8Property", detail: "-", array_index: 8, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 91, kind: 2, elem_size: 1, name: "CurrentStatusStates[9]", prop_class: "Int8Property", detail: "-", array_index: 9, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 92, kind: 2, elem_size: 1, name: "CurrentStatusStates[10]", prop_class: "Int8Property", detail: "-", array_index: 10, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 93, kind: 2, elem_size: 1, name: "CurrentStatusStates[11]", prop_class: "Int8Property", detail: "-", array_index: 11, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 94, kind: 4, elem_size: 4, name: "DinoImprintingQuality", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
];
const PRIMAL_CHARACTER_STATUS_COMPONENT_RPCS: &[StockRpcSpec] = &[
];
pub const PRIMAL_CHARACTER_STATUS_COMPONENT: StockClassSpec = StockClassSpec {
    short_name: "PrimalCharacterStatusComponent",
    class_path: "/Script/ShooterGame.PrimalCharacterStatusComponent",
    super_class: Some("/Script/Engine.ActorComponent"),
    fields_base: 2,
    field_count: 17,
    max_field_index: 19,
    cmds: PRIMAL_CHARACTER_STATUS_COMPONENT_CMDS,
    rpcs: PRIMAL_CHARACTER_STATUS_COMPONENT_RPCS,
};

const PRIMAL_INVENTORY_COMPONENT_CMDS: &[StockRepCmd] = &[
    StockRepCmd { handle: 1, kind: 3, elem_size: 1, name: "bIsActive", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 2, kind: 3, elem_size: 1, name: "bReplicates", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 3, kind: 4, elem_size: 4, name: "MaxInventoryWeight", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
];
const PRIMAL_INVENTORY_COMPONENT_RPCS: &[StockRpcSpec] = &[
    StockRpcSpec { field_net_index: 6, name: "NetAddItemToSlot", owner_class: "/Script/ShooterGame.PrimalInventoryComponent", flags: 0x00024cc0, params: RPC_PARAMS_NETADDITEMTOSLOT },
    StockRpcSpec { field_net_index: 7, name: "ServerAddItemToSlot", owner_class: "/Script/ShooterGame.PrimalInventoryComponent", flags: 0x00220cc0, params: RPC_PARAMS_SERVERADDITEMTOSLOT },
    StockRpcSpec { field_net_index: 11, name: "ServerRemoveItemFromSlot", owner_class: "/Script/ShooterGame.PrimalInventoryComponent", flags: 0x00220cc0, params: RPC_PARAMS_SERVERREMOVEITEMFROMSLOT },
];
pub const PRIMAL_INVENTORY_COMPONENT: StockClassSpec = StockClassSpec {
    short_name: "PrimalInventoryComponent",
    class_path: "/Script/ShooterGame.PrimalInventoryComponent",
    super_class: Some("/Script/Engine.ActorComponent"),
    fields_base: 2,
    field_count: 14,
    max_field_index: 16,
    cmds: PRIMAL_INVENTORY_COMPONENT_CMDS,
    rpcs: PRIMAL_INVENTORY_COMPONENT_RPCS,
};

const CHARACTER_MOVEMENT_COMPONENT_CMDS: &[StockRepCmd] = &[
    StockRepCmd { handle: 1, kind: 3, elem_size: 1, name: "bIsActive", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
    StockRepCmd { handle: 2, kind: 3, elem_size: 1, name: "bReplicates", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1, array_inner_class: "-", array_inner_detail: "-", array_inner_size: 0 },
];
const CHARACTER_MOVEMENT_COMPONENT_RPCS: &[StockRpcSpec] = &[
    StockRpcSpec { field_net_index: 2, name: "ClientAckGoodMove", owner_class: "/Script/Engine.CharacterMovementComponent", flags: 0x01020c40, params: RPC_PARAMS_CLIENTACKGOODMOVE },
    StockRpcSpec { field_net_index: 3, name: "ClientAdjustPosition", owner_class: "/Script/Engine.CharacterMovementComponent", flags: 0x01820c40, params: RPC_PARAMS_CLIENTADJUSTPOSITION },
    StockRpcSpec { field_net_index: 6, name: "ClientVeryShortAdjustPosition", owner_class: "/Script/Engine.CharacterMovementComponent", flags: 0x01820c40, params: RPC_PARAMS_CLIENTVERYSHORTADJUSTPOSITION },
    StockRpcSpec { field_net_index: 8, name: "ServerMove", owner_class: "/Script/Engine.CharacterMovementComponent", flags: 0x80220c40, params: RPC_PARAMS_SERVERMOVE },
    StockRpcSpec { field_net_index: 9, name: "ServerMoveDual", owner_class: "/Script/Engine.CharacterMovementComponent", flags: 0x80220c40, params: RPC_PARAMS_SERVERMOVEDUAL },
    StockRpcSpec { field_net_index: 10, name: "ServerMoveDualOnlyRotation", owner_class: "/Script/Engine.CharacterMovementComponent", flags: 0x80220c40, params: RPC_PARAMS_SERVERMOVEDUALONLYROTATION },
    StockRpcSpec { field_net_index: 11, name: "ServerMoveDualWithRotation", owner_class: "/Script/Engine.CharacterMovementComponent", flags: 0x80a20c40, params: RPC_PARAMS_SERVERMOVEDUALWITHROTATION },
    StockRpcSpec { field_net_index: 12, name: "ServerMoveOld", owner_class: "/Script/Engine.CharacterMovementComponent", flags: 0x80220c40, params: RPC_PARAMS_SERVERMOVEOLD },
    StockRpcSpec { field_net_index: 13, name: "ServerMoveOldWithRotation", owner_class: "/Script/Engine.CharacterMovementComponent", flags: 0x80a20c40, params: RPC_PARAMS_SERVERMOVEOLDWITHROTATION },
    StockRpcSpec { field_net_index: 14, name: "ServerMoveOnlyRotation", owner_class: "/Script/Engine.CharacterMovementComponent", flags: 0x80220c40, params: RPC_PARAMS_SERVERMOVEONLYROTATION },
    StockRpcSpec { field_net_index: 15, name: "ServerMoveWithRotation", owner_class: "/Script/Engine.CharacterMovementComponent", flags: 0x80a20c40, params: RPC_PARAMS_SERVERMOVEWITHROTATION },
];
pub const CHARACTER_MOVEMENT_COMPONENT: StockClassSpec = StockClassSpec {
    short_name: "CharacterMovementComponent",
    class_path: "/Script/Engine.CharacterMovementComponent",
    super_class: Some("/Script/Engine.PawnMovementComponent"),
    fields_base: 2,
    field_count: 14,
    max_field_index: 16,
    cmds: CHARACTER_MOVEMENT_COMPONENT_CMDS,
    rpcs: CHARACTER_MOVEMENT_COMPONENT_RPCS,
};

/// All 10 core replicated classes plus `UCharacterMovementComponent`, and the
/// Stage 149-C PDB-derived classes (`MatineeActor`, instanced-static-mesh
/// components, item-container/supply-crate structures, dropped items).
pub const ALL_CORE_STOCK_CLASSES: &[&StockClassSpec] = &[
    &WORLD_SETTINGS,
    &SHOOTER_GAME_STATE,
    &DAY_CYCLE_MANAGER,
    &SHOOTER_PLAYER_CONTROLLER,
    &SHOOTER_PLAYER_STATE,
    &SHOOTER_CHARACTER,
    &PRIMAL_DINO_CHARACTER,
    &PRIMAL_STRUCTURE,
    &PRIMAL_CHARACTER_STATUS_COMPONENT,
    &PRIMAL_INVENTORY_COMPONENT,
    &CHARACTER_MOVEMENT_COMPONENT,
    &SHOOTER_WEAPON,
    &MATINEE_ACTOR,
    &INSTANCED_STATIC_MESH_COMPONENT,
    &HIERARCHICAL_INSTANCED_STATIC_MESH_COMPONENT,
    &PRIMAL_STRUCTURE_ITEM_CONTAINER,
    &PRIMAL_STRUCTURE_ITEM_CONTAINER_SUPPLY_CRATE,
    &PRIMAL_STRUCTURE_DOOR,
    &PRIMAL_STRUCTURE_WATER_PIPE,
    &PRIMAL_STRUCTURE_SEATING,
    &PRIMAL_STRUCTURE_BED,
    &DROPPED_ITEM,
    &DROPPED_ITEM_EGG,
    &DROPPED_ITEM_TORCH,
    &DROPPED_ITEM_MISSION,
];

/// Builds full inherited `FClassNetCache`s for every generated stock class (all 38 dumped
/// classes from [`crate::gen_layouts`], including the 11 hand-verified classes above).
pub use crate::gen_layouts::{BpRpcFunction, build_all_stock_net_caches, build_blueprint_net_cache};

/// Looks up one of the 11 verified stock classes by short name or full UE4 path.
pub fn find_stock_class(name_or_path: &str) -> Option<&'static StockClassSpec> {
    ALL_CORE_STOCK_CLASSES
        .iter()
        .copied()
        .find(|s| s.short_name == name_or_path || s.class_path == name_or_path)
}

/// Verified cooked parents for door pieces. These two classes are absent
/// from the generated layout table and can be missing on a streamed install.
pub fn door_piece_parent(class_name: &str) -> Option<&'static str> {
    match class_name {
        // Stone_Door/Door_Stone -> Door_Base_SM -> PrimalStructureDoor.
        "Door_Stone_C" => Some("PrimalStructureDoor"),
        // Doorframe_Base_SM -> Wall_Base_Small_SM -> StructureBaseBP.
        "Doorframe_Stone_C" => Some("PrimalStructure"),
        _ => None,
    }
}

/// Static UE 4.5 `NetGUID` outer-chain registry (`Package -> Class -> Default__<Class>` CDO
/// archetypes) for all 10 core replicated classes and `UCharacterMovementComponent`.
#[derive(Clone, Copy, Debug)]
pub struct StockNetGuidRegistry {
    pub script_engine_pkg: NetworkGuid,
    pub script_shooter_pkg: NetworkGuid,
    pub world_settings_class: NetworkGuid,
    pub world_settings_archetype: NetworkGuid,
    pub shooter_game_state_class: NetworkGuid,
    pub shooter_game_state_archetype: NetworkGuid,
    pub day_cycle_manager_class: NetworkGuid,
    pub day_cycle_manager_archetype: NetworkGuid,
    pub shooter_player_controller_class: NetworkGuid,
    pub shooter_player_controller_archetype: NetworkGuid,
    pub shooter_player_state_class: NetworkGuid,
    pub shooter_player_state_archetype: NetworkGuid,
    pub shooter_character_class: NetworkGuid,
    pub shooter_character_archetype: NetworkGuid,
    pub primal_dino_character_class: NetworkGuid,
    pub primal_dino_character_archetype: NetworkGuid,
    pub primal_structure_class: NetworkGuid,
    pub primal_structure_archetype: NetworkGuid,
    pub status_component_class: NetworkGuid,
    pub status_component_archetype: NetworkGuid,
    pub inventory_component_class: NetworkGuid,
    pub inventory_component_archetype: NetworkGuid,
    pub movement_component_class: NetworkGuid,
    pub movement_component_archetype: NetworkGuid,
    pub shooter_hud_class: NetworkGuid,
    pub shooter_weapon_class: NetworkGuid,
    pub shooter_weapon_archetype: NetworkGuid,
}

impl StockNetGuidRegistry {
    /// Registers deterministic static package -> class -> `Default__<Class>` archetype outer
    /// chains in `cache` for all 10 core classes plus `UCharacterMovementComponent`.
    pub fn register_all(cache: &mut NetGuidCache) -> Self {
        let engine_guid = Guid::ZERO;
        let shooter_guid = Guid::ZERO;

        let (script_engine_pkg, world_settings_class, world_settings_archetype) =
            cache.register_class_and_archetype("/Script/Engine", "WorldSettings", engine_guid);
        let (_, movement_component_class, movement_component_archetype) = cache
            .register_class_and_archetype(
                "/Script/Engine",
                "CharacterMovementComponent",
                engine_guid,
            );

        let (script_shooter_pkg, shooter_game_state_class, shooter_game_state_archetype) = cache
            .register_class_and_archetype("/Script/ShooterGame", "ShooterGameState", shooter_guid);
        let (_, day_cycle_manager_class, day_cycle_manager_archetype) = cache
            .register_class_and_archetype("/Script/ShooterGame", "DayCycleManager", shooter_guid);
        let (_, shooter_player_controller_class, shooter_player_controller_archetype) = cache
            .register_class_and_archetype(
                "/Script/ShooterGame",
                "ShooterPlayerController",
                shooter_guid,
            );
        let (_, shooter_player_state_class, shooter_player_state_archetype) = cache
            .register_class_and_archetype(
                "/Script/ShooterGame",
                "ShooterPlayerState",
                shooter_guid,
            );
        let (_, shooter_character_class, shooter_character_archetype) = cache
            .register_class_and_archetype("/Script/ShooterGame", "ShooterCharacter", shooter_guid);
        let (_, primal_dino_character_class, primal_dino_character_archetype) = cache
            .register_class_and_archetype(
                "/Script/ShooterGame",
                "PrimalDinoCharacter",
                shooter_guid,
            );
        let (_, primal_structure_class, primal_structure_archetype) = cache
            .register_class_and_archetype("/Script/ShooterGame", "PrimalStructure", shooter_guid);
        let (_, status_component_class, status_component_archetype) = cache
            .register_class_and_archetype(
                "/Script/ShooterGame",
                "PrimalCharacterStatusComponent",
                shooter_guid,
            );
        let (_, inventory_component_class, inventory_component_archetype) = cache
            .register_class_and_archetype(
                "/Script/ShooterGame",
                "PrimalInventoryComponent",
                shooter_guid,
            );
        let (_, shooter_hud_class, _) = cache
            .register_class_and_archetype("/Script/ShooterGame", "ShooterHUD", shooter_guid);
        let (_, shooter_weapon_class, shooter_weapon_archetype) = cache
            .register_class_and_archetype("/Script/ShooterGame", "ShooterWeapon", shooter_guid);

        Self {
            script_engine_pkg,
            script_shooter_pkg,
            world_settings_class,
            world_settings_archetype,
            shooter_game_state_class,
            shooter_game_state_archetype,
            day_cycle_manager_class,
            day_cycle_manager_archetype,
            shooter_player_controller_class,
            shooter_player_controller_archetype,
            shooter_player_state_class,
            shooter_player_state_archetype,
            shooter_character_class,
            shooter_character_archetype,
            primal_dino_character_class,
            primal_dino_character_archetype,
            primal_structure_class,
            primal_structure_archetype,
            status_component_class,
            status_component_archetype,
            inventory_component_class,
            inventory_component_archetype,
            movement_component_class,
            movement_component_archetype,
            shooter_hud_class,
            shooter_weapon_class,
            shooter_weapon_archetype,
        }
    }
}

fn ark_net_detail<'a>(prop_class: &str, detail: &'a str) -> &'a str {
    if prop_class == "ByteProperty"
        && let Some((n, _)) = detail.split_once(':')
    {
        return n;
    }
    detail
}

/// Exports all 11 verified stock classes and their core RPCs in the exact `ark_contracts::net_layout`
/// tab-separated text format (`N`/`F`/`L`/`P`/`D`) consumed by `games/evolved/ark-net`.
pub fn export_ark_net_layout_dump() -> String {
    let mut out = String::with_capacity(64 * 1024);
    let mut emitted_rpc_layouts = std::collections::HashSet::<String>::new();

    for spec in ALL_CORE_STOCK_CLASSES {
        // ClassNetCache entry: flatten all inherited+own RPC indices under this class with
        // fields_base = 0 and field_count = max_field_index so `ark_net::layout::Index::max_index`
        // equals the exact stock `FClassNetCache::GetMaxIndex()` and `Index::field` resolves every
        // inherited RPC index directly.
        let _ = writeln!(
            out,
            "N	{}	0	{}	-",
            spec.class_path, spec.max_field_index
        );
        for rpc in spec.rpcs {
            let _ = writeln!(out, "F	{}	R	{}", rpc.field_net_index, rpc.name);
        }

        // Class RepLayout: expand dynamic arrays into (ArrayCmd, InnerCmd, ReturnCmd) plus
        // trailing ReturnCmd matching `ark_net::props::handles`.
        let mut expanded_cmds: Vec<(u8, u16, u16, u16, u16, &str, &str)> = Vec::new();
        for (p_idx, cmd) in spec.cmds.iter().enumerate() {
            if cmd.kind == 0 {
                let start = expanded_cmds.len();
                let end_cmd = (start + 3) as u16;
                expanded_cmds.push((
                    0,
                    end_cmd,
                    cmd.elem_size,
                    cmd.handle,
                    p_idx as u16,
                    "ArrayProperty",
                    "-",
                ));
                let inner_cls = if cmd.array_inner_class == "-" {
                    "ByteProperty"
                } else {
                    cmd.array_inner_class
                };
                let inner_det = ark_net_detail(inner_cls, cmd.array_inner_detail);
                expanded_cmds.push((
                    5,
                    0,
                    cmd.array_inner_size.max(1),
                    1,
                    p_idx as u16,
                    inner_cls,
                    inner_det,
                ));
                expanded_cmds.push((1, 0, 0, 0, p_idx as u16, "-", "-"));
            } else {
                let det = ark_net_detail(cmd.prop_class, cmd.detail);
                expanded_cmds.push((
                    cmd.kind,
                    0,
                    cmd.elem_size,
                    cmd.handle,
                    p_idx as u16,
                    cmd.prop_class,
                    det,
                ));
            }
        }
        // Final Return terminator command.
        expanded_cmds.push((1, 0, 0, 0, 0, "-", "-"));

        let _ = writeln!(
            out,
            "L	{}	class	{}	{}",
            spec.class_path,
            spec.cmds.len(),
            expanded_cmds.len()
        );
        for cmd in spec.cmds {
            let _ = writeln!(
                out,
                "P	{}	{}	0	0	-1	{}	{:#x}",
                cmd.name, cmd.array_index, cmd.condition, cmd.flags
            );
        }
        for (kind, end_cmd, elem_size, rel_handle, parent, pcls, det) in &expanded_cmds {
            let _ = writeln!(
                out,
                "D	{kind}	{end_cmd}	{elem_size}	0	{rel_handle}	{parent}	{pcls}	{det}"
            );
        }

        // RPC function RepLayouts keyed under `<spec.class_path>.<rpc.name>`.
        for rpc in spec.rpcs {
            let fn_owner = format!("{}.{}", spec.class_path, rpc.name);
            if !emitted_rpc_layouts.insert(fn_owner.clone()) {
                continue;
            }
            let mut fn_parents: Vec<(&str, usize, usize)> = Vec::new();
            let mut fn_cmds: Vec<(u8, u16, u16, u16, &str, &str)> = Vec::new();
            for (pi, param) in rpc.params.iter().enumerate() {
                let cstart = fn_cmds.len();
                if !param.struct_fields.is_empty() {
                    for sf in param.struct_fields {
                        let det = ark_net_detail(sf.prop_class, sf.detail);
                        fn_cmds.push((
                            5,
                            sf.elem_size,
                            (fn_cmds.len() + 1) as u16,
                            pi as u16,
                            sf.prop_class,
                            det,
                        ));
                    }
                } else {
                    let det = ark_net_detail(param.prop_class, param.detail);
                    fn_cmds.push((
                        5,
                        param.elem_size,
                        (fn_cmds.len() + 1) as u16,
                        pi as u16,
                        param.prop_class,
                        det,
                    ));
                }
                let cend = fn_cmds.len();
                fn_parents.push((param.name, cstart, cend));
            }
            let _ = writeln!(
                out,
                "L	{fn_owner}	function	{}	{}",
                fn_parents.len(),
                fn_cmds.len()
            );
            for (pname, cstart, cend) in &fn_parents {
                let _ = writeln!(out, "P	{pname}	0	{cstart}	{cend}	-1	0	0x0");
            }
            for (kind, elem_size, rel_handle, parent, pcls, det) in &fn_cmds {
                let _ = writeln!(
                    out,
                    "D	{kind}	0	{elem_size}	0	{rel_handle}	{parent}	{pcls}	{det}"
                );
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::replayout::RepLayout;

    #[test]
    fn door_lock_flags_match_native_property_bits() {
        use crate::bitstream::{BitReader, BitWriter};
        use crate::netguid::PackageMapClient;
        use crate::replayout::{PropValue, RepState, ReplicationFlags};

        let door = PRIMAL_STRUCTURE_DOOR.build_rep_layout();
        // Isolate the four door fields with a fresh checksum bit and terminator.
        // The Island capture has only locked set. The control sets only admin.
        for (locked, admin, bits) in [
            (true, false, [0xb8, 0x78, 0x01, 0x2b, 0x06, 0x00, 0x00]),
            (false, true, [0xb8, 0x78, 0x05, 0x23, 0x06, 0x00, 0x00]),
        ] {
            let mut expected = door.default_values();
            let mut shadow = RepState::new(&door);
            // Force all four fields onto the wire, including explicit false and closed.
            for (name, value) in [
                ("bIsPinLocked", false),
                ("bAdminOnlyAccess", admin),
                ("bIsLocked", locked),
            ] {
                door.set_by_name(&mut expected, name, PropValue::Bool(value));
                door.set_by_name(&mut shadow.values, name, PropValue::Bool(!value));
            }
            door.set_by_name(&mut shadow.values, "DoorOpenState", PropValue::Int8(1));
            let mut received = shadow.values.clone();
            let mut pm = PackageMapClient::new();
            let mut cache = NetGuidCache::new();
            let mut reader = BitReader::new(&bits, 52).unwrap();
            door.receive_properties(&mut reader, &mut received, &mut pm, &mut cache).unwrap();
            assert_eq!(reader.bits_left(), 0);
            for name in ["bIsLocked", "bAdminOnlyAccess", "bIsPinLocked", "DoorOpenState"] {
                assert_eq!(door.get_by_name(&received, name), door.get_by_name(&expected, name), "{name}");
            }

            let mut writer = BitWriter::new();
            door.send_properties(&mut writer, &expected, &mut shadow, ReplicationFlags::default(), &mut pm, &cache)
                .unwrap();
            assert_eq!(writer.num_bits(), 52);
            assert_eq!(writer.as_bytes(), bits);
        }
    }

    #[test]
    fn all_ten_core_stock_classes_and_movement_build_cleanly_with_exact_handles() {
        assert_eq!(ALL_CORE_STOCK_CLASSES.len(), 25);
        for spec in ALL_CORE_STOCK_CLASSES {
            let layout: RepLayout = spec.build_rep_layout();
            let cache = spec.build_class_net_cache();
            if spec.cmds.first().is_some_and(|c| c.handle > 1) {
                assert!(
                    layout.properties.len() > spec.cmds.len(),
                    "{}: expected inherited parent commands before handle {}",
                    spec.class_path,
                    spec.cmds[0].handle
                );
            } else {
                assert_eq!(layout.properties.len(), spec.cmds.len(), "{}", spec.class_path);
            }
            for (idx, prop) in layout.properties.iter().enumerate() {
                assert_eq!(
                    prop.handle as usize,
                    idx + 1,
                    "{}: non-contiguous handle at index {idx} ({})",
                    spec.class_path,
                    prop.name
                );
            }
            assert_eq!(cache.max_field_index(), spec.max_field_index);
            assert_eq!(cache.checksum(), spec.checksum());
            assert_ne!(cache.checksum(), 0);
        }

        // Verify wire handles for structure subclasses.
        let door = PRIMAL_STRUCTURE_DOOR.build_rep_layout();
        assert_eq!(door.property_by_handle(45).unwrap().1.name, "bManualPlacementOnShip");
        assert_eq!(door.property_by_handle(46).unwrap().1.name, "bIsPinLocked");
        assert_eq!(door.property_by_handle(47).unwrap().1.name, "bAdminOnlyAccess");
        assert_eq!(door.property_by_handle(48).unwrap().1.name, "bIsLocked");
        assert_eq!(door.property_by_handle(49).unwrap().1.name, "DoorOpenState");

        let container = PRIMAL_STRUCTURE_ITEM_CONTAINER.build_rep_layout();
        assert_eq!(container.property_by_handle(50).unwrap().1.name, "bIsLocked");
        assert_eq!(container.property_by_handle(51).unwrap().1.name, "bIsPinLocked");

        let pipe = PRIMAL_STRUCTURE_WATER_PIPE.build_rep_layout();
        assert_eq!(pipe.property_by_handle(45).unwrap().1.name, "bManualPlacementOnShip");
        assert_eq!(pipe.property_by_handle(46).unwrap().1.name, "bHasWater");

        let seating = PRIMAL_STRUCTURE_SEATING.build_rep_layout();
        assert_eq!(seating.property_by_handle(77).unwrap().1.name, "bIsUsingAlternateFuel");
        assert_eq!(seating.property_by_handle(78).unwrap().1.name, "SeatedCharacter");
        assert_eq!(seating.property_by_handle(79).unwrap().1.name, "CharacterPerSeat");

        let bed = PRIMAL_STRUCTURE_BED.build_rep_layout();
        assert_eq!(bed.property_by_handle(78).unwrap().1.name, "SeatedCharacter");
        assert_eq!(bed.property_by_handle(80).unwrap().1.name, "LinkedPlayerID");
        assert_eq!(bed.property_by_handle(81).unwrap().1.name, "LinkedPlayerName");
        assert_eq!(bed.property_by_handle(82).unwrap().1.name, "BedName");
        assert_eq!(bed.property_by_handle(83).unwrap().1.name, "NextAllowedUseTime");

        // Verify exact stock v361.7 handles across core classes.
        let gs = SHOOTER_GAME_STATE.build_rep_layout();
        assert_eq!(gs.property_by_handle(stock_handles::GAME_STATE_NUM_PLAYER_CONNECTED).unwrap().1.name, "NumPlayerConnected");
        assert_eq!(gs.property_by_handle(stock_handles::GAME_STATE_DAY_NUMBER).unwrap().1.name, "DayNumber");
        assert_eq!(gs.property_by_handle(stock_handles::GAME_STATE_DAY_TIME).unwrap().1.name, "DayTime");
        assert_eq!(gs.property_by_handle(stock_handles::GAME_STATE_NETWORK_TIME).unwrap().1.name, "NetworkTime");

        let pc = SHOOTER_PLAYER_CONTROLLER.build_rep_layout();
        assert_eq!(pc.property_by_handle(stock_handles::ACTOR_REMOTE_ROLE).unwrap().1.name, "RemoteRole");
        assert_eq!(pc.property_by_handle(stock_handles::ACTOR_ROLE).unwrap().1.name, "Role");
        assert_eq!(pc.property_by_handle(stock_handles::PC_PLAYER_STATE).unwrap().1.name, "PlayerState");
        assert_eq!(pc.property_by_handle(stock_handles::PC_PAWN).unwrap().1.name, "Pawn");

        let ps = SHOOTER_PLAYER_STATE.build_rep_layout();
        assert_eq!(ps.property_by_handle(stock_handles::PS_PLAYER_NAME).unwrap().1.name, "PlayerName");
        assert_eq!(ps.property_by_handle(stock_handles::PS_UNIQUE_ID).unwrap().1.name, "UniqueID");

        let ch = SHOOTER_CHARACTER.build_rep_layout();
        assert_eq!(ch.property_by_handle(stock_handles::CHAR_REPLICATED_CURRENT_HEALTH).unwrap().1.name, "ReplicatedCurrentHealth");
        assert_eq!(ch.property_by_handle(stock_handles::SHOOTER_CHAR_PLAYER_NAME).unwrap().1.name, "PlayerName");
        assert_eq!(ch.property_by_handle(stock_handles::SHOOTER_CHAR_CURRENT_WEAPON).unwrap().1.name, "CurrentWeapon");

        let weapon = SHOOTER_WEAPON.build_rep_layout();
        assert_eq!(weapon.property_by_handle(stock_handles::WEAPON_ASSOCIATED_ITEM_NET_INFO).unwrap().1.name, "AssociatedItemNetInfo");
        assert_eq!(weapon.property_by_handle(stock_handles::WEAPON_MY_PAWN).unwrap().1.name, "MyPawn");
        assert_eq!(weapon.property_by_handle(stock_handles::WEAPON_CURRENT_AMMO_IN_CLIP).unwrap().1.name, "CurrentAmmoInClip");

        let st = PRIMAL_CHARACTER_STATUS_COMPONENT.build_rep_layout();
        assert_eq!(st.property_by_handle(stock_handles::STATUS_MAX_HEALTH).unwrap().1.name, "MaxStatusValues");
        assert_eq!(st.property_by_handle(stock_handles::STATUS_CURRENT_HEALTH).unwrap().1.name, "ReplicatedCurrentStatusValues");

        let inv = PRIMAL_INVENTORY_COMPONENT.build_rep_layout();
        assert_eq!(inv.property_by_handle(stock_handles::INV_MAX_INVENTORY_WEIGHT).unwrap().1.name, "MaxInventoryWeight");

        // Verify exact stock RPC FieldNetIndices.
        let pc_cache = SHOOTER_PLAYER_CONTROLLER.build_class_net_cache();
        assert_eq!(pc_cache.index_of("ClientEnableNetworkVoice"), Some(stock_rpc_indices::CLIENT_ENABLE_NETWORK_VOICE));
        assert_eq!(pc_cache.index_of("ClientGotoState"), Some(stock_rpc_indices::CLIENT_GOTO_STATE));
        assert_eq!(pc_cache.index_of("ClientRestart"), Some(stock_rpc_indices::CLIENT_RESTART));
        assert_eq!(pc_cache.index_of("ClientSetViewTarget"), Some(stock_rpc_indices::CLIENT_SET_VIEW_TARGET));
        assert_eq!(pc_cache.index_of("ServerAcknowledgePossession"), Some(stock_rpc_indices::SERVER_ACKNOWLEDGE_POSSESSION));
        assert_eq!(pc_cache.index_of("ServerNotifyLoadedWorld"), Some(stock_rpc_indices::SERVER_NOTIFY_LOADED_WORLD));
        assert_eq!(pc_cache.index_of("ServerShortTimeout"), Some(stock_rpc_indices::SERVER_SHORT_TIMEOUT));
        assert_eq!(pc_cache.index_of("ServerUpdateCamera"), Some(stock_rpc_indices::SERVER_UPDATE_CAMERA));
        assert_eq!(pc_cache.index_of("ServerProcessNetExecCommand"), Some(stock_rpc_indices::SERVER_PROCESS_NET_EXEC_COMMAND));
        assert_eq!(pc_cache.index_of("ServerCheat"), Some(stock_rpc_indices::SERVER_CHEAT));
        assert_eq!(pc_cache.index_of("ServerGlobalCommand"), Some(stock_rpc_indices::SERVER_GLOBAL_COMMAND));

        let mv_cache = CHARACTER_MOVEMENT_COMPONENT.build_class_net_cache();
        assert_eq!(mv_cache.index_of("ClientAckGoodMove"), Some(stock_rpc_indices::CLIENT_ACK_GOOD_MOVE));
        assert_eq!(mv_cache.index_of("ClientAdjustPosition"), Some(stock_rpc_indices::CLIENT_ADJUST_POSITION));
        assert_eq!(mv_cache.index_of("ServerMove"), Some(stock_rpc_indices::SERVER_MOVE));
        assert_eq!(mv_cache.index_of("ServerMoveDual"), Some(stock_rpc_indices::SERVER_MOVE_DUAL));
        assert_eq!(mv_cache.index_of("ServerMoveDualOnlyRotation"), Some(stock_rpc_indices::SERVER_MOVE_DUAL_ONLY_ROTATION));
        assert_eq!(mv_cache.index_of("ServerMoveDualWithRotation"), Some(stock_rpc_indices::SERVER_MOVE_DUAL_WITH_ROTATION));
        assert_eq!(mv_cache.index_of("ServerMoveOld"), Some(stock_rpc_indices::SERVER_MOVE_OLD));
        assert_eq!(mv_cache.index_of("ServerMoveOldWithRotation"), Some(stock_rpc_indices::SERVER_MOVE_OLD_WITH_ROTATION));
        assert_eq!(mv_cache.index_of("ServerMoveOnlyRotation"), Some(stock_rpc_indices::SERVER_MOVE_ONLY_ROTATION));
        assert_eq!(mv_cache.index_of("ServerMoveWithRotation"), Some(stock_rpc_indices::SERVER_MOVE_WITH_ROTATION));
        // Exact stock param counts (raw-stock-netlayout.txt 8943-9028).
        for (name, n) in [
            ("ServerMoveDualOnlyRotation", 5usize),
            ("ServerMoveDualWithRotation", 15),
            ("ServerMoveOldWithRotation", 4),
            ("ServerMoveOnlyRotation", 3),
            ("ServerMoveWithRotation", 10),
        ] {
            let def = mv_cache.get_by_index(mv_cache.index_of(name).unwrap()).unwrap();
            assert_eq!(def.params.len(), n, "{name} param count");
        }
    }

    #[test]
    fn stock_netguid_registry_builds_exact_outer_chains() {
        let mut cache = NetGuidCache::new();
        let reg = StockNetGuidRegistry::register_all(&mut cache);
        assert_eq!(
            cache.full_path(reg.shooter_game_state_archetype).as_deref(),
            Some("/Script/ShooterGame.Default__ShooterGameState")
        );
        assert_eq!(
            cache.full_path(reg.shooter_player_controller_archetype).as_deref(),
            Some("/Script/ShooterGame.Default__ShooterPlayerController")
        );
        assert_eq!(
            cache.full_path(reg.shooter_player_state_archetype).as_deref(),
            Some("/Script/ShooterGame.Default__ShooterPlayerState")
        );
        assert_eq!(
            cache.full_path(reg.shooter_character_archetype).as_deref(),
            Some("/Script/ShooterGame.Default__ShooterCharacter")
        );
        assert_eq!(
            cache.full_path(reg.status_component_class).as_deref(),
            Some("/Script/ShooterGame.PrimalCharacterStatusComponent")
        );
        assert_eq!(
            cache.full_path(reg.inventory_component_class).as_deref(),
            Some("/Script/ShooterGame.PrimalInventoryComponent")
        );
        assert_eq!(
            cache.full_path(reg.movement_component_class).as_deref(),
            Some("/Script/Engine.CharacterMovementComponent")
        );
    }

    /// The seven RPCs the recorded-layout audit found missing from the saved
    /// stock tables. Indices come from the seven saved `net-layout.txt` class
    /// ranges; flags and params from the client/server
    /// `Z_Construct_UFunction_*` bodies (they agree). Neighbour slots are
    /// asserted as wrong-index controls so a renumbering cannot pass.
    #[test]
    fn pdb_verified_missing_rpcs_have_exact_indices_flags_and_params() {
        use crate::bitstream::{BitReader, BitWriter};
        use crate::gen_layouts::find_gen_class;
        use crate::netguid::{NetGuidCache, PackageMapClient};
        use crate::replayout::{
            PropType, PropValue, RpcDirection, read_prop_value, write_prop_value,
        };

        type Params = &'static [(&'static str, PropType)];
        let cases: &[(&str, &str, u32, u32, RpcDirection, Params)] = &[
            ("ShooterWeapon", "StartUnequip", 55, 0x0402_4cc0, RpcDirection::NetMulticast, &[]),
            (
                "PrimalBuff",
                "ClientReceiveRelatedMissionData",
                32,
                0x0102_0cc0,
                RpcDirection::Client,
                &[
                    ("InMission", PropType::Object),
                    ("InHasRelatedMission", PropType::Bool),
                ],
            ),
            (
                "PrimalBuff",
                "Multi_SyncBuffLifetime",
                34,
                0x0402_4cc0,
                RpcDirection::NetMulticast,
                &[("NewDeactivateAfterTime", PropType::Float)],
            ),
            ("PrimalBuff", "NetDeactivate", 35, 0x0002_4cc0, RpcDirection::NetMulticast, &[]),
            ("PrimalBuff", "NetResetBuffStart", 36, 0x0002_4cc0, RpcDirection::NetMulticast, &[]),
        ];
        for &(class, name, index, flags, direction, params) in cases {
            let cache = find_gen_class(class)
                .unwrap_or_else(|| panic!("{class} gen spec"))
                .build_inherited_class_net_cache();
            assert_eq!(cache.index_of(name), Some(index), "{class}.{name} index");
            let def = cache.get_by_index(index).unwrap_or_else(|| panic!("{class}.{name} at {index}"));
            assert_eq!(def.name, name, "{class} slot {index} is another RPC");
            assert_eq!(def.flags, flags, "{class}.{name} flags");
            assert_eq!(def.direction(), direction, "{class}.{name} direction");
            let got: Vec<(&str, PropType)> = def.params.iter().map(|(n, t)| (n.as_str(), t.clone())).collect();
            assert_eq!(got.as_slice(), params, "{class}.{name} params");
        }

        // Wrong-index controls in the generated tables.
        let weapon = find_gen_class("ShooterWeapon").unwrap().build_inherited_class_net_cache();
        assert_eq!(weapon.max_field_index(), 56);
        assert_eq!(weapon.get_by_index(54).unwrap().name, "ServerToggleAccessory");
        let buff = find_gen_class("PrimalBuff").unwrap().build_inherited_class_net_cache();
        assert_eq!(buff.max_field_index(), 39);
        assert_eq!(buff.get_by_index(38).unwrap().name, "ServerRequestRelatedMissionData");
        assert!(buff.get_by_index(33).is_none(), "33 is the DamageCauser property slot, not an RPC");
        assert!(buff.get_by_index(31).is_none(), "31 is the BuffStartTime property slot, not an RPC");

        // Door: hand-verified stock spec and generated spec must agree exactly.
        let door_stock = PRIMAL_STRUCTURE_DOOR.build_class_net_cache();
        let door_gen = find_gen_class("PrimalStructureDoor").unwrap().build_inherited_class_net_cache();
        for cache in [&door_stock, &door_gen] {
            assert_eq!(cache.index_of("NetGotoDoorState"), Some(77));
            let def = cache.get_by_index(77).unwrap();
            assert_eq!(def.flags, 0x0002_4cc0);
            assert_eq!(def.direction(), RpcDirection::NetMulticast);
            assert_eq!(def.params, vec![("DoorState".to_string(), PropType::Byte)]);
            assert_eq!(cache.max_field_index(), 78);
        }
        assert_eq!(door_stock.get_by_index(77), door_gen.get_by_index(77), "stock and generated Door RPCs diverge");
        assert!(door_stock.get_by_index(76).is_none(), "76 is the DoorOpenState property slot");

        // ShowInstances: stock spec (also inherited verbatim by the hierarchical
        // subclass spec) with a typed `TArray<int>` first param.
        for spec in [INSTANCED_STATIC_MESH_COMPONENT, HIERARCHICAL_INSTANCED_STATIC_MESH_COMPONENT] {
            let cache = spec.build_class_net_cache();
            assert_eq!(cache.index_of("MulticastShowInstances"), Some(15), "{}", spec.short_name);
            assert_eq!(cache.get_by_index(14).unwrap().name, "MulticastShowInstance");
            assert_eq!(cache.get_by_index(13).unwrap().name, "MulticastHideInstance");
            let def = cache.get_by_index(15).unwrap();
            assert_eq!(def.flags, 0x0002_4cc0);
            assert_eq!(def.direction(), RpcDirection::NetMulticast);
            assert_eq!(
                def.params,
                vec![
                    ("Indices".to_string(), PropType::DynamicArray(Box::new(PropType::Int32))),
                    ("bMarkRenderStateDirty".to_string(), PropType::Bool),
                ]
            );
        }

        // Codec proof for the array element: int32 elements round-trip exactly,
        // and the old byte-element typing cannot reproduce the same values.
        let cache = INSTANCED_STATIC_MESH_COMPONENT.build_class_net_cache();
        let def = cache.get_by_index(15).unwrap().clone();
        let values = [
            PropValue::Array(vec![PropValue::Int32(7), PropValue::Int32(-3)]),
            PropValue::Bool(true),
        ];
        let guid_cache = NetGuidCache::new();
        let mut pm = PackageMapClient::new();
        let mut writer = BitWriter::new();
        for ((_, ty), value) in def.params.iter().zip(&values) {
            write_prop_value(&mut writer, ty, value, &mut pm, &guid_cache).unwrap();
        }
        let bits = writer.num_bits();
        let bytes = writer.into_bytes();
        let decode = |types: &[PropType]| -> Option<(Vec<PropValue>, usize)> {
            let mut pm = PackageMapClient::new();
            let mut cache = NetGuidCache::new();
            let mut reader = BitReader::new(&bytes, bits).ok()?;
            let mut out = Vec::new();
            for ty in types {
                out.push(read_prop_value(&mut reader, ty, &mut pm, &mut cache).ok()?);
            }
            Some((out, reader.bits_left()))
        };
        let types: Vec<PropType> = def.params.iter().map(|(_, t)| t.clone()).collect();
        assert_eq!(decode(&types), Some((values.to_vec(), 0)), "ShowInstances codec round-trip");
        let wrong_types = [
            PropType::DynamicArray(Box::new(PropType::Byte)),
            PropType::Bool,
        ];
        assert_ne!(
            decode(&wrong_types),
            Some((values.to_vec(), 0)),
            "byte-element control must not reproduce the int32 payload"
        );
    }
}

