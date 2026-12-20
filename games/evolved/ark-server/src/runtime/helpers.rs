use super::*;

/// Decoded `ServerProcessNetExecCommand(forActor, CommandName, FBPNetExecParams)`
/// (Stage 88.54): all 10 `FBPNetExecParams` fields in `gen_layouts` order
/// (`IntParam1..3, FloatParam1..3, ObjParam1..3, StringParam1`) preserved verbatim
/// for `BpRpcBridge::handle_net_exec_command` (S+ pull/teleporter payloads).
#[derive(Clone, Debug, PartialEq)]
pub struct DecodedNetExecCommand {
    pub command_name: String,
    pub target_guid: Option<NetworkGuid>,
    pub params: BpNetExecParams,
}

pub(super) fn prop_to_i32(v: &PropValue) -> i32 {
    match v {
        PropValue::Int8(x) => i32::from(*x),
        PropValue::Int16(x) => i32::from(*x),
        PropValue::Int32(x) => *x,
        PropValue::Int64(x) => *x as i32,
        PropValue::UInt16(x) => i32::from(*x),
        PropValue::UInt32(x) => *x as i32,
        PropValue::UInt64(x) => *x as i32,
        PropValue::Byte(b) => i32::from(*b),
        PropValue::Bool(b) => i32::from(*b),
        PropValue::Float(f) => *f as i32,
        PropValue::Double(f) => *f as i32,
        _ => 0,
    }
}

pub(super) fn prop_to_f32(v: &PropValue) -> f32 {
    match v {
        PropValue::Float(f) => *f,
        PropValue::Double(f) => *f as f32,
        other => prop_to_i32(other) as f32,
    }
}

pub(super) fn prop_to_name_string(v: &PropValue) -> Option<String> {
    match v {
        PropValue::Str(s) => Some(s.clone()),
        PropValue::Name(NetName::Dynamic { name, .. }) => Some(name.clone()),
        PropValue::Name(NetName::Hardcoded(i)) => Some(format!("Hardcoded({i})")),
        _ => None,
    }
}

/// Decodes one `ServerProcessNetExecCommand` argument list. Positional layout is
/// authoritative (`args[0]=forActor`, `args[1]=CommandName`, `args[2]=ExecParams`
/// struct); fallbacks scan for the first object/name/struct when a sender packs a
/// reduced argument list. `resolve_obj` maps a network object ref to its VM object.
pub fn decode_net_exec_command(
    args: &[PropValue],
    resolve_obj: &mut dyn FnMut(NetworkGuid) -> Option<ark_bpvm::ObjectId>,
) -> DecodedNetExecCommand {
    let target_guid = match args.first() {
        Some(PropValue::Object(g)) => Some(*g),
        _ => args.iter().find_map(|a| match a {
            PropValue::Object(g) => Some(*g),
            _ => None,
        }),
    };
    let command_name = prop_to_name_string(args.get(1).unwrap_or(&PropValue::Bool(false)))
        .or_else(|| args.iter().find_map(prop_to_name_string))
        .unwrap_or_default();
    let fields: &[PropValue] = match args.get(2) {
        Some(PropValue::Struct(fields)) => fields,
        _ => args
            .iter()
            .find_map(|a| match a {
                PropValue::Struct(fields) if fields.len() >= 7 => Some(fields.as_slice()),
                _ => None,
            })
            .unwrap_or(&[]),
    };
    let field = |i: usize| fields.get(i);
    let mut obj_param = |i: usize| -> Option<ark_bpvm::ObjectId> {
        match field(i) {
            Some(PropValue::Object(g)) | Some(PropValue::NetworkGuid(g)) => resolve_obj(*g),
            _ => None,
        }
    };
    let zero = PropValue::Bool(false);
    let params = BpNetExecParams {
        int_param1: field(0).map(prop_to_i32).unwrap_or(0),
        int_param2: field(1).map(prop_to_i32).unwrap_or(0),
        int_param3: field(2).map(prop_to_i32).unwrap_or(0),
        float_param1: field(3).map(prop_to_f32).unwrap_or(0.0),
        float_param2: field(4).map(prop_to_f32).unwrap_or(0.0),
        float_param3: field(5).map(prop_to_f32).unwrap_or(0.0),
        obj_param1: obj_param(6),
        obj_param2: obj_param(7),
        obj_param3: obj_param(8),
        string_param1: field(9)
            .and_then(prop_to_name_string)
            .unwrap_or_else(|| match field(9).unwrap_or(&zero) {
                PropValue::Str(s) => s.clone(),
                _ => String::new(),
            }),
    };
    DecodedNetExecCommand { command_name, target_guid, params }
}

// Authoritative dispatcher for the remaining stock tool/world/session RPC
// families (`rpc_world_tools`). `BootedServer` is constructed in `boot.rs`
// (outside this track's owned files), so the single server-wide dispatcher
// lives here thread-locally; the 30 Hz loop is single-threaded.
thread_local! {
    static WORLD_TOOLS_DISPATCHER: std::cell::RefCell<crate::rpc_world_tools::WorldToolsDispatcher> =
        std::cell::RefCell::new(crate::rpc_world_tools::WorldToolsDispatcher::new());
}

pub(super) fn with_world_tools<R>(f: impl FnOnce(&mut crate::rpc_world_tools::WorldToolsDispatcher) -> R) -> R {
    WORLD_TOOLS_DISPATCHER.with(|d| f(&mut d.borrow_mut()))
}

/// Extracts typed wire args for one world-tools RPC, dispatches it through
/// [`crate::rpc_world_tools::WorldToolsDispatcher`], and pushes every typed
/// outbound event to the originating client as a real stock client RPC
/// (family-specific where a known client RPC exists, otherwise the stock
/// `PlayerController::ClientMessage` event line). Returns `false` when the
/// name is not a world-tools RPC so the caller falls through unchanged.
pub(super) fn handle_world_tools_rpc(
    net: &mut NetworkRuntime,
    connection_id: u32,
    rpc_name: &str,
    args: &[PropValue],
) -> bool {
    if !matches!(
        rpc_name,
        "ServerActivate"
            | "ServerSetActivateNightVision"
            | "ServerSetUseCompassInsteadOfGPS"
            | "ServerShowMapOnly"
            | "ServerShowGPSOnly"
            | "ServerShowBoth"
            | "ServerShowNone"
            | "ServerHonk"
            | "ServerSwitchMap"
            | "ServerAttachToSelf"
            | "ServerSetFrequency"
            | "Server_SyncOwnerInputs"
            | "Server_SuggestTetherLength"
            | "Server_SuggestTetherLengths"
            | "ServerRequestPaintingStream"
            | "ServerCancelPaintingStream"
            | "ServerSendNextChunk"
            | "ServerSendArkDataPayloadBegin"
            | "ServerSendArkDataPayloadEnd"
            | "ServerCharacterUploadWithItems_Start"
            | "ServerCharacterUploadWithItems_CharaterPayload"
            | "ServerCharacterUploadWithItems_UploadItem"
            | "ServerCharacterUploadWithItems_FinishAndCreateCharacter"
            | "ServerCheckIsValidPlayerToDownload"
            | "ServerRequestSpawnPointsForDownloadedCharacters"
            | "ServerPermaAttachConfirmationResult"
            | "ServerTransferredPlayerConfirmationResult"
            | "ServerRequestRelatedMissionData"
            | "Server_SetCompanionState"
            | "ServerMulticastRequiredProps"
            | "ServerRequestStartMissionWithMissionTag"
            | "ServerRequestStartMission"
            | "ServerRequestCancelMission"
            | "ServerRequestEquipMissionItem"
            | "ServerRequestMissionEligibilityCheck"
            | "Server_HandleShipPitch"
            | "Server_RequestCreateSteeringWheel"
            | "Server_FireAbilityA"
            | "Server_FireAbilityB"
            | "Server_ResetPitch"
            | "Server_ChangeLightColor"
            | "Server_ToggleHeadlights"
            | "Server_ActivateShield"
            | "Server_SetDefaultAbility"
            | "Server_RequestUpdateAbilityState"
            | "Server_SetForwardInputMagnitude"
            | "Server_SetStrafeInputMagnitude"
            | "Server_StopAbilityA"
            | "Server_StopAbilityB"
            | "Server_FireAbilityC"
            | "Server_StopAbilityC"
            | "Server_FireAbilityD"
            | "Server_StopAbilityD"
            | "ServerStartSurfaceCameraForPassenger"
            | "ServerRequestHexagonTrade"
            | "ServerRequestCreateMissionDataBuff"
            | "ServerRequestShowLeaderboards"
            | "ServerRequestUpdateActiveMissionTags"
            | "ServerSetVRPlayer"
            | "ServerSetSubscribedApp"
            | "ServerRemoveSteamItemSucceeded"
            | "ServerRefreshSteamInventory"
            | "ServerRemoveSteamItem"
            | "ServerSetSupressAdminIcon"
            | "ServerAddAchievementID"
            | "ServerDPC"
            | "ServerLoginToVivox"
            | "ServerSuccessfullyLoggedIntoVivox"
            | "ServerRequestCreateNewPlayer"
            | "ServerReservationRequest"
            | "ServerCancelReservationRequest"
            | "ServerToggleAILogging"
    ) {
        return false;
    }
    use crate::rpc_world_tools::WorldToolsClientEvent as Ev;
    let flag = args
        .iter()
        .find_map(|a| match a {
            PropValue::Bool(b) => Some(*b),
            _ => None,
        })
        .unwrap_or_else(|| args.iter().any(|a| prop_to_i32(a) != 0));
    let int_value = args
        .iter()
        .find_map(|a| match a {
            PropValue::Bool(_) | PropValue::Object(_) | PropValue::NetworkGuid(_) => None,
            _ => Some(prop_to_i32(a)),
        })
        .unwrap_or(0);
    let float_value = args
        .iter()
        .find_map(|a| match a {
            PropValue::Float(f) => Some(*f),
            PropValue::Double(f) => Some(*f as f32),
            _ => None,
        })
        .unwrap_or(int_value as f32);
    let string_value = args
        .iter()
        .find_map(prop_to_name_string)
        .unwrap_or_default();
    let id_value = args
        .iter()
        .find_map(|a| match a {
            PropValue::Object(g) | PropValue::NetworkGuid(g) => Some(u64::from(g.0)),
            _ => None,
        })
        .unwrap_or(0);
    let values: Vec<f32> = args
        .iter()
        .filter_map(|a| match a {
            PropValue::Float(f) => Some(*f),
            PropValue::Double(f) => Some(*f as f32),
            _ => None,
        })
        .collect();
    let wt_args = crate::rpc_world_tools::WorldToolsArgs::new(flag, int_value, float_value, string_value, id_value, values);
    let events = with_world_tools(|d| d.dispatch(rpc_name, connection_id, &wt_args));
    let Some(g) = net.player_guids.get(&connection_id).copied() else {
        return true;
    };
    for ev in &events {
        let text = match ev {
            Ev::ElevatorActivated { activated, height, .. } => format!("Elevator activated={activated} height={height:.1}"),
            Ev::NightVisionToggled { active } => format!("NightVision active={active}"),
            Ev::GpsModeChanged { use_compass_instead, mode } => format!("GPS compass={use_compass_instead} mode={mode}"),
            Ev::Honked { count } => format!("Honk #{count}"),
            Ev::TransponderChanged { attached_to_self, frequency, .. } => format!("Transponder self={attached_to_self} freq={frequency:.2}"),
            Ev::GrappleUpdated { tether_length, forward, strafe } => format!("Grapple tether={tether_length:.1} fwd={forward:.2} strafe={strafe:.2}"),
            Ev::PaintingStream { active, chunks_sent, bytes_buffered } => format!("Painting active={active} chunks={chunks_sent} bytes={bytes_buffered}"),
            Ev::ArkDataStaged { phase, chunks, bytes } => format!("ArkData {phase} chunks={chunks} bytes={bytes}"),
            Ev::CharacterUpload { stage, items_staged, created } => format!("CharacterUpload {stage} items={items_staged} created={created}"),
            Ev::DownloadChecked { valid, spawn_points } => format!("Download valid={valid} spawn_points={spawn_points}"),
            Ev::ConfirmationResult { kind, accepted } => format!("{kind} confirmation accepted={accepted}"),
            Ev::MissionUpdated { kind, active_tags, hexagon_balance } => format!("Mission {kind} tags={active_tags} hexagon={hexagon_balance}"),
            Ev::CompanionUpdated { state } => format!("Companion state={state}"),
            Ev::ShipUpdated { kind, pitch, headlights_on, shield_active, light_color, ability, firing } => format!("Ship {kind} pitch={pitch:.2} lights={headlights_on} shield={shield_active} color={light_color} ability={ability} firing={firing}"),
            Ev::SurfaceCamera { active } => format!("SurfaceCamera active={active}"),
            Ev::SessionFlag { kind, value, id, count } => {
                if matches!(
                    kind.as_str(),
                    "SuppressAdminIcon"
                        | "Achievement"
                        | "SubscribedApp"
                        | "VivoxLogin"
                        | "VivoxLoggedIn"
                        | "SteamRefresh"
                        | "VR"
                ) {
                    continue;
                }
                format!("Session {kind} value={value} id={id} count={count}")
            }
            Ev::PlayerCreationFinalized { name } => format!("Character created {name}"),
        };
        let _ = net.send_stock_client_rpc(
            connection_id,
            g.player_controller,
            "ShooterPlayerController",
            "ClientMessage",
            &[
                PropValue::Str(text),
                PropValue::Name(NetName::Dynamic { name: "Event".to_string(), number: 0 }),
                PropValue::Float(6.0),
            ],
        );
        // Family client RPCs alongside the event line where a stock client
        // RPC with a known-good signature exists.
        match ev {
            Ev::PaintingStream { active, .. } => {
                let _ = net.send_stock_client_rpc(
                    connection_id,
                    g.player_controller,
                    "ShooterPlayerController",
                    "ClientNotifyPaintFinished",
                    &[PropValue::Bool(*active)],
                );
            }
            Ev::ArkDataStaged { phase, .. } if phase == "End" => {
                let _ = net.send_stock_client_rpc(
                    connection_id,
                    g.player_controller,
                    "ShooterPlayerController",
                    "ClientFinishedLoadArkItems",
                    &[PropValue::Object(g.inventory_component)],
                );
            }
            Ev::CharacterUpload { created, .. } if *created => {
                let _ = net.send_stock_client_rpc(
                    connection_id,
                    g.player_controller,
                    "ShooterPlayerController",
                    "ClientUploadedCharactersLoaded",
                    &[PropValue::Bool(true), PropValue::Array(Vec::new())],
                );
            }
            Ev::DownloadChecked { spawn_points, .. } => {
                let infos = (0..*spawn_points).map(|_| PropValue::Struct(Vec::new())).collect();
                let _ = net.send_stock_client_rpc(
                    connection_id,
                    g.player_state,
                    "ShooterPlayerState",
                    "ClientReceiveSpawnPoints",
                    &[PropValue::Array(infos)],
                );
            }
            _ => {}
        }
    }
    true
}

pub(super) fn prop_value_to_bpvm(
    v: &PropValue,
    resolve_obj: &mut dyn FnMut(NetworkGuid) -> Option<ark_bpvm::ObjectId>,
) -> ark_bpvm::Value {
    use ark_bpvm::Value as VmValue;
    match v {
        PropValue::Bool(b) => VmValue::Bool(*b),
        PropValue::Byte(b) => VmValue::Byte(*b),
        PropValue::Int8(x) => VmValue::Int(i32::from(*x)),
        PropValue::Int16(x) => VmValue::Int(i32::from(*x)),
        PropValue::Int32(x) => VmValue::Int(*x),
        PropValue::Int64(x) => VmValue::Int64(*x),
        PropValue::UInt16(x) => VmValue::Int(i32::from(*x)),
        PropValue::UInt32(x) => VmValue::Int(*x as i32),
        PropValue::UInt64(x) => VmValue::Int64(*x as i64),
        PropValue::Float(f) => VmValue::Float(*f),
        PropValue::Double(f) => VmValue::Double(*f),
        PropValue::Name(n) => VmValue::Name(match n {
            NetName::Hardcoded(i) => format!("Hardcoded({i})"),
            NetName::Dynamic { name, number } => {
                if *number > 0 { format!("{name}_{}", number - 1) } else { name.clone() }
            }
        }),
        PropValue::Str(s) => VmValue::Str(s.clone()),
        PropValue::Object(g) | PropValue::NetworkGuid(g) => VmValue::Object(resolve_obj(*g)),
        PropValue::Vector(v) => VmValue::Vector(ark_bpvm::Vec3::new(v.x, v.y, v.z)),
        PropValue::Vector2D(x, y) => VmValue::Vector(ark_bpvm::Vec3::new(*x, *y, 0.0)),
        PropValue::Rotator(r) => VmValue::Rotator(ark_bpvm::Rotator {
            pitch: r.pitch,
            yaw: r.yaw,
            roll: r.roll,
        }),
        PropValue::Struct(fields) => {
            let mut map = std::collections::BTreeMap::new();
            for (i, f) in fields.iter().enumerate() {
                map.insert(format!("f{i}"), prop_value_to_bpvm(f, resolve_obj));
            }
            VmValue::Struct { type_name: "Struct".to_string(), fields: map }
        }
        PropValue::Array(items) => VmValue::Array(
            items.iter().map(|i| prop_value_to_bpvm(i, resolve_obj)).collect(),
        ),
        _ => VmValue::None,
    }
}

pub(super) fn try_dispatch_blueprint_server_rpc(
    net: &mut crate::net_bridge::NetworkRuntime,
    gameplay: &mut GameplayWorld,
    world: &World,
    connection_id: u32,
    receiver: Option<ObjectId>,
    rpc_name: &str,
    args: &[PropValue],
) -> bool {
    let Some(player_id) = gameplay.players.get(&connection_id).map(|p| p.world_pawn_id) else {
        return false;
    };
    let target_id = receiver.or_else(|| args
        .iter()
        .find_map(|a| match a {
            PropValue::Object(g) | PropValue::NetworkGuid(g) => net.net_guid_to_world.get(g).copied(),
            _ => None,
        }))
        .unwrap_or(player_id);
    let class_name = world
        .objects()
        .class_of(target_id)
        .map(|c| world.names().resolve(c))
        .unwrap_or_default();
    let is_blueprint_backed = class_name.ends_with("_C")
        || crate::cdo_compiler::name_has_any_token(&class_name, &["blueprint", "bp"])
        || class_name.ends_with("_BP");
    if !is_blueprint_backed {
        return false;
    }
    let vm_args: Vec<ark_bpvm::Value> = {
        let bp_host = &mut gameplay.bp_host;
        let world_ref = world;
        let mut resolve_obj = |g: NetworkGuid| -> Option<ark_bpvm::ObjectId> {
            let wid = net.net_guid_to_world.get(&g).copied()?;
            if let Some(&vm) = bp_host.world_to_vm.get(&wid) {
                return Some(vm);
            }
            let class = world_ref
                .objects()
                .class_of(wid)
                .map(|c| world_ref.names().resolve(c))
                .unwrap_or_else(|| "Actor".to_string());
            let short = class.rsplit(['.', '/']).next().unwrap_or("Actor");
            let cls = if short.trim().is_empty() { "Actor" } else { short.trim_end_matches('_') };
            let vm = bp_host.memory.spawn_object(format!("{cls}_{}", wid.index), cls.to_string());
            bp_host.vm_to_world.insert(vm, wid);
            bp_host.world_to_vm.insert(wid, vm);
            Some(vm)
        };
        args.iter().map(|a| prop_value_to_bpvm(a, &mut resolve_obj)).collect()
    };
    let outcome = net.live.bp.dispatch_server_rpc(
        world,
        &mut gameplay.bp_host,
        player_id,
        Some(target_id),
        rpc_name,
        &vm_args,
        None,
        None,
    );
    match outcome {
        crate::bp_rpc_bridge::BpRpcDispatchOutcome::Handled { .. } if receiver.is_some() => true,
        crate::bp_rpc_bridge::BpRpcDispatchOutcome::Handled { function, .. } => {
            net.live.outbound.push_back((
                connection_id,
                crate::live_world_sync::OutboundClientEvent::BpNotification(format!(
                    "ClientMessage:BlueprintRpc:{rpc_name}:handled by {function}"
                )),
            ));
            crate::live_world_sync::emit_queued_client_events(net, connection_id, 0.0);
            true
        }
        crate::bp_rpc_bridge::BpRpcDispatchOutcome::CallFailed { function, error } => {
            eprintln!("net: Blueprint RPC {rpc_name} -> {function} failed: {error}");
            false
        }
        crate::bp_rpc_bridge::BpRpcDispatchOutcome::NoBlueprintScript { .. }
        | crate::bp_rpc_bridge::BpRpcDispatchOutcome::NoTargetActor { .. } => false,
    }
}

/// How `ServerStartWeaponFire` / `ServerStartWeaponAltFire` must execute for the
/// player's *actually equipped* weapon (Stage 88.54) — never melee-harvest a gun.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WeaponFireRoute {
    /// Unarmed hands or a melee/harvesting tool: authoritative melee swing.
    Melee,
    /// Instant-trace ranged weapon (pistol/longneck/shotgun/sniper).
    Hitscan,
    /// Gravity projectile (bows).
    Projectile,
    /// Bola: snare a registered nearby combatant, else a thrown projectile.
    Bola,
    /// Grappling hook gun.
    Grapple,
    /// Thrown explosive (frag grenade).
    Thrown,
    /// Rocket-launcher style explosive projectile.
    ExplosiveProjectile,
    /// C4: primary fire plants, alt fire detonates the oldest own charge.
    PlaceC4,
}

/// Maps an equipped item class to its `CombatRpcDispatcher` weapon definition.
pub fn weapon_def_for_class(class_name: &str) -> Option<ark_gameplay::combat_full::WeaponDef> {
    use ark_gameplay::combat_full::WeaponDef;
    let lower = class_name.to_ascii_lowercase();
    let has = |needle: &str| lower.contains(needle);
    Some(match () {
        _ if has("c4") || has("explosivecharge") => WeaponDef::c4_charge(),
        _ if has("grappl") => WeaponDef::grappling_hook(),
        _ if has("bola") => WeaponDef::bola(),
        _ if has("rocketlauncher") || has("rpg") => WeaponDef::rocket_launcher(),
        _ if has("grenade") => WeaponDef::frag_grenade(),
        _ if has("compound") && has("bow") => WeaponDef::compound_bow(),
        _ if has("crossbow") => WeaponDef::crossbow(),
        _ if has("sniper") => WeaponDef::fabricated_sniper(),
        _ if has("shotgun") => WeaponDef::pump_shotgun(),
        _ if has("longneck") => WeaponDef::longneck_rifle(),
        _ if has("pistol") => WeaponDef::simple_pistol(),
        _ if has("bow") => WeaponDef::bow(),
        _ if has("rifle") => WeaponDef::longneck_rifle(),
        _ if has("hatchet") => WeaponDef::metal_hatchet(),
        _ if has("sword") => WeaponDef::metal_sword(),
        _ if has("spear") => WeaponDef::pike(),
        _ if has("pike") => WeaponDef::pike(),
        _ if has("club") => WeaponDef::club(),
        _ if has("torch") => WeaponDef::club(),
        _ if has("pick") => WeaponDef::stone_pick(),
        _ => return None,
    })
}

/// Routes one weapon-fire RPC by equipped class (`None`/empty = bare hands).
pub fn weapon_fire_route(equipped_class: Option<&str>, _alt_fire: bool) -> WeaponFireRoute {
    use ark_gameplay::combat_full::WeaponMode;
    let Some(class) = equipped_class.filter(|c| !c.trim().is_empty()) else {
        return WeaponFireRoute::Melee;
    };
    let Some(def) = weapon_def_for_class(class) else {
        return WeaponFireRoute::Melee;
    };
    match def.mode {
        WeaponMode::Melee => WeaponFireRoute::Melee,
        WeaponMode::Hitscan => WeaponFireRoute::Hitscan,
        WeaponMode::Projectile if def.name == "Bola" => WeaponFireRoute::Bola,
        WeaponMode::Projectile => WeaponFireRoute::Projectile,
        WeaponMode::ExplosiveProjectile => WeaponFireRoute::ExplosiveProjectile,
        WeaponMode::Thrown => WeaponFireRoute::Thrown,
        WeaponMode::PlaceableExplosive => WeaponFireRoute::PlaceC4,
        WeaponMode::Grapple => WeaponFireRoute::Grapple,
    }
}

/// Snapshot of the live weapon+ammo state for one connection, resolved from the
/// authoritative gameplay inventory + the combat contract's loaded template
/// (stock `WeaponAmmoItemTemplate`, changed by ammo-onto-weapon use).
#[derive(Clone, Debug)]
pub struct LiveWeaponState {
    pub weapon_class: String,
    pub weapon_item_id: u64,
    pub def: ark_gameplay::combat_full::WeaponDef,
    pub loaded_class: Option<String>,
    pub reserve_qty: u32,
    pub mode: crate::combat_ammo::AmmoConsumeMode,
    pub clip: i32,
    pub magazine_size: i32,
    pub needs_binding: bool,
}

/// Resolves the loaded ammo class: contract (ammo switched/dragged) wins while
/// that class is still loadable from the bag; otherwise the CDO default template
/// for the weapon (`GameplayWorld::loaded_ammo_class_for_weapon`).
pub(super) fn resolve_loaded_ammo_class(
    net: &NetworkRuntime,
    gameplay: &GameplayWorld,
    connection_id: u32,
    weapon_class: &str,
) -> Option<String> {
    let pid = u64::from(connection_id.max(1));
    if let Some(contract_class) = net
        .live
        .combat
        .weapon_contracts
        .get(&pid)
        .and_then(|c| c.loaded_ammo_class.clone())
    {
        let still_loadable = gameplay.players.get(&connection_id).is_some_and(|p| {
            crate::combat_ammo::quantity_of_ammo_class(&p.inventory.items, &contract_class) > 0
                || crate::combat_ammo::ammo_class_matches_family(
                    crate::combat_ammo::ammo_family_for_weapon(weapon_class),
                    &contract_class,
                )
        });
        if still_loadable {
            return Some(contract_class);
        }
    }
    gameplay.loaded_ammo_class_for_weapon(connection_id, weapon_class)
}

/// Ammo consumption mode for a weapon: CDO facts when the cooked BP was read;
/// headless fallback = consume-on-reload for ammo-using families (every stock
/// bow/rifle/pistol CDO sets `bConsumeAmmoItemOnReload`).
pub(super) fn weapon_ammo_mode(
    facts: Option<&crate::cdo_compiler::WeaponAmmoCdoFacts>,
    weapon_class: &str,
) -> crate::combat_ammo::AmmoConsumeMode {
    match facts {
        Some(facts) => crate::combat_ammo::AmmoConsumeMode::from_cdo(Some(facts)),
        None => {
            let mut mode = crate::combat_ammo::AmmoConsumeMode::default();
            if crate::combat_ammo::ammo_family_for_weapon(weapon_class) != crate::combat_ammo::AmmoFamily::None {
                mode.b_uses_ammo = true;
                mode.consume_on_reload = true;
            }
            mode
        }
    }
}

/// Reads the equipped weapon's live ammo state (no registration side effects).
pub(super) fn live_weapon_state(
    net: &NetworkRuntime,
    gameplay: &GameplayWorld,
    connection_id: u32,
) -> Option<LiveWeaponState> {
    let p = gameplay.players.get(&connection_id)?;
    let item_id = p.equipped_item_id?;
    let item = p.inventory.items.iter().find(|it| it.id == item_id)?;
    let mut def = weapon_def_for_class(&item.class_name)?;
    let ammo_facts = gameplay.weapon_ammo_facts_for(&item.class_name);
    if let Some(delay) = ammo_facts.as_ref().and_then(|facts| facts.forced_reload_commit_secs()) {
        def.reload_time_secs = delay;
    }
    // Crafted weapon damage % scaling (stock `GetWeaponDamageMultiplier`).
    let dmg_stat = item.stat_values[ark_gameplay::inventory::ItemStat::WeaponDamagePercent.index()];
    if dmg_stat > 0 {
        def.base_damage *= 1.0 + (f32::from(dmg_stat) / 10_000.0);
    }
    let loaded_class = resolve_loaded_ammo_class(net, gameplay, connection_id, &item.class_name);
    def.damage_type = crate::combat_ammo::damage_type_for_loaded_ammo(
        def.damage_type,
        loaded_class.as_deref(),
    );
    let reserve_qty = loaded_class
        .as_deref()
        .map(|c| crate::combat_ammo::quantity_of_ammo_class(&p.inventory.items, c))
        .unwrap_or(0);
    let pid = u64::from(connection_id.max(1));
    let bound = net.live.combat.weapon_contracts.get(&pid).and_then(|c| c.weapon_item_id);
    let instance = net
        .live
        .combat
        .players
        .get(&pid)
        .filter(|s| bound == Some(item_id) && s.weapon.def.name == def.name);
    let clip = instance.map_or(item.weapon_clip_ammo, |s| s.weapon.loaded_ammo);
    Some(LiveWeaponState {
        weapon_class: item.class_name.clone(),
        weapon_item_id: item_id,
        def,
        loaded_class,
        reserve_qty,
        mode: weapon_ammo_mode(ammo_facts.as_ref(), &item.class_name),
        clip: clip.min(i32::MAX as u32) as i32,
        magazine_size: def.magazine_size as i32,
        needs_binding: instance.is_none(),
    })
}

/// Registers/refreshes the firing combatant with the REAL equipped weapon,
/// loaded-template damage type, and reserve = inventory quantity of the loaded
/// class (`RefreshAmmoItemQuantity`). Rebind by item ID, preserving the
/// saved magazine even when switching between weapons of the same class.
pub(super) fn prepare_live_weapon_combatant(
    net: &mut NetworkRuntime,
    gameplay: &GameplayWorld,
    connection_id: u32,
    origin: ark_gameplay::Vec3,
) -> Option<LiveWeaponState> {
    let state = live_weapon_state(net, gameplay, connection_id)?;
    let pid = u64::from(connection_id.max(1));
    let player_name = gameplay
        .players
        .get(&connection_id)
        .map(|p| p.player_name.clone())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| format!("connection-{connection_id}"));
    let status_clone = gameplay.players.get(&connection_id)?.status.clone();
    if let Some(s) = net.live.combat.players.get_mut(&pid) {
        // Rebinding an inventory item must not recreate the survivor and
        // discard existing combat effects, damage history or buffs.
        s.combatant.position = origin;
        s.combatant.status = status_clone;
        if state.needs_binding {
            s.weapon = ark_gameplay::combat_full::WeaponInstance::new(state.def, 100.0);
            s.weapon.loaded_ammo = state.clip as u32;
            s.firing = false;
        } else {
            s.weapon.def = state.def;
        }
        s.reserve_ammo = state.reserve_qty;
    } else {
        let mut combatant = ark_gameplay::combat_full::Combatant::new(pid, player_name, "Player", status_clone);
        combatant.position = origin;
        net.live
            .combat
            .register_player(combatant, state.def, state.reserve_qty, 100.0);
        if let Some(s) = net.live.combat.players.get_mut(&pid) {
            s.weapon.loaded_ammo = state.clip as u32;
            s.reserve_ammo = state.reserve_qty;
        }
    }
    let contract = net.live.combat.weapon_contracts.entry(pid).or_default();
    contract.weapon_item_id = Some(state.weapon_item_id);
    if contract.loaded_ammo_class != state.loaded_class {
        contract.loaded_ammo_class = state.loaded_class.clone();
    }
    live_weapon_state(net, gameplay, connection_id)
}

// Save and transfer both read the item, not the short-lived weapon actor.
// Never copy a late combat event onto a different weapon in the same slot.
pub(super) fn remember_clip(net: &mut NetworkRuntime, gameplay: &mut GameplayWorld, cid: u32, clip: i32) {
    let Some(player) = gameplay.players.get_mut(&cid) else { return };
    let Some(id) = player.equipped_item_id else { return };
    let bound = net.live.combat.weapon_contracts.get(&u64::from(cid.max(1))).and_then(|c| c.weapon_item_id);
    if bound != Some(id) { return; }
    let Some(item) = player.inventory.items.iter_mut().find(|item| item.id == id) else { return };
    item.weapon_clip_ammo = clip.max(0) as u32;
    if let Some(inv) = net.live.inventories.get_mut(&cid)
        && let Some(mirror) = inv.inv.items.iter_mut().find(|item| item.id == id)
    {
        mirror.weapon_clip_ammo = item.weapon_clip_ammo;
    }
}

/// Writes stock `AShooterWeapon::{CurrentAmmo, CurrentAmmoInClip}` (reserve is
/// the loaded-template inventory quantity; clip is rounds in the weapon) to the
/// replicated weapon actor, plus the loop-simulating fire flag when given.
pub(super) fn set_weapon_ammo_props(
    net: &mut NetworkRuntime,
    connection_id: u32,
    weapon_guid: Option<NetworkGuid>,
    clip: i32,
    reserve: i32,
    firing: Option<bool>,
) {
    let guid = weapon_guid
        .filter(|g| *g != NetworkGuid::INVALID)
        .or_else(|| net.player_weapon_guids.get(&connection_id).copied())
        .filter(|g| *g != NetworkGuid::INVALID);
    let Some(guid) = guid else { return };
    net.udp
        .net
        .set_actor_property(guid, "CurrentAmmo", PropValue::Int32(reserve.max(0)));
    net.udp
        .net
        .set_actor_property(guid, "CurrentAmmoInClip", PropValue::Int32(clip.max(0)));
    if let Some(f) = firing {
        net.udp
            .net
            .set_actor_property(guid, "bNetLoopedSimulatingWeaponFire", PropValue::Bool(f));
    }
}

/// Consumes `n` rounds of `class` from the authoritative gameplay inventory and
/// emits the exact quantity/remove wire deltas + mirror sync. Returns rounds
/// actually removed.
pub(super) fn consume_gameplay_ammo(
    net: &mut NetworkRuntime,
    gameplay: &mut GameplayWorld,
    connection_id: u32,
    class: &str,
    n: u32,
    world_time: f64,
) -> u32 {
    if n == 0 {
        return 0;
    }
    let before_qty = gameplay
        .players
        .get(&connection_id)
        .map(|p| crate::combat_ammo::quantity_of_ammo_class(&p.inventory.items, class))
        .unwrap_or(0);
    if before_qty == 0 {
        return 0;
    }
    let before = snapshot_inventory_items(gameplay, connection_id);
    let take = n.min(before_qty);
    if let Some(p) = gameplay.players.get_mut(&connection_id) {
        crate::combat_ammo::consume_ammo_class(&mut p.inventory.items, class, take);
    }
    send_inventory_ui_delta(net, gameplay, connection_id, &before, world_time);
    sync_player_inventory_hud(net, gameplay, connection_id);
    take
}

/// Equip-load: nock `min(magazine, reserve)` rounds into the clip; on
/// consume-on-reload weapons the rounds leave the real stack right away
/// (stock `ReloadWeapon` at equip). On consume-on-fire weapons they stay in
/// the stack until fired. Returns the new clip.
pub(super) fn apply_equip_load(
    net: &mut NetworkRuntime,
    gameplay: &mut GameplayWorld,
    connection_id: u32,
    state: &LiveWeaponState,
    world_time: f64,
) -> i32 {
    if state.clip > 0 {
        return state.clip;
    }
    if state.magazine_size <= 0 || state.reserve_qty == 0 {
        return 0;
    }
    let take = state.magazine_size.min(state.reserve_qty as i32);
    if state.mode.consume_item_on_reload()
        && let Some(class) = state.loaded_class.as_deref()
    {
        consume_gameplay_ammo(net, gameplay, connection_id, class, take as u32, world_time);
    }
    let pid = u64::from(connection_id.max(1));
    if let Some(s) = net.live.combat.players.get_mut(&pid) {
        s.weapon.loaded_ammo = take as u32;
    }
    take
}

/// Records the CDO-default loaded template for a freshly equipped weapon in
/// the combat contract (stock spawns the weapon BP whose
/// `WeaponAmmoItemTemplate` is the CDO default for that weapon item).
pub(super) fn sync_contract_loaded_on_equip(
    net: &mut NetworkRuntime,
    gameplay: &GameplayWorld,
    connection_id: u32,
    weapon_class: &str,
) {
    clear_weapon_binding(net, connection_id);
    let pid = u64::from(connection_id.max(1));
    net.live.combat.weapon_contracts.entry(pid).or_default().loaded_ammo_class =
        gameplay.loaded_ammo_class_for_weapon(connection_id, weapon_class);
}

pub(super) fn clear_weapon_binding(net: &mut NetworkRuntime, connection_id: u32) {
    let pid = u64::from(connection_id.max(1));
    let contract = net.live.combat.weapon_contracts.entry(pid).or_default();
    contract.loaded_ammo_class = None;
    contract.pending_reload_class = None;
    contract.weapon_item_id = None;
    if let Some(state) = net.live.combat.players.get_mut(&pid) {
        state.weapon.reload_ready_at = None;
    }
}

/// Stock `StartReload` entry: gates on `CanReload`, starts the dispatcher
/// reload and records its template. The stack can change during the timer.
/// Returns true when a reload actually started.
pub(super) fn start_tracked_reload(
    net: &mut NetworkRuntime,
    gameplay: &GameplayWorld,
    connection_id: u32,
    sim_now: f64,
) -> bool {
    use crate::rpc_combat::CombatServerRpc;
    let Some(state) = live_weapon_state(net, gameplay, connection_id) else {
        return false;
    };
    let Some(loaded) = state.loaded_class.clone() else {
        return false;
    };
    if !crate::combat_ammo::can_reload_port(state.clip, state.magazine_size, state.reserve_qty as i32, state.mode) {
        return false;
    }
    let pid = u64::from(connection_id.max(1));
    let events = net
        .live
        .combat
        .dispatch(CombatServerRpc::Reload { player: pid, reserve_ammo: state.reserve_qty }, sim_now);
    let started = events
        .iter()
        .any(|e| matches!(e, crate::rpc_combat::CombatClientEvent::ReloadStarted { .. }));
    let contract = net.live.combat.weapon_contracts.entry(pid).or_default();
    // A rejected duplicate must leave the original timer and its debit intact.
    if started {
        contract.pending_reload_class = Some(loaded);
    }
    for e in events {
        net.live.outbound.push_back((
            connection_id,
            crate::live_world_sync::OutboundClientEvent::Combat(e),
        ));
    }
    crate::live_world_sync::emit_queued_client_events(net, connection_id, sim_now);
    started
}

/// Claim inventory-backed timers before the generic combat tick queues its
/// notifications. Derive both notifications and actor properties from the
/// same completed transfer, even if the last stack left during the timer.
pub(super) fn finish_inventory_reloads(net: &mut NetworkRuntime, gameplay: &mut GameplayWorld, world_time: f64, now: f64) {
    use crate::live_world_sync::OutboundClientEvent::Combat;
    use crate::rpc_combat::CombatClientEvent::{AmmoUpdated, ReloadCompleted};

    let combat = &mut net.live.combat;
    let mut due = Vec::new();
    for (&pid, contract) in &mut combat.weapon_contracts {
        if contract.pending_reload_class.is_none() {
            continue;
        }
        let Some(state) = combat.players.get_mut(&pid) else { continue };
        if state.weapon.take_due_reload(now).is_some()
            && let (Ok(cid), Some(item), Some(class)) =
                (u32::try_from(pid), contract.weapon_item_id, contract.pending_reload_class.take())
        {
            due.push((cid, item, class));
        }
    }
    for (cid, item, class) in due {
        let Some(st) = live_weapon_state(net, gameplay, cid) else { continue };
        if st.needs_binding || st.weapon_item_id != item || st.loaded_class.as_deref() != Some(&class) {
            continue;
        }
        let reserve = st.reserve_qty.min(i32::MAX as u32) as i32;
        let outcome = crate::combat_ammo::reload_weapon_port(st.clip, reserve, st.magazine_size, st.mode);
        let removed = if st.mode.consume_item_on_reload() {
            consume_gameplay_ammo(net, gameplay, cid, &class, outcome.consume_n as u32, world_time)
        } else {
            0
        };
        let player = u64::from(cid);
        let loaded_ammo = outcome.clip as u32;
        let reserve_ammo = st.reserve_qty - removed;
        let state = net.live.combat.players.get_mut(&player).expect("bound weapon");
        state.reserve_ammo = reserve_ammo;
        state.weapon.loaded_ammo = loaded_ammo;
        remember_clip(net, gameplay, cid, outcome.clip);
        set_weapon_ammo_props(net, cid, None, outcome.clip, reserve_ammo as i32, Some(false));
        for event in [ReloadCompleted { player, loaded_ammo }, AmmoUpdated { player, loaded_ammo, reserve_ammo }] {
            net.live.outbound.push_back((cid, Combat(event)));
        }
    }
}
/// Real consumable stat effects by item class (Stage 88.54): torpor/food/water/health
/// deltas applied via `CharacterStatus::modify_stat`. `None` = not a consumable
/// (the caller equips the item instead). Torpor/health/water/food are stock CDO
/// values from `ark_gameplay::combat_full` where the audited layer defines them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ConsumableEffect {
    pub torpor_delta: f32,
    pub health_delta: f32,
    pub water_delta: f32,
    pub food_delta: f32,
    pub stamina_delta: f32,
}

pub fn consumable_effect_for_class(class_name: &str) -> Option<ConsumableEffect> {
    use crate::cdo_compiler::{name_has_any_token, name_has_token};
    use ark_gameplay::combat_full::{NARCOBERRY_TORPOR, NARCOTIC_TORPOR, STIMBERRY_TORPOR, STIMBERRY_WATER_DRAIN};
    let effect = |torpor_delta, health_delta, water_delta, food_delta, stamina_delta| ConsumableEffect {
        torpor_delta,
        health_delta,
        water_delta,
        food_delta,
        stamina_delta,
    };
    Some(match () {
        _ if name_has_token(class_name, "narcoberry") => effect(NARCOBERRY_TORPOR, 0.0, 0.0, 0.0, 0.0),
        _ if name_has_token(class_name, "narcotic") => effect(NARCOTIC_TORPOR, 0.0, 0.0, 0.0, 0.0),
        _ if name_has_token(class_name, "stimberry") => effect(STIMBERRY_TORPOR, 0.0, -STIMBERRY_WATER_DRAIN, 0.0, 0.0),
        _ if name_has_token(class_name, "stimulant") => effect(-40.0, 0.0, 0.0, 0.0, 0.0),
        _ if name_has_token(class_name, "medicalbrew") => effect(0.0, 40.0, 0.0, 0.0, 0.0),
        _ if name_has_any_token(class_name, &["waterjar", "canteen", "waterskin"]) => {
            effect(0.0, 0.0, 100.0, 0.0, 0.0)
        }
        _ if name_has_any_token(class_name, &["cookedprime", "primecooked"]) => effect(0.0, 0.0, 0.0, 60.0, 0.0),
        _ if name_has_any_token(class_name, &["cookedmeat", "meat_cooked"]) => effect(0.0, 0.0, 0.0, 35.0, 0.0),
        _ if name_has_any_token(class_name, &["rawprime", "primemeat"]) => effect(0.0, 0.0, 0.0, 25.0, 0.0),
        _ if name_has_any_token(class_name, &["rawmeat", "meat_raw"]) => effect(0.0, 0.0, 0.0, 10.0, 0.0),
        _ if name_has_any_token(class_name, &["berry", "berries"]) => effect(0.0, 0.0, 0.0, 8.0, 0.0),
        _ if name_has_any_token(class_name, &["energybrew", "energy_brew"]) => {
            effect(0.0, 0.0, 0.0, 0.0, 40.0)
        }
        _ => return None,
    })
}

/// Synthetic `ItemID1` prefix for a deterministic engram/default-blueprint item ID.
/// `ItemID1 = "ENGR"`, `ItemID2 = FNV-1a(lowercased class)` so the client can craft an
/// unlocked engram from the Crafting tab without a physical blueprint item in the inventory.
pub const ENGRAM_BLUEPRINT_ITEM_ID1: u32 = 0x454E_4752; // "ENGR"

/// Deterministic `FItemNetID` used by `ServerCraftItem` for an unlocked engram class.
pub fn engram_blueprint_item_id(engram_class: &str) -> u64 {
    let mut hash: u32 = 2_166_136_261;
    for b in engram_class.to_ascii_lowercase().bytes() {
        hash ^= u32::from(b);
        hash = hash.wrapping_mul(16_777_619);
    }
    // `combine_item_id` treats ItemID2 <= 1 as the single-id form; keep the hash outside it.
    let id2 = hash.max(2);
    combine_item_id(ENGRAM_BLUEPRINT_ITEM_ID1, id2)
}

/// Resolves a `ServerCraftItem` item ID to the craft class: remote container items (when
/// crafting in a station), physical items in the player inventory, saved `bIsEngram=true`
/// item IDs from `.ark`, and deterministic IDs for unlocked engrams. Unknown or un-unlocked
/// IDs return `None` and are rejected cleanly.
pub(super) fn resolve_craft_target_class(
    gameplay: &GameplayWorld,
    connection_id: u32,
    item_id: u64,
    remote_items: Option<&[PrimalItem]>,
) -> Option<String> {
    if item_id == 0 {
        return None;
    }
    if let Some(items) = remote_items
        && let Some(item) = items.iter().find(|it| it.id == item_id)
    {
        return Some(item.class_name.clone());
    }
    let p = gameplay.players.get(&connection_id)?;
    if let Some(item) = p.inventory.items.iter().find(|it| it.id == item_id) {
        return Some(item.class_name.clone());
    }
    if let Some(recipe) = p.saved_engram_items.iter().find(|e| e.id == item_id) {
        return Some(recipe.class.clone());
    }
    let (id1, id2) = split_item_id(item_id);
    if id1 == ENGRAM_BLUEPRINT_ITEM_ID1 {
        for engram in &p.unlocked_engrams {
            let expected = engram_blueprint_item_id(engram);
            if split_item_id(expected).1 == id2 {
                return Some(engram.clone());
            }
        }
    }
    None
}

/// Resolves a remote structure/dino or inventory component `ObjectId` to its hydrated
/// `net.live.container_inventories` key, if present.
pub(super) fn resolve_live_container_oid(
    world: &World,
    live: &crate::net_bridge::LiveDispatchers,
    rw_id: ObjectId,
) -> Option<ObjectId> {
    if live.container_inventories.contains_key(&rw_id) {
        return Some(rw_id);
    }
    crate::net_bridge::find_actor_inventory_subobject(world, rw_id)
        .map(|(oid, _, _)| oid)
        .filter(|oid| live.container_inventories.contains_key(oid))
}

pub(super) fn transfer_live_stack(
    gameplay: &mut GameplayWorld,
    live: &mut crate::net_bridge::LiveDispatchers,
    connection_id: u32,
    container_oid: ObjectId,
    direction: TransferDirection,
    item_id: u64,
    requested_qty: i32,
) -> Option<InventoryTransferOutcome> {
    gameplay.players.get_mut(&connection_id)?.transfer_stack(
        &mut live.container_inventories.get_mut(&container_oid)?.inv,
        direction,
        item_id,
        requested_qty,
        gameplay.rules.global_spoiling_time_multiplier,
        &mut gameplay.next_live_item_id,
    )
}

pub(super) fn send_transfer_delta(
    net: &mut NetworkRuntime,
    connection_id: u32,
    remote: NetworkGuid,
    direction: TransferDirection,
    out: &InventoryTransferOutcome,
    equipped_on_dino: bool,
    world_time: f64,
) {
    let Some(g) = net.player_guids.get(&connection_id).copied() else {
        return;
    };
    let (source, dest) = match direction {
        TransferDirection::Deposit => (g.inventory_component, remote),
        TransferDirection::Withdraw => (remote, g.inventory_component),
    };
    let pc = g.player_controller;
    if source.is_valid() {
        let (lo, hi) = split_item_id(out.source_item_id);
        // UPrimalItem::IncrementItemQuantity notifies even at zero, then
        // removes the empty stack. A partial transfer leaves the source.
        let _ = net.udp.net.send_client_update_item_quantity(
            connection_id, pc, source, lo, hi, out.source_remaining_qty as i32,
        );
        if out.source_remaining_qty == 0 {
            let _ = net.udp.net.send_client_remove_actor_item(connection_id, pc, source, lo, hi, true);
        }
    }
    if !dest.is_valid() {
        return;
    }
    for &(id, quantity) in &out.merged {
        let (lo, hi) = split_item_id(id);
        let _ = net.udp.net.send_client_update_item_quantity(
            connection_id, pc, dest, lo, hi, quantity as i32,
        );
    }
    for item in &out.added {
        if let Some(info) = net.build_item_net_info(item, None, world_time) {
            let slotted = out.replenished_slots.iter().find(|(id, _)| *id == item.id).map(|&(_, slot)| {
                let mut update = info.clone();
                update.slot_index = i32::from(slot) + 1;
                update
            });
            let _ = net.udp.net.send_client_add_actor_item(
                connection_id, pc, dest, info, equipped_on_dino, true,
            );
            if let Some(update) = slotted {
                let _ = net.udp.net.send_client_add_actor_item(
                    connection_id, pc, dest, update, equipped_on_dino, true,
                );
            }
        }
    }
}

/// Pushes the updated `CurrentItemCount` onto the owning container structure actor's
/// replicated state so the client HUD ("Inventory (N/M)") reflects transfers/crafting
/// immediately.
pub(super) fn sync_container_item_count_on_wire(
    _world: &World,
    net: &mut NetworkRuntime,
    rw_id: ObjectId,
    container_oid: ObjectId,
    connection_id: u32,
    world_time: f64,
) {
    let count = net
        .live
        .container_inventories
        .get(&container_oid)
        .map(|f| (f.inv.items.len() + f.inv.equipped.len()) as i32)
        .unwrap_or(0);
    let actor_guid = net
        .world_to_net_guid
        .get(&rw_id)
        .copied()
        .or_else(|| {
            net.world_to_inv_guid
                .get(&container_oid)
                .and_then(|&ig| net.udp.net.guid_cache.get(ig).map(|e| e.outer))
                .filter(|g| g.is_valid())
        });
    if let Some(guid) = actor_guid {
        net.udp
            .net
            .set_actor_property(guid, "CurrentItemCount", PropValue::Int32(count));
        let _ = net
            .udp
            .net
            .replicate_actor_for_client(connection_id, guid, world_time);
    }
}

pub(super) fn send_remote_inventory_ui_delta(
    net: &mut NetworkRuntime,
    connection_id: u32,
    inventory_guid: NetworkGuid,
    before: &[PrimalItem],
    after: &[PrimalItem],
    world_time: f64,
) {
    let Some(g) = net.player_guids.get(&connection_id).copied() else {
        return;
    };
    let before_ids: std::collections::HashSet<u64> = before.iter().map(|it| it.id).collect();
    for old in before {
        if let Some(new) = after.iter().find(|it| it.id == old.id) {
            if new.quantity != old.quantity {
                let (id1, id2) = split_item_id(old.id);
                let _ = net.udp.net.send_client_update_item_quantity(
                    connection_id,
                    g.player_controller,
                    inventory_guid,
                    id1,
                    id2,
                    new.quantity as i32,
                );
            }
        } else {
            let (id1, id2) = split_item_id(old.id);
            let _ = net.udp.net.send_client_remove_actor_item(
                connection_id,
                g.player_controller,
                inventory_guid,
                id1,
                id2,
                false,
            );
        }
    }
    for new in after {
        if before_ids.contains(&new.id) {
            continue;
        }
        if let Some(info) = net.build_item_net_info(new, None, world_time) {
            let _ = net.udp.net.send_client_add_actor_item(
                connection_id,
                g.player_controller,
                inventory_guid,
                info,
                false,
                false,
            );
        }
    }
}

pub(super) fn item_class_leaf(class_name: &str) -> &str {
    class_name.rsplit(['.', '/']).next().unwrap_or(class_name).trim()
}

pub(super) fn item_class_is_structure(class_name: &str) -> bool {
    item_class_leaf(class_name)
        .to_ascii_lowercase()
        .starts_with("primalitemstructure_")
}

/// Maps a `PrimalItemStructure_*` item class to the world `APrimalStructure` class.
/// Unknown structure items fall back to stripping `PrimalItemStructure_` (preserving case).
pub fn structure_class_for_place_item(item_class: &str) -> Option<String> {
    let leaf = item_class_leaf(item_class);
    let lower = leaf.to_ascii_lowercase();
    const PREFIX: &str = "primalitemstructure_";
    if !lower.starts_with(PREFIX) {
        return None;
    }
    let mapped = match lower.as_str() {
        "primalitemstructure_campfire_c" => "Campfire_C",
        "primalitemstructure_thatchfloor_c" => "ThatchFloor_C",
        "primalitemstructure_thatchwall_c" => "ThatchWall_C",
        "primalitemstructure_bed_simple_c" => "SimpleBed_C",
        "primalitemstructure_storagebox_small_c" => "StorageBox_Small_C",
        "primalitemstructure_standingtorch_c" => "StandingTorch_C",
        _ => return Some(leaf[PREFIX.len()..].to_string()),
    };
    Some(mapped.to_string())
}

pub(super) fn snapshot_inventory_items(gameplay: &GameplayWorld, connection_id: u32) -> Vec<PrimalItem> {
    gameplay
        .players
        .get(&connection_id)
        .map(|p| p.inventory.items.clone())
        .unwrap_or_default()
}

/// Emits the exact `ClientUpdateItemQuantity` / `ClientRemoveActorItem` / `ClientAddActorItem`
/// wire deltas for an authoritative `GameplayWorld` inventory mutation.
pub(super) fn send_inventory_ui_delta(
    net: &mut NetworkRuntime,
    gameplay: &GameplayWorld,
    connection_id: u32,
    before: &[PrimalItem],
    world_time: f64,
) {
    let Some(g) = net.player_guids.get(&connection_id).copied() else {
        return;
    };
    let Some(p) = gameplay.players.get(&connection_id) else {
        return;
    };
    let before_ids: std::collections::HashSet<u64> = before.iter().map(|it| it.id).collect();
    for old in before {
        if let Some(new) = p.inventory.items.iter().find(|it| it.id == old.id) {
            if new.quantity != old.quantity {
                let (id1, id2) = split_item_id(old.id);
                let _ = net.udp.net.send_client_update_item_quantity(
                    connection_id,
                    g.player_controller,
                    g.inventory_component,
                    id1,
                    id2,
                    new.quantity as i32,
                );
            }
        } else {
            let (id1, id2) = split_item_id(old.id);
            let _ = net.udp.net.send_client_remove_actor_item(
                connection_id,
                g.player_controller,
                g.inventory_component,
                id1,
                id2,
                false,
            );
        }
    }
    for new in &p.inventory.items {
        if before_ids.contains(&new.id) {
            continue;
        }
        if let Some(info) =
            net.build_item_net_info(new, p.hotbar_slots.get(&new.id).copied(), world_time)
        {
            let _ = net.udp.net.send_client_add_actor_item(
                connection_id,
                g.player_controller,
                g.inventory_component,
                info,
                false,
                true,
            );
        } else {
            let (id1, id2) = split_item_id(new.id);
            let _ = net.udp.net.send_client_update_item_quantity(
                connection_id,
                g.player_controller,
                g.inventory_component,
                id1,
                id2,
                new.quantity as i32,
            );
        }
    }
}

pub(super) fn sync_player_inventory_hud(
    net: &mut NetworkRuntime,
    gameplay: &GameplayWorld,
    connection_id: u32,
) {
    mirror_player_inventory(&mut net.live, gameplay, connection_id);
    if let Some(p) = gameplay.players.get(&connection_id) {
        net.sync_player_status(connection_id, &p.status, p.inventory.total_weight());
    }
}

pub(super) fn mirror_player_inventory(live: &mut crate::net_bridge::LiveDispatchers, gameplay: &GameplayWorld, connection_id: u32) {
    // Keep the generic `LiveDispatchers` FullInventory mirror aligned with the
    // authoritative GameplayWorld inventory so tick spoilage/other stock RPCs
    // never emit deltas from a stale copy.
    if let Some(p) = gameplay.players.get(&connection_id)
        && let Some(full) = live.inventories.get_mut(&connection_id)
    {
        full.inv.items = p.inventory.items.clone();
        full.inv.equipped = p.inventory.equipped.clone();
        full.inv.max_slots = p.inventory.max_slots;
        full.inv.max_weight = p.inventory.max_weight;
        full.hotbar = [None; ark_gameplay::inventory_ops::HOTBAR_SLOTS];
        for (&id, &slot) in &p.hotbar_slots {
            if let Some(entry) = full.hotbar.get_mut(slot as usize) {
                *entry = Some(id);
            }
        }
    }
}

pub(super) fn prop_item_id(v: &PropValue) -> Option<u64> {
    match v {
        PropValue::Struct(fields) if fields.len() >= 2 => {
            let component = |v: &PropValue| match v {
                PropValue::UInt32(x) => Some(*x),
                PropValue::Int32(x) if *x >= 0 => Some(*x as u32),
                _ => None,
            };
            Some(combine_item_id(component(&fields[0])?, component(&fields[1])?))
        }
        PropValue::UInt32(x) => Some(u64::from(*x)),
        PropValue::Int32(x) if *x >= 0 => Some(u64::from(*x as u32)),
        _ => None,
    }
}

pub(super) fn rpc_item_id_arg(args: &[PropValue], idx: usize) -> Option<u64> {
    args.get(idx).and_then(prop_item_id)
}

pub(super) fn rpc_i32_arg(args: &[PropValue], idx: usize) -> Option<i32> {
    match args.get(idx)? {
        PropValue::Int32(v) => Some(*v),
        PropValue::Int16(v) => Some(i32::from(*v)),
        PropValue::Byte(v) => Some(i32::from(*v)),
        PropValue::UInt32(v) => i32::try_from(*v).ok(),
        _ => None,
    }
}

pub(super) fn rpc_str_arg(args: &[PropValue], idx: usize) -> Option<&str> {
    match args.get(idx)? {
        PropValue::Str(s) => Some(s.as_str()),
        _ => None,
    }
}

pub(super) fn rpc_vec3_arg(args: &[PropValue], idx: usize) -> Option<[f32; 3]> {
    match args.get(idx)? {
        PropValue::Vector(v) => Some([v.x, v.y, v.z]),
        _ => None,
    }
}

pub(super) fn rpc_rotator_arg(args: &[PropValue], idx: usize) -> Option<[f32; 3]> {
    match args.get(idx)? {
        PropValue::Rotator(r) => Some([r.pitch, r.yaw, r.roll]),
        _ => None,
    }
}

pub(super) fn split_amount_for_stack(quantity: u32, requested: i32) -> Option<u32> {
    if quantity <= 1 || requested < 0 {
        return None;
    }
    let amount = if requested == 0 {
        quantity / 2
    } else {
        requested as u32
    };
    (amount > 0 && amount < quantity).then_some(amount)
}

pub(super) fn remove_player_item(gameplay: &mut GameplayWorld, connection_id: u32, item_id: u64) -> bool {
    let Some(p) = gameplay.players.get_mut(&connection_id) else {
        return false;
    };
    let mut removed = false;
    if let Some(pos) = p.inventory.items.iter().position(|it| it.id == item_id) {
        p.inventory.items.remove(pos);
        removed = true;
    }
    if let Some(pos) = p.inventory.equipped.iter().position(|it| it.id == item_id) {
        p.inventory.equipped.remove(pos);
        removed = true;
    }
    if removed {
        p.hotbar_slots.remove(&item_id);
        if p.equipped_item_id == Some(item_id) {
            p.equipped_item_id = None;
        }
    }
    removed
}

pub(super) fn handle_player_inventory_stock_rpc(
    net: &mut NetworkRuntime,
    gameplay: &mut GameplayWorld,
    connection_id: u32,
    rpc_name: &str,
    args: &[PropValue],
    world_time: f64,
) -> bool {
    match rpc_name {
        "ServerSplitItemStack" => {
            let Some(item_id) = rpc_item_id_arg(args, 0) else {
                return true;
            };
            let requested = rpc_i32_arg(args, 1).unwrap_or(0);
            let before = snapshot_inventory_items(gameplay, connection_id);
            let mut changed = false;
            if let Some(p) = gameplay.players.get_mut(&connection_id)
                && let Some(quantity) = p
                    .inventory
                    .items
                    .iter()
                    .find(|it| it.id == item_id)
                    .map(|it| it.quantity)
                && let Some(amount) = split_amount_for_stack(quantity, requested)
                && p.inventory.items.len() < p.inventory.max_slots
                && p.inventory.split_stack(item_id, amount).is_some()
            {
                changed = true;
            }
            if changed {
                send_inventory_ui_delta(net, gameplay, connection_id, &before, world_time);
                sync_player_inventory_hud(net, gameplay, connection_id);
            }
            true
        }
        "ServerDropFromRemoteInventory" => {
            let Some(item_id) = rpc_item_id_arg(args, 1) else {
                return false;
            };
            let has_item = gameplay.players.get(&connection_id).is_some_and(|p| {
                p.inventory.items.iter().any(|it| it.id == item_id)
                    || p.inventory.equipped.iter().any(|it| it.id == item_id)
            });
            if !has_item {
                return false;
            }
            let before = snapshot_inventory_items(gameplay, connection_id);
            if remove_player_item(gameplay, connection_id, item_id) {
                send_inventory_ui_delta(net, gameplay, connection_id, &before, world_time);
                sync_player_inventory_hud(net, gameplay, connection_id);
            }
            true
        }
        "ServerRequestDropAllItems" => {
            let custom = rpc_str_arg(args, 0).unwrap_or("");
            let name = rpc_str_arg(args, 1).unwrap_or("");
            let filter = if !name.trim().is_empty() {
                Some(name.trim().to_ascii_lowercase())
            } else if !custom.trim().is_empty() {
                Some(custom.trim().to_ascii_lowercase())
            } else {
                None
            };
            let before = snapshot_inventory_items(gameplay, connection_id);
            let mut dropped = false;
            if let Some(p) = gameplay.players.get_mut(&connection_id) {
                let mut kept = Vec::with_capacity(p.inventory.items.len());
                let mut removed_ids = Vec::new();
                for item in p.inventory.items.drain(..) {
                    let matches = filter.as_ref().is_none_or(|needle| {
                        item.class_name.to_ascii_lowercase().contains(needle)
                    });
                    if matches {
                        removed_ids.push(item.id);
                        dropped = true;
                    } else {
                        kept.push(item);
                    }
                }
                p.inventory.items = kept;
                for id in removed_ids {
                    p.hotbar_slots.remove(&id);
                    if p.equipped_item_id == Some(id) {
                        p.equipped_item_id = None;
                    }
                }
            }
            if dropped {
                send_inventory_ui_delta(net, gameplay, connection_id, &before, world_time);
                sync_player_inventory_hud(net, gameplay, connection_id);
            }
            true
        }
        _ => false,
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn handle_place_structure_rpc(
    net: &mut NetworkRuntime,
    gameplay: &mut GameplayWorld,
    world: &mut World,
    physics: &PhysicsWorld,
    connection_id: u32,
    build_location: [f32; 3],
    build_rotation: [f32; 3],
    item_id: u64,
    snapped: bool,
) {
    if item_id == 0 {
        return;
    }
    let Some(item_class) = gameplay
        .players
        .get(&connection_id)
        .and_then(|p| p.inventory.items.iter().find(|it| it.id == item_id))
        .map(|it| it.class_name.clone())
    else {
        return;
    };
    let Some(structure_class) = structure_class_for_place_item(&item_class) else {
        return;
    };
    let before = snapshot_inventory_items(gameplay, connection_id);
    let Some(placed) = gameplay.place_structure(
        world,
        physics,
        connection_id,
        &structure_class,
        build_location,
        build_rotation,
        Some(item_id),
        snapped,
    ) else {
        return;
    };
    if placed.remaining_item_qty == 0
        && let Some(p) = gameplay.players.get_mut(&connection_id)
    {
        p.hotbar_slots.remove(&item_id);
        if p.equipped_item_id == Some(item_id) {
            p.equipped_item_id = None;
        }
    }
    if let Some(structure) = gameplay.structures.get(&placed.world_id).cloned() {
        net.live.structure_world.structures.insert(structure.id, structure.clone());
        net.live.structure_world_ids.insert(structure.id, placed.world_id);
    }
    let world_time = world.clock().world_time_seconds();
    send_inventory_ui_delta(net, gameplay, connection_id, &before, world_time);
    sync_player_inventory_hud(net, gameplay, connection_id);
    net.sync_nearby_world_actors(world, gameplay);
}

/// Resolves the bed/spawn point for `ServerRequestRespawn` (Stage 88.54): the
/// requested bed when eligible, else the player's own off-cooldown bed, else any
/// off-cooldown tribe bed (`Bed::can_spawn_for` = owner-or-tribe, not obstructed,
/// off the 300 s cooldown, sleeping bag unconsumed). Returns
/// `(structure_id, location, consumed_sleeping_bag)`; the caller marks the bed
/// used through `StructureRpcDispatcher::BedRespawn` (cooldown/consumption).
pub fn resolve_bed_respawn(
    beds: &[(ark_gameplay::structures::StructureId, ark_gameplay::structures_full::Bed, [f32; 3])],
    player_id: u64,
    player_team: i32,
    now: f64,
    requested: Option<ark_gameplay::structures::StructureId>,
) -> Option<(ark_gameplay::structures::StructureId, [f32; 3], bool)> {
    let eligible =
        |bed: &ark_gameplay::structures_full::Bed| bed.can_spawn_for(player_id, player_team, now);
    let pick = |id: &ark_gameplay::structures::StructureId,
                bed: &ark_gameplay::structures_full::Bed,
                loc: &[f32; 3]| {
        (
            *id,
            *loc,
            bed.kind == ark_gameplay::structures_full::BedKind::SleepingBag,
        )
    };
    if let Some(want) = requested
        && let Some((id, bed, loc)) = beds.iter().find(|(id, bed, _)| *id == want && eligible(bed))
    {
        return Some(pick(id, bed, loc));
    }
    // Own beds first (stable order), then tribe beds.
    for owner_first in [true, false] {
        for (id, bed, loc) in beds {
            if eligible(bed) && (bed.owner == player_id) == owner_first {
                return Some(pick(id, bed, loc));
            }
        }
    }
    None
}

/// Builds `ark_contracts::handover::PlayerSnap`s for every connected player.
pub(super) fn build_player_snaps(gameplay: &GameplayWorld, world: &World) -> Vec<ark_contracts::handover::PlayerSnap> {
    gameplay
        .players
        .values()
        .map(|p| {
            let (riding_class, ride_items) = match p.mounted_dino {
                Some(dino) => {
                    let class = world
                        .objects()
                        .class_of(dino)
                        .map(|c| world.names().resolve(c))
                        .unwrap_or_default();
                    let items = gameplay
                        .inventories
                        .get(&dino)
                        .map(|inv| inv.items.len() as u32)
                        .unwrap_or(0);
                    (class, items)
                }
                None => (String::new(), 0),
            };
            let items: Vec<(String, i32)> = p
                .inventory
                .items
                .iter()
                .map(|it| (it.class_name.clone(), it.quantity as i32))
                .collect();
            handover_hook::player_snap(
                p.steam_id,
                &p.player_name,
                [p.movement.location.x, p.movement.location.y, p.movement.location.z],
                p.status.character_level(),
                p.status.current_values[0] > 0.0,
                &riding_class,
                ride_items,
                &items,
            )
        })
        .collect()
}
