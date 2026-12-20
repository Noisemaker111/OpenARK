use super::*;

/// Resolves an actor's backing `UPrimalInventoryComponent`
/// `(ObjectId, leaf_subobject_name, inventory_class_name)` from `World`, checking the
/// actor's `MyInventoryComponent` object-ref first (real `.ark` saves) and falling back
/// to its owned `children_of` hierarchy (synthetic / delta-omitted saves).
///
/// The returned `leaf_subobject_name` (`names_of(inv_id)[0]`, e.g. `"PrimalInventory1"`,
/// `"PrimalInventoryBP_AnvilBench_C1"`, `"PrimalInventoryBP_Forge_C1"`) matches the exact
/// stably-named Blueprint default subobject on the client so `attach_subobject(..., true)`
/// resolves via `StaticFindObject(Actor, Name)` instead of allocating a bare 0-slot component.
/// The class name (e.g. `"PrimalInventoryBP_Forge_C"`) lets callers register the real
/// cooked Blueprint class GUID instead of the bare C++ component class, so the client's
/// `F`/`E` radial gates (`StaticFindObject` on the exact subobject) open.
pub fn find_actor_inventory_subobject(
    world: &World,
    actor_id: ObjectId,
) -> Option<(ObjectId, String, String)> {
    let leaf_name = |oid: ObjectId| -> Option<String> {
        let leaf = world
            .objects()
            .names_of(oid)
            .and_then(|chain| chain.first())
            .map(|&r| world.names().resolve(r))
            .filter(|s| !s.is_empty())?;
        Some(leaf)
    };
    let inv_class_name = |oid: ObjectId| -> String {
        world
            .objects()
            .class_of(oid)
            .map(|r| world.names().resolve(r))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "PrimalInventoryComponent".to_string())
    };

    if let Some(SavedObjRef::Index(idx)) = world
        .objects()
        .get_obj_ref(actor_id, world.names(), "MyInventoryComponent")
        && idx >= 0
    {
        let resolved = world
            .objects()
            .resolve_save_index(idx)
            .filter(|&oid| world.objects().is_active(oid))
            .or_else(|| {
                let direct = ObjectId {
                    index: idx as u32,
                    generation: 0,
                };
                world.objects().is_active(direct).then_some(direct)
            });
        if let Some(inv_id) = resolved {
            let name = leaf_name(inv_id).unwrap_or_else(|| "PrimalInventory1".to_string());
            let cls = inv_class_name(inv_id);
            return Some((inv_id, name, cls));
        }
    }

    for child in world.objects().children_of(actor_id) {
        if !world.objects().is_active(child) {
            continue;
        }
        let cls_matches = world
            .objects()
            .class_of(child)
            .map(|r| name_has_token(&world.names().resolve(r), "primalinventory"))
            .unwrap_or(false);
        let name_opt = leaf_name(child);
        let name_matches = name_opt
            .as_deref()
            .map(|s| name_has_token(s, "primalinventory"))
            .unwrap_or(false);
        if cls_matches || name_matches {
            let name = name_opt.unwrap_or_else(|| "PrimalInventory1".to_string());
            let cls = inv_class_name(child);
            return Some((child, name, cls));
        }
    }
    None
}

/// Exact stock status-subobject leaf name for species whose cooked Blueprint uses a
/// distinct CDO name instead of the generic `MyCharacterStatusComponent`
/// (stock Coelacanth is `DinoCharacterStatus_BP_Coel_C1`).
pub fn stock_dino_status_subobject_name(actor_class_name: &str) -> Option<&'static str> {
    match actor_class_name {
        "Coel_Character_BP_Ocean_C" | "Coel_Character_BP_C" => Some("DinoCharacterStatus_BP_Coel_C1"),
        "Dodo_Character_BP_C" => Some("DinoCharacterStatus_BP_Dodo_C1"),
        "Dilo_Character_BP_C" => Some("DinoCharacterStatus_BP_Dilo_C1"),
        "Dolphin_Character_BP_C" => Some("DinoCharacterStatus_BP_Dolphin_C1"),
        "Gacha_Claus_Character_BP_C" => Some("DinoCharacterStatus_BP_Gacha"),
        "Lystro_Character_BP_C" => Some("DinoCharacterStatus_BP_Lystro_C1"),
        "Manta_Character_BP_C" => Some("DinoCharacterStatus_BP_Manta_C1"),
        "Megalodon_Character_BP_C" => Some("DinoCharacterStatus_BP_Mega_C1"),
        "Moschops_Character_BP_C" => Some("DinoCharacterStatus_BP_Moschops_C1"),
        "Titanosaur_Character_BP_C" => Some("DinoCharacterStatus_BP_Titanosaur_C2"),
        "Trilobite_Character_C" => Some("DinoCharacterStatus_BP_Trilobite_C1"),
        "Turtle_Character_BP_C" => Some("DinoCharacterStatus_BP_Turtle_C1"),
        "Salmon_Character_BP_C" => Some("DinoCharacterStatus_BP_C1"),
        "Piranha_Character_BP_C" => Some("DinoCharacterStatus_BP_Piranha_C1"),
        "Para_Character_BP_C" => Some("DinoCharacterStatus_BP_Para_C1"),
        "Trike_Character_BP_C" => Some("DinoCharacterStatus_BP_Trike_C1"),
        "Raptor_Character_BP_C" => Some("DinoCharacterStatus_BP_Raptor_C1"),
        _ => None,
    }
}

/// Resolves a dino actor's backing `UPrimalCharacterStatusComponent` subobject
/// `(ObjectId, leaf_subobject_name, status_class_name)` from `World`, mirroring
/// `find_actor_inventory_subobject`: the saved `MyCharacterStatusComponent` object-ref
/// first (real `.ark` saves, e.g. `DinoCharacterStatus_BP_<Species>_C`), then the owned
/// `children_of` hierarchy. Stock attaches this subobject on every replicated dino and
/// clients read level/XP/stats from it — without it dino nameplates show `Lvl 1`.
pub fn find_actor_status_subobject(
    world: &World,
    actor_id: ObjectId,
) -> Option<(ObjectId, String, String)> {
    let actor_class = world
        .objects()
        .class_of(actor_id)
        .map(|r| world.names().resolve(r))
        .unwrap_or_default();
    let leaf_name = |oid: ObjectId| -> Option<String> {
        let leaf = world
            .objects()
            .names_of(oid)
            .and_then(|chain| chain.first())
            .map(|&r| world.names().resolve(r))
            .filter(|s| !s.is_empty())?;
        Some(leaf)
    };
    let status_class_name = |oid: ObjectId| -> String {
        world
            .objects()
            .class_of(oid)
            .map(|r| world.names().resolve(r))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "PrimalCharacterStatusComponent".to_string())
    };
    let resolved_name = |oid: ObjectId| -> String {
        leaf_name(oid)
            .filter(|leaf| leaf != "MyCharacterStatusComponent")
            .or_else(|| stock_dino_status_subobject_name(&actor_class).map(str::to_string))
            .unwrap_or_else(|| "MyCharacterStatusComponent".to_string())
    };

    if let Some(SavedObjRef::Index(idx)) = world
        .objects()
        .get_obj_ref(actor_id, world.names(), "MyCharacterStatusComponent")
        && idx >= 0
    {
        let resolved = world
            .objects()
            .resolve_save_index(idx)
            .filter(|&oid| world.objects().is_active(oid))
            .or_else(|| {
                let direct = ObjectId {
                    index: idx as u32,
                    generation: 0,
                };
                world.objects().is_active(direct).then_some(direct)
            });
        if let Some(status_id) = resolved {
            let name = resolved_name(status_id);
            let cls = status_class_name(status_id);
            return Some((status_id, name, cls));
        }
    }

    for child in world.objects().children_of(actor_id) {
        if !world.objects().is_active(child) {
            continue;
        }
        let cls_matches = world
            .objects()
            .class_of(child)
            .map(|r| {
                name_has_any_token(
                    &world.names().resolve(r),
                    &["characterstatus", "dinocharacterstatus"],
                )
            })
            .unwrap_or(false);
        let name_opt = leaf_name(child);
        let name_matches = name_opt
            .as_deref()
            .map(|s| name_has_any_token(s, &["characterstatus", "dinocharacterstatus"]))
            .unwrap_or(false);
        if cls_matches || name_matches {
            let name = resolved_name(child);
            let cls = status_class_name(child);
            return Some((child, name, cls));
        }
    }
    None
}

/// The base component registers levels and XP (0055fbd0). Only the player
/// subclass registers MaxStatusValues and ReplicatedCurrentStatusValues
/// (0087ed17, 0087f1df). Dinos use the global arrays (006f67e0).
pub(super) fn sync_dino_status_subobject(
    net: &mut ark_server_net::server::DedicatedNetServer,
    dino_guid: NetworkGuid,
    status_guid: NetworkGuid,
    status: &ark_gameplay::status::CharacterStatus,
    state: &DinoWireState,
) {
    net.set_subobject_property(
        dino_guid,
        status_guid,
        "BaseCharacterLevel",
        PropValue::Int32(status.base_character_level),
    );
    net.set_subobject_property(
        dino_guid,
        status_guid,
        "ExtraCharacterLevel",
        PropValue::UInt16(status.extra_character_level),
    );
    net.set_subobject_property(
        dino_guid,
        status_guid,
        "ReplicatedExperiencePoints",
        PropValue::Float(status.experience_points),
    );
    net.set_subobject_property(
        dino_guid,
        status_guid,
        "bAllowLevelUps",
        PropValue::Bool(state.allow_level_ups && status.allow_level_ups),
    );
    if state.replicate_imprint {
        net.set_subobject_property(
            dino_guid, status_guid, "DinoImprintingQuality", PropValue::Float(status.imprinting_quality),
        );
    }
    // ServerSyncReplicatedValues 0057b544 copies global arrays only when
    // bReplicateGlobalStatusValues is enabled. Wild creatures still send levels.
    if !state.replicate_globals {
        return;
    }
    for idx in 0..12 {
        let suffix = if idx == 0 { String::new() } else { format!("[{idx}]") };
        let current = match idx {
            0 => state.current_health,
            2 => state.current_torpor,
            _ => status.current_values[idx],
        };
        for (field, value) in [
            ("ReplicatedGlobalMaxStatusValues", status.max_values[idx]),
            ("ReplicatedBaseLevelMaxStatusValues", status.base_level_max_values[idx]),
            ("ReplicatedGlobalCurrentStatusValues", current),
        ] {
            net.set_subobject_property(
                dino_guid, status_guid, &format!("{field}{suffix}"), PropValue::Float(value),
            );
        }
    }
}

/// Returns `true` iff `leaf_name` is a Blueprint CDO default subobject that already exists on a
/// freshly-spawned client actor (resolved via `StaticFindObject(Actor, Name)` in
/// `UActorChannel::ReadContentBlockHeader`), and `false` for dynamically spawned runtime
/// subobjects (such as tamed dino `DinoTamedInventoryComponent_*_C_0` created by `NewObject` at
/// tame time, which MUST replicate with `bStablyNamed = false` + their cooked `UClass` GUID so
/// the client constructs and attaches them via `OnSubobjectCreatedFromReplication` instead of
/// failing `StaticFindObject` and closing the `UNetConnection`).
pub fn is_stably_named_inventory_subobject(leaf_name: &str) -> bool {
    if leaf_name.starts_with("DinoTamedInventoryComponent") {
        return false;
    }
    if let Some((_, suffix)) = leaf_name.rsplit_once("_C_")
        && !suffix.is_empty()
        && suffix.bytes().all(|b| b.is_ascii_digit())
    {
        return false;
    }
    true
}

pub(super) fn append_remaining_stock_handles(
    b: &mut ark_server_net::replayout::RepLayoutBuilder,
    spec: &StockClassSpec,
    reserved_handles: &[u16],
) {
    let full = spec.build_rep_layout();
    for prop in full.properties {
        if reserved_handles.contains(&prop.handle) {
            continue;
        }
        b.add_with_handle(
            prop.handle,
            prop.name,
            prop.array_index,
            prop.ty,
            prop.condition,
            prop.rep_notify,
        );
    }
}

/// Builds `PlayerPawnTest_Male_C` backed by verified stock v361.7 `AShooterCharacter` handles
/// (`Role = 13`, `RemoteRole = 4`, `ReplicatedMovement = 6`, `ReplicatedCurrentHealth = 57`,
/// `PlayerName = 85`, plus all remaining 141 stock handles).
pub fn build_player_pawn_net_class() -> (RepLayout, ClassNetCache) {
    let mut b = RepLayout::builder("PlayerPawnTest_Male_C");
    // Slots 0..5 match `runtime.rs` positional writes while emitting exact stock wire handles.
    b.add_with_handle(
        stock_handles::ACTOR_ROLE,
        "Role",
        0,
        PropType::Enum { max_value: 5 },
        LifetimeCondition::None,
        None,
    );
    b.add_with_handle(
        stock_handles::ACTOR_REMOTE_ROLE,
        "RemoteRole",
        0,
        PropType::Enum { max_value: 5 },
        LifetimeCondition::None,
        None,
    );
    b.add_with_handle(
        stock_handles::ACTOR_REPLICATED_MOVEMENT,
        "ReplicatedMovement",
        0,
        PropType::RepMovement,
        LifetimeCondition::SimulatedOrPhysics,
        None,
    );
    b.add_with_handle(
        stock_handles::CHAR_REPLICATED_CURRENT_HEALTH,
        "ReplicatedCurrentHealth",
        0,
        PropType::Float,
        LifetimeCondition::None,
        None,
    );
    b.add_with_handle(
        stock_handles::SHOOTER_CHAR_PLAYER_NAME,
        "PlayerName",
        0,
        PropType::Str,
        LifetimeCondition::None,
        None,
    );
    append_remaining_stock_handles(
        &mut b,
        &SHOOTER_CHARACTER,
        &[
            stock_handles::ACTOR_ROLE,
            stock_handles::ACTOR_REMOTE_ROLE,
            stock_handles::ACTOR_REPLICATED_MOVEMENT,
            stock_handles::CHAR_REPLICATED_CURRENT_HEALTH,
            stock_handles::SHOOTER_CHAR_PLAYER_NAME,
        ],
    );
    let layout = b.build();

    // The pawn and its movement component share an actor channel, but
    // each uses its own ClassNetCache. Putting ServerMove on the pawn
    // overwrote an actor RPC and shortened the wrapped index bitstream.
    let cache = ark_server_net::gen_layouts::find_gen_class("PlayerPawnTest_Male_C")
        .expect("generated survivor class")
        .build_inherited_class_net_cache();
    (layout, cache)
}

/// Builds `AShooterPlayerController` backed by verified stock v361.7 handles (`Role = 13`,
/// `RemoteRole = 4`, `Pawn = 18`, `PlayerState = 17`, `TargetViewRotation = 19`,
/// `CurrentPlayerCharacterLocation = 20`) and exact stock `FClassNetCache` RPC indices (`MaxIndex = 362`).
pub fn build_player_controller_net_class() -> (RepLayout, ClassNetCache) {
    let mut b = RepLayout::builder("ShooterPlayerController");
    b.add_with_handle(
        stock_handles::ACTOR_ROLE,
        "Role",
        0,
        PropType::Enum { max_value: 5 },
        LifetimeCondition::None,
        None,
    );
    b.add_with_handle(
        stock_handles::ACTOR_REMOTE_ROLE,
        "RemoteRole",
        0,
        PropType::Enum { max_value: 5 },
        LifetimeCondition::None,
        None,
    );
    b.add_with_handle(
        stock_handles::PC_PAWN,
        "Pawn",
        0,
        PropType::Object,
        LifetimeCondition::None,
        None,
    );
    // Slot 3: local-only shadow slot (handle = 0, never transmitted on wire) for `runtime.rs`
    // positional write `pc.properties[3] = PropValue::Str(player_name)`.
    b.add_with_handle(0, "LocalPlayerName", 0, PropType::Str, LifetimeCondition::OwnerOnly, None);
    append_remaining_stock_handles(
        &mut b,
        &SHOOTER_PLAYER_CONTROLLER,
        &[
            stock_handles::ACTOR_ROLE,
            stock_handles::ACTOR_REMOTE_ROLE,
            stock_handles::PC_PAWN,
        ],
    );
    let layout = b.build();

    let mut cache = SHOOTER_PLAYER_CONTROLLER.build_class_net_cache();
    cache.add_alias_or_rpc(
        "ServerChatMessage",
        stock_rpc_indices::SERVER_SEND_CHAT_MESSAGE,
        RpcFunctionDef {
            name: "ServerChatMessage".into(),
            flags: func_flags::NET | func_flags::NET_SERVER | func_flags::NET_RELIABLE,
            params: vec![("Message".into(), PropType::Str)],
        },
    );
    cache.add_alias_or_rpc(
        "ServerRequestRespawn",
        stock_rpc_indices::SERVER_REQUEST_RESPAWN_AT_POINT,
        RpcFunctionDef {
            name: "ServerRequestRespawn".into(),
            flags: func_flags::NET | func_flags::NET_SERVER | func_flags::NET_RELIABLE,
            params: vec![],
        },
    );
    (layout, cache)
}

/// Saved dinosaurs all spawn against this table, even when the species
/// declares additional fields. The offline audit checks those differences.
pub const DINO_NETWORK_CLASS: &str = "Dino_Character_BP_C";

/// Match a full class path or the CDO of that same package. Mod packages
/// may reuse a stock short name with an entirely different wire layout.
pub fn dino_rpc_table(path: &str) -> Option<&'static str> {
    let (package, name) = path.rsplit_once('.')?;
    let name = name.strip_prefix("Default__").unwrap_or(name);
    ark_server_net::dino_rpc_ranges::DINO_RPC_RANGES.iter().find_map(|&(key, _, _)| {
        let (pkg, class) = key.rsplit_once('.')?;
        (class.eq_ignore_ascii_case(name) && pkg.eq_ignore_ascii_case(package)).then_some(key)
    })
}

pub fn weapon_network_class(package: &str, class: &str) -> &'static str {
    if let Some(stem) = package.strip_prefix("/Game/PrimalEarth/CoreBlueprints/Weapons/")
        && class.strip_suffix("_C").is_some_and(|name| name.eq_ignore_ascii_case(stem))
        && let Some(native) = ark_server_net::stock_projectile_class(class)
    {
        return native;
    }
    "ShooterWeapon"
}

/// Builds `Dino_Character_BP_C` backed by all 165 verified stock v361.7 `APrimalDinoCharacter` handles.
pub fn build_dino_net_class() -> (RepLayout, ClassNetCache) {
    let mut b = RepLayout::builder(DINO_NETWORK_CLASS);
    b.add_with_handle(
        stock_handles::ACTOR_ROLE,
        "Role",
        0,
        PropType::Enum { max_value: 5 },
        LifetimeCondition::None,
        None,
    );
    b.add_with_handle(
        stock_handles::ACTOR_REMOTE_ROLE,
        "RemoteRole",
        0,
        PropType::Enum { max_value: 5 },
        LifetimeCondition::None,
        None,
    );
    b.add_with_handle(
        stock_handles::ACTOR_REPLICATED_MOVEMENT,
        "ReplicatedMovement",
        0,
        PropType::RepMovement,
        LifetimeCondition::SimulatedOrPhysics,
        None,
    );
    b.add_with_handle(
        stock_handles::CHAR_REPLICATED_CURRENT_HEALTH,
        "ReplicatedCurrentHealth",
        0,
        PropType::Float,
        LifetimeCondition::None,
        None,
    );
    b.add_with_handle(
        stock_handles::ACTOR_TARGETING_TEAM,
        "TargetingTeam",
        0,
        PropType::Int32,
        LifetimeCondition::None,
        None,
    );
    append_remaining_stock_handles(
        &mut b,
        &PRIMAL_DINO_CHARACTER,
        &[
            stock_handles::ACTOR_ROLE,
            stock_handles::ACTOR_REMOTE_ROLE,
            stock_handles::ACTOR_REPLICATED_MOVEMENT,
            stock_handles::CHAR_REPLICATED_CURRENT_HEALTH,
            stock_handles::ACTOR_TARGETING_TEAM,
        ],
    );
    let layout = b.build();
    let mut cache = PRIMAL_DINO_CHARACTER.build_class_net_cache();
    cache.class_name = "Dino_Character_BP_C".to_string();
    (layout, cache)
}

/// Builds `APrimalStructure` backed by all 45 verified stock v361.7 handles.
pub fn build_structure_net_class() -> (RepLayout, ClassNetCache) {
    let mut b = RepLayout::builder("PrimalStructure");
    b.add_with_handle(
        stock_handles::ACTOR_ROLE,
        "Role",
        0,
        PropType::Enum { max_value: 5 },
        LifetimeCondition::None,
        None,
    );
    b.add_with_handle(
        stock_handles::ACTOR_REMOTE_ROLE,
        "RemoteRole",
        0,
        PropType::Enum { max_value: 5 },
        LifetimeCondition::None,
        None,
    );
    b.add_with_handle(
        stock_handles::STRUCT_REPLICATED_HEALTH,
        "ReplicatedHealth",
        0,
        PropType::Float,
        LifetimeCondition::None,
        None,
    );
    b.add_with_handle(
        stock_handles::ACTOR_TARGETING_TEAM,
        "TargetingTeam",
        0,
        PropType::Int32,
        LifetimeCondition::None,
        None,
    );
    append_remaining_stock_handles(
        &mut b,
        &PRIMAL_STRUCTURE,
        &[
            stock_handles::ACTOR_ROLE,
            stock_handles::ACTOR_REMOTE_ROLE,
            stock_handles::STRUCT_REPLICATED_HEALTH,
            stock_handles::ACTOR_TARGETING_TEAM,
        ],
    );
    let layout = b.build();
    let cache = PRIMAL_STRUCTURE.build_class_net_cache();
    (layout, cache)
}

/// Builds `AShooterWeapon` backed by all 23 verified stock handles (the `AActor` prefix
/// 1..16 plus its own 7 replicated fields 17..23: `AssociatedItemNetInfo = 18`,
/// `MyPawn = 19`, `CurrentAmmo = 20`, `CurrentAmmoInClip = 21` (OwnerOnly), etc.).
pub fn build_shooter_weapon_net_class() -> (RepLayout, ClassNetCache) {
    (
        SHOOTER_WEAPON.build_rep_layout(),
        SHOOTER_WEAPON.build_class_net_cache(),
    )
}

/// Builds `AShooterGameState` backed by all 194 verified stock v361.7 handles (`NumPlayerConnected = 27`,
/// `DayNumber = 37`, `DayTime = 38`, `NetworkTime = 39`, etc.).
pub fn build_game_state_net_class() -> (RepLayout, ClassNetCache) {
    (
        SHOOTER_GAME_STATE.build_rep_layout(),
        SHOOTER_GAME_STATE.build_class_net_cache(),
    )
}

pub(super) fn net_name_to_string(name: &NetName) -> String {
    match name {
        NetName::Hardcoded(idx) => format!("Hardcoded({idx})"),
        NetName::Dynamic { name, number } => {
            if *number > 0 {
                format!("{name}_{}", number - 1)
            } else {
                name.clone()
            }
        }
    }
}

/// Build exactly the network tables used at startup without binding sockets,
/// loading a map, or running a simulation. Used by the offline API audit.
pub fn register_core_net_tables(net: &mut ark_server_net::server::DedicatedNetServer) -> StockNetGuidRegistry {
    // 1. Register all 11 canonical stock v361.7 classes & static NetGUID outer chains.
    let stock_guids = net.register_stock_ark_classes();
    if !net.layouts.contains_key("InstancedFoliageActor") {
        net.layouts.insert(
            "InstancedFoliageActor".to_string(),
            RepLayout::builder("InstancedFoliageActor").build(),
        );
    }

    // 2. Override the 5 legacy/runtime-indexed classes with stock-handle-backed layouts preserving
    //    `runtime.rs` / `smoke_client.rs` positional slot compatibility.
    let (pawn_layout, pawn_cache) = build_player_pawn_net_class();
    let (pc_layout, pc_cache) = build_player_controller_net_class();
    let (dino_layout, dino_cache) = build_dino_net_class();
    let (struct_layout, struct_cache) = build_structure_net_class();
    let (gs_layout, gs_cache) = build_game_state_net_class();
    let (weapon_layout, weapon_cache) = build_shooter_weapon_net_class();

    net.register_class(pawn_layout, pawn_cache);
    net.register_class(pc_layout, pc_cache);
    net.register_class(dino_layout, dino_cache);
    net.register_class(struct_layout, struct_cache);
    net.register_class(gs_layout, gs_cache);
    // Projectile weapons add five functions but no replicated properties.
    // Keep the original property handles alongside the derived RPC cache.
    let mut projectile_layout = weapon_layout.clone();
    projectile_layout.class_name = "ShooterWeapon_Projectile".into();
    net.layouts.insert(projectile_layout.class_name.clone(), projectile_layout);
    net.register_class(weapon_layout, weapon_cache);

    // 2b. Stage 88.46: mount every generated stock layout (38 classes, 591 RPCs).
    //     Existing manual caches keep precedence (exact-index conflicts skipped);
    //     missing entries are merged in, and classes without a manual cache get
    //     their full inherited gen cache registered for decode.
    for spec in ALL_GEN_CLASSES.iter().chain(EXTRA_GEN_CLASSES.iter()) {
        // Stage 151-A: mount the EXTRA generated layouts too (ShooterWeapon_*,
        // PrimalStructureTurret/Bed/Door, ...). Classes without a manual layout get an
        // empty RepLayout (their field handles are not in the PDB dump); the manual
        // `ShooterWeapon` / `PrimalStructure` / etc. layouts keep precedence.
        if !net.layouts.contains_key(spec.short_name) {
            net.layouts.insert(
                spec.short_name.to_string(),
                RepLayout::builder(spec.short_name).build(),
            );
        }
        let inherited = spec.build_inherited_class_net_cache();
        if let Some(existing) = net.net_caches.get_mut(spec.short_name) {
            for def in &inherited.functions {
                if let Some(idx) = inherited.index_of(&def.name)
                    && existing.index_of(&def.name).is_none()
                    && existing.get_by_index(idx).is_none()
                {
                    existing.add_alias_or_rpc(def.name.clone(), idx, def.clone());
                }
            }
        } else {
            net
                .net_caches
                .insert(spec.short_name.to_string(), inherited);
        }
    }

    ark_server_net::inherited_rpc::register(&mut net.net_caches);
    // Keep unverified Blueprint-only slots empty. Reuse proven inherited
    // signatures with the correct per-class bound for both send and receive.
    for &(key, base, end) in ark_server_net::dino_rpc_ranges::DINO_RPC_RANGES {
        let parent = &net.net_caches[DINO_NETWORK_CLASS];
        let mut entries: Vec<_> = parent.functions.iter()
            .map(|f| (parent.index_of(&f.name).expect("registered dino RPC"), f.clone()))
            .collect();
        for &(leaf, index, owner, name) in ark_server_net::dino_rpc_ranges::DINO_RPC_FIELDS {
            if leaf == key && let Some(def) = ark_server_net::cooked_rpc_signatures::definition(owner, name) {
                assert!(index >= parent.max_field_index() && index < end && parent.index_of(name).is_none());
                entries.push((index, def));
            }
        }
        net.net_caches.insert(key.into(), ClassNetCache::with_stock_indices(key, base, end, entries));
    }
    stock_guids
}

pub(super) fn register_core_ark_net_classes(
    udp: &mut UdpGameServer,
    rpc_queue: Arc<Mutex<VecDeque<PendingRpc>>>,
    client_rpc_state: Arc<Mutex<ClientRpcStateMap>>,
) -> StockNetGuidRegistry {
    let stock_guids = register_core_net_tables(&mut udp.net);
    for &(leaf, index, _, name) in ark_server_net::dino_rpc_ranges::DINO_RPC_FIELDS {
        if udp.net.net_caches[leaf].get_by_index(index).is_some_and(|f| f.direction() == RpcDirection::Server) {
            let q = Arc::clone(&rpc_queue);
            udp.net.rpc_router.register(leaf, name, move |ctx, args| {
                q.lock().unwrap().push_back(PendingRpc::MountedBlueprint {
                    connection_id: ctx.connection_id, actor_guid: ctx.actor_guid, rpc_name: name, args: args.to_vec(),
                });
                Ok(())
            });
        }
    }

    // 2c. Generic live routes for EVERY generated server RPC (own class table; inherited
    //     native RPCs resolve through `RpcRouter`'s super-class fallback, so dedicated
    //     typed handlers registered below on the parent class still win for subclasses).
    for spec in ALL_GEN_CLASSES.iter().chain(EXTRA_GEN_CLASSES.iter()) {
        for rpc in spec.rpcs {
            if gen_rpc_direction(rpc) != RpcDirection::Server {
                continue;
            }
            let q = Arc::clone(&rpc_queue);
            let st = Arc::clone(&client_rpc_state);
            let class_name = spec.short_name.to_string();
            let rpc_name = rpc.name.to_string();
            udp.net.rpc_router.register(
                spec.short_name,
                rpc.name,
                move |ctx, args| {
                    {
                        let mut map = st.lock().unwrap();
                        *map.entry(ctx.connection_id)
                            .or_default()
                            .stock_rpc_counts
                            .entry(rpc_name.clone())
                            .or_default() += 1;
                    }
                    q.lock().unwrap().push_back(PendingRpc::StockServerRpc {
                        connection_id: ctx.connection_id,
                        class_name: class_name.clone(),
                        rpc_name: rpc_name.clone(),
                        args: args.to_vec(),
                    });
                    Ok(())
                },
            );
        }
    }
    // `ServerExec` alias (idx 116 = `ServerCheat`) on the controller surface.
    {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net
            .rpc_router
            .register("ShooterPlayerController", "ServerExec", move |ctx, args| {
                if let Some(PropValue::Str(cmd)) = args.first() {
                    st.lock()
                        .unwrap()
                        .entry(ctx.connection_id)
                        .or_default()
                        .exec_commands
                        .push(cmd.clone());
                }
                q.lock().unwrap().push_back(PendingRpc::StockServerRpc {
                    connection_id: ctx.connection_id,
                    class_name: "ShooterPlayerController".to_string(),
                    rpc_name: "ServerExec".to_string(),
                    args: args.to_vec(),
                });
                Ok(())
            });
    }

    // 3. Wire inbound stock movement RPCs on `UCharacterMovementComponent`
    //    (`ServerMove = 8`, `ServerMoveDual = 9`, `ServerMoveOld = 12`).
    movement::register(udp, &rpc_queue, &client_rpc_state);

    // Stock rotation variants on `UCharacterMovementComponent` (raw-stock-netlayout
    // 851-865 flags, 8943-9028 params): DualOnlyRotation=10, DualWithRotation=11,
    // OldWithRotation=13, OnlyRotation=14, WithRotation=15. No `ServerMoveNoBase` in ASE.
    {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "CharacterMovementComponent",
            "ServerMoveDualOnlyRotation",
            move |ctx, args| {
                if args.len() < 5 {
                    return Err(format!(
                        "stock ServerMoveDualOnlyRotation expected 5 args, got {}",
                        args.len()
                    ));
                }
                // Stock params: (TimeStamp0, View0, TimeStamp, ClientRoll, View);
                // the Implementation is OnlyRotation(old) + OnlyRotation(new)
                // with the shared roll (0x1424da8d0).
                let time_stamp0 = match args[0] { PropValue::Float(v) => v, _ => 0.0 };
                let view0 = match args[1] { PropValue::UInt32(v) => v, _ => 0 };
                let timestamp = match args[2] { PropValue::Float(v) => v, _ => 0.0 };
                let client_roll = match args[3] { PropValue::Byte(b) => b, _ => 0 };
                let view = match args[4] { PropValue::UInt32(v) => v, _ => 0 };
                {
                    let mut map = st.lock().unwrap();
                    let entry = map.entry(ctx.connection_id).or_default();
                    entry.server_move_dual_only_rotation_count += 1;
                    entry.last_client_roll = client_roll;
                    entry.last_view = view;
                    entry.camera_pitch_and_yaw = view as i32;
                }
                let mut queue = q.lock().unwrap();
                queue.push_back(PendingRpc::ServerMoveOnlyRotation {
                    connection_id: ctx.connection_id,
                    actor_guid: ctx.actor_guid,
                    timestamp: time_stamp0,
                    client_roll,
                    view: view0,
                });
                queue.push_back(PendingRpc::ServerMoveOnlyRotation {
                    connection_id: ctx.connection_id,
                    actor_guid: ctx.actor_guid,
                    timestamp,
                    client_roll,
                    view,
                });
                Ok(())
            },
        );
    }

    {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "CharacterMovementComponent",
            "ServerMoveOnlyRotation",
            move |ctx, args| {
                if args.len() < 3 {
                    return Err(format!(
                        "stock ServerMoveOnlyRotation expected 3 args, got {}",
                        args.len()
                    ));
                }
                let timestamp = match args[0] { PropValue::Float(v) => v, _ => 0.0 };
                let client_roll = match args[1] { PropValue::Byte(b) => b, _ => 0 };
                let view = match args[2] { PropValue::UInt32(v) => v, _ => 0 };
                {
                    let mut map = st.lock().unwrap();
                    let entry = map.entry(ctx.connection_id).or_default();
                    entry.server_move_only_rotation_count += 1;
                    entry.last_client_roll = client_roll;
                    entry.last_view = view;
                    entry.camera_pitch_and_yaw = view as i32;
                }
                q.lock().unwrap().push_back(PendingRpc::ServerMoveOnlyRotation {
                    connection_id: ctx.connection_id,
                    actor_guid: ctx.actor_guid,
                    timestamp,
                    client_roll,
                    view,
                });
                Ok(())
            },
        );
    }

    // 4. Wire inbound stock `AShooterPlayerController` RPCs:
    //    `ServerAcknowledgePossession (89)`, `ServerNotifyLoadedWorld (94)`,
    //    `ServerShortTimeout (101)`, `ServerUpdateCamera (104)`, `ServerCheat (116)`,
    //    `ServerProcessNetExecCommand (96)`, `ServerSendChatMessage (333)`,
    //    `ServerRequestRespawnAtPoint (321)`.
    {
        let st = Arc::clone(&client_rpc_state);
        let q = Arc::clone(&rpc_queue);
        udp.net.rpc_router.register(
            "ShooterPlayerController",
            "ServerAcknowledgePossession",
            move |ctx, args| {
                let pawn = match args.first() {
                    Some(PropValue::Object(g)) => *g,
                    _ => NetworkGuid::INVALID,
                };
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .acknowledged_pawn = Some(pawn);
                q.lock().unwrap().push_back(PendingRpc::ServerNotifyLoadedWorld {
                    connection_id: ctx.connection_id,
                    world_package: String::new(),
                });
                Ok(())
            },
        );
    }

    {
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "ShooterPlayerController",
            "ServerUpdateCamera",
            move |ctx, args| {
                let cam_loc = match args.first() {
                    Some(PropValue::Vector(v)) => *v,
                    _ => NetVec3::ZERO,
                };
                let pitch_yaw = match args.get(1) {
                    Some(PropValue::Int32(v)) => *v,
                    _ => 0,
                };
                let mut map = st.lock().unwrap();
                let entry = map.entry(ctx.connection_id).or_default();
                entry.camera_location = Some(cam_loc);
                entry.camera_pitch_and_yaw = pitch_yaw;
                Ok(())
            },
        );
    }

    {
        let st = Arc::clone(&client_rpc_state);
        let q = Arc::clone(&rpc_queue);
        udp.net.rpc_router.register(
            "ShooterPlayerController",
            "ServerNotifyLoadedWorld",
            move |ctx, args| {
                let world_name = match args.first() {
                    Some(PropValue::Name(n)) => net_name_to_string(n),
                    _ => String::new(),
                };
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .loaded_world_package = Some(world_name.clone());
                q.lock().unwrap().push_back(PendingRpc::ServerNotifyLoadedWorld {
                    connection_id: ctx.connection_id,
                    world_package: world_name,
                });
                Ok(())
            },
        );
    }

    {
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "ShooterPlayerController",
            "ServerShortTimeout",
            move |ctx, _args| {
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .short_timeouts += 1;
                Ok(())
            },
        );
    }

    {
        // Stock `APlayerController::ServerReceivedPlayerControllerAck_Implementation`
        // (decompile `APlayerController.c`): the whole function is
        // `bAcknowledgedClientReceivedActor = 1;` — no RPCs, no reload.
        // The flag (synced into the net client's Viewer) is what makes
        // world actors relevant to this connection in stock
        // `IsNetRelevantFor`; the former synthetic
        // `ServerNotifyLoadedWorld` push on ack is gone.
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "ShooterPlayerController",
            "ServerReceivedPlayerControllerAck",
            move |ctx, _args| {
                let mut binding = st.lock().unwrap();
                let entry = binding.entry(ctx.connection_id).or_default();
                entry.client_received_actor_ack = true;
                entry.client_received_actor_ack_count += 1;
                Ok(())
            },
        );
    }

    // Stock `APrimalCharacter::ServerSetRunning` (0x1404f3620) lands on
    // the possessed pawn — the ridden dino while mounted — so register
    // on the shared `PrimalCharacter` chain head as well as
    // `ShooterCharacter` (router walks superclasses).
    for running_class in ["ShooterCharacter", "PrimalCharacter", "PrimalDinoCharacter", "Dino_Character_BP_C"] {
        let q = Arc::clone(&rpc_queue);
        udp.net
            .rpc_router
            .register(running_class, "ServerSetRunning", move |ctx, args| {
                let [PropValue::Bool(running)] = args else {
                    return Err("invalid ServerSetRunning input".into());
                };
                q.lock().unwrap().push_back(PendingRpc::ServerSetRunning {
                    connection_id: ctx.connection_id,
                    actor_guid: ctx.actor_guid,
                    running: *running,
                });
                Ok(())
            });
    }
    // Stage 153 Track 3: the former empty-closure noop routes for the ported
    // weapon/structure contract families are gone; their RPCs fall through the
    // generated class routes to `PendingRpc::StockServerRpc` -> exact-name
    // contract handlers (`handle_combat_family_rpc` / `handle_structure_family_rpc`).

    {
        let st = Arc::clone(&client_rpc_state);
        let q = Arc::clone(&rpc_queue);
        udp.net.rpc_router.register(
            "ShooterPlayerController",
            "ServerCheat",
            move |ctx, args| {
                if let Some(PropValue::Str(cmd)) = args.first() {
                    st.lock()
                        .unwrap()
                        .entry(ctx.connection_id)
                        .or_default()
                        .exec_commands
                        .push(cmd.clone());
                    let trimmed = cmd.trim();
                    let lower = trimmed.to_ascii_lowercase();
                    let chat_body = lower
                        .strip_prefix("serverchat ")
                        .or_else(|| lower.strip_prefix("broadcast "))
                        .or_else(|| lower.strip_prefix("say "))
                        .map(|rest| trimmed[trimmed.len() - rest.len()..].trim().to_string());
                    if let Some(msg) = chat_body
                        && !msg.is_empty()
                    {
                        q.lock().unwrap().push_back(PendingRpc::ServerChat {
                            connection_id: ctx.connection_id,
                            message: msg,
                            send_mode: 0,
                        });
                    } else if !trimmed.is_empty() {
                        q.lock().unwrap().push_back(PendingRpc::ServerCheatCommand {
                            connection_id: ctx.connection_id,
                            command: trimmed.to_string(),
                        });
                    }
                }
                Ok(())
            },
        );
    }

    {
        let st = Arc::clone(&client_rpc_state);
        let q = Arc::clone(&rpc_queue);
        udp.net.rpc_router.register(
            "ShooterPlayerController",
            "ServerGlobalCommand",
            move |ctx, args| {
                if let Some(PropValue::Str(cmd)) = args.first() {
                    st.lock()
                        .unwrap()
                        .entry(ctx.connection_id)
                        .or_default()
                        .exec_commands
                        .push(cmd.clone());
                    let trimmed = cmd.trim();
                    if !trimmed.is_empty() {
                        q.lock().unwrap().push_back(PendingRpc::ServerCheatCommand {
                            connection_id: ctx.connection_id,
                            command: trimmed.to_string(),
                        });
                    }
                }
                Ok(())
            },
        );
    }

    {
        let st = Arc::clone(&client_rpc_state);
        let q = Arc::clone(&rpc_queue);
        udp.net.rpc_router.register(
            "ShooterPlayerController",
            "ServerProcessNetExecCommand",
            move |ctx, args| {
                if let Some(PropValue::Name(cmd)) = args.get(1) {
                    st.lock()
                        .unwrap()
                        .entry(ctx.connection_id)
                        .or_default()
                        .exec_commands
                        .push(net_name_to_string(cmd));
                }
                // Stage 88.46: also route into `BpRpcBridge` (S+ pull/teleporter/
                // mod UI `BPServerHandleNetExecCommand`) via the generic arm.
                q.lock().unwrap().push_back(PendingRpc::StockServerRpc {
                    connection_id: ctx.connection_id,
                    class_name: "ShooterPlayerController".to_string(),
                    rpc_name: "ServerProcessNetExecCommand".to_string(),
                    args: args.to_vec(),
                });
                Ok(())
            },
        );
    }

    {
        let q = Arc::clone(&rpc_queue);
        udp.net.rpc_router.register(
            "ShooterPlayerController",
            "ServerSendChatMessage",
            move |ctx, args| {
                let msg = match args.first() {
                    Some(PropValue::Str(s)) => s.clone(),
                    _ => String::new(),
                };
                let send_mode = match args.get(1) {
                    Some(PropValue::Byte(b)) => *b,
                    _ => 0,
                };
                q.lock().unwrap().push_back(PendingRpc::ServerChat {
                    connection_id: ctx.connection_id,
                    message: msg,
                    send_mode,
                });
                Ok(())
            },
        );
    }

    {
        let st = Arc::clone(&client_rpc_state);
        let q = Arc::clone(&rpc_queue);
        udp.net.rpc_router.register(
            "ShooterPlayerController",
            "ServerReadMessageOFTheDay",
            move |ctx, args| {
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .read_motd_count += 1;
                // Stage 88.56: also enter the live dispatch so the client
                // gets the real MOTD payload back (was counter-only).
                q.lock().unwrap().push_back(PendingRpc::StockServerRpc {
                    connection_id: ctx.connection_id,
                    class_name: "ShooterPlayerController".to_string(),
                    rpc_name: "ServerReadMessageOFTheDay".to_string(),
                    args: args.to_vec(),
                });
                Ok(())
            },
        );
    }

    {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "ShooterPlayerController",
            "ServerRequestActorItems",
            move |ctx, args| {
                let inventory_guid = match args.first() {
                    Some(PropValue::Object(g)) => *g,
                    _ => NetworkGuid::INVALID,
                };
                let inventory_items = matches!(args.get(1), Some(PropValue::Bool(true)));
                let is_first_spawn = matches!(args.get(2), Some(PropValue::Bool(true)));
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .request_actor_items_count += 1;
                q.lock().unwrap().push_back(PendingRpc::ServerRequestActorItems {
                    connection_id: ctx.connection_id,
                    inventory_guid,
                    inventory_items,
                    is_first_spawn,
                });
                Ok(())
            },
        );
    }

    {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "ShooterPlayerController",
            "ServerEquipPawnItem",
            move |ctx, args| {
                let (item_id1, item_id2) = match args.first() {
                    Some(PropValue::Struct(fields)) => (
                        match fields.first() { Some(PropValue::UInt32(v)) => *v, _ => 0 },
                        match fields.get(1) { Some(PropValue::UInt32(v)) => *v, _ => 0 },
                    ),
                    _ => (0, 0),
                };
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .equip_item_count += 1;
                q.lock().unwrap().push_back(PendingRpc::ServerEquipPawnItem {
                    connection_id: ctx.connection_id,
                    item_id1,
                    item_id2,
                });
                Ok(())
            },
        );
    }

    {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "ShooterPlayerController",
            "ServerCraftItem",
            move |ctx, args| {
                let inventory_guid = match args.first() {
                    Some(PropValue::Object(g)) => *g,
                    _ => NetworkGuid::INVALID,
                };
                let (item_id1, item_id2) = match args.get(1) {
                    Some(PropValue::Struct(fields)) => (
                        match fields.first() { Some(PropValue::UInt32(v)) => *v, _ => 0 },
                        match fields.get(1) { Some(PropValue::UInt32(v)) => *v, _ => 0 },
                    ),
                    _ => (0, 0),
                };
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .craft_item_count += 1;
                q.lock().unwrap().push_back(PendingRpc::ServerCraftItem {
                    connection_id: ctx.connection_id,
                    inventory_guid,
                    item_id1,
                    item_id2,
                });
                Ok(())
            },
        );
    }

    {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "ShooterPlayerController",
            "ServerRequestLevelUp",
            move |ctx, args| {
                let status_comp_guid = match args.first() {
                    Some(PropValue::Object(g)) => *g,
                    _ => NetworkGuid::INVALID,
                };
                let stat_index = match args.get(1) {
                    Some(PropValue::Byte(b)) => *b,
                    _ => 0,
                };
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .level_up_count += 1;
                q.lock().unwrap().push_back(PendingRpc::ServerRequestLevelUp {
                    connection_id: ctx.connection_id,
                    status_comp_guid,
                    stat_index,
                });
                Ok(())
            },
        );
    }

    {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "ShooterPlayerController",
            "ServerMultiUse",
            move |ctx, args| {
                let target_guid = match args.first() {
                    Some(PropValue::Object(g)) => *g,
                    _ => NetworkGuid::INVALID,
                };
                let use_index = match args.get(1) {
                    Some(PropValue::Int32(v)) => *v,
                    _ => 0,
                };
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .multi_use_count += 1;
                q.lock().unwrap().push_back(PendingRpc::ServerMultiUse {
                    connection_id: ctx.connection_id,
                    target_guid,
                    use_index,
                });
                Ok(())
            },
        );
    }

    {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "ShooterPlayerState",
            "ServerRequestApplyEngramPoints",
            move |ctx, args| {
                let engram_class_guid = match args.first() {
                    Some(PropValue::Object(g)) => *g,
                    _ => NetworkGuid::INVALID,
                };
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .unlock_engram_count += 1;
                q.lock().unwrap().push_back(PendingRpc::ServerRequestApplyEngramPoints {
                    connection_id: ctx.connection_id,
                    engram_class_guid,
                });
                Ok(())
            },
        );
    }

    {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "ShooterPlayerController",
            "ServerRequestInventoryUseItem",
            move |ctx, args| {
                let inventory_guid = match args.first() {
                    Some(PropValue::Object(g)) => *g,
                    _ => NetworkGuid::INVALID,
                };
                let (item_id1, item_id2) = match args.get(1) {
                    Some(PropValue::Struct(fields)) => (
                        match fields.first() { Some(PropValue::UInt32(v)) => *v, _ => 0 },
                        match fields.get(1) { Some(PropValue::UInt32(v)) => *v, _ => 0 },
                    ),
                    _ => (0, 0),
                };
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .use_item_count += 1;
                q.lock().unwrap().push_back(PendingRpc::ServerRequestInventoryUseItem {
                    connection_id: ctx.connection_id,
                    inventory_guid,
                    item_id1,
                    item_id2,
                });
                Ok(())
            },
        );
    }

    {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "ShooterPlayerController",
            "ServerRequestPlaceStructure",
            move |ctx, args| {
                let structure_index = match args.first() {
                    Some(PropValue::Int32(v)) => *v,
                    _ => 0,
                };
                let build_location = match args.get(1) {
                    Some(PropValue::Vector(v)) => [v.x, v.y, v.z],
                    _ => [0.0; 3],
                };
                let build_rotation = match args.get(2) {
                    Some(PropValue::Rotator(r)) => [r.pitch, r.yaw, r.roll],
                    _ => [0.0; 3],
                };
                let (item_id1, item_id2) = match args.get(8) {
                    Some(PropValue::Struct(fields)) => (
                        match fields.first() { Some(PropValue::UInt32(v)) => *v, _ => 0 },
                        match fields.get(1) { Some(PropValue::UInt32(v)) => *v, _ => 0 },
                    ),
                    _ => (0, 0),
                };
                let snapped = matches!(args.get(9), Some(PropValue::Bool(true)));
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .place_structure_count += 1;
                q.lock().unwrap().push_back(PendingRpc::ServerRequestPlaceStructure {
                    connection_id: ctx.connection_id,
                    structure_index,
                    build_location,
                    build_rotation,
                    item_id1,
                    item_id2,
                    snapped,
                });
                Ok(())
            },
        );
    }

    for (rpc_name, alt_fire) in [
        ("ServerStartWeaponFire", false),
        ("ServerStartWeaponAltFire", true),
    ] {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "ShooterPlayerController",
            rpc_name,
            move |ctx, args| {
                let weapon_guid = match args.first() {
                    Some(PropValue::Object(g)) => *g,
                    _ => NetworkGuid::INVALID,
                };
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .weapon_fire_count += 1;
                q.lock().unwrap().push_back(PendingRpc::ServerStartWeaponFire {
                    connection_id: ctx.connection_id,
                    weapon_guid,
                    alt_fire,
                });
                Ok(())
            },
        );
    }

    // Stage 150-A: `ShooterWeapon` actor fire/stop/reload RPCs (PDB
    // `RPCS_SHOOTERWEAPON`) typed-routed to `runtime.rs` `weapon_fire_route` —
    // melee harvest for fists/tools, `CombatRpcDispatcher` for ranged weapons.
    // (`ServerNotifyHit` does not exist in the PDB layouts; the hitscan notify
    // analogue `ShooterWeapon_Instant::ServerNotifyShot` rides the same route.)
    for (rpc_name, alt_fire) in [("ServerStartFire", false), ("ServerStartAltFire", true)] {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "ShooterWeapon",
            rpc_name,
            move |ctx, args| {
                let weapon_guid = if ctx.actor_guid != NetworkGuid::INVALID {
                    ctx.actor_guid
                } else {
                    match args.first() {
                        Some(PropValue::Object(g)) => *g,
                        _ => NetworkGuid::INVALID,
                    }
                };
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .weapon_fire_count += 1;
                q.lock().unwrap().push_back(PendingRpc::WeaponFire {
                    connection_id: ctx.connection_id,
                    weapon_guid,
                    alt_fire,
                });
                Ok(())
            },
        );
    }
    for (rpc_name, alt_fire) in [("ServerStopFire", false), ("ServerStopAltFire", true)] {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "ShooterWeapon",
            rpc_name,
            move |ctx, args| {
                let weapon_guid = if ctx.actor_guid != NetworkGuid::INVALID {
                    ctx.actor_guid
                } else {
                    match args.first() {
                        Some(PropValue::Object(g)) => *g,
                        _ => NetworkGuid::INVALID,
                    }
                };
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .weapon_fire_count += 1;
                q.lock().unwrap().push_back(PendingRpc::WeaponStopFire {
                    connection_id: ctx.connection_id,
                    weapon_guid,
                    alt_fire,
                });
                Ok(())
            },
        );
    }
    // Literal secondary-action / reload / notify registrations (Stage 150-A):
    // written out per name so each typed route is individually auditable.
    {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "ShooterWeapon",
            "ServerStartSecondaryAction",
            move |ctx, args| {
                let weapon_guid = if ctx.actor_guid != NetworkGuid::INVALID {
                    ctx.actor_guid
                } else {
                    match args.first() {
                        Some(PropValue::Object(g)) => *g,
                        _ => NetworkGuid::INVALID,
                    }
                };
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .weapon_fire_count += 1;
                // Stock: ServerStartSecondaryAction_Implementation -> StartSecondaryAction()
                // (virtual on the weapon actor), never alt-fire. Dedicated route so
                // runtime applies stock semantics + issuer validation.
                q.lock().unwrap().push_back(PendingRpc::WeaponSecondaryAction {
                    connection_id: ctx.connection_id,
                    weapon_guid,
                });
                Ok(())
            },
        );
    }
    {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "ShooterWeapon",
            "ServerStopSecondaryAction",
            move |ctx, args| {
                let weapon_guid = if ctx.actor_guid != NetworkGuid::INVALID {
                    ctx.actor_guid
                } else {
                    match args.first() {
                        Some(PropValue::Object(g)) => *g,
                        _ => NetworkGuid::INVALID,
                    }
                };
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .weapon_fire_count += 1;
                // Stock: ServerStopSecondaryAction_Implementation -> StopSecondaryAction()
                // (base: event only). Must not release alt-fire like WeaponStopFire did.
                q.lock().unwrap().push_back(PendingRpc::WeaponSecondaryStop {
                    connection_id: ctx.connection_id,
                    weapon_guid,
                });
                Ok(())
            },
        );
    }
    {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "ShooterWeapon",
            "ServerStartReload",
            move |ctx, args| {
                let weapon_guid = if ctx.actor_guid != NetworkGuid::INVALID {
                    ctx.actor_guid
                } else {
                    match args.first() {
                        Some(PropValue::Object(g)) => *g,
                        _ => NetworkGuid::INVALID,
                    }
                };
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .weapon_fire_count += 1;
                q.lock().unwrap().push_back(PendingRpc::WeaponReload {
                    connection_id: ctx.connection_id,
                    weapon_guid,
                });
                Ok(())
            },
        );
    }
    {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "ShooterWeapon_ChainSaw",
            "ServerReloadWeapon",
            move |ctx, args| {
                let weapon_guid = if ctx.actor_guid != NetworkGuid::INVALID {
                    ctx.actor_guid
                } else {
                    match args.first() {
                        Some(PropValue::Object(g)) => *g,
                        _ => NetworkGuid::INVALID,
                    }
                };
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .weapon_fire_count += 1;
                q.lock().unwrap().push_back(PendingRpc::WeaponReload {
                    connection_id: ctx.connection_id,
                    weapon_guid,
                });
                Ok(())
            },
        );
    }
    {
        // Hitscan client-simulated shot reported to server: same authoritative
        // fire route as a primary trigger pull.
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "ShooterWeapon_Instant",
            "ServerNotifyShot",
            move |ctx, args| {
                let weapon_guid = if ctx.actor_guid != NetworkGuid::INVALID {
                    ctx.actor_guid
                } else {
                    match args.first() {
                        Some(PropValue::Object(g)) => *g,
                        _ => NetworkGuid::INVALID,
                    }
                };
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .weapon_fire_count += 1;
                q.lock().unwrap().push_back(PendingRpc::WeaponFire {
                    connection_id: ctx.connection_id,
                    weapon_guid,
                    alt_fire: false,
                });
                Ok(())
            },
        );
    }

    {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "PrimalInventoryComponent",
            "ServerAddItemToSlot",
            move |ctx, args| {
                let (item_id1, item_id2) = match args.first() {
                    Some(PropValue::Struct(fields)) => (
                        match fields.first() { Some(PropValue::UInt32(v)) => *v, _ => 0 },
                        match fields.get(1) { Some(PropValue::UInt32(v)) => *v, _ => 0 },
                    ),
                    _ => (0, 0),
                };
                let slot_index = match args.get(1) {
                    Some(PropValue::Int32(v)) => *v,
                    _ => -1,
                };
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .slot_change_count += 1;
                q.lock().unwrap().push_back(PendingRpc::ServerAddItemToSlot {
                    connection_id: ctx.connection_id,
                    item_id1,
                    item_id2,
                    slot_index,
                });
                Ok(())
            },
        );
    }

    {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "PrimalInventoryComponent",
            "ServerRemoveItemFromSlot",
            move |ctx, args| {
                let (item_id1, item_id2) = match args.first() {
                    Some(PropValue::Struct(fields)) => (
                        match fields.first() { Some(PropValue::UInt32(v)) => *v, _ => 0 },
                        match fields.get(1) { Some(PropValue::UInt32(v)) => *v, _ => 0 },
                    ),
                    _ => (0, 0),
                };
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .slot_change_count += 1;
                q.lock().unwrap().push_back(PendingRpc::ServerRemoveItemFromSlot {
                    connection_id: ctx.connection_id,
                    item_id1,
                    item_id2,
                });
                Ok(())
            },
        );
    }

    // Stage 88.58: no dedicated `ServerRequestDinoOrderGroups` registration —
    // the counter-only handler here shadowed `LiveDispatchers`, which now
    // answers with real `ClientRefreshDinoOrderGroup` emits (generic gen
    // route above queues `StockServerRpc` -> `handle_stock_rpc`).

    {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "ShooterPlayerState",
            "ServerRequestCreateNewTribe",
            move |ctx, args| {
                let tribe_name = match args.first() {
                    Some(PropValue::Str(s)) => s.clone(),
                    _ => String::new(),
                };
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .create_tribe_count += 1;
                q.lock().unwrap().push_back(PendingRpc::ServerCreateNewTribe {
                    connection_id: ctx.connection_id,
                    tribe_name,
                });
                Ok(())
            },
        );
    }

    {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "ShooterPlayerState",
            "ServerRequestLeaveTribe",
            move |ctx, _args| {
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .leave_tribe_count += 1;
                q.lock().unwrap().push_back(PendingRpc::ServerLeaveTribe {
                    connection_id: ctx.connection_id,
                });
                Ok(())
            },
        );
    }

    {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "ShooterPlayerController",
            "ServerTransferToRemoteInventory",
            move |ctx, args| {
                let inventory_guid = match args.first() {
                    Some(PropValue::Object(g)) => *g,
                    _ => NetworkGuid::INVALID,
                };
                let (item_id1, item_id2) = match args.get(1) {
                    Some(PropValue::Struct(fields)) => (
                        match fields.first() { Some(PropValue::UInt32(v)) => *v, _ => 0 },
                        match fields.get(1) { Some(PropValue::UInt32(v)) => *v, _ => 0 },
                    ),
                    _ => (0, 0),
                };
                let also_equip = matches!(args.get(2), Some(PropValue::Bool(true)));
                let requested_quantity = match args.get(3) {
                    Some(PropValue::Int32(v)) => *v,
                    _ => -1,
                };
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .transfer_to_remote_count += 1;
                q.lock()
                    .unwrap()
                    .push_back(PendingRpc::ServerTransferToRemoteInventory {
                        connection_id: ctx.connection_id,
                        inventory_guid,
                        item_id1,
                        item_id2,
                        also_equip,
                        requested_quantity,
                    });
                Ok(())
            },
        );
    }

    {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "ShooterPlayerController",
            "ServerTransferFromRemoteInventory",
            move |ctx, args| {
                let inventory_guid = match args.first() {
                    Some(PropValue::Object(g)) => *g,
                    _ => NetworkGuid::INVALID,
                };
                let (item_id1, item_id2) = match args.get(1) {
                    Some(PropValue::Struct(fields)) => (
                        match fields.first() { Some(PropValue::UInt32(v)) => *v, _ => 0 },
                        match fields.get(1) { Some(PropValue::UInt32(v)) => *v, _ => 0 },
                    ),
                    _ => (0, 0),
                };
                let requested_quantity = match args.get(2) {
                    Some(PropValue::Int32(v)) => *v,
                    _ => -1,
                };
                let to_slot_index = match args.get(3) {
                    Some(PropValue::Int32(v)) => *v,
                    _ => -1,
                };
                let equip_item = matches!(args.get(4), Some(PropValue::Bool(true)));
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .transfer_from_remote_count += 1;
                q.lock()
                    .unwrap()
                    .push_back(PendingRpc::ServerTransferFromRemoteInventory {
                        connection_id: ctx.connection_id,
                        inventory_guid,
                        item_id1,
                        item_id2,
                        requested_quantity,
                        to_slot_index,
                        equip_item,
                    });
                Ok(())
            },
        );
    }

    {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "ShooterPlayerController",
            "ServerTransferAllToRemoteInventory",
            move |ctx, args| {
                let inventory_guid = match args.first() {
                    Some(PropValue::Object(g)) => *g,
                    _ => NetworkGuid::INVALID,
                };
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .transfer_to_remote_count += 1;
                q.lock()
                    .unwrap()
                    .push_back(PendingRpc::ServerTransferAllToRemoteInventory {
                        connection_id: ctx.connection_id,
                        inventory_guid,
                    });
                Ok(())
            },
        );
    }

    {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "ShooterPlayerController",
            "ServerTransferAllFromRemoteInventory",
            move |ctx, args| {
                let inventory_guid = match args.first() {
                    Some(PropValue::Object(g)) => *g,
                    _ => NetworkGuid::INVALID,
                };
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .transfer_from_remote_count += 1;
                q.lock()
                    .unwrap()
                    .push_back(PendingRpc::ServerTransferAllFromRemoteInventory {
                        connection_id: ctx.connection_id,
                        inventory_guid,
                    });
                Ok(())
            },
        );
    }

    for dino_class in ["PrimalDinoCharacter", "Dino_Character_BP_C"] {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            dino_class,
            "ServerClearRider",
            move |ctx, args| {
                let override_unboard_dir = match args.first() {
                    Some(PropValue::Int32(v)) => *v,
                    _ => 0,
                };
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .clear_rider_count += 1;
                q.lock().unwrap().push_back(PendingRpc::ServerClearRider {
                    connection_id: ctx.connection_id,
                    dino_guid: ctx.actor_guid,
                    override_unboard_dir,
                });
                Ok(())
            },
        );
    }

    {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "ShooterPlayerController",
            "ServerRequestRespawnAtPoint",
            move |ctx, args| {
                // Keep the choice with this request even if two arrive in one tick.
                let spawn_point = arg_i32_at(args, 0).ok_or("missing SpawnPointID")?;
                {
                    let mut guard = st.lock().unwrap();
                    let state = guard.entry(ctx.connection_id).or_default();
                    record_respawn_at_point_state(state, args);
                }
                q.lock().unwrap().push_back(PendingRpc::ServerRequestRespawn {
                    spawn_point: Some(spawn_point),
                    connection_id: ctx.connection_id,
                });
                Ok(())
            },
        );
    }

    // Stage 88.58: no dedicated `ServerRequestMySpawnPoints` registration —
    // the counter-only handler here shadowed `LiveDispatchers`, which now
    // answers with the real hydrated bed list (generic gen route above
    // queues `StockServerRpc` -> `handle_stock_rpc`).

    // Legacy controller chat route. Movement belongs to CharMoveComp.
    {
        let q_chat = Arc::clone(&rpc_queue);
        udp.net
            .rpc_router
            .register("ShooterPlayerController", "ServerChatMessage", move |ctx, args| {
                let msg = match args.first() {
                    Some(PropValue::Str(s)) => s.clone(),
                    _ => String::new(),
                };
                q_chat.lock().unwrap().push_back(PendingRpc::ServerChat {
                    connection_id: ctx.connection_id,
                    message: msg,
                    send_mode: 0,
                });
                Ok(())
            });
    }

    {
        let q_respawn = Arc::clone(&rpc_queue);
        udp.net.rpc_router.register(
            "ShooterPlayerController",
            "ServerRequestRespawn",
            move |ctx, _args| {
                q_respawn
                    .lock()
                    .unwrap()
                    .push_back(PendingRpc::ServerRequestRespawn {
                        spawn_point: None,
                        connection_id: ctx.connection_id,
                    });
                Ok(())
            },
        );
    }

    stock_guids
}



/// Canonical core starter tools/weapons `WeaponTemplate` fallback table
/// (`(package_path, weapon_class)`), used when no cooked CDO chain is reachable
/// (offline runs, unit tests) so equip still resolves cleanly.
pub(crate) fn canonical_weapon_template(class_name: &str) -> Option<(String, String)> {
    let weapons_dir = "/Game/PrimalEarth/CoreBlueprints/Weapons";
    let template = match class_name {
        "PrimalItem_WeaponStonePick_C" => "WeapStonePick_C",
        "PrimalItem_WeaponStoneHatchet_C" => "WeapStoneHatchet_C",
        "PrimalItem_WeaponMetalPick_C" => "WeapMetalPick_C",
        "PrimalItem_WeaponMetalHatchet_C" => "WeapMetalHatchet_C",
        "PrimalItem_WeaponTorch_C" => "WeapTorch_C",
        "PrimalItem_WeaponSpear_C" => "WeapSpear_C",
        "PrimalItem_WeaponCrossbow_C" => "WeapCrossbow_C",
        "PrimalItem_WeaponGun_C" => "WeapGun_C",
        "PrimalItem_WeaponOneShotRifle_C" => "WeapOneShotRifle_C",
        _ => return None,
    };
    let stem = template.strip_suffix("_C").unwrap_or(template);
    Some((format!("{weapons_dir}/{stem}"), template.to_string()))
}

/// Fallback table of canonical ASE Blueprint package paths for common TheIsland beach dinos
/// and structures when running against a sparse Tiny `Content/` directory where not every
/// species `.uasset` is present locally on disk.
pub(super) fn canonical_blueprint_package_path(stem_lower: &str) -> Option<&'static str> {
    match stem_lower {
        "dodo_character_bp" => Some("/Game/PrimalEarth/Dinos/Dodo/Dodo_Character_BP"),
        "para_character_bp" => Some("/Game/PrimalEarth/Dinos/Para/Para_Character_BP"),
        "trike_character_bp" => Some("/Game/PrimalEarth/Dinos/Trike/Trike_Character_BP"),
        "turtle_character_bp" => Some("/Game/PrimalEarth/Dinos/Turtle/Turtle_Character_BP"),
        "dilo_character_bp" => Some("/Game/PrimalEarth/Dinos/Dilo/Dilo_Character_BP"),
        "raptor_character_bp" => Some("/Game/PrimalEarth/Dinos/Raptor/Raptor_Character_BP"),
        "ptero_character_bp" => Some("/Game/PrimalEarth/Dinos/Ptero/Ptero_Character_BP"),
        "phiomia_character_bp" => Some("/Game/PrimalEarth/Dinos/Phiomia/Phiomia_Character_BP"),
        "stego_character_bp" => Some("/Game/PrimalEarth/Dinos/Stego/Stego_Character_BP"),
        "sauropod_character_bp" => Some("/Game/PrimalEarth/Dinos/Sauropod/Sauropod_Character_BP"),
        "coel_character_bp" => Some("/Game/PrimalEarth/Dinos/Coelacanth/Coel_Character_BP"),
        "coel_character_bp_ocean" => Some("/Game/PrimalEarth/Dinos/Coelacanth/Coel_Character_BP_Ocean"),
        "salmon_character_bp" => Some("/Game/PrimalEarth/Dinos/Salmon/Salmon_Character_BP"),
        "megalodon_character_bp" => Some("/Game/PrimalEarth/Dinos/Megalodon/Megalodon_Character_BP"),
        "dolphin_character_bp" => Some("/Game/PrimalEarth/Dinos/Dolphin/Dolphin_Character_BP"),
        "manta_character_bp" => Some("/Game/PrimalEarth/Dinos/Manta/Manta_Character_BP"),
        "piranha_character_bp" => Some("/Game/PrimalEarth/Dinos/Piranha/Piranha_Character_BP"),
        "sarco_character_bp" => Some("/Game/PrimalEarth/Dinos/Sarco/Sarco_Character_BP"),
        "rex_character_bp" => Some("/Game/PrimalEarth/Dinos/Rex/Rex_Character_BP"),
        "carno_character_bp" => Some("/Game/PrimalEarth/Dinos/Carno/Carno_Character_BP"),
        "ankylo_character_bp" => Some("/Game/PrimalEarth/Dinos/Ankylo/Ankylo_Character_BP"),
        "pachy_character_bp" => Some("/Game/PrimalEarth/Dinos/Pachy/Pachy_Character_BP"),
        "dimorph_character_bp" => Some("/Game/PrimalEarth/Dinos/Dimorphodon/Dimorph_Character_BP"),
        "compy_character_bp" => Some("/Game/PrimalEarth/Dinos/Compy/Compy_Character_BP"),
        "lystro_character_bp" => Some("/Game/PrimalEarth/Dinos/Lystrosaurus/Lystro_Character_BP"),
        "moschops_character_bp" => Some("/Game/PrimalEarth/Dinos/Moschops/Moschops_Character_BP"),
        "pegomastax_character_bp" => Some("/Game/PrimalEarth/Dinos/Pegomastax/Pegomastax_Character_BP"),
        "ichthyornis_character_bp" => Some("/Game/PrimalEarth/Dinos/Ichthyornis/Ichthyornis_Character_BP"),
        "trilobite_character" => Some("/Game/PrimalEarth/Dinos/Trilobite/Trilobite_Character"),
        "titanomyrma_character_bp" => Some("/Game/PrimalEarth/Dinos/Ant/Ant_Character_BP"),
        "ant_character_bp" => Some("/Game/PrimalEarth/Dinos/Ant/Ant_Character_BP"),
        "flyingant_character_bp" => Some("/Game/PrimalEarth/Dinos/Ant/FlyingAnt_Character_BP"),
        "dragonfly_character_bp" => Some("/Game/PrimalEarth/Dinos/Dragonfly/Dragonfly_Character_BP"),
        "hesperornis_character_bp" => Some("/Game/PrimalEarth/Dinos/Hesperornis/Hesperornis_Character_BP"),
        "pelagornis_character_bp" => Some("/Game/PrimalEarth/Dinos/Pelagornis/Pelagornis_Character_BP"),
        "therizino_character_bp" => Some("/Game/PrimalEarth/Dinos/Therizinosaurus/Therizino_Character_BP"),
        "spino_character_bp" => Some("/Game/PrimalEarth/Dinos/Spino/Spino_Character_BP"),
        "baryonyx_character_bp" => Some("/Game/PrimalEarth/Dinos/Baryonyx/Baryonyx_Character_BP"),
        // Species paths below verified against cooked assets (tools/sim/cooked-taming.json blueprintPath extraction).
        "achatina_character_bp" => Some("/Game/PrimalEarth/Dinos/Achatina/Achatina_Character_BP"),
        "allo_character_bp" => Some("/Game/PrimalEarth/Dinos/Allosaurus/Allo_Character_BP"),
        "amargasaurus_character_bp" => Some("/Game/LostIsland/Dinos/Amargasaurus/Amargasaurus_Character_BP"),
        "andrewsarchus_character_bp" => Some("/Game/Fjordur/Dinos/Andrewsarchus/Andrewsarchus_Character_BP"),
        "angler_character_bp" => Some("/Game/PrimalEarth/Dinos/Anglerfish/Angler_Character_BP"),
        "archa_character_bp" => Some("/Game/PrimalEarth/Dinos/Archaeopteryx/Archa_Character_BP"),
        "argent_character_bp" => Some("/Game/PrimalEarth/Dinos/Argentavis/Argent_Character_BP"),
        "arthro_character_bp" => Some("/Game/PrimalEarth/Dinos/Arthropluera/Arthro_Character_BP"),
        "basilisk_character_bp" => Some("/Game/Aberration/Dinos/Basilisk/Basilisk_Character_BP"),
        "basilosaurus_character_bp" => Some("/Game/PrimalEarth/Dinos/Basilosaurus/Basilosaurus_Character_BP"),
        "bat_character_bp" => Some("/Game/PrimalEarth/Dinos/Bat/Bat_Character_BP"),
        "beaver_character_bp" => Some("/Game/PrimalEarth/Dinos/Beaver/Beaver_Character_BP"),
        "bee_character_bp" => Some("/Game/PrimalEarth/Dinos/Bee/Bee_Character_BP"),
        "bee_queen_character_bp" => Some("/Game/PrimalEarth/Dinos/Bee/Bee_Queen_Character_BP"),
        "bigfoot_character_bp" => Some("/Game/PrimalEarth/Dinos/Bigfoot/Bigfoot_Character_BP"),
        "bionicgigant_character_bp" => Some("/Game/PrimalEarth/Dinos/Giganotosaurus/BionicGigant_Character_BP"),
        "bionicpara_character_bp" => Some("/Game/PrimalEarth/Dinos/Para/BionicPara_Character_BP"),
        "bionicquetz_character_bp" => Some("/Game/PrimalEarth/Dinos/Quetzalcoatlus/BionicQuetz_Character_BP"),
        "bionicraptor_character_bp" => Some("/Game/PrimalEarth/Dinos/Raptor/BionicRaptor_Character_BP"),
        "bionicrex_character_bp" => Some("/Game/PrimalEarth/Dinos/Rex/BionicRex_Character_BP"),
        "bionicstego_character_bp" => Some("/Game/PrimalEarth/Dinos/Stego/BionicStego_Character_BP"),
        "bionictrike_character_bp" => Some("/Game/PrimalEarth/Dinos/Trike/BionicTrike_Character_BP"),
        "boafrill_character_bp" => Some("/Game/PrimalEarth/Dinos/BoaFrill/BoaFrill_Character_BP"),
        "bogspider_character_bp" => Some("/Game/Genesis/Dinos/BogSpider/BogSpider_Character_BP"),
        "brainslug_character_bp" => Some("/Game/Genesis2/Dinos/BrainSlug/BrainSlug_Character_BP"),
        "camelsaurus_character_bp" => Some("/Game/ScorchedEarth/Dinos/Camelsaurus/camelsaurus_Character_BP"),
        "carcha_character_bp" => Some("/Game/PrimalEarth/Dinos/Carcharodontosaurus/Carcha_Character_BP"),
        "cavewolf_character_bp" => Some("/Game/Aberration/Dinos/CaveWolf/CaveWolf_Character_BP"),
        "chalico_character_bp" => Some("/Game/PrimalEarth/Dinos/Chalicotherium/Chalico_Character_BP"),
        "cherufe_character_bp" => Some("/Game/Genesis/Dinos/Cherufe/Cherufe_Character_BP"),
        "chupacabra_character_bp" => Some("/Game/Aberration/Dinos/ChupaCabra/ChupaCabra_Character_BP"),
        "cnidaria_character_bp" => Some("/Game/PrimalEarth/Dinos/Cnidaria/Cnidaria_Character_BP"),
        "crab_character_bp" => Some("/Game/Aberration/Dinos/Crab/Crab_Character_BP"),
        "crystalwyvern_character_bp_blood" => Some("/Game/PrimalEarth/Dinos/CrystalWyvern/CrystalWyvern_Character_BP_Blood"),
        "crystalwyvern_character_bp_ember" => Some("/Game/PrimalEarth/Dinos/CrystalWyvern/CrystalWyvern_Character_BP_Ember"),
        "crystalwyvern_character_bp_ws" => Some("/Game/PrimalEarth/Dinos/CrystalWyvern/CrystalWyvern_Character_BP_WS"),
        "daeodon_character_bp" => Some("/Game/PrimalEarth/Dinos/Daeodon/Daeodon_Character_BP"),
        "deathworm_character_bp" => Some("/Game/ScorchedEarth/Dinos/Deathworm/Deathworm_Character_BP"),
        "defender_character_bp" => Some("/Game/Extinction/Dinos/Tank/Defender_Character_BP"),
        "deinonychus_character_bp" => Some("/Game/PrimalEarth/Dinos/Raptor/Uberraptor/Deinonychus_Character_BP"),
        "desmodus_character_bp" => Some("/Game/Fjordur/Dinos/Desmodus/Desmodus_Character_BP"),
        "dimetro_character_bp" => Some("/Game/PrimalEarth/Dinos/Dimetrodon/Dimetro_Character_BP"),
        "dinopithecus_character_bp" => Some("/Game/LostIsland/Dinos/Dinopithecus/Dinopithecus_Character_BP"),
        "diplocaulus_character_bp" => Some("/Game/PrimalEarth/Dinos/Diplocaulus/Diplocaulus_Character_BP"),
        "diplodocus_character_bp" => Some("/Game/PrimalEarth/Dinos/Diplodocus/Diplodocus_Character_BP"),
        "direbear_character_bp" => Some("/Game/PrimalEarth/Dinos/Direbear/Direbear_Character_BP"),
        "direwolf_character_bp" => Some("/Game/PrimalEarth/Dinos/Direwolf/Direwolf_Character_BP"),
        "doed_character_bp" => Some("/Game/PrimalEarth/Dinos/Doedicurus/Doed_Character_BP"),
        "dungbeetle_character_bp" => Some("/Game/PrimalEarth/Dinos/DungBeetle/DungBeetle_Character_BP"),
        "dunkle_character_bp" => Some("/Game/PrimalEarth/Dinos/Dunkleosteus/Dunkle_Character_BP"),
        "eel_character_bp" => Some("/Game/PrimalEarth/Dinos/Eel/Eel_Character_BP"),
        "enforcer_character_bp" => Some("/Game/Extinction/Dinos/Enforcer/Enforcer_Character_BP"),
        "equus_character_bp" => Some("/Game/PrimalEarth/Dinos/Equus/Equus_Character_BP"),
        "equus_character_bp_unicorn" => Some("/Game/PrimalEarth/Dinos/Equus/Equus_Character_BP_Unicorn"),
        "exosuit_character_bp" => Some("/Game/Genesis2/Dinos/Exosuit/Exosuit_Character_BP"),
        "fenrir_character_bp" => Some("/Game/Fjordur/Dinos/Fenrir/Fenrir_Character_BP"),
        "fjordhawk_character_bp" => Some("/Game/Fjordur/Dinos/Fjordhawk/Fjordhawk_Character_BP"),
        "gacha_character_bp" => Some("/Game/Extinction/Dinos/Gacha/Gacha_Character_BP"),
        "gacha_claus_character_bp" => Some("/Game/Extinction/Dinos/Gacha/Gacha_Claus_Character_BP"),
        "galli_character_bp" => Some("/Game/PrimalEarth/Dinos/Gallimimus/Galli_Character_BP"),
        "gasbags_character_bp" => Some("/Game/Extinction/Dinos/GasBag/GasBags_Character_BP"),
        "gigant_character_bp" => Some("/Game/PrimalEarth/Dinos/Giganotosaurus/Gigant_Character_BP"),
        "griffin_character_bp" => Some("/Game/PrimalEarth/Dinos/Griffin/Griffin_Character_BP"),
        "hyaenodon_character_bp" => Some("/Game/PrimalEarth/Dinos/Hyaenodon/Hyaenodon_Character_BP"),
        "icegolem_character_bp" => Some("/Game/PrimalEarth/Dinos/IceGolem/IceGolem_Character_BP"),
        "icejumper_character_bp" => Some("/Game/Extinction/Dinos/IceJumper/IceJumper_Character_BP"),
        "iguanodon_character_bp" => Some("/Game/PrimalEarth/Dinos/Iguanodon/Iguanodon_Character_BP"),
        "jerboa_character_bp" => Some("/Game/ScorchedEarth/Dinos/Jerboa/Jerboa_Character_BP"),
        "jugbug_oil_character_bp" => Some("/Game/ScorchedEarth/Dinos/JugBug/Jugbug_Oil_Character_BP"),
        "jugbug_water_character_bp" => Some("/Game/ScorchedEarth/Dinos/JugBug/Jugbug_Water_Character_BP"),
        "kairuku_character_bp" => Some("/Game/PrimalEarth/Dinos/Kairuku/Kairuku_Character_BP"),
        "kaprosuchus_character_bp" => Some("/Game/PrimalEarth/Dinos/Kaprosuchus/Kaprosuchus_Character_BP"),
        "kentro_character_bp" => Some("/Game/PrimalEarth/Dinos/Kentrosaurus/Kentro_Character_BP"),
        "lanternbird_character_bp" => Some("/Game/Aberration/Dinos/LanternBird/LanternBird_Character_BP"),
        "lanterngoat_character_bp" => Some("/Game/Aberration/Dinos/LanternGoat/LanternGoat_Character_BP"),
        "lanternlizard_character_bp" => Some("/Game/Aberration/Dinos/LanternLizard/LanternLizard_Character_BP"),
        "lanternpug_character_bp" => Some("/Game/Aberration/Dinos/LanternPug/LanternPug_Character_BP"),
        "leedsichthys_character_bp" => Some("/Game/PrimalEarth/Dinos/Leedsichthys/Leedsichthys_Character_BP"),
        "lionfishlion_character_bp" => Some("/Game/Genesis2/Dinos/LionfishLion/LionfishLion_Character_BP"),
        "liopleurodon_character_bp" => Some("/Game/PrimalEarth/Dinos/Liopleurodon/Liopleurodon_Character_BP"),
        "mammoth_character_bp" => Some("/Game/PrimalEarth/Dinos/Mammoth/Mammoth_Character_BP"),
        "mantis_character_bp" => Some("/Game/ScorchedEarth/Dinos/Mantis/Mantis_Character_BP"),
        "mek_character_bp" => Some("/Game/Extinction/Dinos/Mek/Mek_Character_BP"),
        "microraptor_character_bp" => Some("/Game/PrimalEarth/Dinos/Microraptor/Microraptor_Character_BP"),
        "milkglider_character_bp" => Some("/Game/Genesis2/Dinos/MilkGlider/MilkGlider_Character_BP"),
        "molerat_character_bp" => Some("/Game/Aberration/Dinos/MoleRat/MoleRat_Character_BP"),
        "monkey_character_bp" => Some("/Game/PrimalEarth/Dinos/Monkey/Monkey_Character_BP"),
        "mosa_character_bp" => Some("/Game/PrimalEarth/Dinos/Mosasaurus/Mosa_Character_BP"),
        "moth_character_bp" => Some("/Game/ScorchedEarth/Dinos/Moth/Moth_Character_BP"),
        "otter_character_bp" => Some("/Game/PrimalEarth/Dinos/Otter/Otter_Character_BP"),
        "oviraptor_character_bp" => Some("/Game/PrimalEarth/Dinos/Oviraptor/Oviraptor_Character_BP"),
        "owl_character_bp" => Some("/Game/Extinction/Dinos/Owl/Owl_Character_BP"),
        "pachyrhino_character_bp" => Some("/Game/PrimalEarth/Dinos/Pachyrhinosaurus/Pachyrhino_Character_BP"),
        "paracer_character_bp" => Some("/Game/PrimalEarth/Dinos/Paraceratherium/Paracer_Character_BP"),
        "pela_character_bp" => Some("/Game/PrimalEarth/Dinos/Pelagornis/Pela_Character_BP"),
        "phoenix_character_bp" => Some("/Game/ScorchedEarth/Dinos/Phoenix/Phoenix_Character_BP"),
        "plesiosaur_character_bp" => Some("/Game/PrimalEarth/Dinos/Plesiosaur/Plesiosaur_Character_BP"),
        "procoptodon_character_bp" => Some("/Game/PrimalEarth/Dinos/Procoptodon/Procoptodon_Character_BP"),
        "purlovia_character_bp" => Some("/Game/PrimalEarth/Dinos/Purlovia/Purlovia_Character_BP"),
        "purlovia_character_bp_polar" => Some("/Game/PrimalEarth/Dinos/Purlovia/Purlovia_Character_BP_Polar"),
        "quetz_character_bp" => Some("/Game/PrimalEarth/Dinos/Quetzalcoatlus/Quetz_Character_BP"),
        "rhino_character_bp" => Some("/Game/PrimalEarth/Dinos/WoollyRhino/Rhino_Character_BP"),
        "rhynio_character_bp" => Some("/Game/PrimalEarth/Dinos/Rhyniognatha/Rhynio_Character_BP"),
        "rockdrake_character_bp" => Some("/Game/Aberration/Dinos/RockDrake/RockDrake_Character_BP"),
        "rockgolem_character_bp" => Some("/Game/ScorchedEarth/Dinos/RockGolem/RockGolem_Character_BP"),
        "rubblegolem_character_bp" => Some("/Game/ScorchedEarth/Dinos/RockGolem/RubbleGolem_Character_BP"),
        "saber_character_bp" => Some("/Game/PrimalEarth/Dinos/Saber/Saber_Character_BP"),
        "scorpion_character_bp" => Some("/Game/PrimalEarth/Dinos/Scorpion/Scorpion_Character_BP"),
        "shapeshifter_large_character_bp" => Some("/Game/Genesis/Dinos/Shapeshifter/Shapeshifter_Large/Shapeshifter_Large_Character_BP"),
        "sheep_character_bp" => Some("/Game/PrimalEarth/Dinos/Sheep/Sheep_Character_BP"),
        "sinomacrops_character_bp" => Some("/Game/LostIsland/Dinos/Sinomacrops/Sinomacrops_Character_BP"),
        "spacedolphin_character_bp" => Some("/Game/Genesis2/Dinos/SpaceDolphin/SpaceDolphin_Character_BP"),
        "spacewhale_character_bp" => Some("/Game/Genesis/Dinos/SpaceWhale/SpaceWhale_Character_BP"),
        "spiders_character_bp" => Some("/Game/PrimalEarth/Dinos/Spider-Small/SpiderS_Character_BP"),
        "spindles_character_bp" => Some("/Game/Extinction/Dinos/Spindles/Spindles_Character_BP"),
        "spineylizard_character_bp" => Some("/Game/ScorchedEarth/Dinos/SpineyLizard/SpineyLizard_Character_BP"),
        "summoner_character_bp" => Some("/Game/Genesis2/Dinos/Summoner/Summoner_Character_BP"),
        "tapejara_character_bp" => Some("/Game/PrimalEarth/Dinos/Tapejara/Tapejara_Character_BP"),
        "tekstrider_character_bp" => Some("/Game/Genesis2/Dinos/TekStrider/TekStrider_Character_BP"),
        "tekwyvern_character_bp" => Some("/Game/Genesis2/Dinos/TekWyvern/TekWyvern_Character_BP"),
        "terrorbird_character_bp" => Some("/Game/PrimalEarth/Dinos/TerrorBird/TerrorBird_Character_BP"),
        "thylacoleo_character_bp" => Some("/Game/PrimalEarth/Dinos/Thylacoleo/Thylacoleo_Character_BP"),
        "titanosaur_character_bp" => Some("/Game/PrimalEarth/Dinos/Titanosaur/Titanosaur_Character_BP"),
        "toad_character_bp" => Some("/Game/PrimalEarth/Dinos/Toad/Toad_Character_BP"),
        "troodon_character_bp" => Some("/Game/PrimalEarth/Dinos/Troodon/Troodon_Character_BP"),
        "tropeognathus_character_bp" => Some("/Game/PrimalEarth/Dinos/Tropeognathus/Tropeognathus_Character_BP"),
        "tusoteuthis_character_bp" => Some("/Game/PrimalEarth/Dinos/Tusoteuthis/Tusoteuthis_Character_BP"),
        "vulture_character_bp" => Some("/Game/ScorchedEarth/Dinos/Vulture/Vulture_Character_BP"),
        "wyvern_character_bp_fire" => Some("/Game/ScorchedEarth/Dinos/Wyvern/Wyvern_Character_BP_Fire"),
        "wyvern_character_bp_lightning" => Some("/Game/ScorchedEarth/Dinos/Wyvern/Wyvern_Character_BP_Lightning"),
        "wyvern_character_bp_poison" => Some("/Game/ScorchedEarth/Dinos/Wyvern/Wyvern_Character_BP_Poison"),
        "xenomorph_character_bp_female" => Some("/Game/Aberration/Dinos/Nameless/Xenomorph_Character_BP_Female"),
        "xenomorph_character_bp_male_chupa" => Some("/Game/Aberration/Dinos/Nameless/Xenomorph_Character_BP_Male_Chupa"),
        "xenomorph_character_bp_male_surface" => Some("/Game/Aberration/Dinos/Nameless/Xenomorph_Character_BP_Male_Surface"),
        "xenomorph_character_bp_male_tamed" => Some("/Game/Aberration/Dinos/Nameless/Xenomorph_Character_BP_Male_Tamed"),
        "yeti_character_bp" => Some("/Game/PrimalEarth/Dinos/Bigfoot/Yeti_Character_BP"),
        "yutyrannus_character_bp" => Some("/Game/PrimalEarth/Dinos/Yutyrannus/Yutyrannus_Character_BP"),
        "zombiedodo_character_bp" => Some("/Game/PrimalEarth/Dinos/Dodo/ZombieDodo_Character_BP"),
        "thatchfoundation" => Some("/Game/PrimalEarth/Structures/Thatch/Thatch_Floor"),
        "thatch_floor" => Some("/Game/PrimalEarth/Structures/Thatch/Thatch_Floor"),
        "thatch_wall" => Some("/Game/PrimalEarth/Structures/Thatch/Thatch_Wall"),
        "thatch_wall_small" => Some("/Game/PrimalEarth/Structures/Thatch/Thatch_Wall_Small"),
        "thatch_doorframe" => Some("/Game/PrimalEarth/Structures/Thatch/Thatch_Doorframe"),
        "thatch_ceiling" => Some("/Game/PrimalEarth/Structures/Thatch/Thatch_Ceiling"),
        "wood_floor" | "floor_wood_sm_new" => Some("/Game/PrimalEarth/Structures/Wooden/Floor_Wood_SM_New"),
        "stone_floor" => Some("/Game/PrimalEarth/Structures/Stone/Stone_Floor/Stone_Floor"),
        // Stone structure family verified against depot 346111 manifest file
        // paths (`ShooterGame/Content/PrimalEarth/Structures/Stone/...`):
        // without these, sparse Stream content (no loose BP `.uasset`) made
        // `resolve_blueprint_archetype` return `None` and every saved stone
        // wall/floor/ceiling was silently skipped during world sync
        // (stock-compare run-GyPPd6: 54x Wall_Stone_C, 14x Floor_Stone_C,
        // 14x Ceiling_Stone_C missing while canonical Thatch pieces spawned).
        "wall_stone" => Some("/Game/PrimalEarth/Structures/Stone/Stone_Wall/Wall_Stone"),
        "ceiling_stone" => Some("/Game/PrimalEarth/Structures/Stone/Stone_Ceiling/Ceiling_Stone"),
        "floor_stone" => Some("/Game/PrimalEarth/Structures/Stone/Stone_Floor/Floor_Stone"),
        "door_stone" => Some("/Game/PrimalEarth/Structures/Stone/Stone_Door/Door_Stone"),
        "doorframe_stone" => Some("/Game/PrimalEarth/Structures/Stone/Stone_Doorframe/Doorframe_Stone"),
        "supplycrate_level03" => Some("/Game/PrimalEarth/Structures/SupplyCrate_Level03"),
        "supplycrate_level15" => Some("/Game/PrimalEarth/Structures/SupplyCrate_Level15"),
        "supplycrate_level25" => Some("/Game/PrimalEarth/Structures/SupplyCrate_Level25"),
        "supplycrate_level35" => Some("/Game/PrimalEarth/Structures/SupplyCrate_Level35"),
        "supplycrate_level45" => Some("/Game/PrimalEarth/Structures/SupplyCrate_Level45"),
        "supplycrate_level45_double" => Some("/Game/PrimalEarth/Structures/SupplyCrate_Level45_Double"),
        "preservingbin" => Some("/Game/PrimalEarth/Structures/PreservingBin/PreservingBin"),
        "campfire" => Some("/Game/PrimalEarth/Structures/Campfire"),
        "storagebox_small" => Some("/Game/PrimalEarth/Structures/StorageBox_Small"),
        "storagebox_large" => Some("/Game/PrimalEarth/Structures/StorageBox_Large"),
        "simplebed" => Some("/Game/PrimalEarth/Structures/SimpleBed"),
        "standingtorch" => Some("/Game/PrimalEarth/Structures/StandingTorch"),
        // Core survival items & weapons (`UPrimalItem` Blueprints)
        "primalitem_weaponstonepick" => Some("/Game/PrimalEarth/CoreBlueprints/Weapons/PrimalItem_WeaponStonePick"),
        "primalitem_weaponstonehatchet" => Some("/Game/PrimalEarth/CoreBlueprints/Weapons/PrimalItem_WeaponStoneHatchet"),
        "primalitem_weapontorch" => Some("/Game/PrimalEarth/CoreBlueprints/Weapons/PrimalItem_WeaponTorch"),
        "primalitem_weaponspear" => Some("/Game/PrimalEarth/CoreBlueprints/Weapons/PrimalItem_WeaponSpear"),
        "primalitem_startingnote" => Some("/Game/PrimalEarth/CoreBlueprints/PrimalItem_StartingNote"),
        "primalitemresource_stone" => Some("/Game/PrimalEarth/CoreBlueprints/Resources/PrimalItemResource_Stone"),
        "primalitemresource_wood" => Some("/Game/PrimalEarth/CoreBlueprints/Resources/PrimalItemResource_Wood"),
        "primalitemresource_thatch" => Some("/Game/PrimalEarth/CoreBlueprints/Resources/PrimalItemResource_Thatch"),
        "primalitemresource_fibers" => Some("/Game/PrimalEarth/CoreBlueprints/Resources/PrimalItemResource_Fibers"),
        "primalitemresource_flint" => Some("/Game/PrimalEarth/CoreBlueprints/Resources/PrimalItemResource_Flint"),
        "primalitemresource_hide" => Some("/Game/PrimalEarth/CoreBlueprints/Resources/PrimalItemResource_Hide"),
        "primalitemconsumable_rawmeat" => Some("/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_RawMeat"),
        "primalitemconsumable_berry_amarberry" => Some("/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_Berry_Amarberry"),
        "primalitemstructure_campfire" => Some("/Game/PrimalEarth/CoreBlueprints/Items/Structures/Misc/PrimalItemStructure_Campfire"),
        "primalitemstructure_thatchfloor" => Some("/Game/PrimalEarth/CoreBlueprints/Items/Structures/Thatch/PrimalItemStructure_ThatchFloor"),
        "primalitemstructure_thatchwall" => Some("/Game/PrimalEarth/CoreBlueprints/Items/Structures/Thatch/PrimalItemStructure_ThatchWall"),
        "primalitemstructure_woodfloor" => Some("/Game/PrimalEarth/CoreBlueprints/Items/Structures/Wooden/PrimalItemStructure_WoodFloor"),
        "primalitemstructure_storagebox_small" => Some("/Game/PrimalEarth/CoreBlueprints/Items/Structures/Misc/PrimalItemStructure_StorageBox_Small"),
        "primalitemstructure_bed_simple" => Some("/Game/PrimalEarth/CoreBlueprints/Items/Structures/Misc/PrimalItemStructure_Bed_Simple"),
        "primalitemstructure_standingtorch" => Some("/Game/PrimalEarth/CoreBlueprints/Items/Structures/Misc/PrimalItemStructure_StandingTorch"),
        _ => None,
    }
}

/// Normalizes either a short Blueprint class name (`PrimalItem_WeaponStoneHatchet_C`) or a
/// full `.arkprofile` UE4 object reference (`BlueprintGeneratedClass'/Game/.../Foo.Foo_C'` or
/// `/Game/.../Foo.Foo_C`) into `(Option<package_path>, class_name)`.
pub(crate) fn parse_blueprint_ref(raw: &str) -> Option<(Option<&str>, &str)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let body = trimmed
        .split_once('\'')
        .map(|(_, rest)| rest.trim_end_matches('\''))
        .or_else(|| trimmed.split_once(' ').map(|(_, rest)| rest))
        .unwrap_or(trimmed)
        .trim();
    if let Some((pkg, cls)) = body.rsplit_once('.') {
        if cls.ends_with("_C") && pkg.starts_with('/') {
            return Some((Some(pkg), cls));
        }
        if cls.ends_with("_C") {
            return Some((None, cls));
        }
    }
    if body.ends_with("_C") {
        Some((None, body))
    } else {
        None
    }
}

