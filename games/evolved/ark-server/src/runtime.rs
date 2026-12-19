//! Real 30 Hz UE 4.5 / ARK dedicated server simulation loop, live network/RCON/RPC dispatch,
//! graceful `.ark` v9 save export, and structured `ark-server-diag/v1` summary finalization.

use ark_ai::dino_ai::{DinoAttackEvent, UnstasisCaster};
use ark_ai::perception::PerceivableActor;
use ark_gameplay::inventory::PrimalItem;
use ark_handover::now_unix_ms;
use ark_handover::parity_probe::{
    ProbeConfig, StandInRouteWalker, StartRow, end_row_json, player_row_json,
};
use ark_movement::server_move::{ClientAdjustment, ReconcileOutcome};
use ark_native_diag::boot_diag::{
    PhaseStatus, SaveDiffEvent, Severity, TickSummaryEvent, UnhandledKind, VerdictStatus,
};
use ark_server_net::bitstream::{NetName, Rotator as NetRotator, Vec3 as NetVec3};
use ark_server_net::netguid::NetworkGuid;
use ark_server_net::replayout::PropValue;
use ark_server_net::server::{PostJoinPlayerAppearance, PostJoinPlayerConfig, ServerEvent};
use ark_world::store::{ObjectId, ObjectKind};
use ark_world::{TickGroup, TickHandler, TickId, TimerHandle, World};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::boot::BootedServer;
use crate::cli::LaunchConfig;
use crate::diag::{sample_os_memory, summarize_ticks};
use crate::gameplay_world::{
    DrinkingWaterOutcome, GameplayWorld, MeleeHarvestOutcome, solo_targeting_team,
    tick_tags, timer_ids,
};
use crate::bp_rpc_bridge::BpNetExecParams;
use crate::net_bridge::{
    NetworkRuntime, PendingRpc, ServerRpcCategory, classify_server_rpc, combine_item_id,
    split_item_id,
};
use crate::physics_bridge::PhysicsWorld;
use crate::smoke_client::{SmokeReport, run_smoke_client};

#[path = "handover_hook.rs"]
pub mod handover_hook;

use handover_hook::{HandoverHook, ReconnectTarget};

/// True for an inbound `arkmods ...` command (OpenARK payload client traffic).
fn is_arkmods_command(text: &str) -> bool {
    let t = text.trim();
    t.len() >= 7
        && t[..7].eq_ignore_ascii_case("arkmods")
        && (t.len() == 7 || t.as_bytes()[7].is_ascii_whitespace())
}

/// Replicates one player's live `AShooterPlayerState` fields (engrams, engram-point
/// totals, dynamic `MyPlayerDataStruct`) from authoritative gameplay state (Stage 149-D).
fn sync_player_state_to_net(
    net: &mut crate::net_bridge::NetworkRuntime,
    gameplay: &mut GameplayWorld,
    connection_id: u32,
    spawn_world_time: Option<f64>,
) {
    let Some(p) = gameplay.players.get(&connection_id) else {
        return;
    };
    let steam_id = p.steam_id;
    let unlocked = p.unlocked_engrams.clone();
    let total_ep_saved = p.total_engram_points;
    let purchased_saved = p.purchased_engram_points;
    let ep_remaining = p.engram_points_remaining;
    let spawn_day_number = p.spawn_day_number;
    let spawn_day_time = p.spawn_day_time;
    let platform_name = p.platform_profile_name.clone();
    let extra_lvl = p.status.extra_character_level;
    let xp = p.status.experience_points;
    let targeting_team = p.targeting_team;
    let player_data_id = gameplay
        .profiles
        .get(&steam_id.to_string())
        .and_then(|pr| pr.player_data_id())
        .filter(|&id| id != 0)
        .unwrap_or(steam_id);
    let is_female = gameplay
        .profiles
        .get(&steam_id.to_string())
        .and_then(|pr| pr.is_female())
        .unwrap_or(false);
    let num_tribe_dinos = gameplay
        .dino_stubs
        .values()
        .filter(|s| s.is_tamed && crate::net_bridge::targeting_team_i32(s.team) == targeting_team)
        .count() as i32;
    let purchased_from_engrams = gameplay.unlocked_engrams_total_cost(&unlocked);
    let total_ep = total_ep_saved
        .max(ep_remaining.saturating_add(purchased_saved))
        .max(0);
    let effective_purchased = purchased_saved.max(purchased_from_engrams);
    // When AutoEngrams or profile unlocked more engram cost than TotalEngramPoints, stock
    // replicates negative `FreeEngramPoints` (which renders `0` EP on the HUD).
    let free = if total_ep_saved > 0 && effective_purchased > total_ep_saved {
        total_ep_saved - effective_purchased
    } else {
        ep_remaining
    };
    let spawn_day = if spawn_day_number > 0 {
        Some((spawn_day_number, spawn_day_time))
    } else {
        spawn_world_time.map(|_| (gameplay.day_number, gameplay.day_time_s as f32))
    };
    net.sync_player_state(
        connection_id,
        player_data_id,
        &platform_name,
        steam_id,
        extra_lvl,
        xp,
        total_ep,
        free,
        &unlocked,
        spawn_day,
        targeting_team,
        is_female,
    );
    if let Some(p) = gameplay.players.get(&connection_id) {
        net.sync_player_identity_and_insulation(
            connection_id,
            p,
            gameplay.tribe_files.get(&targeting_team),
            num_tribe_dinos,
        );
    }
}

/// Best-effort extraction of the chosen survivor name from a
/// `ServerRequestCreateNewPlayer` (`PrimalPlayerCharacterConfigStructReplicated`)
/// argument tree: the first plausible display-name string leaf.
fn find_character_config_name(v: &PropValue) -> Option<String> {
    match v {
        PropValue::Str(s) => {
            let t = s.trim();
            let plausible = (2..=32).contains(&t.len())
                && t.chars().any(|c| c.is_alphabetic())
                && !t.contains('/')
                && !t.contains('\\')
                && !t.to_ascii_lowercase().ends_with(".uasset");
            plausible.then(|| t.to_string())
        }
        PropValue::Struct(fields) | PropValue::Array(fields) => {
            fields.iter().find_map(find_character_config_name)
        }
        _ => None,
    }
}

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

fn prop_to_i32(v: &PropValue) -> i32 {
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

fn prop_to_f32(v: &PropValue) -> f32 {
    match v {
        PropValue::Float(f) => *f,
        PropValue::Double(f) => *f as f32,
        other => prop_to_i32(other) as f32,
    }
}

fn prop_to_name_string(v: &PropValue) -> Option<String> {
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

fn with_world_tools<R>(f: impl FnOnce(&mut crate::rpc_world_tools::WorldToolsDispatcher) -> R) -> R {
    WORLD_TOOLS_DISPATCHER.with(|d| f(&mut d.borrow_mut()))
}

/// Extracts typed wire args for one world-tools RPC, dispatches it through
/// [`crate::rpc_world_tools::WorldToolsDispatcher`], and pushes every typed
/// outbound event to the originating client as a real stock client RPC
/// (family-specific where a known client RPC exists, otherwise the stock
/// `PlayerController::ClientMessage` event line). Returns `false` when the
/// name is not a world-tools RPC so the caller falls through unchanged.
fn handle_world_tools_rpc(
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
        .unwrap_or_else(|| int_value as f32);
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

fn prop_value_to_bpvm(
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

fn try_dispatch_blueprint_server_rpc(
    net: &mut crate::net_bridge::NetworkRuntime,
    gameplay: &mut GameplayWorld,
    world: &World,
    connection_id: u32,
    rpc_name: &str,
    args: &[PropValue],
) -> bool {
    let Some(player_id) = gameplay.players.get(&connection_id).map(|p| p.world_pawn_id) else {
        return false;
    };
    let target_id = args
        .iter()
        .find_map(|a| match a {
            PropValue::Object(g) | PropValue::NetworkGuid(g) => net.net_guid_to_world.get(g).copied(),
            _ => None,
        })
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
}

/// Resolves the loaded ammo class: contract (ammo switched/dragged) wins while
/// that class is still loadable from the bag; otherwise the CDO default template
/// for the weapon (`GameplayWorld::loaded_ammo_class_for_weapon`).
fn resolve_loaded_ammo_class(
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
fn weapon_ammo_mode(gameplay: &GameplayWorld, weapon_class: &str) -> crate::combat_ammo::AmmoConsumeMode {
    match gameplay.weapon_ammo_facts_for(weapon_class) {
        Some(facts) => crate::combat_ammo::AmmoConsumeMode::from_cdo(Some(&facts)),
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
fn live_weapon_state(
    net: &NetworkRuntime,
    gameplay: &GameplayWorld,
    connection_id: u32,
) -> Option<LiveWeaponState> {
    let p = gameplay.players.get(&connection_id)?;
    let item_id = p.equipped_item_id?;
    let item = p.inventory.items.iter().find(|it| it.id == item_id)?;
    let mut def = weapon_def_for_class(&item.class_name)?;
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
    let clip = net
        .live
        .combat
        .players
        .get(&pid)
        .filter(|s| s.weapon.def.name == def.name)
        .map(|s| s.weapon.loaded_ammo as i32)
        .unwrap_or(0);
    Some(LiveWeaponState {
        weapon_class: item.class_name.clone(),
        weapon_item_id: item_id,
        def,
        loaded_class,
        reserve_qty,
        mode: weapon_ammo_mode(gameplay, &item.class_name),
        clip,
        magazine_size: def.magazine_size as i32,
    })
}

/// Registers/refreshes the firing combatant with the REAL equipped weapon,
/// loaded-template damage type, and reserve = inventory quantity of the loaded
/// class (`RefreshAmmoItemQuantity`). A weapon change resets the clip to 0;
/// the caller applies the equip-load take (stock equip nocks a round, consuming
/// from the stack on consume-on-reload weapons) via `apply_weapon_clip_change`.
fn prepare_live_weapon_combatant(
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
    let weapon_changed = match net.live.combat.players.get(&pid) {
        None => true,
        Some(s) => s.weapon.def.name != state.def.name,
    };
    if weapon_changed {
        let mut combatant = ark_gameplay::combat_full::Combatant::new(pid, player_name, "Player", status_clone);
        combatant.position = origin;
        net.live
            .combat
            .register_player(combatant, state.def, state.reserve_qty, 100.0);
        if let Some(s) = net.live.combat.players.get_mut(&pid) {
            s.weapon.loaded_ammo = 0;
            s.reserve_ammo = state.reserve_qty;
        }
    } else if let Some(s) = net.live.combat.players.get_mut(&pid) {
        s.combatant.position = origin;
        s.combatant.status = status_clone;
        s.weapon.def = state.def;
        s.reserve_ammo = state.reserve_qty;
    }
    let contract = net.live.combat.weapon_contracts.entry(pid).or_default();
    if contract.loaded_ammo_class != state.loaded_class {
        contract.loaded_ammo_class = state.loaded_class.clone();
    }
    live_weapon_state(net, gameplay, connection_id)
}

/// Writes stock `AShooterWeapon::{CurrentAmmo, CurrentAmmoInClip}` (reserve is
/// the loaded-template inventory quantity; clip is rounds in the weapon) to the
/// replicated weapon actor, plus the loop-simulating fire flag when given.
fn set_weapon_ammo_props(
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
fn consume_gameplay_ammo(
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
fn apply_equip_load(
    net: &mut NetworkRuntime,
    gameplay: &mut GameplayWorld,
    connection_id: u32,
    state: &LiveWeaponState,
    world_time: f64,
) -> i32 {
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
fn sync_contract_loaded_on_equip(
    net: &mut NetworkRuntime,
    gameplay: &GameplayWorld,
    connection_id: u32,
    weapon_class: &str,
) {
    if let Some(cls) = gameplay.loaded_ammo_class_for_weapon(connection_id, weapon_class) {
        let pid = u64::from(connection_id.max(1));
        net.live.combat.weapon_contracts.entry(pid).or_default().loaded_ammo_class = Some(cls);
    }
}

/// Stock `StartReload` entry: gates on `CanReload`, starts the dispatcher
/// reload from the LOADED class reserve, and records the take the finished
/// reload must consume from the real stack. Queues + emits the combat events.
/// Returns true when a reload actually started.
fn start_tracked_reload(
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
    let outcome = crate::combat_ammo::reload_weapon_port(
        state.clip,
        state.reserve_qty as i32,
        state.magazine_size,
        state.mode,
    );
    let pid = u64::from(connection_id.max(1));
    let events = net
        .live
        .combat
        .dispatch(CombatServerRpc::Reload { player: pid, reserve_ammo: state.reserve_qty }, sim_now);
    let started = events
        .iter()
        .any(|e| matches!(e, crate::rpc_combat::CombatClientEvent::ReloadStarted { .. }));
    let contract = net.live.combat.weapon_contracts.entry(pid).or_default();
    if started && state.mode.consume_item_on_reload() {
        contract.pending_reload_take = outcome.consume_n.max(0) as u32;
        contract.pending_reload_class = Some(loaded);
    } else {
        contract.pending_reload_take = 0;
        contract.pending_reload_class = None;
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

/// After the live tick: finished reloads consume their take from the real
/// inventory stack (`ConsumeAmmoItem` in `ReloadWeapon`), then clip/reserve
/// props replicate the post-reload numbers.
fn reconcile_finished_reloads(net: &mut NetworkRuntime, gameplay: &mut GameplayWorld, world_time: f64) {
    let mut finished: Vec<(u32, String, u32, i32)> = Vec::new();
    for (pid, contract) in net.live.combat.weapon_contracts.iter() {
        if contract.pending_reload_take == 0 {
            continue;
        }
        let Some(s) = net.live.combat.players.get(pid) else { continue };
        if s.weapon.reload_ready_at.is_some() {
            continue;
        }
        // Pending take is only set when a reload started, so a cleared timer
        // with rounds in the clip means `ReloadWeapon` just ran.
        if s.weapon.loaded_ammo == 0 {
            continue;
        }
        if let (Some(cid), Some(class)) = (
            u32::try_from(*pid).ok().filter(|v| *v > 0),
            contract.pending_reload_class.clone(),
        ) {
            finished.push((cid, class, contract.pending_reload_take, s.weapon.loaded_ammo as i32));
        }
    }
    for (cid, class, take, clip) in finished {
        let removed = consume_gameplay_ammo(net, gameplay, cid, &class, take, world_time);
        let pid = u64::from(cid.max(1));
        if let Some(contract) = net.live.combat.weapon_contracts.get_mut(&pid) {
            contract.pending_reload_take = 0;
            contract.pending_reload_class = None;
        }
        let reserve = gameplay
            .players
            .get(&cid)
            .map(|p| crate::combat_ammo::quantity_of_ammo_class(&p.inventory.items, &class) as i32)
            .unwrap_or(0);
        if let Some(s) = net.live.combat.players.get_mut(&pid) {
            s.reserve_ammo = reserve.max(0) as u32;
        }
        set_weapon_ammo_props(net, cid, None, clip, reserve, Some(false));
        eprintln!(
            "combat: reload finished cid={cid} class={class} consumed={removed} clip={clip} reserve={reserve}"
        );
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
fn resolve_craft_target_class(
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
    if let Some((ecls, _, _)) = p.saved_engram_items.iter().find(|(_, eid, _)| *eid == item_id) {
        return Some(ecls.clone());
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
fn resolve_live_container_oid(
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

/// Transfers `requested_qty` (or full stack when `<= 0`) from a player's authoritative
/// inventory into a hydrated `net.live.container_inventories` entry.
fn transfer_player_to_live_container(
    gameplay: &mut GameplayWorld,
    live: &mut crate::net_bridge::LiveDispatchers,
    connection_id: u32,
    container_oid: ObjectId,
    item_id: u64,
    requested_qty: i32,
) -> Option<crate::gameplay_world::InventoryTransferOutcome> {
    if !live.container_inventories.contains_key(&container_oid) {
        return None;
    }
    let global_spoil = gameplay.rules.global_spoiling_time_multiplier;
    let (moved_cls, move_qty, source_remaining_qty, base_item) = {
        let p = gameplay.players.get_mut(&connection_id)?;
        let pos = p.inventory.items.iter().position(|it| it.id == item_id)?;
        let cur_qty = p.inventory.items[pos].quantity;
        let qty = if requested_qty <= 0 || requested_qty as u32 >= cur_qty {
            cur_qty
        } else {
            requested_qty as u32
        };
        let base = p.inventory.items[pos].clone();
        let rem = cur_qty.saturating_sub(qty);
        if rem == 0 {
            p.inventory.items.remove(pos);
            p.hotbar_slots.remove(&item_id);
            if p.equipped_item_id == Some(item_id) {
                p.equipped_item_id = None;
            }
        } else {
            p.inventory.items[pos].quantity = rem;
        }
        (base.class_name.clone(), qty, rem, base)
    };

    let new_id = if source_remaining_qty == 0 {
        item_id
    } else {
        gameplay.alloc_item_id()
    };
    let mut moved = base_item;
    moved.id = new_id;
    moved.quantity = move_qty;

    let remote_inv = &mut live.container_inventories.get_mut(&container_oid)?.inv;
    if let Some(existing) = remote_inv
        .items
        .iter_mut()
        .find(|it| it.class_name == moved_cls && !it.uses_durability)
    {
        existing.quantity = existing.quantity.saturating_add(move_qty);
        let merged_id = existing.id;
        let new_qty = existing.quantity;
        return Some(crate::gameplay_world::InventoryTransferOutcome {
            moved_item: moved,
            source_item_id: item_id,
            source_remaining_qty,
            dest_merged_item_id: Some(merged_id),
            dest_new_qty: new_qty,
        });
    }
    let _ = remote_inv.add_item(moved.clone(), global_spoil);
    if let Some(stored) = remote_inv.items.last() {
        moved.id = stored.id;
    }
    Some(crate::gameplay_world::InventoryTransferOutcome {
        moved_item: moved,
        source_item_id: item_id,
        source_remaining_qty,
        dest_merged_item_id: None,
        dest_new_qty: move_qty,
    })
}

/// Transfers `requested_qty` (or full stack when `<= 0`) from a hydrated
/// `net.live.container_inventories` entry into a player's authoritative inventory.
fn transfer_live_container_to_player(
    gameplay: &mut GameplayWorld,
    live: &mut crate::net_bridge::LiveDispatchers,
    connection_id: u32,
    container_oid: ObjectId,
    item_id: u64,
    requested_qty: i32,
) -> Option<crate::gameplay_world::InventoryTransferOutcome> {
    if !gameplay.players.contains_key(&connection_id) {
        return None;
    }
    let global_spoil = gameplay.rules.global_spoiling_time_multiplier;
    let (moved_cls, move_qty, source_remaining_qty, base_item) = {
        let remote_inv = &mut live.container_inventories.get_mut(&container_oid)?.inv;
        let pos = remote_inv.items.iter().position(|it| it.id == item_id)?;
        let cur_qty = remote_inv.items[pos].quantity;
        let qty = if requested_qty <= 0 || requested_qty as u32 >= cur_qty {
            cur_qty
        } else {
            requested_qty as u32
        };
        let base = remote_inv.items[pos].clone();
        let rem = cur_qty.saturating_sub(qty);
        if rem == 0 {
            remote_inv.items.remove(pos);
        } else {
            remote_inv.items[pos].quantity = rem;
        }
        (base.class_name.clone(), qty, rem, base)
    };

    let new_id = if source_remaining_qty == 0 {
        item_id
    } else {
        gameplay.alloc_item_id()
    };
    let mut moved = base_item;
    moved.id = new_id;
    moved.quantity = move_qty;

    let p = gameplay.players.get_mut(&connection_id)?;
    if let Some(existing) = p
        .inventory
        .items
        .iter_mut()
        .find(|it| it.class_name == moved_cls && !it.uses_durability)
    {
        existing.quantity = existing.quantity.saturating_add(move_qty);
        let merged_id = existing.id;
        let new_qty = existing.quantity;
        return Some(crate::gameplay_world::InventoryTransferOutcome {
            moved_item: moved,
            source_item_id: item_id,
            source_remaining_qty,
            dest_merged_item_id: Some(merged_id),
            dest_new_qty: new_qty,
        });
    }
    let _ = p.inventory.add_item(moved.clone(), global_spoil);
    if let Some(stored) = p.inventory.items.last() {
        moved.id = stored.id;
    }
    Some(crate::gameplay_world::InventoryTransferOutcome {
        moved_item: moved,
        source_item_id: item_id,
        source_remaining_qty,
        dest_merged_item_id: None,
        dest_new_qty: move_qty,
    })
}

/// Pushes the updated `CurrentItemCount` onto the owning container structure actor's
/// replicated state so the client HUD ("Inventory (N/M)") reflects transfers/crafting
/// immediately.
fn sync_container_item_count_on_wire(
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

fn send_remote_inventory_ui_delta(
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

fn item_class_leaf(class_name: &str) -> &str {
    class_name.rsplit(['.', '/']).next().unwrap_or(class_name).trim()
}

fn item_class_is_structure(class_name: &str) -> bool {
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

fn snapshot_inventory_items(gameplay: &GameplayWorld, connection_id: u32) -> Vec<PrimalItem> {
    gameplay
        .players
        .get(&connection_id)
        .map(|p| p.inventory.items.clone())
        .unwrap_or_default()
}

/// Emits the exact `ClientUpdateItemQuantity` / `ClientRemoveActorItem` / `ClientAddActorItem`
/// wire deltas for an authoritative `GameplayWorld` inventory mutation.
fn send_inventory_ui_delta(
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

fn sync_player_inventory_hud(
    net: &mut NetworkRuntime,
    gameplay: &GameplayWorld,
    connection_id: u32,
) {
    // Keep the generic `LiveDispatchers` FullInventory mirror aligned with the
    // authoritative GameplayWorld inventory so tick spoilage/other stock RPCs
    // never emit deltas from a stale copy.
    if let Some(p) = gameplay.players.get(&connection_id)
        && let Some(full) = net.live.inventories.get_mut(&connection_id)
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
    if let Some(p) = gameplay.players.get(&connection_id) {
        net.sync_player_status(connection_id, &p.status, p.inventory.total_weight());
    }
}

fn prop_item_id(v: &PropValue) -> Option<u64> {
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

fn rpc_item_id_arg(args: &[PropValue], idx: usize) -> Option<u64> {
    args.get(idx).and_then(prop_item_id)
}

fn rpc_i32_arg(args: &[PropValue], idx: usize) -> Option<i32> {
    match args.get(idx)? {
        PropValue::Int32(v) => Some(*v),
        PropValue::Int16(v) => Some(i32::from(*v)),
        PropValue::Byte(v) => Some(i32::from(*v)),
        PropValue::UInt32(v) => i32::try_from(*v).ok(),
        _ => None,
    }
}

fn rpc_str_arg(args: &[PropValue], idx: usize) -> Option<&str> {
    match args.get(idx)? {
        PropValue::Str(s) => Some(s.as_str()),
        _ => None,
    }
}

fn rpc_vec3_arg(args: &[PropValue], idx: usize) -> Option<[f32; 3]> {
    match args.get(idx)? {
        PropValue::Vector(v) => Some([v.x, v.y, v.z]),
        _ => None,
    }
}

fn rpc_rotator_arg(args: &[PropValue], idx: usize) -> Option<[f32; 3]> {
    match args.get(idx)? {
        PropValue::Rotator(r) => Some([r.pitch, r.yaw, r.roll]),
        _ => None,
    }
}

fn split_amount_for_stack(quantity: u32, requested: i32) -> Option<u32> {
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

fn remove_player_item(gameplay: &mut GameplayWorld, connection_id: u32, item_id: u64) -> bool {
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

fn handle_player_inventory_stock_rpc(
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

fn handle_place_structure_rpc(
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
fn build_player_snaps(gameplay: &GameplayWorld, world: &World) -> Vec<ark_contracts::handover::PlayerSnap> {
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

/// Final runtime summary returned when the server shuts down cleanly.
#[derive(Clone, Debug)]
pub struct RunSummary {
    pub map_name: String,
    pub cold_boot_ms: f64,
    pub steady_rss_mib: f64,
    pub tick_summary: TickSummaryEvent,
    pub players_joined_total: u64,
    pub rpcs_processed_total: u64,
    pub rcon_commands_total: u64,
    pub save_exported_bytes: Option<usize>,
    pub save_export_byte_identical: Option<bool>,
    pub smoke_report: Option<SmokeReport>,
    pub standby_aborted: bool,
    pub standby_swap_ms: Option<f64>,
    pub parity_samples: usize,
    pub parity_near_moving_dino_s: u64,
    pub bp_boot_calls_ok: u64,
    pub bp_tick_calls_ok: u64,
    pub bp_static_missing_thunks: usize,
    pub bp_runtime_missing_thunks: usize,
    pub navmesh_tiles_loaded: usize,
    pub navmesh_tiles_indexed: usize,
    pub verdict: VerdictStatus,
}

struct ServerTickHandler<'a> {
    gameplay: &'a mut GameplayWorld,
    physics: &'a PhysicsWorld,
    casters: Vec<UnstasisCaster>,
    perceivable: Vec<PerceivableActor>,
    attacks_out: Vec<DinoAttackEvent>,
    fired_bp_timers: Vec<u64>,
}

impl TickHandler for ServerTickHandler<'_> {
    fn on_tick(
        &mut self,
        world: &mut World,
        group: TickGroup,
        _tick_id: TickId,
        target: ObjectId,
        tag: u32,
        delta_seconds: f32,
    ) {
        match (group, tag) {
            (TickGroup::PrePhysics, tick_tags::DINO_AI) => {
                self.gameplay.tick_dino(
                    world,
                    self.physics,
                    target,
                    delta_seconds,
                    &self.casters,
                    &self.perceivable,
                    &mut self.attacks_out,
                );
            }
            (TickGroup::PostPhysics, tick_tags::CHARACTER_STATUS) => {
                self.gameplay.tick_player_status(world, target, delta_seconds);
            }
            _ => {}
        }
    }

    fn on_timer(
        &mut self,
        world: &mut World,
        _handle: TimerHandle,
        _owner: Option<ObjectId>,
        callback_id: u64,
    ) {
        match callback_id {
            timer_ids::SPOILAGE_PASS
            | timer_ids::STRUCTURE_DECAY_PASS
            | timer_ids::SPAWNER_REPLENISH
            | timer_ids::AUTO_SAVE => {
                self.gameplay.handle_timer(world, callback_id);
            }
            other => {
                self.fired_bp_timers.push(other);
            }
        }
    }
}

/// Live Stage-105 World-Parity Probe state driven directly inside `ark-server`'s 30 Hz loop.
struct LiveParityDriver {
    walker_ms: f64,
    spawners_ms: f64,
    blueprint_ms: f64,
    full_ms: f64,
    out_path: PathBuf,
    run_id: String,
    walker: StandInRouteWalker,
    tick_hz: u32,
    empty_ticks: u64,
    total_ticks: u64,
    route_secs: u32,
    freeze_wild: bool,
    player_spawned: bool,
    lines: Vec<String>,
    sample_t: u32,
    sec_tick_ms: f64,
    sec_frames: u32,
    samples_emitted: usize,
    near_moving_dino_s: u64,
    route_near_awake_sum: u64,
    route_near_speed_sum: f64,
    route_sample_count: u64,
    started_at: Instant,
}

impl LiveParityDriver {
    fn new(
        world: &World,
        gameplay: &GameplayWorld,
        launch: &LaunchConfig,
        out_path: PathBuf,
        tick_hz: u32,
        save_bytes_hint: usize,
    ) -> Self {
        let run_id = format!("ark-server-{}", launch.map_name);
        let tick_hz = tick_hz.max(1);
        let empty_secs = launch.parity_empty_secs;
        let route_secs = launch.parity_route_secs;
        let seed = launch.parity_seed;
        let freeze_wild = launch.freeze_wild;
        let wild_spots = count_wild_dino_spots(world);
        let probe_cfg = ProbeConfig {
            run_id: run_id.clone(),
            empty_secs,
            route_secs,
            seed,
            waypoints: 8,
            tick_hz,
            start_world: launch.parity_start_world,
            explicit_route: launch.parity_waypoints.clone(),
            stasis_range_multipliers: gameplay.stasis_range_multipliers.clone(),
            freeze_wild,
            include_extended_metrics: true,
            save_bytes_hint,
        };
        let walker = StandInRouteWalker::new(world, probe_cfg);
        let start = StartRow {
            run: run_id.clone(),
            unix_ms: now_unix_ms(),
            mask_before: Some("0".into()),
            mask: Some("0".into()),
            idle_before: 0,
            idle_ok: true,
            idle: Some(0),
            empty_secs,
            route_secs,
            seed,
            tick_stasis_ok: true,
            wild_spots,
            waypoints: walker.waypoints().to_vec(),
            world_time: Some(world.clock().world_time_seconds()),
            start_world: launch.parity_start_world,
            tick_before: Some(tick_hz),
            tick: Some(tick_hz),
        };
        let empty_ticks = u64::from(empty_secs) * u64::from(tick_hz);
        let total_ticks = u64::from(empty_secs + route_secs) * u64::from(tick_hz);
        Self {
            out_path,
            run_id,
            walker,
            tick_hz,
            empty_ticks,
            total_ticks,
            walker_ms: 0.0,
            spawners_ms: 0.0,
            blueprint_ms: 0.0,
            full_ms: 0.0,
            route_secs,
            freeze_wild,
            player_spawned: false,
            lines: vec![start.to_json()],
            sample_t: 0,
            sec_tick_ms: 0.0,
            sec_frames: 0,
            samples_emitted: 0,
            near_moving_dino_s: 0,
            route_near_awake_sum: 0,
            route_near_speed_sum: 0.0,
            route_sample_count: 0,
            started_at: Instant::now(),
        }
    }
}

fn count_wild_dino_spots(world: &World) -> u32 {
    let mut n = 0u32;
    for id in world.objects().iter_ids() {
        if !world.objects().is_active(id)
            || world.objects().kind_of(id) != Some(ObjectKind::Dino)
            || world.objects().location_of(id).is_none()
        {
            continue;
        }
        let team = world
            .objects()
            .get_i32(id, world.names(), "TargetingTeam")
            .unwrap_or(0);
        // Match stock `livemods/src/parity_probe/runtime.rs::tamed`: strictly `TargetingTeam >= 50_000`.
        if team < 50_000 {
            n += 1;
        }
    }
    n
}

impl BootedServer {
    /// Runs the real UE 4.5 server tick loop until `--max-ticks` is reached, `stop_flag` is set,
    /// `--parity-out` finishes, or RCON `DoExit` is received. Performs graceful `.ark` v9 save
    /// export and writes structured `ark-server-diag/v1` telemetry.
    pub fn run(mut self, external_stop: Option<Arc<AtomicBool>>) -> Result<RunSummary, String> {
        let target_hz = self.launch.tick_hz.max(1.0);
        let dt_secs = 1.0 / target_hz;
        let dt_f32 = dt_secs as f32;
        let frame_budget = Duration::from_secs_f64(dt_secs);

        // If parked in `--standby-dir` and aborted by the coordinator, exit cleanly without
        // ever touching live sockets.
        if self.standby_aborted || self.network.is_none() {
            let mem = self.diag.record_rss(
                "standby_abort",
                Some(self.world.memory_breakdown().total_mib()),
                Some(self.world.objects().len() as u64),
            );
            let tick_summary = summarize_ticks(
                &[],
                target_hz,
                self.world.objects().len() as u64,
                self.world.timers().len() as u64,
            );
            self.diag.record_tick_summary(tick_summary.clone());
            self.diag.flush_unhandled(32);
            self.diag.record_verdict(
                VerdictStatus::Pass,
                0,
                Some("standby aborted cleanly before binding live ports".into()),
            );
            if let Some(ref diag_path) = self.launch.diag_out {
                self.diag.write_to_file(diag_path)?;
            }
            return Ok(RunSummary {
                map_name: self.launch.map_name.clone(),
                cold_boot_ms: self.cold_boot_ms,
                steady_rss_mib: mem.rss_mib,
                tick_summary,
                players_joined_total: 0,
                rpcs_processed_total: 0,
                rcon_commands_total: 0,
                save_exported_bytes: None,
                save_export_byte_identical: None,
                smoke_report: None,
                standby_aborted: true,
                standby_swap_ms: None,
                parity_samples: 0,
                parity_near_moving_dino_s: 0,
                bp_boot_calls_ok: self.gameplay.bp_boot_calls_ok,
                bp_tick_calls_ok: self.gameplay.bp_tick_calls_ok,
                bp_static_missing_thunks: self.bp_static_missing_thunks,
                bp_runtime_missing_thunks: self.gameplay.bp_host.missing_thunks().unique_count(),
                navmesh_tiles_loaded: self.physics.navmesh_tiles_loaded,
                navmesh_tiles_indexed: self.physics.navmesh_tiles_indexed,
                verdict: VerdictStatus::Pass,
            });
        }

        // Attach `--net-trace` and Steam-auth mode before the first UDP poll.
        // Steam auth is independent of BattlEye (`-NoBattlEye` must not
        // silently disable ticket admission): only the explicit launch flag
        // decides. `--smoke-client` is its own explicit loopback opt-in —
        // its in-process smoke client presents no Steam ticket.
        if let Some(ref mut net) = self.network {
            net.set_no_steam_auth(self.launch.no_steam_auth || self.launch.smoke_client);
            if let Some(ref trace_path) = self.launch.net_trace {
                net.attach_net_trace(trace_path)?;
            }
        }

        // Stage 88.47: hydrate the live gameplay dispatchers directly from the booted
        // `.ark` world (+ `.arktribe`/`.arkprofile`) instead of starting them empty.
        // Runs here (after boot) so standby `go` delta reloads are covered too.
        if let Some(ref mut net) = self.network {
            net.live.tribe_save_dir = self
                .launch
                .save_out
                .as_deref()
                .and_then(|p| p.parent())
                .filter(|p| !p.as_os_str().is_empty())
                .map(PathBuf::from)
                .or_else(|| self.launch.resolved_save_dir());
            let report = crate::live_world_sync::hydrate_live_dispatchers_from_world_with_rules(
                &self.world,
                &self.gameplay.profiles,
                &self.gameplay.tribe_files,
                &self.gameplay.tribes,
                &mut net.live,
                &self.gameplay.rules,
            );
            eprintln!(
                "live_world_sync hydrate: structures={} turrets={} beds={} dinos={} tamed={} tribes={} container_items={}",
                report.structures, report.turrets, report.beds, report.dinos, report.tamed_dinos, report.tribes, report.container_items
            );
        }

        // Synchronize world clock & cooked spawners up to `--parity-start-world` before emitting
        // the parity `StartRow` so both engines start at the exact same simulated world time.
        if self.launch.parity_out.is_some()
            && let Some(target_wt) = self.launch.parity_start_world
            && target_wt > self.world.clock().world_time_seconds()
        {
            let max_warmup_ticks = (target_hz.round().max(1.0) as u64).saturating_mul(600);
            for _ in 0..max_warmup_ticks {
                if self.world.clock().world_time_seconds() >= target_wt {
                    break;
                }
                let _ = self.world.tick(dt_f32);
                let _ = self.gameplay.tick_world_spawners_and_crates(
                    &mut self.world,
                    &self.physics,
                    dt_f32,
                );
            }
        }

        // Initialize Stage-105 World-Parity Probe driver when `--parity-out` is configured.
        let mut parity_driver = self.launch.parity_out.clone().map(|out_path| {
            LiveParityDriver::new(
                &self.world,
                &self.gameplay,
                &self.launch,
                out_path,
                target_hz.round().max(1.0) as u32,
                self.source_save_bytes_len,
            )
        });
        self.gameplay.bp_tick_costs = parity_driver.as_ref().map(|_| Default::default());
        let effective_max_ticks = match (self.launch.max_ticks, &parity_driver) {
            (Some(m), _) => Some(m),
            (None, Some(p)) => Some(p.total_ticks),
            (None, None) => None,
        };

        // If `--smoke-client` is enabled, spawn the real loopback UDP + A2S + RCON client now
        // while the server tick loop is about to drive the bound sockets!
        let smoke_handle = if self.launch.smoke_client {
            let net = self.network.as_ref().expect("live network bound");
            let game_addr = net.bound.game_udp;
            let query_addr = net.bound.query_udp;
            let rcon_addr = net.bound.rcon_tcp;
            let rcon_pw = self.effective_rcon_password.clone();
            let server_pw = self.effective_server_password.clone();
            let expected_map = self.launch.map_name.clone();
            let active_mods: Vec<u64> = self
                .mod_runtime
                .vfs
                .mounted_mods()
                .iter()
                .map(|m| m.mod_id)
                .collect();
            Some(std::thread::spawn(move || {
                run_smoke_client(
                    game_addr,
                    query_addr,
                    rcon_addr,
                    &rcon_pw,
                    server_pw.as_deref(),
                    &expected_map,
                    &active_mods,
                )
            }))
        } else {
            None
        };

        const MAX_LATENCY_WINDOW: usize = 10_000;
        let loop_started = Instant::now();
        let mut tick_latencies_ms: Vec<f64> =
            Vec::with_capacity(effective_max_ticks.unwrap_or(300).min(MAX_LATENCY_WINDOW as u64) as usize);
        let mut players_joined_total = 0u64;
        let mut rpcs_processed_total = 0u64;
        let mut rcon_commands_total = 0u64;
        let mut stop_requested = false;
        let mut tick_num = 0u64;

        // Seamless-handover hook (`ark_contracts::handover`): polled every ~100 ms when a
        // `--state-dir` (or `--standby-dir` parent) is configured.
        let handover_state_dir = self.launch.resolved_state_dir();
        let mut handover_hook = HandoverHook::new();
        let mut handover_game_paused = false;
        let mut handover_query_hidden = false;

        while !stop_requested {
            if let Some(max) = effective_max_ticks
                && tick_num >= max
            {
                break;
            }
            if crate::shutdown_requested() {
                break;
            }
            if let Some(ref flag) = external_stop
                && flag.load(Ordering::Relaxed)
            {
                break;
            }

            let tick_start = Instant::now();
            let sim_now = loop_started.elapsed().as_secs_f64();

            // 1. Poll live UDP game socket, process control handshakes/RPCs, run replication.
            let net_events = self
                .network
                .as_mut()
                .expect("live network bound")
                .poll_and_tick(dt_secs, sim_now)?;
            // While a seamless handover is paused, packets still flush outbound (the
            // reconnect RPCs) but nothing inbound reaches the world.
            let mut net_events = if handover_game_paused { Vec::new() } else { net_events };
            // Prune UDP peers that went silent (killed client, vanished connection)
            // even when zero packets arrived this tick, so ghosts never linger.
            if let Some(ref mut net) = self.network {
                net_events.extend(net.udp.net.prune_timed_out_clients(sim_now));
            }
            for ev in net_events {
                match ev {
                    ServerEvent::PlayerJoined {
                        connection_id,
                        steam_id,
                        player_name,
                        ..
                    } => {
                        players_joined_total += 1;
                        self.on_player_joined(connection_id, steam_id, player_name)?;
                    }
                    ServerEvent::PlayerDisconnected { connection_id, reason } => {
                        self.on_player_disconnected(connection_id, &reason);
                    }
                    ServerEvent::RpcReceived { .. } => {
                        rpcs_processed_total += 1;
                    }
                }
            }

            // 2. Process decoded gameplay RPCs (`ServerMove`, `ServerChatMessage`, `ServerRequestRespawn`).
            let pending_rpcs = self
                .network
                .as_ref()
                .expect("live network bound")
                .drain_rpcs();
            let pending_rpcs = if handover_game_paused { Vec::new() } else { pending_rpcs };
            for rpc in pending_rpcs {
                self.dispatch_pending_rpc(rpc, sim_now)?;
            }

            // 2b. Keep raft/platform-saddle structures glued to their moving bases.
            let moved_basing = self.gameplay.sync_platform_basing(&mut self.world);
            if !moved_basing.is_empty()
                && let Some(ref mut net) = self.network
            {
                net.sync_nearby_world_actors(&self.world, &self.gameplay);
            }

            // 3. Process queued RCON commands against live authoritative state.
            let mut rcon_batch = Vec::new();
            if let Some(ref net) = self.network {
                while let Ok(req) = net.rcon_rx.try_recv() {
                    rcon_batch.push(req);
                }
            }
            for req in rcon_batch {
                rcon_commands_total += 1;
                let (reply, should_exit) = self.execute_rcon_command(&req.command);
                let _ = req.reply_tx.send(reply);
                if should_exit {
                    stop_requested = true;
                }
            }

            // 3b. Seamless-handover hook (every ~100 ms at 30 Hz): answer panel player-snapshot
            // requests, tell clients to reconnect on `live-reconnect.txt`, pause inbound game
            // input one pass later, and resume on `handover-thaw.req`/timeout.
            if tick_num.is_multiple_of(3)
                && let Some(ref state_dir) = handover_state_dir
            {
                // `ServerProcessNetExecCommand` arkmods traffic is recorded per-connection
                // by net_bridge, not queued as RPCs: harvest it into `arkmods_capable`.
                let exec_capable: Vec<u32> = self
                    .gameplay
                    .players
                    .keys()
                    .copied()
                    .filter(|&cid| {
                        self.network
                            .as_ref()
                            .and_then(|net| net.connection_rpc_state(cid))
                            .is_some_and(|st| st.exec_commands.iter().any(|c| is_arkmods_command(c)))
                    })
                    .collect();
                for cid in exec_capable {
                    if let Some(p) = self.gameplay.players.get_mut(&cid) {
                        p.arkmods_capable = true;
                    }
                }

                let snaps = build_player_snaps(&self.gameplay, &self.world);
                let capable: HashSet<u64> = self
                    .gameplay
                    .players
                    .values()
                    .filter(|p| p.arkmods_capable)
                    .map(|p| p.steam_id)
                    .collect();
                let outcome = handover_hook.poll(state_dir, &snaps, &capable, |snap, target| {
                    let Some(cid) = self
                        .gameplay
                        .players
                        .values()
                        .find(|p| p.steam_id == snap.id)
                        .map(|p| p.connection_id)
                    else {
                        return false;
                    };
                    let Some(ref mut net) = self.network else {
                        return false;
                    };
                    let Some(guids) = net.player_guids.get(&cid).copied() else {
                        return false;
                    };
                    match target {
                        ReconnectTarget::Console { line } => net.udp.net.send_client_run_local_console_command(
                            cid,
                            guids.player_controller,
                            &format!("arkmods reconnect {line}"),
                            false,
                        ),
                        ReconnectTarget::Travel { url } => {
                            net.udp.net.send_client_travel(cid, guids.player_controller, url, 0, false, [0; 4])
                        }
                    }
                    .is_ok()
                });
                handover_game_paused = outcome.game_paused;
                handover_query_hidden = outcome.query_hidden;
                if let Some(ref net) = self.network
                    && let Ok(mut guard) = net.a2s.state().write()
                {
                    guard.paused = handover_query_hidden;
                }
            }

            // 4. Step simulation: either Stage-105 live WorldParityProbe or standard UE 4.5 tick groups.
            let mut pending_sample = None;
            let mut fired_bp_timers: Vec<u64> = Vec::new();
            if let Some(ref mut parity) = parity_driver {
                if tick_num == parity.empty_ticks && parity.route_secs > 0 && !parity.player_spawned {
                    let caster = parity.walker.spawn_stand_in(&mut self.world);
                    parity.lines.push(player_row_json(
                        &parity.run_id,
                        caster.is_some_and(|c| c.is_valid()),
                        caster.map(|c| c.controller_id),
                        caster.map(|c| c.pawn_id),
                    ));
                    parity.player_spawned = true;
                }
                let route_elapsed = (tick_num >= parity.empty_ticks && parity.route_secs > 0)
                    .then(|| (tick_num - parity.empty_ticks) as f32 * dt_f32);
                let step_ms = parity
                    .walker
                    .step_frame(&mut self.world, dt_f32, route_elapsed);
                parity.walker_ms += step_ms;
                let spawn_start = Instant::now();
                let spawn_ev = self.gameplay.tick_world_spawners_and_crates(
                    &mut self.world,
                    &self.physics,
                    dt_f32,
                );
                for (did, prevent_stasis, stationary) in spawn_ev.spawned_dinos {
                    parity
                        .walker
                        .register_dino(&self.world, did, prevent_stasis, stationary);
                }
                for cid in spawn_ev.spawned_crates {
                    parity.walker.register_crate(cid);
                }
                if spawn_ev.spawned_structures > 0 {
                    parity
                        .walker
                        .adjust_structures(spawn_ev.spawned_structures as i32);
                }
                parity.spawners_ms += spawn_start.elapsed().as_secs_f64() * 1000.0;
                parity.sec_frames += 1;

                let blueprint_start = Instant::now();
                // Tick Blueprint singletons + flush deferred pending-kill at end of tick.
                self.gameplay.tick_bp_singletons_live(
                    &mut self.world,
                    &mut self.physics,
                    &mut self.mod_runtime,
                    dt_f32,
                    &[],
                );

                parity.blueprint_ms += blueprint_start.elapsed().as_secs_f64() * 1000.0;
                // Capture the world at the original sampling point. Serialize the row
                // after all gameplay and replication for this tick have been timed.
                if parity.sec_frames >= parity.tick_hz {
                    let phase = if tick_num < parity.empty_ticks {
                        "empty"
                    } else {
                        "route"
                    };
                    let row = parity.walker.sample(
                        &self.world,
                        parity.sample_t,
                        phase,
                        u64::from(parity.sec_frames),
                        1.0,
                        0.0,
                    );
                    if phase == "route" {
                        parity.near_moving_dino_s += u64::from(row.near.moving);
                        parity.route_near_awake_sum += u64::from(row.near.awake);
                        parity.route_near_speed_sum += row.near.speed_sum;
                        parity.route_sample_count += 1;
                    }
                    pending_sample = Some(row);
                    parity.samples_emitted += 1;
                    parity.sample_t += 1;
                }
            } else {
                // Reconcile spatial dino stasis/unstasis bubble (`WILD_AI_WAKE`), then advance
                // UE 4.5 World tick groups + FTimerManager (`WorldClock` -> PrePhysics -> Timers -> PostPhysics).
                let casters = self.gameplay.build_unstasis_casters();
                if tick_num == 0 || tick_num.is_multiple_of(15) || !casters.is_empty() {
                    self.gameplay.update_stasis_bubble(&mut self.world, &casters);
                }
                let perceivable = self.gameplay.build_perceivable_actors();
                let mut handler = ServerTickHandler {
                    gameplay: &mut self.gameplay,
                    physics: &self.physics,
                    casters,
                    perceivable,
                    attacks_out: Vec::new(),
                    fired_bp_timers: Vec::new(),
                };
                let _report = self.world.tick_with(dt_f32, &mut handler);
                let attacks_emitted = handler.attacks_out.len() as u64;
                fired_bp_timers = handler.fired_bp_timers;
                self.gameplay.dino_attacks_emitted += attacks_emitted;
                let _ = self.gameplay.tick_world_spawners_and_crates(
                    &mut self.world,
                    &self.physics,
                    dt_f32,
                );

                // 5. Tick Blueprint world singletons + fired BP timers + end-of-tick `flush_pending_kill()`.
                self.gameplay.tick_bp_singletons_live(
                    &mut self.world,
                    &mut self.physics,
                    &mut self.mod_runtime,
                    dt_f32,
                    &fired_bp_timers,
                );
            }
            let _ = fired_bp_timers;

            // Stage 150-B + Item #4: sync live moving dino positions into `net.live.combat`
            // before ticking projectiles/turrets, then propagate any dino damage/torpor/KO/death
            // back to `gameplay.statuses` / `active_dinos` / `world` + wire immediately.
            self.sync_combat_dinos_before_tick();
            let tick_events = if let Some(ref mut net) = self.network {
                let evs = crate::live_world_sync::tick_live_subsystems(
                    &mut net.live,
                    &mut self.world,
                    dt_f32,
                    sim_now,
                );
                let wt = self.world.clock().world_time_seconds();
                reconcile_finished_reloads(net, &mut self.gameplay, wt);
                // Stage 88.47: encode queued typed client events (inventory/structure/
                // combat/dino-cluster/BP notifications) onto real wire RPCs per client.
                let conns: Vec<u32> = net.player_guids.keys().copied().collect();
                for cid in conns {
                    crate::live_world_sync::emit_queued_client_events(net, cid, sim_now);
                }
                evs
            } else {
                Vec::new()
            };
            if !tick_events.is_empty() {
                self.propagate_combat_events_to_dinos(&tick_events, sim_now);
            }
            if tick_num.is_multiple_of((self.launch.tick_hz.round() as u64).max(1)) {
                self.tick_unconscious_dino_taming(1.0, sim_now);
            }

            self.sync_live_state_to_net(tick_num);

            // While paused/told for handover, silence A2S so reconnecting clients wait for the
            // incoming server to bind the query port instead of hitting our outgoing server.
            if let Some(ref net) = self.network
                && let Ok(mut guard) = net.a2s.state().write()
            {
                guard.paused = handover_query_hidden;
            }

            if self.gameplay.save_requested {
                self.gameplay.save_requested = false;
                self.persist_world_and_profiles_to_disk();
            }

            let elapsed_ms = tick_start.elapsed().as_secs_f64() * 1_000.0;
            if let Some(parity) = parity_driver.as_mut() {
                parity.full_ms += elapsed_ms;
                parity.sec_tick_ms += elapsed_ms;
                if let Some(mut row) = pending_sample {
                    row.tick_ms = parity.sec_tick_ms / f64::from(parity.sec_frames);
                    parity.lines.push(row.to_extended_json());
                    parity.sec_tick_ms = 0.0;
                    parity.sec_frames = 0;
                }
            }
            if tick_latencies_ms.len() < MAX_LATENCY_WINDOW {
                tick_latencies_ms.push(elapsed_ms);
            } else {
                tick_latencies_ms[(tick_num as usize) % MAX_LATENCY_WINDOW] = elapsed_ms;
            }
            tick_num += 1;

            let sample_rss = tick_num == 1
                || (tick_num <= 1_500 && tick_num.is_multiple_of(150))
                || tick_num.is_multiple_of(18_000);
            if sample_rss {
                let phase = format!("tick_{tick_num}");
                self.diag.record_rss(
                    &phase,
                    Some(self.world.memory_breakdown().total_mib()),
                    Some(self.world.objects().len() as u64),
                );
            }

            if !self.launch.no_sleep {
                let spent = tick_start.elapsed();
                if spent < frame_budget {
                    std::thread::sleep(frame_budget - spent);
                }
            }
        }

        // Finalize Stage-105 World-Parity Probe JSONL if active.
        let mut parity_samples = 0usize;
        let mut parity_near_moving_dino_s = 0u64;
        if let Some(mut parity) = parity_driver {
            let complete = tick_num == parity.total_ticks;
            let end_reason = if complete { "done" } else { "incomplete" };
            parity.walker.despawn_stand_in(&mut self.world);
            parity
                .lines
                .push(end_row_json(&parity.run_id, parity.sample_t, end_reason));
            let mut jsonl = parity.lines.join("\n");
            jsonl.push('\n');
            write_file_atomic(&parity.out_path, jsonl.as_bytes())?;
            parity_samples = parity.samples_emitted;
            parity_near_moving_dino_s = parity.near_moving_dino_s;
            let mean_near_awake = if parity.route_sample_count == 0 {
                0.0
            } else {
                parity.route_near_awake_sum as f64 / parity.route_sample_count as f64
            };
            let mean_near_speed = if parity.near_moving_dino_s == 0 {
                0.0
            } else {
                parity.route_near_speed_sum / parity.near_moving_dino_s as f64
            };
            // Keep per-class execution separate from the whole Blueprint phase,
            // which includes dispatch, setup, timers and pending-kill cleanup.
            let mut costs: Vec<_> = self.gameplay.bp_tick_costs.take().unwrap_or_default().into_iter().collect();
            costs.sort_unstable_by(|(a, x), (b, y)| y.elapsed.cmp(&x.elapsed).then(a.cmp(b)));
            for (class, cost) in costs.into_iter().take(10) {
                self.diag.record_phase(
                    "blueprint_receive_tick",
                    PhaseStatus::Ok,
                    cost.elapsed.as_secs_f64() * 1000.0,
                    Some(format!("class={class} calls={} failed={} completed_steps={}", cost.calls, cost.failed, cost.steps)),
                    None, None,
                );
            }
            self.diag.record_phase(
                "parity_probe",
                if complete { PhaseStatus::Ok } else { PhaseStatus::Fail },
                parity.started_at.elapsed().as_secs_f64() * 1_000.0,
                Some(format!(
                    "path={} samples={} near_moving_dino_s={} route_mean_near_awake={:.1} route_mean_near_speed={:.1} freeze_wild={} ticks={}/{} total_ms={:.2} walker_ms={:.2} spawners_ms={:.2} blueprint_ms={:.2} other_ms={:.2}",
                    parity.out_path.display(),
                    parity_samples,
                    parity_near_moving_dino_s,
                    mean_near_awake,
                    mean_near_speed,
                    parity.freeze_wild,
                    tick_num, parity.total_ticks, parity.full_ms, parity.walker_ms,
                    parity.spawners_ms, parity.blueprint_ms,
                    parity.full_ms - parity.walker_ms - parity.spawners_ms - parity.blueprint_ms,
                )),
                Some(self.world.memory_breakdown().total_mib()),
                Some(self.world.objects().len() as u64),
            );
        }

        // Wait for `--smoke-client` if spawned and record its verification phase.
        let mut smoke_report = None;
        if let Some(handle) = smoke_handle {
            let t_smoke = Instant::now();
            let res = handle
                .join()
                .map_err(|_| "smoke client thread panicked".to_string())?;
            match res {
                Ok(rep) => {
                    let detail = format!(
                        "udp_handshake=ok welcome_map='{}' mods_rx={} replicated_bunches={} server_move_ack={} a2s_info=ok a2s_players={} a2s_rules={} rcon_list=ok rcon_save=ok",
                        rep.welcome_map,
                        rep.mod_infos_received,
                        rep.replicated_actor_bunches,
                        rep.server_move_ack_received,
                        rep.a2s_player_count,
                        rep.a2s_rules_count,
                    );
                    self.diag.record_phase(
                        "smoke_client",
                        PhaseStatus::Ok,
                        t_smoke.elapsed().as_secs_f64() * 1_000.0,
                        Some(detail),
                        None,
                        None,
                    );
                    smoke_report = Some(rep);
                }
                Err(e) => {
                    self.diag.record_phase(
                        "smoke_client",
                        PhaseStatus::Fail,
                        t_smoke.elapsed().as_secs_f64() * 1_000.0,
                        Some(e.clone()),
                        None,
                        None,
                    );
                    if let Some(ref mut net) = self.network {
                        net.shutdown();
                    }
                    self.diag.flush_unhandled(32);
                    self.diag
                        .record_verdict(VerdictStatus::Fail, 1, Some(format!("smoke client failed: {e}")));
                    if let Some(ref diag_path) = self.launch.diag_out {
                        let _ = self.diag.write_to_file(diag_path);
                    }
                    return Err(format!("smoke client failed: {e}"));
                }
            }
        }

        // Sample true steady-state OS RSS at the end of the simulation loop (before shutdown export).
        let steady_mem = self.diag.record_rss(
            "steady",
            Some(self.world.memory_breakdown().total_mib()),
            Some(self.world.objects().len() as u64),
        );

        // Graceful shutdown: stop background sockets, export `.ark` v9 save, verify clean parse/round-trip.
        if let Some(ref mut net) = self.network {
            net.shutdown();
        }

        let (save_exported_bytes, save_export_byte_identical) = if let Some(ref save_out) = self.launch.save_out {
            let t_save = Instant::now();
            if let Some(ref mut net) = self.network {
                let _ = crate::live_world_sync::flush_live_mutations_to_world(&mut self.world, &mut net.live);
            }
            self.gameplay
                .persist_all_players(&mut self.world, &self.launch.map_name);
            if let Some(save_dir) = save_out.parent().filter(|p| !p.as_os_str().is_empty()) {
                let _ = self.gameplay.write_profiles_to_dir(save_dir);
            }
            let exported = self.export_stock_compatible_save_bytes();
            write_file_atomic(save_out, &exported)?;
            // Re-parse the exported `.ark` v9 file once and verify byte-identical serialization.
            let verify_t0 = Instant::now();
            let parsed = ark_save::read(&exported)
                .map_err(|e| format!("re-parse exported save {}: {e}", save_out.display()))?;
            let obj_count = parsed.objects.len();
            let re_written = ark_save::write(&parsed);
            drop(parsed);
            let sd = if exported == re_written {
                SaveDiffEvent {
                    save_path: save_out.display().to_string(),
                    bytes_checked: exported.len() as u64,
                    byte_identical: true,
                    objects_checked: obj_count as u64,
                    diff_count: 0,
                    first_diff_offset: None,
                    duration_ms: verify_t0.elapsed().as_secs_f64() * 1_000.0,
                    detail: None,
                }
            } else {
                SaveDiffEvent::from_save_bytes(
                    save_out.display().to_string(),
                    &exported,
                    &re_written,
                )?
            };
            let identical = sd.byte_identical && sd.diff_count == 0;
            self.diag.record_phase(
                "save_export",
                if identical { PhaseStatus::Ok } else { PhaseStatus::Fail },
                t_save.elapsed().as_secs_f64() * 1_000.0,
                Some(format!(
                    "path={} bytes={} objs={} reparse_byte_identical={identical}",
                    save_out.display(),
                    exported.len(),
                    obj_count,
                )),
                Some(self.world.memory_breakdown().total_mib()),
                Some(self.world.objects().len() as u64),
            );
            self.diag.record_save_diff(sd);
            (Some(exported.len()), Some(identical))
        } else {
            (None, None)
        };

        // Drain any runtime `missing_thunk` telemetry collected during Blueprint tick execution.
        let runtime_missing_records = self.gameplay.bp_host.missing_thunks().ranked();
        let bp_runtime_missing_thunks = runtime_missing_records.len();
        for rec in runtime_missing_records {
            let ctx = if rec.sample_callers.is_empty() {
                Some("runtime:missing_thunk".into())
            } else {
                Some(format!("missing_thunk callers={}", rec.sample_callers.join(",")))
            };
            self.diag.record_unhandled(
                UnhandledKind::Thunk,
                rec.symbol,
                rec.count,
                rec.sample_packages.first().cloned(),
                ctx,
                Severity::Warn,
            );
        }

        let tick_summary = summarize_ticks(
            &tick_latencies_ms,
            target_hz,
            self.world.objects().len() as u64,
            self.world.timers().len() as u64,
        );
        self.diag.record_tick_summary(tick_summary.clone());
        self.diag.flush_unhandled(32);

        let verdict = if self.diag.checks_failed > 0 {
            VerdictStatus::Fail
        } else {
            VerdictStatus::Pass
        };
        let exit_code = if verdict == VerdictStatus::Fail { 1 } else { 0 };
        self.diag.record_verdict(
            verdict,
            exit_code,
            Some(format!(
                "boot={:.1}ms steady_rss={:.1}MiB ticks={} mean={:.3}ms p99={:.3}ms bp_boot_ok={} bp_tick_ok={} missing_static={} nav_tiles={}",
                self.cold_boot_ms,
                steady_mem.rss_mib,
                tick_summary.ticks,
                tick_summary.mean_ms,
                tick_summary.p99_ms,
                self.gameplay.bp_boot_calls_ok,
                self.gameplay.bp_tick_calls_ok,
                self.bp_static_missing_thunks,
                self.physics.navmesh_tiles_loaded,
            )),
        );

        if let Some(ref diag_path) = self.launch.diag_out {
            self.diag.write_to_file(diag_path)?;
        }

        let _ = sample_os_memory();
        Ok(RunSummary {
            map_name: self.launch.map_name.clone(),
            cold_boot_ms: self.cold_boot_ms,
            steady_rss_mib: steady_mem.rss_mib,
            tick_summary,
            players_joined_total,
            rpcs_processed_total,
            rcon_commands_total,
            save_exported_bytes,
            save_export_byte_identical,
            smoke_report,
            standby_aborted: false,
            standby_swap_ms: self.standby_swap_ms,
            parity_samples,
            parity_near_moving_dino_s,
            bp_boot_calls_ok: self.gameplay.bp_boot_calls_ok,
            bp_tick_calls_ok: self.gameplay.bp_tick_calls_ok,
            bp_static_missing_thunks: self.bp_static_missing_thunks,
            bp_runtime_missing_thunks,
            navmesh_tiles_loaded: self.physics.navmesh_tiles_loaded,
            navmesh_tiles_indexed: self.physics.navmesh_tiles_indexed,
            verdict,
        })
    }

    /// Resolves a grounded beach/terrain spawn position using `--spawn-at`, populated South Beach
    /// wild dino / structure clusters (`--spawn-near-populated`, default `true`), cooked
    /// `APlayerStart`s, and curated `TheIsland` South/West beach coordinates, tracing straight down
    /// onto `PhysicsWorld`'s cooked heightfield/collision BVH.
    pub fn resolve_grounded_spawn_point(&self) -> [f32; 3] {
        self.resolve_grounded_spawn_with_yaw().0
    }

    /// Resolves `(spawn_pos, initial_yaw_deg)` facing the nearest visible wild dino or structure.
    pub fn resolve_grounded_spawn_with_yaw(&self) -> ([f32; 3], f32) {
        use ark_movement::collision::CollisionQuery;
        use ark_movement::math::Vec3 as MoveVec3;

        const HUMAN_SPAWN_Z_OFFSET: f32 = 98.0; // capsule half_height (96 cm) + 2 cm clearance
        const ISLAND_WATER_Z: f32 = -14_150.0;

        if let Some(explicit) = self.launch.spawn_at {
            return (explicit, 0.0);
        }

        if self.physics.scene.body_count() == 0 {
            return ([0.0, 0.0, HUMAN_SPAWN_Z_OFFSET], 0.0);
        }

        let is_island = self.launch.map_name.eq_ignore_ascii_case("theisland");
        let mut candidates: Vec<[f32; 2]> = Vec::new();

        // When `--spawn-near-populated` is active and saved wild dinos or structures exist,
        // prioritize grounded beach positions offset ~1,400 cm (14 m) from South Beach wild land
        // dinos & player structures so real moving dinos/structures are immediately visible on screen!
        if self.launch.spawn_near_populated {
            for s in self.gameplay.structures.values().take(16) {
                let p = s.location;
                if !is_island || (p.y > 140_000.0 && p.z > ISLAND_WATER_Z && p.z < -10_000.0) {
                    candidates.push([p.x - 1_200.0, p.y - 600.0]);
                }
            }
            for d in self.gameplay.dino_stubs.values() {
                if d.is_land_walker
                    && !d.is_tamed
                    && (!is_island
                        || (d.pos[1] > 140_000.0
                            && d.pos[2] > ISLAND_WATER_Z + 100.0
                            && d.pos[2] < -11_000.0))
                {
                    // Offset 12 m back from the dino so the player spawns facing it cleanly.
                    candidates.push([d.pos[0] - 1_200.0, d.pos[1]]);
                    if candidates.len() >= 48 {
                        break;
                    }
                }
            }
        }

        // Cooked `PlayerStart`s from map `.umap`s (on `TheIsland`, prefer South Beach `Y > 160_000`).
        if is_island {
            for ps in &self.player_starts {
                if ps[1] > 160_000.0 {
                    candidates.push([ps[0], ps[1]]);
                }
            }
            for xy in [
                [-40_000.0, 225_000.0],
                [-20_000.0, 230_000.0],
                [15_000.0, 228_000.0],
                [45_000.0, 220_000.0],
                [-80_000.0, 215_000.0],
                [-120_000.0, 215_000.0],
                [80_000.0, 220_000.0],
            ] {
                candidates.push(xy);
            }
            for ps in &self.player_starts {
                if ps[1] <= 160_000.0 {
                    candidates.push([ps[0], ps[1]]);
                }
            }
        } else {
            for ps in &self.player_starts {
                candidates.push([ps[0], ps[1]]);
            }
        }

        // Any other coastal land-walker wild dino as fallback.
        for d in self.gameplay.dino_stubs.values() {
            if d.is_land_walker
                && !d.is_tamed
                && d.pos[2] > ISLAND_WATER_Z
                && d.pos[2] < -11_500.0
            {
                candidates.push([d.pos[0] - 1_200.0, d.pos[1]]);
                if candidates.len() >= 96 {
                    break;
                }
            }
        }

        let mut best_populated: Option<(usize, [f32; 3])> = None;
        let mut first_beach: Option<[f32; 3]> = None;
        let mut fallback_walkable: Option<[f32; 3]> = None;

        for [x, y] in candidates {
            let Some(hit) = self.physics.line_trace(
                MoveVec3::new(x, y, 50_000.0),
                MoveVec3::new(x, y, -20_000.0),
            ) else {
                continue;
            };
            if hit.start_penetrating || hit.impact_normal.z < 0.71 {
                continue;
            }
            let z = hit.impact_point.z;
            if is_island && z <= ISLAND_WATER_Z {
                continue;
            }
            let spawn = [x, y, z + HUMAN_SPAWN_Z_OFFSET];
            if fallback_walkable.is_none() {
                fallback_walkable = Some(spawn);
            }
            let is_beach = !is_island || (z > ISLAND_WATER_Z + 100.0 && z < -10_000.0);
            if is_beach && hit.impact_normal.z >= 0.85 {
                if first_beach.is_none() {
                    first_beach = Some(spawn);
                }
                if !self.launch.spawn_near_populated || self.gameplay.dino_stubs.is_empty() {
                    let yaw = self.yaw_toward_nearest_actor(spawn);
                    return (spawn, yaw);
                }
                // Count visible wild land dinos & structures within 80 m (4..80 m).
                let mut score = 0usize;
                for id in self.world.objects().query_radius(spawn, 8_000.0) {
                    if !self.world.objects().is_active(id) {
                        continue;
                    }
                    if let Some(dloc) = self.world.objects().location_of(id) {
                        let dx = dloc[0] - spawn[0];
                        let dy = dloc[1] - spawn[1];
                        let dist2 = dx * dx + dy * dy;
                        if dist2 < 400.0 * 400.0 {
                            continue;
                        }
                        if self.gameplay.dino_stubs.get(&id).is_some_and(|d| d.is_land_walker) {
                            score += if dist2 <= 3_500.0 * 3_500.0 { 4 } else { 2 };
                        } else if self.gameplay.structures.contains_key(&id) {
                            score += 3;
                        }
                    }
                }
                if score > 0 && best_populated.is_none_or(|(bs, _)| score > bs) {
                    best_populated = Some((score, spawn));
                    if score >= 10 {
                        break;
                    }
                }
            }
        }

        let chosen = best_populated
            .map(|(_, s)| s)
            .or(first_beach)
            .or(fallback_walkable)
            .unwrap_or([0.0, 0.0, HUMAN_SPAWN_Z_OFFSET]);
        let yaw = self.yaw_toward_nearest_actor(chosen);
        (chosen, yaw)
    }

    fn yaw_toward_nearest_actor(&self, from: [f32; 3]) -> f32 {
        let mut nearest: Option<(f32, f32, f32)> = None;
        for id in self.world.objects().query_radius(from, 8_000.0) {
            if !self.world.objects().is_active(id) {
                continue;
            }
            if !self.gameplay.dino_stubs.contains_key(&id)
                && !self.gameplay.structures.contains_key(&id)
            {
                continue;
            }
            if let Some(loc) = self.world.objects().location_of(id) {
                let dx = loc[0] - from[0];
                let dy = loc[1] - from[1];
                let d2 = dx * dx + dy * dy;
                if d2 > 200.0 * 200.0 && nearest.is_none_or(|(bd2, _, _)| d2 < bd2) {
                    nearest = Some((d2, dx, dy));
                }
            }
        }
        nearest.map(|(_, dx, dy)| dy.atan2(dx).to_degrees()).unwrap_or(0.0)
    }

    fn on_player_joined(
        &mut self,
        connection_id: u32,
        steam_id: u64,
        player_name: String,
    ) -> Result<(), String> {
        let restored = self.gameplay.find_saved_player(&self.world, steam_id);
        let (spawn_pos, spawn_rot) = if let Some(ref r) = restored {
            (
                r.location,
                NetRotator {
                    pitch: r.rotation[0],
                    yaw: r.rotation[1],
                    roll: r.rotation[2],
                },
            )
        } else if let Some(other) = self.gameplay.players.values().next() {
            // Spawn subsequent survivors ~250 cm in front of the first connected survivor on
            // grounded terrain, facing each other so both players are immediately visible!
            use ark_movement::collision::CollisionQuery;
            use ark_movement::math::Vec3 as MoveVec3;
            let o_loc = other.movement.location;
            let o_yaw = other.movement.rotation.yaw;
            let rad = o_yaw.to_radians();
            let sx = o_loc.x + rad.cos() * 250.0;
            let sy = o_loc.y + rad.sin() * 250.0;
            let mut sz = o_loc.z;
            if self.physics.scene.body_count() > 0
                && let Some(hit) = self.physics.line_trace(
                    MoveVec3::new(sx, sy, sz + 600.0),
                    MoveVec3::new(sx, sy, sz - 1_200.0),
                )
                && !hit.start_penetrating
            {
                sz = hit.impact_point.z + 98.0;
            }
            let face_yaw = (o_yaw + 180.0).rem_euclid(360.0);
            (
                [sx, sy, sz],
                NetRotator {
                    pitch: 0.0,
                    yaw: face_yaw,
                    roll: 0.0,
                },
            )
        } else {
            let (pos, yaw) = self.resolve_grounded_spawn_with_yaw();
            (
                pos,
                NetRotator {
                    pitch: 0.0,
                    yaw,
                    roll: 0.0,
                },
            )
        };
        eprintln!(
            "net: player joined cid={connection_id} name={player_name} steam_id={steam_id} restored={} pos=[{:.0},{:.0},{:.0}]",
            restored.is_some(),
            spawn_pos[0],
            spawn_pos[1],
            spawn_pos[2]
        );
        let Some(ref mut net) = self.network else {
            return Ok(());
        };
        let profile = self.gameplay.profiles.get(&steam_id.to_string());
        let player_id = profile
            .and_then(|p| p.player_data_id())
            .map(|id| id as i32)
            .filter(|&id| id != 0)
            .unwrap_or(connection_id as i32);
        // Stock solo team: `TargetingTeam == LinkedPlayerDataID` (Stage 149-D).
        let targeting_team = profile
            .and_then(|p| p.tribe_id())
            .filter(|&t| t != 0)
            .unwrap_or_else(|| {
                solo_targeting_team(
                    profile
                        .and_then(|p| p.player_data_id())
                        .filter(|&id| id != 0)
                        .unwrap_or(steam_id),
                )
            });
        let tribe_name = profile
            .and_then(|p| p.tribe_id())
            .and_then(|tid| self.gameplay.tribes.tribes.get(&tid))
            .map(|t| t.name.clone())
            .unwrap_or_default();
        let appearance = restored
            .as_ref()
            .map(|r| PostJoinPlayerAppearance {
                character_name: if r.character_name.is_empty() {
                    player_name.clone()
                } else {
                    r.character_name.clone()
                },
                platform_profile_name: if r.platform_profile_name.is_empty() {
                    player_name.clone()
                } else {
                    r.platform_profile_name.clone()
                },
                body_colors: r.body_colors,
                facial_hair_growth: r.facial_hair_growth,
                head_hair_growth: r.head_hair_growth,
            })
            .unwrap_or_else(|| PostJoinPlayerAppearance::stock_default(&player_name));
        let guids = net.spawn_stock_post_join_player_staged(
            &PostJoinPlayerConfig {
                connection_id,
                steam_id,
                player_id,
                player_name: player_name.clone(),
                tribe_name,
                targeting_team,
                spawn_location: NetVec3::new(spawn_pos[0], spawn_pos[1], spawn_pos[2]),
                spawn_rotation: spawn_rot,
                max_health: 100.0,
                current_health: 100.0,
                max_inventory_weight: 200.0,
                base_character_level: 1,
                include_unique_id: true,
            },
            &appearance,
        )?;
        net.player_guids.insert(connection_id, guids);

        self.gameplay.spawn_player_for_connection(
            &mut self.world,
            connection_id,
            steam_id,
            player_name,
            guids.player_controller,
            guids.character,
            spawn_pos,
        );
        // Hydrate the survivor's full restored `.arkprofile` + `.ark` state (all 12 rescaled
        // stats, ExtraCharacterLevel, thermal insulation, 700+ EngramItemBlueprints,
        // DefaultItemSlotClasses, MyTribeData) *before* opening actor channels so every
        // initial property rides reliably inside each channel's opening bunch (`bOpen=true,
        // bReliable=true`), matching stock `ShooterGameServer`.
        if let Some(p) = self.gameplay.players.get(&connection_id) {
            let carried = p.inventory.total_weight();
            net.sync_player_status(connection_id, &p.status, carried);
        }
        sync_player_state_to_net(
            net,
            &mut self.gameplay,
            connection_id,
            Some(self.world.clock().world_time_seconds()),
        );
        net.commit_stock_post_join_player(connection_id, guids);

        // Greet OpenARK payload clients on the `arkmods` channel (`arkmods ping` -> client replies
        // `ServerGlobalCommand("arkmods hello ...")`), matching `livemods` so `arkmods_capable`
        // is known before any `Rust -> C++` seamless handover.
        let _ = net.udp.net.send_client_run_local_console_command(
            connection_id,
            guids.player_controller,
            "arkmods ping",
            false,
        );
        // Stock post-join controller RPCs: HUD class, saved camera rotation, admin flag,
        // and reconnect confirmation + saved held weapon for restored survivors.
        let hud_class = net.class_shooter_hud;
        let _ = net.send_stock_client_rpc(
            connection_id,
            guids.player_controller,
            "ShooterPlayerController",
            "ClientSetHUD",
            &[PropValue::Object(hud_class)],
        );
        let _ = net.send_stock_client_rpc(
            connection_id,
            guids.player_controller,
            "ShooterPlayerController",
            "ClientSetRotation",
            &[
                PropValue::Rotator(NetRotator {
                    pitch: 0.0,
                    yaw: spawn_rot.yaw,
                    roll: 0.0,
                }),
                PropValue::Bool(true),
            ],
        );
        let _ = net.send_stock_client_rpc(
            connection_id,
            guids.player_controller,
            "ShooterPlayerController",
            "ClientNotifyAdmin",
            &[],
        );
        if restored.is_some() {
            let _ = net.send_stock_client_rpc(
                connection_id,
                guids.player_controller,
                "ShooterPlayerController",
                "ClientNotifyReconnected",
                &[PropValue::Object(guids.character)],
            );
            let restored_weap_item = self
                .gameplay
                .players
                .get(&connection_id)
                .and_then(|p| {
                    let wid = p.restored_weapon_item_id?;
                    p.inventory.items.iter().find(|it| it.id == wid).cloned()
                });
            if let Some(weap_item) = restored_weap_item {
                if let Some(p) = self.gameplay.players.get_mut(&connection_id) {
                    p.equipped_item_id = Some(weap_item.id);
                }
                let reserve = self
                    .gameplay
                    .reserve_ammo_for_weapon(connection_id, &weap_item.class_name);
                let world_time = self.world.clock().world_time_seconds();
                let _ = net.equip_player_weapon_with_ammo(
                    connection_id,
                    &weap_item,
                    reserve,
                    world_time,
                );
                sync_contract_loaded_on_equip(net, &self.gameplay, connection_id, &weap_item.class_name);
            }
        }
        if restored.is_none() {
            // Fresh survivor: stock keeps them in Character Creation
            // (`ClientShowCharacterCreationUI(bShowDownloadCharacter=false)`) until
            // `ServerRequestCreateNewPlayer` finalizes the spawn (handled in the
            // StockServerRpc dispatch below). The pawn+controller already replicated
            // above so headless clients that never create a character still get a
            // usable pawn; a real `ShooterGame.exe` opens the creation UI on this RPC
            // and the finalize path re-sends the stock respawn/cap/folder sequence.
            net.pending_character_creation.insert(connection_id);
            let _ = net.send_stock_client_rpc(
                connection_id,
                guids.player_controller,
                "ShooterPlayerController",
                "ClientShowCharacterCreationUI",
                &[PropValue::Bool(false)],
            );
            // Bare fists equipped (stock fresh spawn has no weapon item).
            let world_time = self.world.clock().world_time_seconds();
            net.equip_player_fists(connection_id, world_time);
        }
        // Stage 88.47: seed this player's live FullInventory + combatant from their
        // restored `.ark` pawn + `.arkprofile` (saved items, hotbar, level/XP/points).
        crate::live_world_sync::hydrate_player_into_live(&self.world, &self.gameplay, connection_id, steam_id, &mut net.live);
        // Stock `ShooterGameServer` never pushes an unsolicited inventory snapshot on join:
        // the client requests equipped (`bInventoryItems=false`) and bag+engrams
        // (`bInventoryItems=true`) once via `ServerRequestActorItems`, avoiding duplicate items.
        if let Some(ref mut net) = self.network {
            net.sync_nearby_world_actors(&self.world, &self.gameplay);
            net.sync_a2s(self.world.clock().world_time_seconds());
        }
        Ok(())
    }

    fn send_full_inventory_snapshot(
        &mut self,
        connection_id: u32,
        inv_guid: NetworkGuid,
        equipped_only: bool,
    ) {
        let Some(ref mut net) = self.network else {
            return;
        };
        let Some(g) = net.player_guids.get(&connection_id).copied() else {
            return;
        };
        let target_inv = if inv_guid.is_valid() {
            inv_guid
        } else {
            g.inventory_component
        };
        let world_time = self.world.clock().world_time_seconds();
        let remote_world_id = if target_inv != g.inventory_component {
            net.resolve_remote_inventory_world_id(target_inv)
        } else {
            None
        };
        // Never substitute the local inventory for an unknown remote component.
        if target_inv != g.inventory_component && remote_world_id.is_none() {
            return;
        }
        let net_items: Vec<ark_server_net::replayout::ItemNetInfo> = if let Some(rw_id) =
            remote_world_id
        {
            // Stage 145: read remote container/dino items from `net.live.container_inventories`
            // first (where real `.ark` `OwnerInventory` items are hydrated), resolving either
            // the inventory component `ObjectId` directly or via the owning actor's
            // `MyInventoryComponent`, then falling back to `self.gameplay.inventories`.
            let inv_obj_id = if net.live.container_inventories.contains_key(&rw_id) {
                Some(rw_id)
            } else {
                crate::net_bridge::find_actor_inventory_subobject(&self.world, rw_id).map(|(oid, _, _)| oid)
            };
            let live_items = inv_obj_id
                .and_then(|oid| net.live.container_inventories.get(&oid))
                .map(|full| {
                    if equipped_only {
                        full.inv.equipped.clone()
                    } else {
                        full.inv.items.clone()
                    }
                })
                .filter(|v| !v.is_empty());
            if let Some(items) = live_items {
                let mut built = Vec::with_capacity(items.len());
                let mut dropped: Vec<String> = Vec::new();
                for it in &items {
                    if let Some(info) = net.build_item_net_info(it, None, world_time) {
                        built.push(info);
                    } else if dropped.len() < 8 {
                        dropped.push(it.class_name.clone());
                    }
                }
                if !dropped.is_empty() {
                    eprintln!("net: inventory snapshot unresolved remote item classes: {dropped:?}");
                }
                built
            } else if equipped_only {
                Vec::new()
            } else {
                self.gameplay
                    .inventories
                    .get(&rw_id)
                    .or_else(|| inv_obj_id.and_then(|oid| self.gameplay.inventories.get(&oid)))
                    .map(|inv| {
                        inv.items
                            .iter()
                            .filter_map(|it| net.build_item_net_info(it, None, world_time))
                            .collect()
                    })
                    .unwrap_or_default()
            }
        } else if let Some(p) = self.gameplay.players.get(&connection_id) {
            if equipped_only {
                let mut built = Vec::with_capacity(p.inventory.equipped.len());
                let mut dropped: Vec<String> = Vec::new();
                for it in &p.inventory.equipped {
                    if let Some(info) = net.build_item_net_info(it, None, world_time) {
                        built.push(info);
                    } else if dropped.len() < 8 {
                        dropped.push(it.class_name.clone());
                    }
                }
                if !dropped.is_empty() {
                    eprintln!("net: player equipped snapshot unresolved item classes: {dropped:?}");
                }
                built
            } else {
                let mut built = Vec::with_capacity(p.inventory.items.len());
                let mut dropped: Vec<String> = Vec::new();
                for it in &p.inventory.items {
                    if let Some(info) = net.build_item_net_info(it, p.hotbar_slots.get(&it.id).copied(), world_time) {
                        built.push(info);
                    } else if dropped.len() < 8 {
                        dropped.push(it.class_name.clone());
                    }
                }
                // Queue saved `bIsEngram=true` items into the paced outbound stream so 300+
                // craftable engrams never overflow UE 4.5's 256-slot reliable bunch limit.
                if !p.saved_engram_items.is_empty() {
                    let mut q = std::collections::VecDeque::with_capacity(p.saved_engram_items.len());
                    for (ecls, eid, created) in &p.saved_engram_items {
                        if let Some(info) = net.build_engram_item_net_info(ecls, *eid, *created) {
                            q.push_back((target_inv, info));
                        }
                    }
                    net.pending_engram_sends.insert(connection_id, q);
                }
                if !dropped.is_empty() {
                    eprintln!("net: player inventory snapshot unresolved item classes: {dropped:?}");
                }
                built
            }
        } else {
            Vec::new()
        };
        let _ = net.udp.net.send_client_inventory_snapshot(
            connection_id,
            g.player_controller,
            g.character,
            target_inv,
            &net_items,
            equipped_only,
        );
    }

    /// Exports `.ark` v9 bytes compatible with stock C++ `UWorld::LoadFromFile`:
    /// - excludes transient actors that stock C++ never persists (`ShooterPlayerController`,
    ///   wild `BeeHive_C`, `Bee_Queen_Character_BP_C`, and `SupplyCrate_*`/`ArtifactCrate_*`)
    /// - ensures every object has at least the 4-byte `[0, 0, 0, 0]` trailing `extra` data
    ///   expected after `None` by `UObject::Serialize` so `LoadFromFile` never hits EOF.
    fn export_stock_compatible_save_bytes(&self) -> Vec<u8> {
        let mut save = ark_world::SaveLoader::export_save(&self.world);
        let orig_len = save.objects.len();
        let mut keep_map: std::collections::HashMap<i32, i32> = std::collections::HashMap::with_capacity(orig_len);
        let mut kept = Vec::with_capacity(orig_len);
        for (old_idx, o) in save.objects.into_iter().enumerate() {
            let idx = o.class.index;
            let keep = if idx > 0
                && let Some(n) = save.names.get((idx - 1) as usize)
            {
                if n.is_ascii("ShooterPlayerController")
                    || n.is_ascii("BeeHive_C")
                    || n.is_ascii("Bee_Queen_Character_BP_C")
                {
                    false
                } else {
                    let s = n.to_string_lossy();
                    !ark_world::ObjectKind::is_supply_crate_class(&s)
                }
            } else {
                true
            };
            if keep {
                let new_idx = kept.len() as i32;
                keep_map.insert(old_idx as i32, new_idx);
                kept.push(o);
            }
        }
        save.objects = kept;
        if save.objects.len() != orig_len {
            ark_world::SaveLoader::remap_object_refs(&mut save, &keep_map);
        }
        for o in &mut save.objects {
            if o.extra.is_empty() {
                o.extra = vec![0, 0, 0, 0];
            }
        }
        ark_save::write(&save)
    }

    fn persist_world_and_profiles_to_disk(&mut self) {
        // Stage 88.47: flush every live dispatcher mutation back into `World` first.
        if let Some(ref mut net) = self.network {
            let _ = crate::live_world_sync::flush_live_mutations_to_world(&mut self.world, &mut net.live);
        }
        self.gameplay
            .persist_all_players(&mut self.world, &self.launch.map_name);
        if let Some(ref out_path) = self.launch.save_out {
            let bytes = self.export_stock_compatible_save_bytes();
            let _ = write_file_atomic(out_path, &bytes);
            if let Some(dir) = out_path.parent().filter(|p| !p.as_os_str().is_empty()) {
                let _ = self.gameplay.write_profiles_to_dir(dir);
            }
        } else if let Some(dir) = self.launch.resolved_save_dir() {
            let _ = self.gameplay.write_profiles_to_dir(&dir);
        }
    }

    fn on_player_disconnected(&mut self, connection_id: u32, reason: &str) {
        eprintln!("net: player disconnected cid={connection_id} reason={reason}");
        if let Some(ref mut net) = self.network {
            let _ = crate::live_world_sync::flush_live_mutations_to_world(&mut self.world, &mut net.live);
        }
        self.gameplay
            .despawn_player_for_connection(&mut self.world, connection_id);
        if let Some(dir) = self
            .launch
            .save_out
            .as_deref()
            .and_then(|p| p.parent())
            .filter(|p| !p.as_os_str().is_empty())
            .map(PathBuf::from)
            .or_else(|| self.launch.resolved_save_dir())
        {
            let _ = self.gameplay.write_profiles_to_dir(&dir);
        }
        if let Some(ref mut net) = self.network {
            net.unequip_player_weapon(connection_id);
            net.hud_initialized.remove(&connection_id);
            net.last_inv_close_time.remove(&connection_id);
            if let Some(guids) = net.player_guids.remove(&connection_id) {
                net.udp.net.actors.remove(&guids.character);
                net.udp.net.actors.remove(&guids.player_state);
                net.udp.net.actors.remove(&guids.player_controller);
            }
            net.sync_a2s(self.world.clock().world_time_seconds());
        }
    }

    fn dispatch_pending_rpc(&mut self, rpc: PendingRpc, sim_now: f64) -> Result<(), String> {
        let respawn_pos_if_needed = matches!(rpc, PendingRpc::ServerRequestRespawn { .. })
            .then(|| self.resolve_grounded_spawn_point());
        let Some(ref mut net) = self.network else {
            return Ok(());
        };
        match rpc {
            PendingRpc::ServerSetRunning {
                connection_id,
                actor_guid,
                running,
            } => {
                // Stock lands sprint on the possessed pawn: the ridden
                // dino while mounted, the survivor otherwise.
                let on_mounted_dino = self
                    .gameplay
                    .players
                    .get(&connection_id)
                    .and_then(|p| p.mounted_dino_guid)
                    .is_some_and(|g| g == actor_guid);
                self.gameplay.set_mounted_running(connection_id, on_mounted_dino, running);
            }
            PendingRpc::ServerMoveOnlyRotation {
                connection_id,
                actor_guid,
                timestamp,
                client_roll,
                view,
            } => {
                // Stock `ServerMoveOnlyRotation_Implementation`: apply
                // the packed rotation to the possessed pawn and ack the
                // timestamp on its CMC. The ack advances the client's
                // LastAckedMove; skipping it strands a mounted client's
                // LastAckedMove so it only ever sends rotation-only
                // moves and the dino never translates (Dec 18 proof).
                let mounted = self
                    .gameplay
                    .players
                    .get(&connection_id)
                    .map(|p| (p.mounted_dino, p.mounted_dino_guid))
                    .unwrap_or((None, None));
                let on_mounted_dino = mounted.1.is_some_and(|g| g == actor_guid);
                let applied = self.gameplay.apply_rotation_only_move(
                    &mut self.world,
                    connection_id,
                    on_mounted_dino,
                    view,
                    client_roll,
                );
                if applied {
                    let target = if on_mounted_dino {
                        mounted
                            .0
                            .and_then(|did| net.world_to_move_guid.get(&did).copied())
                            .map(|mguid| (actor_guid, mguid))
                    } else {
                        net.player_guids
                            .get(&connection_id)
                            .map(|g| (g.character, g.movement_component))
                    };
                    if let Some((target_actor, target_move)) = target {
                        let _ = net.udp.net.send_subobject_client_rpc(
                            connection_id,
                            target_actor,
                            target_move,
                            "ClientAckGoodMove",
                            &[PropValue::Float(timestamp)],
                        );
                    }
                }
            }
            PendingRpc::ServerMove {
                connection_id,
                actor_guid,
                input,
            } => {
                // Ignore stale in-flight survivor `ServerMove` packets while riding a dino
                // (prevents an immediate mount-transition `VeryShortAdjustPosition` snap).
                if let Some(p) = self.gameplay.players.get(&connection_id)
                    && let Some(dguid) = p.mounted_dino_guid
                    && actor_guid != dguid
                    && net
                        .player_guids
                        .get(&connection_id)
                        .is_some_and(|g| actor_guid == g.character)
                {
                    return Ok(());
                }
                // Moves arriving on the ridden dino's CMC go through
                // its own movement state (stock dino path); survivor
                // moves keep the survivor handler.
                let on_mounted_dino = self
                    .gameplay
                    .players
                    .get(&connection_id)
                    .and_then(|p| p.mounted_dino_guid)
                    .is_some_and(|g| g == actor_guid);
                let move_outcome = if on_mounted_dino {
                    self.gameplay
                        .handle_mounted_server_move(&mut self.world, &self.physics, connection_id, input, sim_now)
                } else {
                    self.gameplay
                        .handle_server_move(&mut self.world, &self.physics, connection_id, input, sim_now)
                };
                if let Some(trace) = &net.udp.net.trace {
                    use ark_server_net::trace::{NetTraceRecord, TraceDir};
                    let decision = match move_outcome {
                        None => "no_player",
                        Some(ReconcileOutcome::Rejected { .. }) => "rejected",
                        Some(ReconcileOutcome::Accepted { .. }) => "accepted",
                        Some(ReconcileOutcome::Corrected { .. }) => "corrected",
                        Some(ReconcileOutcome::SimulatedNoCheck { .. }) => {
                            if on_mounted_dino {
                                "mounted_no_check"
                            } else if self.gameplay.players.get(&connection_id)
                                .is_some_and(|p| p.prediction.burst_spike_detected)
                            {
                                "burst_spike"
                            } else if input.client_loc == ark_movement::server_move::SKIP_CLIENT_ERROR_CHECK_LOC {
                                "sentinel"
                            } else {
                                "update_delay"
                            }
                        }
                    };
                    trace.record(&NetTraceRecord::new(sim_now, TraceDir::Event, "move_decision")
                        .with_conn(connection_id)
                        .with_name(decision)
                        .with_detail(format!("actor={} timestamp={}", actor_guid.0, input.timestamp)));
                }
                if let Some(outcome) = move_outcome {
                    let stock_guids = net.player_guids.get(&connection_id).copied();
                    let move_target = self
                        .gameplay
                        .players
                        .get(&connection_id)
                        .and_then(|p| {
                            let did = p.mounted_dino?;
                            let dguid = p.mounted_dino_guid?;
                            if actor_guid == dguid {
                                let mguid = net.world_to_move_guid.get(&did).copied()?;
                                Some((dguid, mguid))
                            } else {
                                None
                            }
                        })
                        .or_else(|| stock_guids.map(|g| (g.character, g.movement_component)));
                    match outcome {
                        ReconcileOutcome::Accepted {
                            adjustment: ClientAdjustment::AckGoodMove { timestamp },
                            ..
                        }
                        | ReconcileOutcome::Corrected {
                            adjustment: ClientAdjustment::AckGoodMove { timestamp },
                            ..
                        }
                        | ReconcileOutcome::Rejected {
                            adjustment: Some(ClientAdjustment::AckGoodMove { timestamp }),
                            ..
                        } => {
                            if let Some((target_actor, target_move)) = move_target {
                                let _ = net.udp.net.send_subobject_client_rpc(
                                    connection_id,
                                    target_actor,
                                    target_move,
                                    "ClientAckGoodMove",
                                    &[PropValue::Float(timestamp)],
                                );
                            } else {
                                let _ = net.udp.net.send_client_rpc(
                                    connection_id,
                                    actor_guid,
                                    "ClientAckGoodMove",
                                    &[PropValue::Float(timestamp)],
                                );
                            }
                        }
                        ReconcileOutcome::Corrected {
                            adjustment:
                                ClientAdjustment::VeryShortAdjustPosition {
                                    timestamp,
                                    new_loc,
                                    server_movement_mode,
                                    ..
                                },
                            ..
                        }
                        | ReconcileOutcome::Rejected {
                            adjustment:
                                Some(ClientAdjustment::VeryShortAdjustPosition {
                                    timestamp,
                                    new_loc,
                                    server_movement_mode,
                                    ..
                                }),
                            ..
                        } => {
                            if let Some((target_actor, target_move)) = move_target {
                                let _ = net.udp.net.send_subobject_client_rpc(
                                    connection_id,
                                    target_actor,
                                    target_move,
                                    "ClientVeryShortAdjustPosition",
                                    &[
                                        PropValue::Float(timestamp),
                                        PropValue::Vector(NetVec3::new(new_loc.x, new_loc.y, new_loc.z)),
                                        PropValue::Object(NetworkGuid::INVALID),
                                        PropValue::Name(NetName::Hardcoded(0)),
                                        PropValue::Bool(false),
                                        PropValue::Bool(false),
                                        PropValue::Byte(server_movement_mode),
                                    ],
                                );
                            } else {
                                let _ = net.udp.net.send_client_rpc(
                                    connection_id,
                                    actor_guid,
                                    "ClientAdjustPosition",
                                    &[
                                        PropValue::Float(timestamp),
                                        PropValue::Vector(NetVec3::new(new_loc.x, new_loc.y, new_loc.z)),
                                        PropValue::Vector(NetVec3::ZERO),
                                        PropValue::Byte(server_movement_mode),
                                    ],
                                );
                            }
                        }
                        ReconcileOutcome::Corrected {
                            adjustment:
                                ClientAdjustment::AdjustPosition {
                                    timestamp,
                                    new_loc,
                                    new_vel,
                                    server_movement_mode,
                                    ..
                                },
                            ..
                        }
                        | ReconcileOutcome::Rejected {
                            adjustment:
                                Some(ClientAdjustment::AdjustPosition {
                                    timestamp,
                                    new_loc,
                                    new_vel,
                                    server_movement_mode,
                                    ..
                                }),
                            ..
                        } => {
                            if let Some((target_actor, target_move)) = move_target {
                                let _ = net.udp.net.send_subobject_client_rpc(
                                    connection_id,
                                    target_actor,
                                    target_move,
                                    "ClientAdjustPosition",
                                    &[
                                        PropValue::Float(timestamp),
                                        PropValue::Vector(NetVec3::new(new_loc.x, new_loc.y, new_loc.z)),
                                        PropValue::Vector(NetVec3::new(new_vel.x, new_vel.y, new_vel.z)),
                                        PropValue::Object(NetworkGuid::INVALID),
                                        PropValue::Name(NetName::Hardcoded(0)),
                                        PropValue::Bool(false),
                                        PropValue::Bool(false),
                                        PropValue::Byte(server_movement_mode),
                                    ],
                                );
                            } else {
                                let _ = net.udp.net.send_client_rpc(
                                    connection_id,
                                    actor_guid,
                                    "ClientAdjustPosition",
                                    &[
                                        PropValue::Float(timestamp),
                                        PropValue::Vector(NetVec3::new(new_loc.x, new_loc.y, new_loc.z)),
                                        PropValue::Vector(NetVec3::new(new_vel.x, new_vel.y, new_vel.z)),
                                        PropValue::Byte(server_movement_mode),
                                    ],
                                );
                            }
                        }
                        _ => {}
                    }
                }
            }
            PendingRpc::ServerChat {
                connection_id,
                message,
                send_mode,
            } => {
                if is_arkmods_command(&message)
                    && let Some(p) = self.gameplay.players.get_mut(&connection_id)
                {
                    p.arkmods_capable = true;
                }
                let (sender, tribe_name, steam_id, team_id) = self
                    .gameplay
                    .players
                    .get(&connection_id)
                    .map(|p| {
                        (
                            p.player_name.clone(),
                            p.tribe_name.clone(),
                            p.steam_id,
                            p.targeting_team,
                        )
                    })
                    .unwrap_or_else(|| (format!("Conn_{connection_id}"), String::new(), 0, 50_000));
                net.udp.net.chat_log.push(format!("{sender}: {message}"));
                let now_world = self.world.clock().world_time_seconds();
                let targets: Vec<(u32, ark_server_net::netguid::NetworkGuid)> = net
                    .player_guids
                    .iter()
                    .map(|(&cid, g)| (cid, g.player_controller))
                    .collect();
                for (cid, pc_guid) in targets {
                    let _ = net.udp.net.send_client_chat_message(
                        cid,
                        pc_guid,
                        &sender,
                        &sender,
                        &tribe_name,
                        connection_id,
                        &message,
                        team_id,
                        now_world,
                        send_mode,
                        &steam_id.to_string(),
                    );
                }
            }
            PendingRpc::ServerRequestRespawn { connection_id } => {
                // Stage 88.54: respawn at the player's real owned/tribe bed when one
                // is off cooldown (marking it used = 300 s cooldown / sleeping-bag
                // consumption via the structure dispatcher), else the grounded
                // beach spawn. The typed route carries no requested spawn point.
                // Stock gate: the combat layer only respawns a dead combatant
                // (`on_respawn` no-ops while alive); consume its success flag so
                // a living player cannot free-teleport to a bed.
                let respawn_pid = self
                    .gameplay
                    .players
                    .get(&connection_id)
                    .map(|p| if p.steam_id != 0 { p.steam_id } else { u64::from(connection_id.max(1)) })
                    .unwrap_or(0);
                let respawn_ok = net.live.combat.respawned_pending.remove(&respawn_pid);
                let bed_choice = {
                    if !respawn_ok {
                        None
                    } else {
                    let (pid, team) = self
                        .gameplay
                        .players
                        .get(&connection_id)
                        .map(|p| {
                            let pid = if p.steam_id != 0 { p.steam_id } else { u64::from(connection_id.max(1)) };
                            (pid, p.targeting_team)
                        })
                        .unwrap_or((0, 0));
                    let candidates: Vec<(
                        ark_gameplay::structures::StructureId,
                        ark_gameplay::structures_full::Bed,
                        [f32; 3],
                    )> = net
                        .live
                        .structures
                        .beds
                        .iter()
                        .filter_map(|(sid, bed)| {
                            let loc = net
                                .live
                                .structure_world
                                .structures
                                .get(sid)
                                .map(|s| [s.location.x, s.location.y, s.location.z])
                                .or_else(|| {
                                    net.live.structure_world_ids.get(sid).and_then(|wid| {
                                        self.gameplay.structures.get(wid).map(|s| {
                                            [s.location.x, s.location.y, s.location.z]
                                        })
                                    })
                                })?;
                            Some((*sid, bed.clone(), loc))
                        })
                        .collect();
                    let requested = net
                        .live
                        .last_requested_spawn_point_id
                        .remove(&connection_id)
                        .or_else(|| {
                            net.connection_rpc_state(connection_id)
                                .and_then(|s| s.last_requested_spawn_point_id)
                        })
                        .filter(|&id| id > 0)
                        .map(|id| id as u32);
                    resolve_bed_respawn(&candidates, pid, team, sim_now, requested).map(|(sid, loc, _)| {
                        let events = {
                            let (structures, tribes, world) = (
                                &mut net.live.structures,
                                &net.live.tribes,
                                &mut net.live.structure_world,
                            );
                            structures.handle(
                                crate::rpc_structures::StructureServerRpc::BedRespawn {
                                    player_id: pid,
                                    structure_id: sid,
                                    player_team: team,
                                    at_time: sim_now,
                                },
                                tribes,
                                world,
                                sim_now,
                            )
                        };
                        for e in events {
                            net.live.outbound.push_back((
                                connection_id,
                                crate::live_world_sync::OutboundClientEvent::Structure(e),
                            ));
                        }
                        [loc[0], loc[1], loc[2] + 95.0]
                    })
                    }
                };
                let respawn_pos = if respawn_ok {
                    Some(bed_choice.or(respawn_pos_if_needed).unwrap_or([0.0, 0.0, 98.0]))
                } else {
                    None
                };
                if respawn_ok {
                    // Stock death moved the whole inventory to the death cache
                    // (`DropInventoryDeposit`); the respawned survivor starts
                    // empty except the Specimen Implant (`FRESH_SURVIVOR_ITEM_CLASS`).
                    let before_inv = snapshot_inventory_items(&self.gameplay, connection_id);
                    if let Some(p) = self.gameplay.players.get_mut(&connection_id) {
                        p.inventory
                            .items
                            .retain(|it| it.class_name == crate::gameplay_world::FRESH_SURVIVOR_ITEM_CLASS);
                        let kept: std::collections::HashSet<u64> =
                            p.inventory.items.iter().map(|it| it.id).collect();
                        p.hotbar_slots.retain(|id, _| kept.contains(id));
                        if p.equipped_item_id.is_some_and(|id| !kept.contains(&id)) {
                            p.equipped_item_id = None;
                        }
                    }
                    send_inventory_ui_delta(net, &self.gameplay, connection_id, &before_inv, sim_now);
                    sync_player_inventory_hud(net, &self.gameplay, connection_id);
                }
                if let (Some(respawn_pos), Some(p)) =
                    (respawn_pos, self.gameplay.players.get_mut(&connection_id))
                {
                    p.movement.location =
                        ark_movement::math::Vec3::new(respawn_pos[0], respawn_pos[1], respawn_pos[2]);
                    p.movement.velocity = ark_movement::math::Vec3::ZERO;
                    p.status.set_all_stats_to_max();
                    net.sync_player_status(connection_id, &p.status, p.inventory.total_weight());
                    if let Some(g) = net.player_guids.get(&connection_id).copied() {
                        let _ = net.udp.net.send_subobject_client_rpc(
                            connection_id,
                            g.character,
                            g.movement_component,
                            "ClientAdjustPosition",
                            &[
                                PropValue::Float(sim_now as f32),
                                PropValue::Vector(NetVec3::new(
                                    respawn_pos[0],
                                    respawn_pos[1],
                                    respawn_pos[2],
                                )),
                                PropValue::Vector(NetVec3::ZERO),
                                PropValue::Object(NetworkGuid::INVALID),
                                PropValue::Name(NetName::Hardcoded(0)),
                                PropValue::Bool(false),
                                PropValue::Bool(false),
                                PropValue::Byte(1),
                            ],
                        );
                    }
                }
            }
            PendingRpc::ServerRequestActorItems {
                connection_id,
                inventory_guid,
                inventory_items,
                ..
            } => {
                let _ = net;
                self.send_full_inventory_snapshot(connection_id, inventory_guid, !inventory_items);
            }
            PendingRpc::ServerEquipPawnItem {
                connection_id,
                item_id1,
                item_id2,
            } => {
                let item_id = combine_item_id(item_id1, item_id2);
                let equipped = self
                    .gameplay
                    .players
                    .get_mut(&connection_id)
                    .is_some_and(|p| {
                        if p.inventory.items.iter().any(|it| it.id == item_id) {
                            p.equipped_item_id = Some(item_id);
                            true
                        } else {
                            false
                        }
                    });
                let item_clone = self
                    .gameplay
                    .players
                    .get(&connection_id)
                    .and_then(|p| p.inventory.items.iter().find(|it| it.id == item_id).cloned());
                // Stage 88.54: echo the equip back to the client (stock
                // `NetAddItemToSlot` equipment confirmation, slot 0 like
                // `live_world_sync`'s `EquipmentChanged` emission).
                if equipped
                    && let Some(g) = net.player_guids.get(&connection_id).copied()
                {
                    let _ = net.udp.net.send_net_add_item_to_slot(
                        connection_id,
                        g.character,
                        g.inventory_component,
                        item_id1,
                        item_id2,
                        0,
                        true,
                    );
                }
                // Stage 147C: weapons also spawn the real `AShooterWeapon` actor and
                // set `CurrentWeapon` (handle 90) on the pawn.
                if equipped && let Some(item) = item_clone {
                    let reserve = self
                        .gameplay
                        .reserve_ammo_for_weapon(connection_id, &item.class_name);
                    let world_time = self.world.clock().world_time_seconds();
                    let _ = net.equip_player_weapon_with_ammo(
                        connection_id,
                        &item,
                        reserve,
                        world_time,
                    );
                    sync_contract_loaded_on_equip(net, &self.gameplay, connection_id, &item.class_name);
                }
            }
            PendingRpc::ServerAddItemToSlot {
                connection_id,
                item_id1,
                item_id2,
                slot_index,
            } => {
                let item_id = combine_item_id(item_id1, item_id2);
                // Stock ServerAddItemToSlot -> UPrimalItem::AddToSlot gates on
                // AllowSlotting (bCanSlot && MyItemType != Equipment || blueprint).
                // Enforced only when cooked CDO facts resolve for the item class.
                let slotting_blocked = {
                    let item_class = self
                        .gameplay
                        .players
                        .get(&connection_id)
                        .and_then(|p| p.inventory.items.iter().find(|it| it.id == item_id))
                        .map(|it| it.class_name.clone());
                    match item_class.and_then(|c| self.gameplay.item_cdos.item_cdo_facts(&c)) {
                        Some(f) => !crate::mount_rules::allow_slotting(
                            &crate::mount_rules::EquipItemFacts {
                                present: true,
                                my_item_type: f.item_type,
                                b_can_slot: f.b_can_slot,
                                b_is_blueprint: f.b_is_blueprint,
                                ..Default::default()
                            },
                        ),
                        None => false,
                    }
                };
                if slotting_blocked {
                    // Stock AddToSlot returns silently; no slot echo.
                } else if let Some(p) = self.gameplay.players.get_mut(&connection_id)
                    && p.inventory.items.iter().any(|it| it.id == item_id)
                {
                    if (0..10).contains(&slot_index) {
                        p.hotbar_slots.insert(item_id, slot_index as u8);
                    } else {
                        p.hotbar_slots.remove(&item_id);
                    }
                    if let Some(g) = net.player_guids.get(&connection_id).copied() {
                        let _ = net.udp.net.send_net_add_item_to_slot(
                            connection_id,
                            g.character,
                            g.inventory_component,
                            item_id1,
                            item_id2,
                            slot_index,
                            true,
                        );
                    }
                }
            }
            PendingRpc::ServerRemoveItemFromSlot {
                connection_id,
                item_id1,
                item_id2,
            } => {
                let item_id = combine_item_id(item_id1, item_id2);
                let removed_slot = self
                    .gameplay
                    .players
                    .get_mut(&connection_id)
                    .and_then(|p| p.hotbar_slots.remove(&item_id));
                // Stage 88.54: echo the slot removal back to the client.
                if removed_slot.is_some()
                    && let Some(g) = net.player_guids.get(&connection_id).copied()
                {
                    let _ = net.udp.net.send_net_add_item_to_slot(
                        connection_id,
                        g.character,
                        g.inventory_component,
                        item_id1,
                        item_id2,
                        -1,
                        true,
                    );
                }
            }
            PendingRpc::ServerCraftItem {
                connection_id,
                inventory_guid,
                item_id1,
                item_id2,
            } => {
                let item_id = combine_item_id(item_id1, item_id2);
                let player_inv_guid = net
                    .player_guids
                    .get(&connection_id)
                    .map(|g| g.inventory_component);
                let remote_target = if player_inv_guid.is_some_and(|pg| pg != inventory_guid)
                    && inventory_guid.is_valid()
                {
                    net.resolve_remote_inventory_world_id(inventory_guid)
                        .and_then(|rw_id| {
                            resolve_live_container_oid(&self.world, &net.live, rw_id)
                                .map(|c_oid| (rw_id, c_oid))
                        })
                } else {
                    None
                };

                if let Some((rw_id, c_oid)) = remote_target {
                    let remote_snapshot = net
                        .live
                        .container_inventories
                        .get(&c_oid)
                        .map(|f| f.inv.items.clone())
                        .unwrap_or_default();
                    let Some(target_class) = resolve_craft_target_class(
                        &self.gameplay,
                        connection_id,
                        item_id,
                        Some(&remote_snapshot),
                    ) else {
                        return Ok(());
                    };
                    let crafted = net
                        .live
                        .container_inventories
                        .get_mut(&c_oid)
                        .and_then(|full| {
                            self.gameplay
                                .craft_item_in_inventory(connection_id, &mut full.inv, &target_class)
                        });
                    if crafted.is_some() {
                        let after = net
                            .live
                            .container_inventories
                            .get(&c_oid)
                            .map(|f| f.inv.items.clone())
                            .unwrap_or_default();
                        let world_time = self.world.clock().world_time_seconds();
                        send_remote_inventory_ui_delta(
                            net,
                            connection_id,
                            inventory_guid,
                            &remote_snapshot,
                            &after,
                            world_time,
                        );
                        sync_container_item_count_on_wire(
                            &self.world,
                            net,
                            rw_id,
                            c_oid,
                            connection_id,
                            world_time,
                        );
                        sync_player_state_to_net(net, &mut self.gameplay, connection_id, None);
                    }
                    return Ok(());
                }

                // Stage 88.54: unknown/missing blueprint and un-unlocked engram IDs
                // reject cleanly - never silently craft a Stone Pick. Stage 152-B:
                // accept physical blueprints, saved engram item IDs, and synthetic
                // unlocked engram IDs.
                let Some(target_class) =
                    resolve_craft_target_class(&self.gameplay, connection_id, item_id, None)
                else {
                    return Ok(());
                };
                let before = snapshot_inventory_items(&self.gameplay, connection_id);
                let xp_before = self
                    .gameplay
                    .players
                    .get(&connection_id)
                    .map(|p| p.status.experience_points)
                    .unwrap_or(0.0);
                if self
                    .gameplay
                    .craft_item_by_class(connection_id, &target_class)
                    .is_some()
                {
                    // `craft_item_by_class` already grants its crafting XP; only add
                    // through the ramped path if a future path didn't.
                    let xp_after = self
                        .gameplay
                        .players
                        .get(&connection_id)
                        .map(|p| p.status.experience_points)
                        .unwrap_or(0.0);
                    if xp_after <= xp_before {
                        let multiplier = self.gameplay.rules.xp_multiplier;
                        if let Some(p) = self.gameplay.players.get_mut(&connection_id) {
                            let ramp = ark_gameplay::status::XpRamp::stock_player(
                                p.status.character_level().max(1) as usize,
                            );
                            let _ = p.status.add_experience(2.0 * multiplier, &ramp);
                        }
                    }
                    let world_time = self.world.clock().world_time_seconds();
                    send_inventory_ui_delta(
                        net,
                        &self.gameplay,
                        connection_id,
                        &before,
                        world_time,
                    );
                    sync_player_inventory_hud(net, &self.gameplay, connection_id);
                    sync_player_state_to_net(net, &mut self.gameplay, connection_id, None);
                    if let Some(g) = net.player_guids.get(&connection_id).copied() {
                        let _ = net.udp.net.replicate_actor_for_client(
                            connection_id,
                            g.player_state,
                            sim_now,
                        );
                    }
                }
            }
            PendingRpc::ServerRequestApplyEngramPoints {
                connection_id,
                engram_class_guid,
            } => {
                // Stage 88.54: unknown engram GUID rejects cleanly — never
                // silently unlock a Stone Hatchet.
                let Some(class_name) = net
                    .udp
                    .net
                    .guid_cache
                    .full_path(engram_class_guid)
                    .filter(|c| !c.trim().is_empty())
                else {
                    return Ok(());
                };
                // The wire arg is an `EngramEntry_*` class; store+replicate the item
                // Blueprint class it unlocks (`EngramItemBlueprints` is a PrimalItem array).
                let item_class = crate::gameplay_world::engram_entry_to_item_class(&class_name);
                if self.gameplay.unlock_engram(connection_id, &item_class)
                    && let Some(g) = net.player_guids.get(&connection_id).copied()
                {
                    let _ = net.udp.net.send_client_notify_unlocked_engram(
                        connection_id,
                        g.player_controller,
                        engram_class_guid,
                        false,
                    );
                    // Stage 149-D: immediately replicate updated EngramItemBlueprints +
                    // engram-point totals; persisted to `.arkprofile` on save/disconnect.
                    sync_player_state_to_net(net, &mut self.gameplay, connection_id, None);
                    let _ = net.udp.net.replicate_actor_for_client(
                        connection_id,
                        g.player_state,
                        sim_now,
                    );
                }
            }
            PendingRpc::ServerRequestInventoryUseItem {
                connection_id,
                item_id1,
                item_id2,
                ..
            } => {
                let item_id = combine_item_id(item_id1, item_id2);
                // Stage 147C: hotbar slot presses arrive as `ServerRequestInventoryUseItem`
                // (not `ServerEquipPawnItem`). A weapon item toggles equip: pressing the
                // slot of the already-equipped weapon unequips it (clearing `CurrentWeapon`
                // handle 90); otherwise the real `AShooterWeapon` actor is spawned.
                // Only non-weapons fall through to the consumable eat/drink path below.
                let item_clone = self
                    .gameplay
                    .players
                    .get(&connection_id)
                    .and_then(|p| p.inventory.items.iter().find(|it| it.id == item_id).cloned());
                let is_weapon = item_clone
                    .as_ref()
                    .is_some_and(|it| net.resolve_weapon_template(&it.class_name).is_some());
                if is_weapon {
                    if let Some(item) = item_clone {
                        let world_time = self.world.clock().world_time_seconds();
                        let currently_equipped = self
                            .gameplay
                            .players
                            .get(&connection_id)
                            .is_some_and(|p| p.equipped_item_id == Some(item_id));
                        let recently_closed_inv = net
                            .last_inv_close_time
                            .get(&connection_id)
                            .is_some_and(|&t| (sim_now - t) < 2.0);
                        if currently_equipped && recently_closed_inv {
                            // Closing the inventory UI automatically re-sends
                            // `ServerRequestInventoryUseItem` to restore the active weapon;
                            // keep it equipped instead of treating it as a manual toggle-off.
                        } else if currently_equipped {
                            if let Some(p) = self.gameplay.players.get_mut(&connection_id) {
                                p.equipped_item_id = None;
                            }
                            // Manual toggle-off returns to bare fists (stock `WeapFists_C`),
                            // never an invalid `CurrentWeapon`.
                            net.equip_player_fists(connection_id, world_time);
                        } else {
                            if let Some(p) = self.gameplay.players.get_mut(&connection_id) {
                                p.equipped_item_id = Some(item_id);
                            }
                            let reserve = self
                                .gameplay
                                .reserve_ammo_for_weapon(connection_id, &item.class_name);
                            let _ = net.equip_player_weapon_with_ammo(
                                connection_id,
                                &item,
                                reserve,
                                world_time,
                            );
                            sync_contract_loaded_on_equip(net, &self.gameplay, connection_id, &item.class_name);
                        }
                    }
                } else if let Some(item) = item_clone {
                    let class_name = item.class_name.clone();
                    let cooked_effect =
                        self.gameplay.resolve_consumable_deltas(&class_name).map(|d| ConsumableEffect {
                            health_delta: d[0],
                            stamina_delta: d[1],
                            torpor_delta: d[2],
                            food_delta: d[4],
                            water_delta: d[5],
                        });
                    if item_class_is_structure(&class_name) {
                        // Placement preview only: structure items are consumed by
                        // `ServerRequestPlaceStructure`, never by UseItem and never equipped.
                    } else if let Some(effect) = cooked_effect.or_else(|| consumable_effect_for_class(&class_name)) {
                        let before = snapshot_inventory_items(&self.gameplay, connection_id);
                        let world_time = self.world.clock().world_time_seconds();
                        let mut consumed = false;
                        if let Some(p) = self.gameplay.players.get_mut(&connection_id)
                            && let Some(pos) =
                                p.inventory.items.iter().position(|it| it.id == item_id)
                        {
                            let _ = p.status.modify_stat(
                                ark_gameplay::status::Stat::Torpidity,
                                effect.torpor_delta,
                                world_time,
                            );
                            let _ = p.status.modify_stat(
                                ark_gameplay::status::Stat::Health,
                                effect.health_delta,
                                world_time,
                            );
                            let _ = p.status.modify_stat(
                                ark_gameplay::status::Stat::Water,
                                effect.water_delta,
                                world_time,
                            );
                            let _ = p.status.modify_stat(
                                ark_gameplay::status::Stat::Food,
                                effect.food_delta,
                                world_time,
                            );
                            let _ = p.status.modify_stat(
                                ark_gameplay::status::Stat::Stamina,
                                effect.stamina_delta,
                                world_time,
                            );
                            if p.inventory.items[pos].quantity > 1 {
                                p.inventory.items[pos].quantity -= 1;
                            } else {
                                p.inventory.items.remove(pos);
                                p.hotbar_slots.remove(&item_id);
                                if p.equipped_item_id == Some(item_id) {
                                    p.equipped_item_id = None;
                                }
                            }
                            consumed = true;
                        }
                        if consumed {
                            send_inventory_ui_delta(
                                net,
                                &self.gameplay,
                                connection_id,
                                &before,
                                world_time,
                            );
                            sync_player_inventory_hud(net, &self.gameplay, connection_id);
                        }
                    } else if let Some(p) = self.gameplay.players.get_mut(&connection_id) {
                        p.equipped_item_id = Some(item_id);
                    }
                }
            }
            PendingRpc::ServerRequestLevelUp {
                connection_id,
                stat_index,
                ..
            } => {
                let mut leveled_up = false;
                if let Some(p) = self.gameplay.players.get_mut(&connection_id)
                    && let Some(&stat) = ark_gameplay::status::Stat::ALL.get(stat_index as usize)
                {
                    // Stage 88.54: the player's actual level drives the XP ramp.
                    let ramp = ark_gameplay::status::XpRamp::stock_player(
                        p.status.character_level().max(1) as usize,
                    );
                    if p.status
                        .apply_level_up(stat, &ramp, &self.gameplay.rules.stat_multipliers)
                    {
                        let new_level = p.status.character_level();
                        p.engram_points_remaining +=
                            crate::gameplay_world::engram_points_gain_for_level(new_level);
                        net.sync_player_status(connection_id, &p.status, p.inventory.total_weight());
                        leveled_up = true;
                    }
                }
                if leveled_up {
                    sync_player_state_to_net(net, &mut self.gameplay, connection_id, None);
                }
            }
            PendingRpc::ServerMultiUse {
                connection_id,
                target_guid,
                use_index,
            } => {
                // Stage 147: Pressing `F` (`TryAccessInventory`) on a container or tamed dino
                // sends `ServerMultiUse(ForObject = UPrimalInventoryComponent*, UseIndex = 0)`.
                // Handle inventory subobject targets directly: reply `ClientDoMultiUse(inv_guid, use_index)`
                // (which calls `UPrimalInventoryComponent::ClientMultiUse -> AShooterHUD::ShowInventory`)
                // and stream the hydrated remote inventory snapshot.
                if let Some(&inv_owner_world) = net.inv_guid_to_world.get(&target_guid) {
                    eprintln!(
                        "net: ServerMultiUse cid={connection_id} inv_guid={target_guid:?} owner_oid={} use_index={use_index} -> OpenRemoteInventory",
                        inv_owner_world.index
                    );
                    let inv_oid = crate::net_bridge::find_actor_inventory_subobject(
                        &self.world,
                        inv_owner_world,
                    )
                    .map(|(oid, _, _)| oid)
                    .unwrap_or(inv_owner_world);
                    net.live.open_remote_inventories.insert(connection_id, inv_oid);
                    if let Some(g) = net.player_guids.get(&connection_id).copied() {
                        let _ = net.send_stock_client_rpc(
                            connection_id,
                            g.player_controller,
                            "ShooterPlayerController",
                            "ClientDoMultiUse",
                            &[PropValue::Object(target_guid), PropValue::Int32(use_index)],
                        );
                    }
                    self.send_full_inventory_snapshot(connection_id, target_guid, false);
                    self.send_full_inventory_snapshot(connection_id, target_guid, true);
                    return Ok(());
                }
                // Stage 88.54: honor the exact `use_index`. Blueprint/mod targets
                // run `BPTryMultiUse` first through `BpRpcBridge`; native actions
                // (open inventory, ride, toggle, pickup) execute on the outcome.
                // Unknown/disabled indexes are dropped — never a melee swing.
                let Some(target_world) = net.net_guid_to_world.get(&target_guid).copied() else {
                    // Stage 150-A: `E` ground/bush gather — no structure/dino
                    // target in reach, so the press harvests the nearest cooked
                    // foliage node (berries/fiber/stone + XP + stamina + weight),
                    // replicating each granted item like a melee harvest.
                    let before_inv = snapshot_inventory_items(&self.gameplay, connection_id);
                    let outcome = self.gameplay.gather_foliage(&self.world, connection_id);
                    if let MeleeHarvestOutcome::Harvested { .. } = outcome {
                        let world_time = self.world.clock().world_time_seconds();
                        if let Some(p) = self.gameplay.players.get(&connection_id) {
                            net.sync_player_status(
                                connection_id,
                                &p.status,
                                p.inventory.total_weight(),
                            );
                        }
                        send_inventory_ui_delta(
                            net,
                            &self.gameplay,
                            connection_id,
                            &before_inv,
                            world_time,
                        );
                    }
                    return Ok(());
                };
                let Some(player_world) = self
                    .gameplay
                    .players
                    .get(&connection_id)
                    .map(|p| p.world_pawn_id)
                else {
                    return Ok(());
                };
                let result = net.live.bp.execute_multi_use(
                    &self.world,
                    &mut self.gameplay.bp_host,
                    player_world,
                    target_world,
                    use_index,
                );
                eprintln!(
                    "net: ServerMultiUse cid={connection_id} actor_guid={target_guid:?} oid={} use_index={use_index} -> {:?}",
                    target_world.index,
                    result.outcome
                );
                for note in &result.notifications {
                    net.live.outbound.push_back((
                        connection_id,
                        crate::live_world_sync::OutboundClientEvent::BpNotification(note.clone()),
                    ));
                }
                let mut deferred_open_inv: Option<NetworkGuid> = None;
                if let crate::bp_rpc_bridge::MultiUseOutcome::NativeHandled { action, .. } =
                    &result.outcome
                {
                    match action.as_str() {
                            "OpenInventory" => {
                                // Deferred: the snapshot helper reborrows
                                // `self.network`, so it runs after `net` is done.
                                deferred_open_inv = net.world_to_inv_guid.get(&target_world).copied();
                                let inv_oid = crate::net_bridge::find_actor_inventory_subobject(
                                    &self.world,
                                    target_world,
                                )
                                .map(|(oid, _, _)| oid)
                                .unwrap_or(target_world);
                                net.live.open_remote_inventories.insert(connection_id, inv_oid);
                            }
                            "RideDino" => {
                                if self
                                    .gameplay
                                    .dino_stubs
                                    .get(&target_world)
                                    .is_some_and(|d| d.is_tamed)
                                    && self.gameplay.mount_dino(
                                        &mut self.world,
                                        connection_id,
                                        target_world,
                                        target_guid,
                                    )
                                {
                                    net.apply_dino_mount(connection_id, target_guid, sim_now);
                                    net.sync_nearby_world_actors(&self.world, &self.gameplay);
                                }
                            }
                            "ToggleActivate" | "Pickup" => {
                                if let Some((sid, _)) = net
                                    .live
                                    .structure_world_ids
                                    .iter()
                                    .find(|(_, wid)| **wid == target_world)
                                {
                                    let sid = *sid;
                                    let pid = u64::from(connection_id.max(1));
                                    let events = {
                                        let (structures, tribes, world) = (
                                            &mut net.live.structures,
                                            &net.live.tribes,
                                            &mut net.live.structure_world,
                                        );
                                        if action == "ToggleActivate" {
                                            let current = structures.activated.get(&sid).copied().unwrap_or(false);
                                            structures.handle(
                                                crate::rpc_structures::StructureServerRpc::ToggleActivation {
                                                    player_id: pid,
                                                    structure_id: sid,
                                                    active: !current,
                                                },
                                                tribes,
                                                world,
                                                sim_now,
                                            )
                                        } else {
                                            structures.handle(
                                                crate::rpc_structures::StructureServerRpc::Pickup {
                                                    player_id: pid,
                                                    structure_id: sid,
                                                    at_time: sim_now,
                                                },
                                                tribes,
                                                world,
                                                sim_now,
                                            )
                                        }
                                    };
                                    let mut new_active: Option<bool> = None;
                                    for e in events {
                                        if let crate::rpc_structures::StructureClientEvent::ActivationToggled {
                                            active,
                                            ..
                                        } = &e
                                        {
                                            new_active = Some(*active);
                                        }
                                        net.live.outbound.push_back((
                                            connection_id,
                                            crate::live_world_sync::OutboundClientEvent::Structure(e),
                                        ));
                                    }
                                    if action == "ToggleActivate" {
                                        let is_door = net
                                            .udp
                                            .net
                                            .actors
                                            .get(&target_guid)
                                            .is_some_and(|a| a.class_name == "PrimalStructureDoor");
                                        if is_door {
                                            let cur_open = self
                                                .world
                                                .objects()
                                                .get_i8(target_world, self.world.names(), "DoorOpenState")
                                                .unwrap_or(0);
                                            let next_open: i8 = if cur_open == 0 { 1 } else { 0 };
                                            let pname = self.world.names_mut().intern("DoorOpenState");
                                            let pty = self.world.names_mut().intern("Int8Property");
                                            self.world.objects_mut().set_property(
                                                target_world,
                                                ue_archive::tagged::Property {
                                                    name: pname,
                                                    ty: pty,
                                                    size: 1,
                                                    index: 0,
                                                    tag: ue_archive::tagged::Tag::None,
                                                    value: vec![next_open as u8],
                                                },
                                            );
                                            net.udp.net.set_actor_property(
                                                target_guid,
                                                "DoorOpenState",
                                                PropValue::Int8(next_open),
                                            );
                                            let _ = net.udp.net.replicate_actor_for_client(
                                                connection_id,
                                                target_guid,
                                                sim_now,
                                            );
                                        } else if let Some(active) = new_active {
                                            net.udp.net.set_actor_property(
                                                target_guid,
                                                "bContainerActivated",
                                                PropValue::Bool(active),
                                            );
                                            let time_prop = if active {
                                                "LastActivatedTime"
                                            } else {
                                                "LastDeactivatedTime"
                                            };
                                            net.udp.net.set_actor_property(
                                                target_guid,
                                                time_prop,
                                                PropValue::Double(sim_now),
                                            );
                                            let _ = net.udp.net.replicate_actor_for_client(
                                                connection_id,
                                                target_guid,
                                                sim_now,
                                            );
                                        }
                                    }
                                }
                            }
                            _ => {}
                    }
                }
                crate::live_world_sync::emit_queued_client_events(net, connection_id, sim_now);
                if let Some(inv_guid) = deferred_open_inv {
                    if let Some(g) = self
                        .network
                        .as_ref()
                        .and_then(|n| n.player_guids.get(&connection_id).copied())
                        && let Some(ref mut net) = self.network
                    {
                        let _ = net.send_stock_client_rpc(
                            connection_id,
                            g.player_controller,
                            "ShooterPlayerController",
                            "ClientDoMultiUse",
                            &[PropValue::Object(inv_guid), PropValue::Int32(0)],
                        );
                    }
                    self.send_full_inventory_snapshot(connection_id, inv_guid, false);
                    self.send_full_inventory_snapshot(connection_id, inv_guid, true);
                }
            }
            PendingRpc::ServerStartWeaponFire {
                connection_id,
                weapon_guid,
                alt_fire,
            }
            | PendingRpc::WeaponFire {
                connection_id,
                weapon_guid,
                alt_fire,
            } => {
                // Stage 88.54: route by the player's actually equipped weapon.
                // Melee tools keep the authoritative harvest swing; ranged,
                // projectile, bola, grapple, thrown, explosive and C4 weapons
                // dispatch through `CombatRpcDispatcher` and queue their
                // multicast/projectile events for nearby players.
                let (equipped_class, player_loc, player_rot, status_clone, player_name) = self
                    .gameplay
                    .players
                    .get(&connection_id)
                    .map(|p| {
                        let class = p
                            .equipped_item_id
                            .and_then(|id| p.inventory.items.iter().find(|it| it.id == id))
                            .map(|it| it.class_name.clone());
                        (
                            class,
                            p.movement.location,
                            p.movement.rotation,
                            p.status.clone(),
                            p.player_name.clone(),
                        )
                    })
                    .unwrap_or_else(|| {
                        (
                            None,
                            ark_movement::math::Vec3::ZERO,
                            ark_movement::math::Rotator::default(),
                            ark_gameplay::status::CharacterStatus::new(
                                ark_gameplay::status::StatusSpeciesDefaults::human_player(),
                                [0; ark_gameplay::status::STAT_COUNT],
                                false,
                                &ark_gameplay::status::StatMultipliers::official_defaults(),
                            ),
                            String::new(),
                        )
                    });
                let route = weapon_fire_route(equipped_class.as_deref(), alt_fire);
                if route == WeaponFireRoute::Melee {
                    let before_inv = snapshot_inventory_items(&self.gameplay, connection_id);
                    let outcome = self
                        .gameplay
                        .perform_melee_or_harvest(&mut self.world, connection_id);
                    let world_time = self.world.clock().world_time_seconds();
                    if let Some(p) = self.gameplay.players.get(&connection_id) {
                        net.sync_player_status(connection_id, &p.status, p.inventory.total_weight());
                    }
                    if let Some(g) = net.player_guids.get(&connection_id).copied() {
                        match outcome {
                            MeleeHarvestOutcome::HitDino { .. } => {
                                send_inventory_ui_delta(
                                    net,
                                    &self.gameplay,
                                    connection_id,
                                    &before_inv,
                                    world_time,
                                );
                                net.sync_nearby_world_actors(&self.world, &self.gameplay);
                            }
                            MeleeHarvestOutcome::Harvested { .. } => {
                                let _ = net.udp.net.send_client_rpc(
                                    connection_id,
                                    g.character,
                                    "ClientPlayHarvestAnim",
                                    &[],
                                );
                                send_inventory_ui_delta(
                                    net,
                                    &self.gameplay,
                                    connection_id,
                                    &before_inv,
                                    world_time,
                                );
                            }
                            MeleeHarvestOutcome::NoEffect => {}
                        }
                    }
                } else if equipped_class.as_deref().and_then(weapon_def_for_class).is_some() {
                    use crate::rpc_combat::CombatServerRpc;
                    // Stock fire split (decompile): `ServerStartFire`/`ServerStartWeaponFire`
                    // only STARTS firing (`StartFire` -> `HandleFiring`); projectile
                    // weapons spawn the authoritative shot in
                    // `ServerFireProjectile_Implementation` from the client's real
                    // origin/shoot-dir (clamped to the camera cache fed by
                    // `ServerUpdateCamera`). So here we register/refresh the real
                    // weapon + loaded-template damage type (tranq ONLY when the
                    // loaded class is tranq — never "any tranq in the bag") and
                    // reserve = quantity of the loaded class; projectile routes
                    // dispatch NO shot here (the ServerFireProjectile path does,
                    // exactly once). Aim for the legacy spawn fallbacks below
                    // comes from the camera cache, not movement rotation.
                    let pid = u64::from(connection_id.max(1));
                    let cam_state = net.connection_rpc_state(connection_id);
                    let (origin, direction) = match cam_state {
                        Some(st) if st.camera_location.is_some() || st.camera_pitch_and_yaw != 0 => {
                            let loc = st.camera_location.unwrap_or(NetVec3::ZERO);
                            let (pitch, yaw) = crate::combat_ammo::decode_camera_pitch_yaw(st.camera_pitch_and_yaw);
                            let dir = crate::combat_ammo::rotator_vector(
                                crate::combat_ammo::normalize_pitch_deg(pitch),
                                yaw,
                            );
                            (
                                ark_gameplay::Vec3::new(loc.x, loc.y, loc.z),
                                dir,
                            )
                        }
                        _ => {
                            let yaw = player_rot.yaw.to_radians();
                            let pitch = player_rot.pitch.to_radians();
                            (
                                ark_gameplay::Vec3::new(player_loc.x, player_loc.y, player_loc.z + 100.0),
                                ark_gameplay::Vec3::new(pitch.cos() * yaw.cos(), pitch.cos() * yaw.sin(), pitch.sin()),
                            )
                        }
                    };
                    let _ = (status_clone, player_name);
                    let pre_state = live_weapon_state(net, &self.gameplay, connection_id);
                    let weapon_changed = match (pre_state.as_ref(), net.live.combat.players.get(&pid)) {
                        (Some(st), Some(s)) => s.weapon.def.name != st.def.name,
                        (Some(_), None) => true,
                        _ => false,
                    };
                    let clip_before = pre_state.as_ref().map(|s| s.clip).unwrap_or(0);
                    let prepared = prepare_live_weapon_combatant(net, &self.gameplay, connection_id, origin);
                    let world_time = self.world.clock().world_time_seconds();
                    if let Some(state) = prepared.as_ref()
                        && weapon_changed
                    {
                        apply_equip_load(net, &mut self.gameplay, connection_id, state, world_time);
                    }
                    let loaded_class = prepared.as_ref().and_then(|s| s.loaded_class.clone());
                    let mode = prepared.as_ref().map(|s| s.mode).unwrap_or_default();
                    let battles_clip_before = net
                        .live
                        .combat
                        .players
                        .get(&pid)
                        .map(|s| s.weapon.loaded_ammo as i32)
                        .unwrap_or(clip_before);
                    let events = match route {
                        WeaponFireRoute::Hitscan => net
                            .live
                            .combat
                            .dispatch(CombatServerRpc::StartFire { player: pid }, sim_now),
                        WeaponFireRoute::Bola => {
                            let target = net.live.combat.players.iter()
                                .filter(|(id, s)| **id != pid && !s.combatant.dead)
                                .min_by_key(|(_, s)| {
                                    let d = s.combatant.position.dist(origin);
                                    d.to_bits()
                                })
                                .filter(|(_, s)| s.combatant.position.dist(origin) <= 3000.0)
                                .map(|(id, _)| *id);
                            match target {
                                Some(t) => net
                                    .live
                                    .combat
                                    .dispatch(CombatServerRpc::ThrowBola { attacker: pid, target: t }, sim_now),
                                None => net.live.combat.dispatch(
                                    CombatServerRpc::FireProjectile { player: pid, origin, direction },
                                    sim_now,
                                ),
                            }
                        }
                        WeaponFireRoute::Grapple => net.live.combat.dispatch(
                            CombatServerRpc::GrappleFire {
                                player: pid,
                                anchor: ark_gameplay::Vec3::new(origin.x + direction.x * 2000.0, origin.y + direction.y * 2000.0, origin.z + direction.z * 2000.0),
                            },
                            sim_now,
                        ),
                        WeaponFireRoute::PlaceC4 if alt_fire => {
                            match net.live.combat.charges.iter().filter(|c| c.owner == pid).map(|c| c.id).min() {
                                Some(charge_id) => net.live.combat.dispatch(
                                    CombatServerRpc::DetonateC4 { player: pid, charge_id },
                                    sim_now,
                                ),
                                None => {
                                    let charge_id = (sim_now * 1_000_000.0) as u64 ^ u64::from(connection_id);
                                    let pos = ark_gameplay::Vec3::new(origin.x + direction.x * 200.0, origin.y + direction.y * 200.0, origin.z + direction.z * 200.0);
                                    net.live.combat.dispatch(
                                        CombatServerRpc::PlaceC4 { player: pid, charge_id, pos },
                                        sim_now,
                                    )
                                }
                            }
                        }
                        WeaponFireRoute::PlaceC4 => {
                            let charge_id = (sim_now * 1_000_000.0) as u64 ^ u64::from(connection_id);
                            let pos = ark_gameplay::Vec3::new(origin.x + direction.x * 200.0, origin.y + direction.y * 200.0, origin.z + direction.z * 200.0);
                            net.live.combat.dispatch(
                                CombatServerRpc::PlaceC4 { player: pid, charge_id, pos },
                                sim_now,
                            )
                        }
                        // Projectile/thrown/explosive: stock spawns the shot only in
                        // ServerFireProjectile(_Ex) with the client's real aim —
                        // dispatching here too would double-fire and double-consume.
                        _ => {
                            if let Some(s) = net.live.combat.players.get_mut(&pid) {
                                s.firing = true;
                            }
                            eprintln!(
                                "combat: start-fire cid={connection_id} weapon={} clip={battles_clip_before} loaded={loaded_class:?} (shot via ServerFireProjectile)",
                                prepared.as_ref().map(|s| s.weapon_class.as_str()).unwrap_or("?")
                            );
                            Vec::new()
                        }
                    };
                    // Inventory consume for the routes dispatched HERE (stock
                    // `UseAmmo` -> `ConsumeAmmoItem` when `bConsumeAmmoOnUseAmmo`):
                    // the real stack of the loaded class shrinks by the clip spent.
                    // Consume-on-reload weapons shrink at reload completion instead
                    // (see `reconcile_finished_reloads`).
                    {
                        let clip_after = net
                            .live
                            .combat
                            .players
                            .get(&pid)
                            .map(|s| s.weapon.loaded_ammo as i32)
                            .unwrap_or(battles_clip_before);
                        let spent = (battles_clip_before - clip_after).max(0) as u32;
                        if route == WeaponFireRoute::Hitscan
                            && spent > 0
                            && mode.consume_item_on_shot()
                            && let Some(class) = loaded_class.as_deref()
                        {
                            consume_gameplay_ammo(net, &mut self.gameplay, connection_id, class, spent, world_time);
                        } else if route == WeaponFireRoute::Bola
                            && events.iter().any(|e| matches!(
                                e,
                                crate::rpc_combat::CombatClientEvent::BuffApplied { .. }
                                    | crate::rpc_combat::CombatClientEvent::ProjectileSpawned { .. }
                            ))
                            && let Some(wclass) = prepared.as_ref().map(|s| s.weapon_class.clone())
                        {
                            // A thrown bola IS the ammo: stock consumes the bola item.
                            consume_gameplay_ammo(net, &mut self.gameplay, connection_id, &wclass, 1, world_time);
                        } else if route == WeaponFireRoute::Grapple
                            && spent > 0
                            && mode.consume_item_on_shot()
                            && let Some(class) = loaded_class.as_deref()
                        {
                            consume_gameplay_ammo(net, &mut self.gameplay, connection_id, class, spent, world_time);
                        }
                        if spent > 0 {
                            eprintln!(
                                "combat: fire cid={connection_id} route={route:?} spent={spent} clip={clip_after} loaded={loaded_class:?}"
                            );
                        }
                    }
                    for e in events {
                        net.live.outbound.push_back((
                            connection_id,
                            crate::live_world_sync::OutboundClientEvent::Combat(e),
                        ));
                    }
                    crate::live_world_sync::emit_queued_client_events(net, connection_id, sim_now);
                }
                // Stage 150-A + ammo parity: replicate the weapon's real ammo
                // state — `CurrentAmmo` is the RESERVE (inventory quantity of
                // the loaded template class, `RefreshAmmoItemQuantity`),
                // `CurrentAmmoInClip` is the clip. Writing the clip into both
                // desyncs the client's HUD reserve and its reload logic.
                {
                    let pid = u64::from(connection_id.max(1));
                    let (clip, reserve) = match live_weapon_state(net, &self.gameplay, connection_id) {
                        Some(st) if route != WeaponFireRoute::Melee => {
                            let reserve = st
                                .loaded_class
                                .as_deref()
                                .map(|c| {
                                    self.gameplay
                                        .players
                                        .get(&connection_id)
                                        .map(|p| crate::combat_ammo::quantity_of_ammo_class(&p.inventory.items, c) as i32)
                                        .unwrap_or(0)
                                })
                                .unwrap_or(0);
                            (st.clip, reserve)
                        }
                        _ => (
                            net.live
                                .combat
                                .players
                                .get(&pid)
                                .map(|s| s.weapon.loaded_ammo as i32)
                                .unwrap_or(1),
                            0,
                        ),
                    };
                    set_weapon_ammo_props(
                        net,
                        connection_id,
                        Some(weapon_guid),
                        clip,
                        reserve,
                        Some(route != WeaponFireRoute::Melee),
                    );
                }
            }
            PendingRpc::WeaponStopFire {
                connection_id,
                weapon_guid,
                alt_fire: _,
            } => {
                // A release already in flight for a retired weapon must never
                // cancel firing on its replacement.
                if weapon_guid != NetworkGuid::INVALID && net.player_weapon_guids.get(&connection_id)
                    .is_some_and(|current| *current != weapon_guid) {
                    return Ok(());
                }
                // Stage 150-A: release held fire — stop the combat dispatcher's
                // firing state (ranged) and clear loop-simulation on the weapon.
                let pid = u64::from(connection_id.max(1));
                if net.live.combat.players.contains_key(&pid) {
                    let events = net
                        .live
                        .combat
                        .dispatch(crate::rpc_combat::CombatServerRpc::StopFire { player: pid }, sim_now);
                    for e in events {
                        net.live.outbound.push_back((
                            connection_id,
                            crate::live_world_sync::OutboundClientEvent::Combat(e),
                        ));
                    }
                    crate::live_world_sync::emit_queued_client_events(net, connection_id, sim_now);
                }
                let ammo_guid = if weapon_guid != NetworkGuid::INVALID {
                    weapon_guid
                } else {
                    net.player_weapon_guids
                        .get(&connection_id)
                        .copied()
                        .unwrap_or(NetworkGuid::INVALID)
                };
                let _ = ammo_guid;
                let clip = net
                    .live
                    .combat
                    .players
                    .get(&pid)
                    .map(|s| s.weapon.loaded_ammo as i32)
                    .unwrap_or(0);
                let reserve = live_weapon_state(net, &self.gameplay, connection_id)
                    .map(|st| st.reserve_qty as i32)
                    .unwrap_or(0);
                set_weapon_ammo_props(net, connection_id, Some(weapon_guid), clip, reserve, Some(false));
            }
            PendingRpc::WeaponReload {
                connection_id,
                weapon_guid,
            } => {
                // Stock `ServerStartReload` -> `StartReload` -> timer ->
                // `ReloadWeapon`: clip fills from the LOADED class reserve; on
                // consume-on-reload weapons the take leaves the real stack at
                // completion (`reconcile_finished_reloads`). Never a sum over
                // all ammo types in the bag.
                let _started = start_tracked_reload(net, &self.gameplay, connection_id, sim_now);
                let clip = net
                    .live
                    .combat
                    .players
                    .get(&u64::from(connection_id.max(1)))
                    .map(|s| s.weapon.loaded_ammo as i32)
                    .unwrap_or(0);
                let reserve = live_weapon_state(net, &self.gameplay, connection_id)
                    .map(|st| st.reserve_qty as i32)
                    .unwrap_or(0);
                set_weapon_ammo_props(net, connection_id, Some(weapon_guid), clip, reserve, Some(false));
            }
            PendingRpc::WeaponSecondaryAction {
                connection_id,
                weapon_guid,
            }
            | PendingRpc::WeaponSecondaryStop {
                connection_id,
                weapon_guid,
            } => {
                // Stock AShooterWeapon::ServerStartSecondaryAction_Implementation
                // calls StartSecondaryAction() and the Stop twin calls
                // StopSecondaryAction() (base: event only) — never alt-fire
                // (that was the old misroute through WeaponFire/WeaponStopFire).
                // Mounted dino attacks go through ServerRequestAttack, already
                // wired elsewhere; a mounted player's secondary action is the
                // weapon's own virtual, logged but not alt-fired here.
                // (`bSecondaryActionStopsFire` -> StopFire is not fact-wired yet.)
                // Start and Stop share the issuer check; both are base no-ops.
                let expected = net.player_weapon_guids.get(&connection_id).copied();
                let issuer_ok = match expected {
                    Some(exp) => weapon_guid == NetworkGuid::INVALID || weapon_guid == exp,
                    None => true,
                };
                let mounted = self
                    .gameplay
                    .players
                    .get(&connection_id)
                    .is_some_and(|p| p.mounted_dino.is_some());
                if !issuer_ok {
                    eprintln!(
                        "net: dropping weapon secondary action cid={connection_id} \
                         weapon_guid={weapon_guid:?} != equipped {expected:?} (issuer check)"
                    );
                } else if mounted {
                    eprintln!(
                        "net: weapon secondary action cid={connection_id} while mounted \
                         (stock StartSecondaryAction semantics; no alt-fire, dino \
                         attacks use ServerRequestAttack)"
                    );
                }
                // Issuer-valid, unmounted: stock base semantics are event/no-op.
            }
            PendingRpc::ServerRequestPlaceStructure {
                connection_id,
                build_location,
                build_rotation,
                item_id1,
                item_id2,
                snapped,
                ..
            } => {
                let item_id = combine_item_id(item_id1, item_id2);
                handle_place_structure_rpc(
                    net,
                    &mut self.gameplay,
                    &mut self.world,
                    &self.physics,
                    connection_id,
                    build_location,
                    build_rotation,
                    item_id,
                    snapped,
                );
            }
            PendingRpc::ServerCheatCommand {
                connection_id,
                command,
            } => {
                // Console drivers may send the verbatim `cheat <cmd>` string;
                // stock clients strip the prefix before ServerCheat.
                let command = {
                    let t = command.trim();
                    if t.len() > 6 && t[..6].eq_ignore_ascii_case("cheat ") {
                        t[6..].trim_start()
                    } else {
                        t
                    }
                };
                let mut parts = command.split_whitespace();
                let verb = parts.next().unwrap_or("").to_ascii_lowercase();
                match verb.as_str() {
                    // OpenARK payload capability probe (`arkmods hello|cap|have ...`):
                    // accept cleanly and remember the client for handover reconnects.
                    "arkmods" => {
                        if let Some(p) = self.gameplay.players.get_mut(&connection_id) {
                            p.arkmods_capable = true;
                        }
                    }
                    "saveworld" => {
                        let _ = net;
                        self.persist_world_and_profiles_to_disk();
                    }
                    "openarkaction" => {
                        let sub = parts.next().unwrap_or("").to_ascii_lowercase();
                        let arg = parts.next().unwrap_or("");
                        match sub.as_str() {
                            "harvest" | "attack" => {
                                let outcome = self
                                    .gameplay
                                    .perform_melee_or_harvest(&mut self.world, connection_id);
                                let world_time = self.world.clock().world_time_seconds();
                                if let Some(g) = net.player_guids.get(&connection_id).copied() {
                                    match outcome {
                                        MeleeHarvestOutcome::HitDino { loot_added, .. } => {
                                            for it in loot_added {
                                                if let Some(info) = net.build_item_net_info(&it, None, world_time) {
                                                    let _ = net.udp.net.send_client_add_actor_item(
                                                        connection_id,
                                                        g.player_controller,
                                                        g.inventory_component,
                                                        info,
                                                        false,
                                                        true,
                                                    );
                                                }
                                            }
                                            net.sync_nearby_world_actors(&self.world, &self.gameplay);
                                        }
                                        MeleeHarvestOutcome::Harvested { items_added } => {
                                            for it in items_added {
                                                if let Some(info) = net.build_item_net_info(&it, None, world_time) {
                                                    let _ = net.udp.net.send_client_add_actor_item(
                                                        connection_id,
                                                        g.player_controller,
                                                        g.inventory_component,
                                                        info,
                                                        false,
                                                        true,
                                                    );
                                                }
                                            }
                                        }
                                        MeleeHarvestOutcome::NoEffect => {}
                                    }
                                }
                            }
                            "craft" => {
                                let cls = if arg.is_empty() {
                                    "PrimalItem_WeaponStoneHatchet_C"
                                } else {
                                    arg
                                };
                                let world_time = self.world.clock().world_time_seconds();
                                if let Some(outcome) =
                                    self.gameplay.craft_item_by_class(connection_id, cls)
                                    && let Some(g) = net.player_guids.get(&connection_id).copied()
                                {
                                    for (uid, new_qty) in outcome.consumed_updates {
                                        let (u1, u2) = split_item_id(uid);
                                        let _ = net.udp.net.send_client_update_item_quantity(
                                            connection_id,
                                            g.player_controller,
                                            g.inventory_component,
                                            u1,
                                            u2,
                                            new_qty as i32,
                                        );
                                    }
                                    if let Some(info) =
                                        net.build_item_net_info(&outcome.crafted_item, None, world_time)
                                    {
                                        let _ = net.udp.net.send_client_add_actor_item(
                                            connection_id,
                                            g.player_controller,
                                            g.inventory_component,
                                            info,
                                            false,
                                            true,
                                        );
                                    }
                                }
                            }
                            "feed" => {
                                // Rig stands in for the inventory drag a scripted
                                // client cannot perform: move up to <qty> food
                                // (same herbivore/carnivore classifier as the
                                // unconscious-feeding tick) from the caller's bag
                                // into the KO'd dino they knocked out. The feeding
                                // and taming tick itself is the real code path.
                                let want: u32 = arg.parse().unwrap_or(30);
                                let world_time = self.world.clock().world_time_seconds();
                                let target_oid = self
                                    .gameplay
                                    .taming_progress
                                    .iter()
                                    .find(|(_, (_, tamer))| *tamer == connection_id)
                                    .map(|(&oid, _)| oid)
                                    .or_else(|| {
                                        self.gameplay.taming_progress.keys().next().copied()
                                    });
                                if let Some(oid) = target_oid {
                                    let cls_name = self
                                        .world
                                        .objects()
                                        .class_of(oid)
                                        .map(|r| self.world.names().resolve(r))
                                        .unwrap_or_default();
                                    let carnivore = self
                                        .gameplay
                                        .cdos
                                        .compile_species(&cls_name)
                                        .is_some_and(|c| c.b_is_carnivore);
                                    let is_food = |c: &str| {
                                        crate::cdo_compiler::name_has_token(c, "kibble")
                                            || if carnivore {
                                                crate::cdo_compiler::name_has_any_token(
                                                    c,
                                                    &["meat", "fish", "mutton"],
                                                )
                                            } else {
                                                crate::cdo_compiler::name_has_any_token(
                                                    c,
                                                    &[
                                                        "berry", "berries", "veggie", "crop", "savoroot",
                                                        "longrass", "rockarrot", "citronal",
                                                    ],
                                                )
                                            }
                                    };
                                    let c_oid = resolve_live_container_oid(&self.world, &net.live, oid);
                                    let has_container = c_oid
                                        .is_some_and(|c| net.live.container_inventories.contains_key(&c));
                                    if has_container {
                                        let before = snapshot_inventory_items(&self.gameplay, connection_id);
                                        let mut moved: Vec<ark_gameplay::inventory::PrimalItem> = Vec::new();
                                        let mut remaining = want;
                                        if let Some(p) = self.gameplay.players.get_mut(&connection_id) {
                                            let mut i = 0;
                                            while i < p.inventory.items.len() && remaining > 0 {
                                                if is_food(&p.inventory.items[i].class_name)
                                                    && p.inventory.items[i].quantity > 0
                                                {
                                                    let take = remaining.min(p.inventory.items[i].quantity);
                                                    let mut stack = p.inventory.items[i].clone();
                                                    stack.quantity = take;
                                                    moved.push(stack);
                                                    remaining -= take;
                                                    p.inventory.items[i].quantity -= take;
                                                    if p.inventory.items[i].quantity == 0 {
                                                        let gone = p.inventory.items.remove(i);
                                                        p.hotbar_slots.remove(&gone.id);
                                                        continue;
                                                    }
                                                }
                                                i += 1;
                                            }
                                        }
                                        let moved_total: u32 = moved.iter().map(|m| m.quantity).sum();
                                        if moved_total > 0 {
                                            if let Some(c_oid) = c_oid
                                                && let Some(full) =
                                                    net.live.container_inventories.get_mut(&c_oid)
                                            {
                                                for stack in &moved {
                                                    if let Some(existing) = full
                                                        .inv
                                                        .items
                                                        .iter_mut()
                                                        .find(|it| it.id == stack.id)
                                                    {
                                                        existing.quantity += stack.quantity;
                                                    } else {
                                                        full.inv.items.push(stack.clone());
                                                    }
                                                }
                                            }
                                            send_inventory_ui_delta(
                                                net,
                                                &self.gameplay,
                                                connection_id,
                                                &before,
                                                world_time,
                                            );
                                            sync_player_inventory_hud(net, &self.gameplay, connection_id);
                                            if let Some(g) = net.player_guids.get(&connection_id).copied()
                                                && let Some(&inv_guid) = net.world_to_inv_guid.get(&oid)
                                            {
                                                for stack in &moved {
                                                    if let Some(info) =
                                                        net.build_item_net_info(stack, None, world_time)
                                                    {
                                                        let _ = net.udp.net.send_client_add_actor_item(
                                                            connection_id,
                                                            g.player_controller,
                                                            inv_guid,
                                                            info,
                                                            false,
                                                            false,
                                                        );
                                                    }
                                                }
                                            }
                                            eprintln!(
                                                "combat: feed cid={connection_id} dino={oid:?} class={cls_name} carnivore={carnivore} moved={moved_total}"
                                            );
                                        } else {
                                            eprintln!(
                                                "combat: feed cid={connection_id} no matching food in bag (carnivore={carnivore})"
                                            );
                                        }
                                    } else {
                                        eprintln!("combat: feed cid={connection_id} dino {oid:?} has no live container");
                                    }
                                } else {
                                    eprintln!("combat: feed cid={connection_id} no KO'd dino being tamed");
                                }
                            }
                            "engram" => {
                                let cls = if arg.is_empty() {
                                    "PrimalItem_WeaponStoneHatchet_C"
                                } else {
                                    arg
                                };
                                if self.gameplay.unlock_engram(connection_id, cls)
                                    && let Some(g) = net.player_guids.get(&connection_id).copied()
                                    && let Some(cls_guid) = net.resolve_blueprint_class_guid(cls)
                                {
                                    let _ = net.udp.net.send_client_notify_unlocked_engram(
                                        connection_id,
                                        g.player_controller,
                                        cls_guid,
                                        false,
                                    );
                                    sync_player_state_to_net(
                                        net,
                                        &mut self.gameplay,
                                        connection_id,
                                        None,
                                    );
                                    let _ = net.udp.net.replicate_actor_for_client(
                                        connection_id,
                                        g.player_state,
                                        sim_now,
                                    );
                                }
                            }
                            "build" => {
                                let cls = if arg.is_empty() {
                                    "Campfire_C"
                                } else {
                                    arg
                                };
                                if self
                                    .gameplay
                                    .place_structure(
                                        &mut self.world,
                                        &self.physics,
                                        connection_id,
                                        cls,
                                        [0.0; 3],
                                        [0.0; 3],
                                        None,
                                        false,
                                    )
                                    .is_some()
                                {
                                    net.sync_nearby_world_actors(&self.world, &self.gameplay);
                                }
                            }
                            "tribe" => {
                                let sub2 = arg.to_ascii_lowercase();
                                let rest: String = parts.collect::<Vec<_>>().join(" ");
                                match sub2.as_str() {
                                    "create" => {
                                        let tname = if rest.is_empty() { "OpenARK" } else { rest.as_str() };
                                        if let Some((tid, final_name)) = self.gameplay.create_tribe(
                                            &mut self.world,
                                            connection_id,
                                            tname,
                                            &self.launch.map_name,
                                        ) {
                                            net.sync_player_tribe(connection_id, tid, &final_name, connection_id);
                                            net.sync_nearby_world_actors(&self.world, &self.gameplay);
                                        }
                                    }
                                    "join" => {
                                        let tid_opt = if rest.is_empty() {
                                            self.gameplay.tribes.tribes.keys().next().copied()
                                        } else {
                                            self.gameplay.find_tribe_by_name(&rest)
                                        };
                                        if let Some(tid) = tid_opt
                                            && let Some((tid, final_name)) =
                                                self.gameplay.join_tribe(&mut self.world, connection_id, tid)
                                        {
                                            let owner_id = self
                                                .gameplay
                                                .tribe_files
                                                .get(&tid)
                                                .and_then(|tf| tf.owner_player_data_id())
                                                .unwrap_or(1);
                                            net.sync_player_tribe(connection_id, tid, &final_name, owner_id);
                                            net.sync_nearby_world_actors(&self.world, &self.gameplay);
                                        }
                                    }
                                    "leave" => {
                                        if let Some(team) = self.gameplay.leave_tribe(&mut self.world, connection_id) {
                                            net.sync_player_tribe(connection_id, team, "", 0);
                                        }
                                    }
                                    _ => {}
                                }
                            }
                            "tame" => {
                                let name_opt = (!arg.is_empty()).then_some(arg);
                                if self
                                    .gameplay
                                    .tame_dino(&mut self.world, &self.physics, connection_id, None, name_opt)
                                    .is_some()
                                {
                                    net.sync_nearby_world_actors(&self.world, &self.gameplay);
                                }
                            }
                            "ride" => {
                                let team = self
                                    .gameplay
                                    .players
                                    .get(&connection_id)
                                    .map(|p| p.targeting_team)
                                    .unwrap_or(0);
                                let tamed_id = self
                                    .gameplay
                                    .dino_stubs
                                    .iter()
                                    .find(|(_, d)| {
                                        d.is_tamed
                                            && d.team
                                                == ark_ai::perception::TargetingTeam::Tribe(
                                                    team as u32,
                                                )
                                    })
                                    .map(|(&id, _)| id);
                                if let Some(did) = tamed_id {
                                    net.sync_nearby_world_actors(&self.world, &self.gameplay);
                                    if let Some(&dguid) = net.world_to_net_guid.get(&did)
                                        && self.gameplay.mount_dino(&mut self.world, connection_id, did, dguid)
                                    {
                                        net.apply_dino_mount(connection_id, dguid, sim_now);
                                    }
                                }
                            }
                            "ridestep" => {
                                let dist = arg.parse::<f32>().unwrap_or(250.0);
                                if let Some((did, loc, rot)) =
                                    self.gameplay.ride_step(&mut self.world, &self.physics, connection_id, dist)
                                    && let Some(&dguid) = net.world_to_net_guid.get(&did)
                                {
                                    net.sync_actor_transform(dguid, loc, [0.0; 3], rot);
                                    // The possessed client's CMC is locally
                                    // authoritative for its pawn: force the
                                    // step onto it (transform replication
                                    // alone is smoothed back to the old spot).
                                    if let Some(&mguid) = net.world_to_move_guid.get(&did) {
                                        let _ = net.udp.net.send_subobject_client_rpc(
                                            connection_id,
                                            dguid,
                                            mguid,
                                            "ClientAdjustPosition",
                                            &[
                                                PropValue::Float(sim_now as f32),
                                                PropValue::Vector(NetVec3::new(
                                                    loc[0], loc[1], loc[2],
                                                )),
                                                PropValue::Vector(NetVec3::ZERO),
                                                PropValue::Object(NetworkGuid::INVALID),
                                                PropValue::Name(NetName::Hardcoded(0)),
                                                PropValue::Bool(false),
                                                PropValue::Bool(false),
                                                PropValue::Byte(1),
                                            ],
                                        );
                                    }
                                }
                            }
                            "dismount" => {
                                if let Some((_, dguid, dismount_pos)) =
                                    self.gameplay.dismount_dino(&mut self.world, &self.physics, connection_id)
                                {
                                    net.apply_dino_dismount(connection_id, dguid);
                                    if let Some(g) = net.player_guids.get(&connection_id).copied() {
                                        let _ = net.udp.net.send_subobject_client_rpc(
                                            connection_id,
                                            g.character,
                                            g.movement_component,
                                            "ClientAdjustPosition",
                                            &[
                                                PropValue::Float(sim_now as f32),
                                                PropValue::Vector(NetVec3::new(
                                                    dismount_pos[0],
                                                    dismount_pos[1],
                                                    dismount_pos[2],
                                                )),
                                                PropValue::Vector(NetVec3::ZERO),
                                                PropValue::Object(NetworkGuid::INVALID),
                                                PropValue::Name(NetName::Hardcoded(0)),
                                                PropValue::Bool(false),
                                                PropValue::Bool(false),
                                                PropValue::Byte(1),
                                            ],
                                        );
                                    }
                                }
                            }
                            "transfer_to" | "transfer_from" => {
                                let target_kind = arg.to_ascii_lowercase();
                                let world_id_opt = if target_kind == "dino" {
                                    let team = self
                                        .gameplay
                                        .players
                                        .get(&connection_id)
                                        .map(|p| p.targeting_team)
                                        .unwrap_or(0);
                                    self.gameplay
                                        .dino_stubs
                                        .iter()
                                        .find(|(_, d)| {
                                            d.is_tamed
                                                && d.team
                                                    == ark_ai::perception::TargetingTeam::Tribe(
                                                        team as u32,
                                                    )
                                        })
                                        .map(|(&id, _)| id)
                                } else {
                                    self.gameplay.structures.keys().next().copied()
                                };
                                if let Some(rw_id) = world_id_opt {
                                    net.sync_nearby_world_actors(&self.world, &self.gameplay);
                                    let remote_inv_guid = net
                                        .world_to_inv_guid
                                        .get(&rw_id)
                                        .copied()
                                        .unwrap_or(NetworkGuid::INVALID);
                                    let world_time = self.world.clock().world_time_seconds();
                                    if sub == "transfer_to" {
                                        let item_id_opt = self
                                            .gameplay
                                            .players
                                            .get(&connection_id)
                                            .and_then(|p| {
                                                p.inventory
                                                    .items
                                                    .iter()
                                                    .find(|it| !p.hotbar_slots.contains_key(&it.id))
                                                    .or_else(|| p.inventory.items.first())
                                                    .map(|it| it.id)
                                            });
                                        if let Some(iid) = item_id_opt
                                            && let Some(out) = self
                                                .gameplay
                                                .transfer_to_remote_inventory(connection_id, rw_id, iid, 2)
                                            && let Some(g) = net.player_guids.get(&connection_id).copied()
                                        {
                                            let (s1, s2) = split_item_id(out.source_item_id);
                                            if out.source_remaining_qty > 0 {
                                                let _ = net.udp.net.send_client_update_item_quantity(
                                                    connection_id,
                                                    g.player_controller,
                                                    g.inventory_component,
                                                    s1,
                                                    s2,
                                                    out.source_remaining_qty as i32,
                                                );
                                            } else {
                                                let _ = net.udp.net.send_client_remove_actor_item(
                                                    connection_id,
                                                    g.player_controller,
                                                    g.inventory_component,
                                                    s1,
                                                    s2,
                                                    false,
                                                );
                                            }
                                            if remote_inv_guid.is_valid()
                                                && let Some(info) = net.build_item_net_info(&out.moved_item, None, world_time)
                                            {
                                                let _ = net.udp.net.send_client_add_actor_item(
                                                    connection_id,
                                                    g.player_controller,
                                                    remote_inv_guid,
                                                    info,
                                                    false,
                                                    false,
                                                );
                                            }
                                        }
                                    } else {
                                        let item_id_opt = self
                                            .gameplay
                                            .inventories
                                            .get(&rw_id)
                                            .and_then(|inv| inv.items.first().map(|it| it.id));
                                        if let Some(iid) = item_id_opt
                                            && let Some(out) = self
                                                .gameplay
                                                .transfer_from_remote_inventory(connection_id, rw_id, iid, 1)
                                            && let Some(g) = net.player_guids.get(&connection_id).copied()
                                        {
                                            if remote_inv_guid.is_valid() {
                                                let (s1, s2) = split_item_id(out.source_item_id);
                                                if out.source_remaining_qty > 0 {
                                                    let _ = net.udp.net.send_client_update_item_quantity(
                                                        connection_id,
                                                        g.player_controller,
                                                        remote_inv_guid,
                                                        s1,
                                                        s2,
                                                        out.source_remaining_qty as i32,
                                                    );
                                                } else {
                                                    let _ = net.udp.net.send_client_remove_actor_item(
                                                        connection_id,
                                                        g.player_controller,
                                                        remote_inv_guid,
                                                        s1,
                                                        s2,
                                                        false,
                                                    );
                                                }
                                            }
                                            if let Some(mid) = out.dest_merged_item_id {
                                                let (m1, m2) = split_item_id(mid);
                                                let _ = net.udp.net.send_client_update_item_quantity(
                                                    connection_id,
                                                    g.player_controller,
                                                    g.inventory_component,
                                                    m1,
                                                    m2,
                                                    out.dest_new_qty as i32,
                                                );
                                            } else if let Some(info) = net.build_item_net_info(&out.moved_item, None, world_time) {
                                                let _ = net.udp.net.send_client_add_actor_item(
                                                    connection_id,
                                                    g.player_controller,
                                                    g.inventory_component,
                                                    info,
                                                    false,
                                                    true,
                                                );
                                            }
                                        }
                                    }
                                }
                            }
                            "say" => {
                                let mut words = Vec::new();
                                if !arg.is_empty() {
                                    words.push(arg);
                                }
                                words.extend(parts);
                                let message = words.join(" ");
                                if !message.is_empty() {
                                    let (sender, tribe_name, steam_id, team_id) = self
                                        .gameplay
                                        .players
                                        .get(&connection_id)
                                        .map(|p| {
                                            (
                                                p.player_name.clone(),
                                                p.tribe_name.clone(),
                                                p.steam_id,
                                                p.targeting_team,
                                            )
                                        })
                                        .unwrap_or_else(|| {
                                            (format!("Conn_{connection_id}"), String::new(), 0, 50_000)
                                        });
                                    net.udp.net.chat_log.push(format!("{sender}: {message}"));
                                    let now_world = self.world.clock().world_time_seconds();
                                    let targets: Vec<(u32, ark_server_net::netguid::NetworkGuid)> =
                                        net.player_guids
                                            .iter()
                                            .map(|(&cid, g)| (cid, g.player_controller))
                                            .collect();
                                    for (cid, pc_guid) in targets {
                                        let _ = net.udp.net.send_client_chat_message(
                                            cid,
                                            pc_guid,
                                            &sender,
                                            &sender,
                                            &tribe_name,
                                            connection_id,
                                            &message,
                                            team_id,
                                            now_world,
                                            0,
                                            &steam_id.to_string(),
                                        );
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    "forcetame" | "dotame"
                        if self
                            .gameplay
                            .tame_dino(&mut self.world, &self.physics, connection_id, None, None)
                            .is_some() =>
                    {
                        net.sync_nearby_world_actors(&self.world, &self.gameplay);
                    }
                    // `cheat SpawnDino <BlueprintPath> <Level>` /
                    // `cheat Summon <BlueprintPath>`: spawn a wild dino in
                    // front of the player and replicate it.
                    "spawndino" | "summon" => {
                        let path = parts.next().unwrap_or("").to_string();
                        let level: i32 = parts
                            .next()
                            .and_then(|a| a.parse::<f32>().ok())
                            .map(|f| f as i32)
                            .unwrap_or(1)
                            .max(1);
                        if !path.is_empty()
                            && self
                                .gameplay
                                .cheat_spawn_dino(
                                    &mut self.world,
                                    &self.physics,
                                    connection_id,
                                    &path,
                                    level,
                                )
                                .is_some()
                        {
                            net.sync_nearby_world_actors(&self.world, &self.gameplay);
                        }
                    }
                    // `cheat GiveItem <BlueprintPath> <Quantity> <Quality>
                    // <BlueprintFlag>`: add a fresh item to the player's
                    // inventory and replicate it.
                    "giveitem" => {
                        let path = parts.next().unwrap_or("").to_string();
                        let qty: u32 = parts
                            .next()
                            .and_then(|a| a.parse::<f32>().ok())
                            .map(|f| f.max(1.0) as u32)
                            .unwrap_or(1);
                        if !path.is_empty()
                            && let Some(item) =
                                self.gameplay.cheat_give_item(connection_id, &path, qty)
                            && let Some(g) = net.player_guids.get(&connection_id).copied()
                        {
                            let world_time = self.world.clock().world_time_seconds();
                            if let Some(info) = net.build_item_net_info(&item, None, world_time)
                            {
                                let _ = net.udp.net.send_client_add_actor_item(
                                    connection_id,
                                    g.player_controller,
                                    g.inventory_component,
                                    info,
                                    false,
                                    true,
                                );
                            }
                        }
                    }
                    _ => {}
                }
            }
            PendingRpc::ServerCreateNewTribe {
                connection_id,
                tribe_name,
            } => {
                if let Some((tid, final_name)) = self.gameplay.create_tribe(
                    &mut self.world,
                    connection_id,
                    &tribe_name,
                    &self.launch.map_name,
                ) {
                    net.sync_player_tribe(connection_id, tid, &final_name, connection_id);
                    net.sync_nearby_world_actors(&self.world, &self.gameplay);
                }
            }
            PendingRpc::ServerLeaveTribe { connection_id } => {
                if let Some(team) = self.gameplay.leave_tribe(&mut self.world, connection_id) {
                    net.sync_player_tribe(connection_id, team, "", 0);
                }
            }
            PendingRpc::ServerTransferToRemoteInventory {
                connection_id,
                inventory_guid,
                item_id1,
                item_id2,
                also_equip,
                requested_quantity,
            } => {
                let item_id = combine_item_id(item_id1, item_id2);
                if let Some(rw_id) = net.resolve_remote_inventory_world_id(inventory_guid) {
                    let inv_oid = resolve_live_container_oid(&self.world, &net.live, rw_id);
                    let transfer = if let Some(c_oid) = inv_oid {
                        transfer_player_to_live_container(
                            &mut self.gameplay,
                            &mut net.live,
                            connection_id,
                            c_oid,
                            item_id,
                            requested_quantity,
                        )
                    } else {
                        self.gameplay.transfer_to_remote_inventory(
                            connection_id,
                            rw_id,
                            item_id,
                            requested_quantity,
                        )
                    };
                    if let Some(out) = transfer
                        && let Some(g) = net.player_guids.get(&connection_id).copied()
                    {
                        let world_time = self.world.clock().world_time_seconds();
                        // Resolve owning actor `ObjectId` (in case `rw_id` is the inventory subobject).
                        let owner_actor_oid = if self.gameplay.dino_stubs.contains_key(&rw_id) {
                            Some(rw_id)
                        } else {
                            self.world
                                .objects()
                                .outer_of(rw_id)
                                .filter(|o| self.gameplay.dino_stubs.contains_key(o))
                        };
                        if let Some(dino_oid) = owner_actor_oid
                            && self
                                .gameplay
                                .dino_stubs
                                .get(&dino_oid)
                                .is_some_and(|s| !s.is_tamed)
                        {
                            self.gameplay
                                .taming_progress
                                .entry(dino_oid)
                                .and_modify(|e| e.1 = connection_id)
                                .or_insert((0.0, connection_id));
                        }
                        // Stock equip gate: ServerTransferToRemoteInventory(also_equip)
                        // -> ServerEquipToRemoteInventory -> ServerEquipItem ->
                        // CanEquipItem (mount_rules::can_equip_item, whole port).
                        // Saddle-specific guards from the same stock functions:
                        // (a) replacing a bCanBuildStructures saddle while structures
                        //     sit on the platform sends ClientFailedRemoveSaddle and
                        //     aborts the equip;
                        // (b) wrong-species / baby / wild saddles stay unequipped in
                        //     the dino's inventory (no SaddleArmor, no equip echo).
                        let mut saddle_equip_blocked = false;
                        let mut saddle_armor: Option<f32> = None;
                        if also_equip
                            && let Some(dino_oid) = owner_actor_oid
                            && crate::cdo_compiler::name_has_token(
                                &out.moved_item.class_name,
                                "saddle",
                            )
                        {
                            let item_facts = self
                                .gameplay
                                .item_cdos
                                .item_cdo_facts(&out.moved_item.class_name);
                            let species_class = self
                                .world
                                .objects()
                                .class_of(dino_oid)
                                .map(|c| self.world.names().resolve(c))
                                .unwrap_or_default();
                            let species = self.gameplay.world_cdos.species(&species_class);
                            let stub_team = self
                                .gameplay
                                .dino_stubs
                                .get(&dino_oid)
                                .map(|s| match s.team {
                                    ark_ai::perception::TargetingTeam::Tribe(n) => n as i32,
                                    ark_ai::perception::TargetingTeam::Wild(_) => 1,
                                })
                                .unwrap_or(1);
                            let targeting_team = self
                                .world
                                .objects()
                                .get_i32(dino_oid, self.world.names(), "TargetingTeam")
                                .unwrap_or(stub_team);
                            let is_baby = self
                                .world
                                .objects()
                                .get_f32(dino_oid, self.world.names(), "BabyAge")
                                .is_some_and(|age| age < 1.0);
                            let (owner_classes, owner_tags) = match &item_facts {
                                Some(f) => (
                                    f.equip_requires_owner_classes
                                        .as_ref()
                                        .map(|v| {
                                            v.iter().map(|(_, c)| c.clone()).collect::<Vec<_>>()
                                        }),
                                    f.equip_requires_owner_tags.clone(),
                                ),
                                // No cooked content: requirement arrays unknown —
                                // treat as unset (documented fallback; with content
                                // mounted the exact CDO arrays gate the equip).
                                None => (None, None),
                            };
                            let eq_type = item_facts
                                .as_ref()
                                .and_then(|f| f.my_equipment_type)
                                .unwrap_or(crate::mount_rules::EQUIP_DINO_SADDLE);
                            let item = crate::mount_rules::EquipItemFacts {
                                present: true,
                                actual_equipment_type: Some(eq_type),
                                my_equipment_type: Some(eq_type),
                                my_item_type: Some(
                                    item_facts
                                        .as_ref()
                                        .and_then(|f| f.item_type)
                                        .unwrap_or(crate::mount_rules::ITEM_TYPE_EQUIPMENT),
                                ),
                                b_allow_equpping_item: item_facts
                                    .as_ref()
                                    .map(|f| f.b_allow_equpping_item)
                                    .unwrap_or(true),
                                b_can_slot: item_facts.as_ref().map(|f| f.b_can_slot).unwrap_or(true),
                                b_is_blueprint: item_facts.as_ref().map(|f| f.b_is_blueprint).unwrap_or(false),
                                b_only_equip_when_unconscious: item_facts
                                    .as_ref()
                                    .map(|f| f.b_only_equip_when_unconscious)
                                    .unwrap_or(false),
                                has_weapon_template: item_facts
                                    .as_ref()
                                    .is_some_and(|f| f.weapon_template.is_some()),
                                weapon_as_equipment_allowed: false,
                                equipping_requires_engrams: item_facts
                                    .as_ref()
                                    .map(|f| f.equipping_requires_engrams)
                                    .unwrap_or(0),
                                equip_requires_owner_classes: owner_classes,
                                equip_requires_owner_tags: owner_tags,
                                ..Default::default()
                            };
                            let owner = crate::mount_rules::EquipOwnerFacts {
                                owner_present: true,
                                owner_targeting_team: targeting_team,
                                owner_b_allow_wild_dino_equipment: species
                                    .as_ref()
                                    .map(|s| s.b_allow_wild_dino_equipment)
                                    .unwrap_or(false),
                                owner_is_baby: is_baby,
                                owner_class_chain: vec![
                                    species_class.clone(),
                                    "APrimalDinoCharacter".to_string(),
                                    "APrimalCharacter".to_string(),
                                ],
                                owner_custom_tag: species
                                    .as_ref()
                                    .map(|s| s.custom_tag.clone())
                                    .unwrap_or_default(),
                                ..Default::default()
                            };
                            let inv = crate::mount_rules::InventoryEquipFacts {
                                can_equip_items: true,
                                equippable_item_types_contains: true,
                                ..Default::default()
                            };
                            // Content-less fallback: with no cooked CDO facts the
                            // requirement arrays are UNKNOWN (None in our fact
                            // model), not stock-empty. The port treats None as
                            // empty and would refuse every saddle, so the gate
                            // only binds when the merged CDO actually resolved
                            // requirement arrays. (With content mounted, the
                            // exact CDO arrays gate the equip — live-proven path.)
                            let reqs_unknown = item_facts.is_none()
                                || (item.equip_requires_owner_classes.is_none()
                                    && item.equip_requires_owner_tags.is_none());
                            let allowed = reqs_unknown
                                || crate::mount_rules::can_equip_item(
                                    &inv,
                                    &owner,
                                    &item,
                                    true,
                                    true,
                                );
                            // Failed-remove-saddle guard (stock transfer + equip fns).
                            let existing_platform_saddle = inv_oid.and_then(|c_oid| {
                                net.live.container_inventories.get(&c_oid).and_then(|full| {
                                    full.inv.equipped.iter().find(|it| {
                                        crate::cdo_compiler::name_has_token(
                                            &it.class_name,
                                            "saddle",
                                        ) && crate::cdo_compiler::name_has_token(
                                            &it.class_name,
                                            "platform",
                                        )
                                    })
                                })
                            });
                            if existing_platform_saddle.is_some()
                                && self.gameplay.platform_basing.based_count(dino_oid) > 0
                            {
                                let _ = net.udp.net.send_client_rpc(
                                    connection_id,
                                    g.player_controller,
                                    "ClientFailedRemoveSaddle",
                                    &[],
                                );
                                saddle_equip_blocked = true;
                            } else if !allowed {
                                saddle_equip_blocked = true;
                            } else {
                                let raw_stat = out.moved_item.stat_values
                                    [ark_gameplay::inventory::ItemStat::Armor.index()];
                                saddle_armor = Some(match &item_facts {
                                    Some(f) => crate::mount_rules::saddle_armor_value(f, raw_stat),
                                    // Measured generic-saddle chain (PrimalItem_Base
                                    // slot1 {0.2, 0.001} under SaddleGeneric {25}):
                                    // primitive = 25.0 exactly.
                                    None => crate::item_cdo::ItemStatScaling {
                                        initial_value_constant: Some(25.0),
                                        randomizer_range_multiplier: Some(0.2),
                                        state_modifier_scale: Some(0.001),
                                        ..Default::default()
                                    }
                                    .get_modifier(raw_stat),
                                });
                            }
                        }
                        let mut equipped_on_dino = false;
                        if also_equip
                            && !saddle_equip_blocked
                            && let Some(c_oid) = inv_oid
                            && (owner_actor_oid.is_some()
                                || crate::cdo_compiler::name_has_token(
                                    &out.moved_item.class_name,
                                    "saddle",
                                ))
                            && let Some(full) = net.live.container_inventories.get_mut(&c_oid)
                            && let Some(pos) = full
                                .inv
                                .items
                                .iter()
                                .position(|it| it.id == out.moved_item.id)
                        {
                            let mut saddle = full.inv.items.remove(pos);
                            saddle.quantity = 1;
                            full.inv.equipped.push(saddle);
                            equipped_on_dino = true;
                            if let Some(dino_oid) = owner_actor_oid {
                                let armor = saddle_armor.unwrap_or(25.0f32);
                                self.gameplay
                                    .dino_saddles
                                    .insert(dino_oid, out.moved_item.class_name.clone());
                                let pname = self.world.names_mut().intern("SaddleArmor");
                                let pty = self.world.names_mut().intern("FloatProperty");
                                self.world.objects_mut().set_property(
                                    dino_oid,
                                    ue_archive::tagged::Property {
                                        name: pname,
                                        ty: pty,
                                        size: 4,
                                        index: 0,
                                        tag: ue_archive::tagged::Tag::None,
                                        value: armor.to_le_bytes().to_vec(),
                                    },
                                );
                                if let Some((&did, _)) = net
                                    .live
                                    .dino_world_ids
                                    .iter()
                                    .find(|(_, wid)| **wid == dino_oid)
                                    && let Some(cs) = net.live.combat.players.get_mut(
                                        &(crate::live_world_sync::DINO_COMBATANT_ID_OFFSET + did),
                                    )
                                {
                                    cs.combatant.saddle_armor = armor;
                                }
                            }
                        }
                        if let Some(c_oid) = inv_oid {
                            sync_container_item_count_on_wire(
                                &self.world,
                                net,
                                rw_id,
                                c_oid,
                                connection_id,
                                world_time,
                            );
                        }
                        let (s1, s2) = split_item_id(out.source_item_id);
                        if out.source_remaining_qty > 0 {
                            let _ = net.udp.net.send_client_update_item_quantity(
                                connection_id,
                                g.player_controller,
                                g.inventory_component,
                                s1,
                                s2,
                                out.source_remaining_qty as i32,
                            );
                        } else {
                            let _ = net.udp.net.send_client_remove_actor_item(
                                connection_id,
                                g.player_controller,
                                g.inventory_component,
                                s1,
                                s2,
                                false,
                            );
                        }
                        if let Some(mid) = out.dest_merged_item_id {
                            let (m1, m2) = split_item_id(mid);
                            let _ = net.udp.net.send_client_update_item_quantity(
                                connection_id,
                                g.player_controller,
                                inventory_guid,
                                m1,
                                m2,
                                out.dest_new_qty as i32,
                            );
                        } else if let Some(info) =
                            net.build_item_net_info(&out.moved_item, None, world_time)
                        {
                            let _ = net.udp.net.send_client_add_actor_item(
                                connection_id,
                                g.player_controller,
                                inventory_guid,
                                info,
                                equipped_on_dino,
                                false,
                            );
                        }
                        // Stage 88.54: honor `also_equip` — echo the destination-side
                        // equip confirmation for the moved item (slot 0). Stock sends
                        // no confirmation when the equip was refused (CanEquipItem
                        // failed / ClientFailedRemoveSaddle above).
                        if also_equip && !saddle_equip_blocked {
                            let moved_id = out.dest_merged_item_id.unwrap_or(out.moved_item.id);
                            let (m1, m2) = split_item_id(moved_id);
                            let _ = net.udp.net.send_net_add_item_to_slot(
                                connection_id,
                                g.character,
                                inventory_guid,
                                m1,
                                m2,
                                0,
                                true,
                            );
                        }
                    }
                }
            }
            PendingRpc::ServerTransferFromRemoteInventory {
                connection_id,
                inventory_guid,
                item_id1,
                item_id2,
                requested_quantity,
                to_slot_index,
                equip_item,
            } => {
                let item_id = combine_item_id(item_id1, item_id2);
                if let Some(rw_id) = net.resolve_remote_inventory_world_id(inventory_guid) {
                    let inv_oid = resolve_live_container_oid(&self.world, &net.live, rw_id);
                    let transfer = if let Some(c_oid) = inv_oid {
                        transfer_live_container_to_player(
                            &mut self.gameplay,
                            &mut net.live,
                            connection_id,
                            c_oid,
                            item_id,
                            requested_quantity,
                        )
                    } else {
                        self.gameplay.transfer_from_remote_inventory(
                            connection_id,
                            rw_id,
                            item_id,
                            requested_quantity,
                        )
                    };
                    if let Some(out) = transfer
                        && let Some(g) = net.player_guids.get(&connection_id).copied()
                    {
                        let world_time = self.world.clock().world_time_seconds();
                        if let Some(c_oid) = inv_oid {
                            sync_container_item_count_on_wire(
                                &self.world,
                                net,
                                rw_id,
                                c_oid,
                                connection_id,
                                world_time,
                            );
                        }
                        let (s1, s2) = split_item_id(out.source_item_id);
                        if out.source_remaining_qty > 0 {
                            let _ = net.udp.net.send_client_update_item_quantity(
                                connection_id,
                                g.player_controller,
                                inventory_guid,
                                s1,
                                s2,
                                out.source_remaining_qty as i32,
                            );
                        } else {
                            let _ = net.udp.net.send_client_remove_actor_item(
                                connection_id,
                                g.player_controller,
                                inventory_guid,
                                s1,
                                s2,
                                false,
                            );
                        }
                        if let Some(mid) = out.dest_merged_item_id {
                            let (m1, m2) = split_item_id(mid);
                            let _ = net.udp.net.send_client_update_item_quantity(
                                connection_id,
                                g.player_controller,
                                g.inventory_component,
                                m1,
                                m2,
                                out.dest_new_qty as i32,
                            );
                        } else if let Some(info) = net.build_item_net_info(&out.moved_item, None, world_time) {
                            let _ = net.udp.net.send_client_add_actor_item(
                                connection_id,
                                g.player_controller,
                                g.inventory_component,
                                info,
                                false,
                                true,
                            );
                        }
                        // Stage 88.54: honor `to_slot_index` / `equip_item` — place
                        // the moved item in the requested hotbar slot and/or equip
                        // it, echoing the slot assignment back to the client.
                        let moved_id = out.dest_merged_item_id.unwrap_or(out.moved_item.id);
                        let mut echo_slot: Option<i32> = None;
                        if let Some(p) = self.gameplay.players.get_mut(&connection_id) {
                            if (0..10).contains(&to_slot_index) {
                                p.hotbar_slots.insert(moved_id, to_slot_index as u8);
                                echo_slot = Some(to_slot_index);
                            }
                            if equip_item {
                                p.equipped_item_id = Some(moved_id);
                                echo_slot = echo_slot.or(Some(0));
                            }
                        }
                        if let Some(slot) = echo_slot {
                            let (m1, m2) = split_item_id(moved_id);
                            let _ = net.udp.net.send_net_add_item_to_slot(
                                connection_id,
                                g.character,
                                g.inventory_component,
                                m1,
                                m2,
                                slot,
                                true,
                            );
                        }
                    }
                }
            }
            PendingRpc::ServerTransferAllToRemoteInventory {
                connection_id,
                inventory_guid,
            } => {
                if let Some(rw_id) = net.resolve_remote_inventory_world_id(inventory_guid) {
                    let inv_oid = resolve_live_container_oid(&self.world, &net.live, rw_id);
                    let ids: Vec<u64> = self
                        .gameplay
                        .players
                        .get(&connection_id)
                        .map(|p| {
                            p.inventory
                                .items
                                .iter()
                                .filter(|it| !p.hotbar_slots.contains_key(&it.id))
                                .map(|it| it.id)
                                .collect()
                        })
                        .unwrap_or_default();
                    for iid in ids {
                        if let Some(c_oid) = inv_oid {
                            let _ = transfer_player_to_live_container(
                                &mut self.gameplay,
                                &mut net.live,
                                connection_id,
                                c_oid,
                                iid,
                                -1,
                            );
                        } else {
                            let _ = self
                                .gameplay
                                .transfer_to_remote_inventory(connection_id, rw_id, iid, -1);
                        }
                    }
                    if let Some(c_oid) = inv_oid {
                        let world_time = self.world.clock().world_time_seconds();
                        sync_container_item_count_on_wire(
                            &self.world,
                            net,
                            rw_id,
                            c_oid,
                            connection_id,
                            world_time,
                        );
                    }
                    let _ = net;
                    self.send_full_inventory_snapshot(connection_id, NetworkGuid::INVALID, false);
                    self.send_full_inventory_snapshot(connection_id, inventory_guid, false);
                }
            }
            PendingRpc::ServerTransferAllFromRemoteInventory {
                connection_id,
                inventory_guid,
            } => {
                if let Some(rw_id) = net.resolve_remote_inventory_world_id(inventory_guid) {
                    let inv_oid = resolve_live_container_oid(&self.world, &net.live, rw_id);
                    let ids: Vec<u64> = if let Some(c_oid) = inv_oid {
                        net.live
                            .container_inventories
                            .get(&c_oid)
                            .map(|full| full.inv.items.iter().map(|it| it.id).collect())
                            .unwrap_or_default()
                    } else {
                        self.gameplay
                            .inventories
                            .get(&rw_id)
                            .map(|inv| inv.items.iter().map(|it| it.id).collect())
                            .unwrap_or_default()
                    };
                    for iid in ids {
                        if let Some(c_oid) = inv_oid {
                            let _ = transfer_live_container_to_player(
                                &mut self.gameplay,
                                &mut net.live,
                                connection_id,
                                c_oid,
                                iid,
                                -1,
                            );
                        } else {
                            let _ = self
                                .gameplay
                                .transfer_from_remote_inventory(connection_id, rw_id, iid, -1);
                        }
                    }
                    if let Some(c_oid) = inv_oid {
                        let world_time = self.world.clock().world_time_seconds();
                        sync_container_item_count_on_wire(
                            &self.world,
                            net,
                            rw_id,
                            c_oid,
                            connection_id,
                            world_time,
                        );
                    }
                    let _ = net;
                    self.send_full_inventory_snapshot(connection_id, NetworkGuid::INVALID, false);
                    self.send_full_inventory_snapshot(connection_id, inventory_guid, false);
                }
            }
            PendingRpc::ServerClearRider { connection_id, .. } => {
                if let Some((_, dguid, dismount_pos)) =
                    self.gameplay.dismount_dino(&mut self.world, &self.physics, connection_id)
                {
                    eprintln!(
                        "net: ServerClearRider cid={connection_id} dino_guid={dguid:?} dismount_pos={dismount_pos:?}"
                    );
                    net.apply_dino_dismount(connection_id, dguid);
                    if let Some(g) = net.player_guids.get(&connection_id).copied() {
                        let _ = net.udp.net.send_subobject_client_rpc(
                            connection_id,
                            g.character,
                            g.movement_component,
                            "ClientAdjustPosition",
                            &[
                                PropValue::Float(sim_now as f32),
                                PropValue::Vector(NetVec3::new(
                                    dismount_pos[0],
                                    dismount_pos[1],
                                    dismount_pos[2],
                                )),
                                PropValue::Vector(NetVec3::ZERO),
                                PropValue::Object(NetworkGuid::INVALID),
                                PropValue::Name(NetName::Hardcoded(0)),
                                PropValue::Bool(false),
                                PropValue::Bool(false),
                                PropValue::Byte(1),
                            ],
                        );
                    }
                }
            }
            PendingRpc::ServerNotifyLoadedWorld {
                connection_id,
                world_package: _,
            } => {
                // Stage 147B+C: the client finished loading the final map `UWorld`.
                // Fire `reassert_world_singletons_and_hud` ONCE per connection so
                // `ClientSetHUDAndInitUIScenes` runs after map load + viewport layout.
                if !net.hud_initialized.insert(connection_id) {
                    return Ok(());
                }
                let ws = net.world_singletons;
                if let Some(g) = net.player_guids.get(&connection_id).copied() {
                    let hud_class = net.class_shooter_hud;
                    eprintln!("net: post-load HUD+singleton assert cid={connection_id}");
                    if let Err(e) = net.udp.net.reassert_world_singletons_and_hud(
                        connection_id,
                        g.player_controller,
                        g.character,
                        hud_class,
                        &ws,
                    ) {
                        eprintln!("net: reassert_world_singletons_and_hud cid={connection_id} failed: {e}");
                    }
                    let _ = net
                        .udp
                        .net
                        .replicate_actor_for_client(connection_id, g.character, sim_now);
                } else {
                    net.hud_initialized.remove(&connection_id);
                    let _ = net
                        .udp
                        .net
                        .replicate_actor_for_client(connection_id, ws.world_settings, sim_now);
                    if net.udp.net.actors.get(&ws.day_cycle_manager).is_some_and(|a| a.meta.always_relevant) {
                        let _ = net
                            .udp
                            .net
                            .replicate_actor_for_client(connection_id, ws.day_cycle_manager, sim_now);
                    }
                    let _ = net
                        .udp
                        .net
                        .replicate_actor_for_client(connection_id, ws.game_state, sim_now);
                }
            }
            PendingRpc::StockServerRpc {
                connection_id,
                class_name: _,
                rpc_name,
                mut args,
            } => {
                // Stage 152-B: exact PDB layout
                // `[StructureIndex Int, BuildLocation Vector, BuildRotation Rotator,
                //   PlayerViewRotation Rotator, AttachToPawn Obj, DinoCharacter Obj,
                //   ParentStructure Obj, BoneName Name, PlaceUsingItemID Struct,
                //   bSnapped Bool, bIsCheat Bool, bIsFlipped Bool, SnapPointCycle Int]`
                // if a server class routes it through the generic stock table.
                if rpc_name == "ServerRequestPlaceStructure" {
                    let build_location = rpc_vec3_arg(&args, 1).unwrap_or([0.0; 3]);
                    let build_rotation = rpc_rotator_arg(&args, 2).unwrap_or([0.0; 3]);
                    let item_id = rpc_item_id_arg(&args, 8).unwrap_or(0);
                    let snapped = matches!(args.get(9), Some(PropValue::Bool(true)));
                    handle_place_structure_rpc(
                        net,
                        &mut self.gameplay,
                        &mut self.world,
                        &self.physics,
                        connection_id,
                        build_location,
                        build_rotation,
                        item_id,
                        snapped,
                    );
                    return Ok(());
                }
                let world_time = self.world.clock().world_time_seconds();
                if handle_player_inventory_stock_rpc(
                    net,
                    &mut self.gameplay,
                    connection_id,
                    &rpc_name,
                    &args,
                    world_time,
                ) {
                    return Ok(());
                }
                // Stage 149-D: Character Creation finalize. A fresh join was shown
                // `ClientShowCharacterCreationUI` and tracked in
                // `pending_character_creation`; the real client answers with
                // `ServerRequestCreateNewPlayer` (chosen name/colors/spawn region in
                // the config struct). Apply the chosen name, guarantee the Specimen
                // Implant, then send the stock first-spawn sequence.
                if rpc_name == "ServerRequestCreateNewPlayer" {
                    if net.pending_character_creation.remove(&connection_id) {
                        let chosen_name = args.iter().find_map(find_character_config_name);
                        if let Some(p) = self.gameplay.players.get_mut(&connection_id)
                            && let Some(name) = chosen_name
                        {
                            p.player_name = name;
                        }
                        if let Some(pawn_id) = self
                            .gameplay
                            .players
                            .get(&connection_id)
                            .map(|p| (p.world_pawn_id, p.player_name.clone()))
                        {
                            let _ = self.world.set_prop_str(pawn_id.0, "PlayerName", &pawn_id.1);
                        }
                        let has_implant = self.gameplay.players.get(&connection_id).is_some_and(|p| {
                            p.inventory
                                .items
                                .iter()
                                .any(|i| i.class_name.eq_ignore_ascii_case(crate::gameplay_world::FRESH_SURVIVOR_ITEM_CLASS))
                        });
                        if !has_implant {
                            self.gameplay.seed_fresh_survivor_inventory(connection_id);
                        }
                        if let Some(g) = net.player_guids.get(&connection_id).copied() {
                            let _ = net.send_stock_client_rpc(
                                connection_id,
                                g.player_controller,
                                "ShooterPlayerController",
                                "ClientNotifyRespawned",
                                &[PropValue::Object(g.character), PropValue::Bool(true)],
                            );
                            let _ = net.send_stock_client_rpc(
                                connection_id,
                                g.player_controller,
                                "ShooterPlayerController",
                                "ClientCapBandwidth",
                                &[PropValue::Int32(1_000_000)],
                            );
                            let _ = net.send_stock_client_rpc(
                                connection_id,
                                g.player_controller,
                                "ShooterPlayerController",
                                "ClientSendFolderData",
                                &[PropValue::Object(g.inventory_component), PropValue::Array(vec![])],
                            );
                            // Fresh survivor has no populated dino order groups: `send_client_rpc`
                            // expands one `ClientRefreshDinoOrderGroup` call into stock's 10 clean
                            // empty groups 0..=9 (stock only has 10 slots; >=10 crashes client).
                            let group_data = PropValue::Struct(vec![
                                PropValue::Str(String::new()),
                                PropValue::Array(Vec::new()),
                                PropValue::Array(Vec::new()),
                            ]);
                            let _ = net.send_stock_client_rpc(
                                connection_id,
                                g.player_state,
                                "ShooterPlayerState",
                                "ClientRefreshDinoOrderGroup",
                                &[
                                    PropValue::Int32(0),
                                    group_data,
                                    PropValue::Int32(0),
                                ],
                            );
                            net.udp
                                .net
                                .set_actor_property(g.character, "bPlaySpawnAnim", PropValue::Bool(true));
                            let _ = net
                                .udp
                                .net
                                .replicate_actor_for_client(connection_id, g.character, sim_now);
                        }
                        // Fresh inventory (Specimen Implant) is streamed exactly once when the
                        // client asks via `ServerRequestActorItems`; sync status XP/health too.
                        if let Some(p) = self.gameplay.players.get(&connection_id) {
                            let carried = p.inventory.total_weight();
                            net.sync_player_status(connection_id, &p.status, carried);
                        }
                        sync_player_state_to_net(
                            net,
                            &mut self.gameplay,
                            connection_id,
                            Some(sim_now),
                        );
                    }
                    return Ok(());
                }
                // Convert-Once Wave 2 Track C: the remaining 72 distinct
                // stock world-tools RPC names (75 class rows) dispatch
                // through `rpc_world_tools` with real outbound client RPCs
                // before the Blueprint/category fallbacks below.
                if handle_world_tools_rpc(net, connection_id, &rpc_name, &args) {
                    return Ok(());
                }
                if rpc_name == "ServerCheckDrinkingWater" {
                    // Stock `ShooterCharacter::ServerCheckDrinkingWater_Implementation`:
                    // refill Water to 100% when in/near water and ratio <= 0.97; on dry land
                    // route the `E` press to gathering a nearby foliage node.
                    let before_inv = snapshot_inventory_items(&self.gameplay, connection_id);
                    match self.gameplay.check_drinking_water(&self.world, connection_id) {
                        DrinkingWaterOutcome::Refilled { .. } => {
                            if let Some(p) = self.gameplay.players.get(&connection_id) {
                                net.sync_player_status(
                                    connection_id,
                                    &p.status,
                                    p.inventory.total_weight(),
                                );
                            }
                        }
                        DrinkingWaterOutcome::Harvested { .. } => {
                            let world_time = self.world.clock().world_time_seconds();
                            if let Some(p) = self.gameplay.players.get(&connection_id) {
                                net.sync_player_status(
                                    connection_id,
                                    &p.status,
                                    p.inventory.total_weight(),
                                );
                            }
                            if let Some(g) = net.player_guids.get(&connection_id).copied() {
                                let _ = net.udp.net.send_client_rpc(
                                    connection_id,
                                    g.character,
                                    "ClientPlayHarvestAnim",
                                    &[],
                                );
                            }
                            send_inventory_ui_delta(
                                net,
                                &self.gameplay,
                                connection_id,
                                &before_inv,
                                world_time,
                            );
                        }
                        DrinkingWaterOutcome::NoEffect => {}
                    }
                    return Ok(());
                }
                // Stage 153 Track 3: broad Blueprint/mod Server* RPC fallback. Any
                // Server* RPC targeting a Blueprint-backed actor that compiles a Kismet
                // function with this RPC's name is invoked through `ark-bpvm` before
                // falling back to the native contract dispatcher.
                if rpc_name != "ServerMultiUse"
                    && rpc_name != "ServerProcessNetExecCommand"
                    && try_dispatch_blueprint_server_rpc(
                        net,
                        &mut self.gameplay,
                        &self.world,
                        connection_id,
                        &rpc_name,
                        &args,
                    )
                {
                    return Ok(());
                }
                // Stage 88.46 full wiring: every remaining stock `Server*` RPC lands
                // here (dedicated typed routes above keep their hot paths). Bp names
                // go through `BpRpcBridge` with live world/bp_host; the rest through
                // the category dispatchers on `NetworkRuntime::live`. Never errors.
                match classify_server_rpc(&rpc_name) {
                    ServerRpcCategory::Bp => {
                        *net.live.handled_counts.entry(rpc_name.clone()).or_default() += 1;
                        let player_id = self
                            .gameplay
                            .players
                            .get(&connection_id)
                            .map(|p| p.world_pawn_id);
                        let target_id = args
                            .iter()
                            .find_map(|a| match a {
                                PropValue::Object(g) => net.net_guid_to_world.get(g).copied(),
                                _ => None,
                            })
                            .or(player_id);
                        if let (Some(pid), Some(tid)) = (player_id, target_id) {
                            if rpc_name == "ServerMultiUse" {
                                let use_index = args
                                    .iter()
                                    .find_map(|a| match a {
                                        PropValue::Int32(v) => Some(*v),
                                        _ => None,
                                    })
                                    .unwrap_or(0);
                                let result = net.live.bp.execute_multi_use(
                                    &self.world,
                                    &mut self.gameplay.bp_host,
                                    pid,
                                    tid,
                                    use_index,
                                );
                                for note in result.notifications {
                                    net.live.outbound.push_back((connection_id, crate::live_world_sync::OutboundClientEvent::BpNotification(note)));
                                }
                            } else {
                                // Stage 88.54: decode all 10 `FBPNetExecParams`
                                // fields (ints, floats, objects, string) verbatim
                                // instead of passing a zeroed default — S+ pull
                                // menus and teleporters carry their payload here.
                                let decoded = {
                                    let bp_host = &mut self.gameplay.bp_host;
                                    let world = &self.world;
                                    let mut resolve_obj = |g: NetworkGuid| -> Option<ark_bpvm::ObjectId> {
                                        let wid = net.net_guid_to_world.get(&g).copied()?;
                                        if let Some(&vm) = bp_host.world_to_vm.get(&wid) {
                                            return Some(vm);
                                        }
                                        let class = world
                                            .objects()
                                            .class_of(wid)
                                            .map(|c| world.names().resolve(c))
                                            .unwrap_or_else(|| "Actor".to_string());
                                        let short = class.rsplit(['.', '/']).next().unwrap_or("Actor");
                                        let cls = if short.trim().is_empty() { "Actor" } else { short.trim_end_matches('_') };
                                        let vm = bp_host.memory.spawn_object(
                                            format!("{cls}_{}", wid.index),
                                            cls.to_string(),
                                        );
                                        bp_host.vm_to_world.insert(vm, wid);
                                        bp_host.world_to_vm.insert(wid, vm);
                                        Some(vm)
                                    };
                                    decode_net_exec_command(&args, &mut resolve_obj)
                                };
                                let exec_target = decoded
                                    .target_guid
                                    .and_then(|g| net.net_guid_to_world.get(&g).copied())
                                    .unwrap_or(tid);
                                let _ = net.live.bp.handle_net_exec_command(
                                    &self.world,
                                    &mut self.gameplay.bp_host,
                                    pid,
                                    exec_target,
                                    &decoded.command_name,
                                    &decoded.params,
                                );
                            }
                            crate::live_world_sync::emit_queued_client_events(net, connection_id, sim_now);
                        }
                    }
                    _ => {
                        if rpc_name == "ServerGiveDefaultWeapon" {
                            // Opening Inventory (`I`) sends `ServerGiveDefaultWeapon` to holster the
                            // active weapon to `DefaultWeapon` (`WeapFists_C`); UE 4.5's
                            // `UCharacterViewPanelWidget::RefreshPreviewWidget` (`0x0017bbb0`) gates
                            // the 3D survivor preview on `CurrentWeapon->Class == DefaultWeapon`.
                            if let Some(p) = self.gameplay.players.get_mut(&connection_id) {
                                p.equipped_item_id = None;
                            }
                            let world_time = self.world.clock().world_time_seconds();
                            net.equip_player_fists(connection_id, world_time);
                        }
                        if rpc_name == "ServerSetViewingInventory" {
                            let viewing = matches!(args.first(), Some(PropValue::Bool(true)));
                            if !viewing {
                                net.last_inv_close_time.insert(connection_id, sim_now);
                            }
                            if let Some(g) = net.player_guids.get(&connection_id).copied() {
                                net.udp.net.set_actor_property(
                                    g.character,
                                    "bIsViewingInventory",
                                    PropValue::Bool(viewing),
                                );
                            }
                        }
                        net.live.sync_net_guid_map(&net.net_guid_to_world);
                        for (&ig, &oid) in &net.inv_guid_to_world {
                            net.live.net_guid_to_world.insert(ig, oid);
                        }
                        // --- Weapon ammo parity intercepts (stock transfers) ---
                        // Ammo dragged onto the weapon item arrives as
                        // ServerRequestInventoryUseItemWithItem(inv, ammoID,
                        // weaponID, 0) (`LocalUseItemOntoItem`); stock server
                        // `ServerUseItemWithItem` -> ammo.UseItemOntoItem(weapon)
                        // swaps the weapon's loaded template. It must never fall
                        // through to the generic UseItem path (which would eat
                        // the ammo stack).
                        let weapon_state_pre = live_weapon_state(net, &self.gameplay, connection_id);
                        let is_projectile_fire =
                            rpc_name == "ServerFireProjectile" || rpc_name == "ServerFireProjectileEx";
                        let mut weapon_handled = false;
                        if rpc_name == "ServerRequestInventoryUseItemWithItem" {
                            weapon_handled = true;
                            let ammo_id = rpc_item_id_arg(&args, 1);
                            let onto_id = rpc_item_id_arg(&args, 2);
                            let resolved = ammo_id.and_then(|a| {
                                onto_id.and_then(|o| {
                                    self.gameplay.players.get(&connection_id).and_then(|p| {
                                        let ammo = p.inventory.items.iter().find(|i| i.id == a)?;
                                        let onto = p.inventory.items.iter().find(|i| i.id == o)?;
                                        Some((ammo.class_name.clone(), onto.class_name.clone(), o))
                                    })
                                })
                            });
                            if let Some((ammo_class, weapon_class, onto_item_id)) = resolved
                                && crate::combat_ammo::ammo_class_matches_family(
                                    crate::combat_ammo::ammo_family_for_weapon(&weapon_class),
                                    &ammo_class,
                                )
                            {
                                let pid = u64::from(connection_id.max(1));
                                net.live.combat.weapon_contracts.entry(pid).or_default().loaded_ammo_class =
                                    Some(ammo_class.clone());
                                eprintln!(
                                    "combat: ammo loaded cid={connection_id} weapon={weapon_class} loaded={ammo_class}"
                                );
                                let equipped_this = self
                                    .gameplay
                                    .players
                                    .get(&connection_id)
                                    .and_then(|p| p.equipped_item_id)
                                    == Some(onto_item_id);
                                if equipped_this {
                                    let loc = self
                                        .gameplay
                                        .players
                                        .get(&connection_id)
                                        .map(|p| p.movement.location)
                                        .unwrap_or_else(|| ark_movement::math::Vec3::ZERO);
                                    let origin = ark_gameplay::Vec3::new(loc.x, loc.y, loc.z + 100.0);
                                    let _ = prepare_live_weapon_combatant(net, &self.gameplay, connection_id, origin);
                                    if let Some(s) = net.live.combat.players.get_mut(&pid) {
                                        s.weapon.loaded_ammo = 0;
                                        s.weapon.reload_ready_at = None;
                                    }
                                    if let Some(st) = live_weapon_state(net, &self.gameplay, connection_id) {
                                        apply_equip_load(net, &mut self.gameplay, connection_id, &st, world_time);
                                        let clip = net
                                            .live
                                            .combat
                                            .players
                                            .get(&pid)
                                            .map(|s| s.weapon.loaded_ammo as i32)
                                            .unwrap_or(0);
                                        let reserve = crate::combat_ammo::quantity_of_ammo_class(
                                            &self
                                                .gameplay
                                                .players
                                                .get(&connection_id)
                                                .map(|p| p.inventory.items.clone())
                                                .unwrap_or_default(),
                                            &ammo_class,
                                        ) as i32;
                                        set_weapon_ammo_props(net, connection_id, None, clip, reserve, Some(false));
                                    }
                                }
                            }
                        } else if (rpc_name == "ServerStartReload" || rpc_name == "ServerReloadWeapon")
                            && weapon_state_pre.is_some()
                        {
                            weapon_handled = true;
                            let loc = self
                                .gameplay
                                .players
                                .get(&connection_id)
                                .map(|p| p.movement.location)
                                .unwrap_or_else(|| ark_movement::math::Vec3::ZERO);
                            let origin = ark_gameplay::Vec3::new(loc.x, loc.y, loc.z + 100.0);
                            let _ = prepare_live_weapon_combatant(net, &self.gameplay, connection_id, origin);
                            let _started = start_tracked_reload(net, &self.gameplay, connection_id, sim_now);
                        } else if rpc_name == "ServerSwitchAmmoType"
                            && weapon_state_pre
                                .as_ref()
                                .is_some_and(|st| {
                                    crate::combat_ammo::ammo_family_for_weapon(&st.weapon_class)
                                        != crate::combat_ammo::AmmoFamily::None
                                })
                        {
                            weapon_handled = true;
                            let st = weapon_state_pre.clone().unwrap();
                            let present = self
                                .gameplay
                                .players
                                .get(&connection_id)
                                .map(|p| {
                                    crate::combat_ammo::eligible_ammo_classes_present(
                                        &p.inventory.items,
                                        &st.weapon_class,
                                    )
                                })
                                .unwrap_or_default();
                            if present.len() > 1 {
                                let cur = st.loaded_class.clone();
                                let idx = cur
                                    .as_ref()
                                    .and_then(|c| present.iter().position(|x| crate::combat_ammo::same_item_class(x, c)))
                                    .unwrap_or(usize::MAX);
                                let next = if idx == usize::MAX {
                                    present[0].clone()
                                } else {
                                    present[(idx + 1) % present.len()].clone()
                                };
                                let pid = u64::from(connection_id.max(1));
                                net.live.combat.weapon_contracts.entry(pid).or_default().loaded_ammo_class =
                                    Some(next.clone());
                                if let Some(s) = net.live.combat.players.get_mut(&pid) {
                                    s.weapon.loaded_ammo = 0;
                                    s.weapon.reload_ready_at = None;
                                }
                                if let Some(nst) = live_weapon_state(net, &self.gameplay, connection_id) {
                                    apply_equip_load(net, &mut self.gameplay, connection_id, &nst, world_time);
                                }
                                eprintln!("combat: ammo switch cid={connection_id} loaded={next}");
                            }
                        }
                        // ServerFireProjectile(_Ex): prepare the REAL weapon
                        // (def + loaded damage type + loaded reserve), clamp the
                        // client origin/shoot-dir to the camera cache exactly as
                        // stock (origin vs muzzle*1.5, angle vs adjusted aim*1.25;
                        // camera stands in for the muzzle center here), dispatch
                        // once, then consume-on-fire from the real stack.
                        let mut fire_reconcile: Option<(i32, crate::combat_ammo::AmmoConsumeMode, Option<String>, String)> =
                            None;
                        if is_projectile_fire {
                            if let (Some(origin_arr), Some(st_pre)) =
                                (rpc_vec3_arg(&args, 0), weapon_state_pre.clone())
                            {
                                let origin = ark_gameplay::Vec3::new(origin_arr[0], origin_arr[1], origin_arr[2]);
                                let pid = u64::from(connection_id.max(1));
                                let weapon_changed = match net.live.combat.players.get(&pid) {
                                    Some(s) => s.weapon.def.name != st_pre.def.name,
                                    None => true,
                                };
                                let _ = prepare_live_weapon_combatant(net, &self.gameplay, connection_id, origin);
                                if weapon_changed
                                    && let Some(st) = live_weapon_state(net, &self.gameplay, connection_id)
                                {
                                    apply_equip_load(net, &mut self.gameplay, connection_id, &st, world_time);
                                }
                                if let Some(st) = live_weapon_state(net, &self.gameplay, connection_id) {
                                    // Camera-cache clamps (stock bounds from the
                                    // weapon CDO; skipped when CDO facts absent).
                                    if let (Some(facts), Some(cam)) = (
                                        self.gameplay.weapon_ammo_facts_for(&st.weapon_class),
                                        net.connection_rpc_state(connection_id),
                                    ) {
                                        if facts.server_max_projectile_origin_error > 0.0
                                            && let Some(cloc) = cam.camera_location
                                        {
                                            let center = ark_gameplay::Vec3::new(cloc.x, cloc.y, cloc.z);
                                            let clamped = crate::combat_ammo::clamp_projectile_origin(
                                                origin,
                                                center,
                                                facts.server_max_projectile_origin_error * 1.5,
                                            );
                                            if let Some(PropValue::Vector(v)) = args.get_mut(0) {
                                                v.x = clamped.x;
                                                v.y = clamped.y;
                                                v.z = clamped.z;
                                            }
                                        }
                                        if facts.server_max_projectile_angle_error > 0.0
                                            && cam.camera_pitch_and_yaw != 0
                                            && let Some(dir_arr) = rpc_vec3_arg(&args, 1)
                                        {
                                            let (pitch, yaw) =
                                                crate::combat_ammo::decode_camera_pitch_yaw(cam.camera_pitch_and_yaw);
                                            let clamped_dir = crate::combat_ammo::clamp_shoot_dir(
                                                ark_gameplay::Vec3::new(dir_arr[0], dir_arr[1], dir_arr[2]),
                                                pitch,
                                                yaw,
                                                facts.server_max_projectile_angle_error * 1.25,
                                            );
                                            if let Some(PropValue::Vector(v)) = args.get_mut(1) {
                                                v.x = clamped_dir.x;
                                                v.y = clamped_dir.y;
                                                v.z = clamped_dir.z;
                                            }
                                        }
                                    }
                                    let clip_now = net
                                        .live
                                        .combat
                                        .players
                                        .get(&pid)
                                        .map(|s| s.weapon.loaded_ammo as i32)
                                        .unwrap_or(0);
                                    fire_reconcile = Some((
                                        clip_now,
                                        st.mode,
                                        st.loaded_class.clone(),
                                        st.weapon_class.clone(),
                                    ));
                                }
                            }
                        }
                        if !weapon_handled {
                            net.live.handle_stock_rpc(connection_id, &rpc_name, &args, sim_now);
                        }
                        if let Some((clip_before, mode, loaded_class, _wclass)) = fire_reconcile {
                            let pid = u64::from(connection_id.max(1));
                            let clip_after = net
                                .live
                                .combat
                                .players
                                .get(&pid)
                                .map(|s| s.weapon.loaded_ammo as i32)
                                .unwrap_or(clip_before);
                            let spent = (clip_before - clip_after).max(0) as u32;
                            if spent > 0
                                && mode.consume_item_on_shot()
                                && let Some(class) = loaded_class.as_deref()
                            {
                                consume_gameplay_ammo(net, &mut self.gameplay, connection_id, class, spent, world_time);
                            }
                            let reserve = loaded_class
                                .as_deref()
                                .map(|c| {
                                    self.gameplay
                                        .players
                                        .get(&connection_id)
                                        .map(|p| crate::combat_ammo::quantity_of_ammo_class(&p.inventory.items, c) as i32)
                                        .unwrap_or(0)
                                })
                                .unwrap_or(0);
                            if let Some(s) = net.live.combat.players.get_mut(&pid) {
                                s.reserve_ammo = reserve.max(0) as u32;
                            }
                            set_weapon_ammo_props(net, connection_id, None, clip_after, reserve, None);
                            eprintln!(
                                "combat: projectile-fire cid={connection_id} spent={spent} clip={clip_after} reserve={reserve} loaded={loaded_class:?}"
                            );
                        }
                        crate::live_world_sync::emit_queued_client_events(net, connection_id, sim_now);
                    }
                }
            }
        }
        Ok(())
    }

    fn execute_rcon_command(&mut self, cmd: &str) -> (String, bool) {
        let trimmed = cmd.trim();
        let lower = trimmed.to_ascii_lowercase();
        match lower.as_str() {
            "saveworld" => {
                // Persist live player pawns, inventories, placed structures & `.arkprofile`s,
                // then export `.ark` v9 cleanly without stalling the tick loop.
                if let Some(ref mut net) = self.network {
                    let _ = crate::live_world_sync::flush_live_mutations_to_world(&mut self.world, &mut net.live);
                }
                self.gameplay
                    .persist_all_players(&mut self.world, &self.launch.map_name);
                if let Some(ref out_path) = self.launch.save_out {
                    if let Some(dir) = out_path.parent().filter(|p| !p.as_os_str().is_empty()) {
                        let _ = self.gameplay.write_profiles_to_dir(dir);
                    }
                    let bytes = self.export_stock_compatible_save_bytes();
                    let dest = out_path.clone();
                    let _ = std::thread::spawn(move || {
                        let _ = write_file_atomic(&dest, &bytes);
                    });
                } else if let Some(dir) = self.launch.resolved_save_dir() {
                    let _ = self.gameplay.write_profiles_to_dir(&dir);
                }
                ("World Saved".into(), false)
            }
            "doexit" => ("Exiting...".into(), true),
            "serverstatus" => {
                let mem = sample_os_memory();
                let tamed_count = self
                    .gameplay
                    .dino_stubs
                    .values()
                    .filter(|d| d.is_tamed)
                    .count();
                let mounted_count = self
                    .gameplay
                    .players
                    .values()
                    .filter(|p| p.mounted_dino.is_some())
                    .count();
                let remote_items_count: usize = self
                    .gameplay
                    .inventories
                    .values()
                    .map(|inv| inv.items.len())
                    .sum();
                let s = format!(
                    "map={} steam_id={} players={} objects={} dinos={} awake_dinos={} tamed={} mounted={} structs={} tribes={} remote_items={} bp_boot_ok={} nav_tiles={} rss={:.1}MiB",
                    self.launch.map_name,
                    self.steam_id,
                    self.gameplay.players.len(),
                    self.world.objects().len(),
                    self.gameplay.dino_stubs.len(),
                    self.gameplay.active_dinos.len(),
                    tamed_count,
                    mounted_count,
                    self.gameplay.structures.len(),
                    self.gameplay.tribe_files.len(),
                    remote_items_count,
                    self.gameplay.bp_boot_calls_ok,
                    self.physics.navmesh_tiles_loaded,
                    mem.rss_mib,
                );
                (s, false)
            }
            _ => {
                let reply = self
                    .network
                    .as_mut()
                    .map(|net| net.udp.net.handle_rcon_command(trimmed))
                    .unwrap_or_else(|| "Server not bound".into());
                (reply, false)
            }
        }
    }

    fn sync_live_state_to_net(&mut self, tick_num: u64) {
        let Some(ref mut net) = self.network else {
            return;
        };
        let world_time = self.world.clock().world_time_seconds();
        let hz = (self.launch.tick_hz.round() as u64).max(1);
        let periodic_10hz = tick_num.is_multiple_of((hz / 10).max(1));
        let periodic_2hz = tick_num.is_multiple_of((hz / 2).max(1));
        // Stage 149-D: dynamic GameState counts/framerate/UTC + live rain flag (at ~10 Hz).
        if periodic_10hz {
            net.update_game_state(
                world_time,
                self.gameplay.day_number,
                self.gameplay.day_time_s as f32,
                self.gameplay.dino_stubs.len() as i32,
                self.gameplay.active_dinos.len() as i32,
                self.gameplay.dino_stubs.values().filter(|s| s.is_tamed).count() as i32,
                self.launch.tick_hz as f32,
            );
            net.sync_game_state_config(&self.gameplay.rules);
            net.sync_day_cycle_rain(self.gameplay.is_raining);
        }
        // Drain paced craftable-engram `ClientAddActorItem` sends while PC channel stays
        // well below UE 4.5's 256-bunch reliable window.
        let engram_cids: Vec<u32> = net.pending_engram_sends.keys().copied().collect();
        for cid in engram_cids {
            let Some(g) = net.player_guids.get(&cid).copied() else {
                net.pending_engram_sends.remove(&cid);
                continue;
            };
            let mut sent_this_tick = 0usize;
            while sent_this_tick < 24
                && net.udp.net.reliable_in_flight_for_actor(cid, g.player_controller) < 120
            {
                let next = net
                    .pending_engram_sends
                    .get_mut(&cid)
                    .and_then(|q| q.pop_front());
                let Some((inv_guid, info)) = next else {
                    net.pending_engram_sends.remove(&cid);
                    break;
                };
                let _ = net.udp.net.send_client_add_actor_item(
                    cid,
                    g.player_controller,
                    inv_guid,
                    info,
                    false,
                    false,
                );
                sent_this_tick += 1;
            }
        }
        let mut player_cids = if periodic_10hz {
            Vec::with_capacity(self.gameplay.players.len())
        } else {
            Vec::new()
        };
        for p in self.gameplay.players.values() {
            let loc = p.movement.location;
            let vel = p.movement.velocity;
            let rot = p.movement.rotation;
            let net_loc = NetVec3::new(loc.x, loc.y, loc.z);
            net.sync_actor_transform(
                p.net_pawn_guid,
                [loc.x, loc.y, loc.z],
                [vel.x, vel.y, vel.z],
                [rot.pitch, rot.yaw, rot.roll],
            );
            if let Some(guids) = net.player_guids.get(&p.connection_id).copied() {
                net.udp.net.set_actor_property(
                    guids.player_controller,
                    "CurrentPlayerCharacterLocation",
                    PropValue::Vector(net_loc),
                );
            }
            if let Some(c) = net.udp.net.clients.get_mut(&p.connection_id) {
                c.viewer.location = net_loc;
            }
            if periodic_10hz {
                player_cids.push(p.connection_id);
                net.sync_player_status(p.connection_id, &p.status, p.inventory.total_weight());
            }
        }
        if periodic_10hz {
            // PlayerState (engrams + dynamic PlayerDataStruct) + nearby actors at ~10 Hz
            // (event handlers already push immediately on join/respawn/level-up/engram/harvest).
            for cid in player_cids {
                sync_player_state_to_net(net, &mut self.gameplay, cid, None);
            }
            net.sync_nearby_world_actors(&self.world, &self.gameplay);
        }
        if periodic_2hz {
            net.sync_a2s(world_time);
        }
    }

    /// Keeps live moving dino positions (both tamed and nearby replicated wild dinos)
    /// synchronized into `net.live.combat.players` before projectiles/turrets run hit
    /// detection so shots against any nearby wild or tamed dino hit its real current
    /// coordinates instead of stale boot positions or missing wild combatants.
    fn sync_combat_dinos_before_tick(&mut self) {
        let Some(ref mut net) = self.network else {
            return;
        };
        if net.live.combat.projectiles.is_empty() && net.live.structures.turrets.is_empty() {
            return;
        }
        // Lazily register every currently replicated nearby wild/tamed dino into
        // `net.live.combat.players` without polluting `live.dinos` save-flush records.
        let nearby_dinos: Vec<ObjectId> = net
            .world_to_net_guid
            .keys()
            .copied()
            .filter(|oid| self.gameplay.dino_stubs.contains_key(oid))
            .collect();
        for oid in nearby_dinos {
            let dino_id = u64::from(oid.index.saturating_add(1)).max(1);
            net.live.dino_world_ids.entry(dino_id).or_insert(oid);
            let cid = crate::live_world_sync::DINO_COMBATANT_ID_OFFSET + dino_id;
            let loc = self
                .world
                .objects()
                .location_of(oid)
                .unwrap_or([0.0; 6]);
            if let Some(cs) = net.live.combat.players.get_mut(&cid) {
                cs.combatant.position = ark_gameplay::Vec3::new(loc[0], loc[1], loc[2]);
            } else {
                let cls_name = self
                    .world
                    .objects()
                    .class_of(oid)
                    .map(|r| self.world.names().resolve(r))
                    .unwrap_or_default();
                let is_tamed = self
                    .gameplay
                    .dino_stubs
                    .get(&oid)
                    .is_some_and(|s| s.is_tamed);
                let status = self.gameplay.statuses.get(&oid).cloned().unwrap_or_else(|| {
                    let defaults = self
                        .gameplay
                        .cdos
                        .compile_species(&cls_name)
                        .map(|c| c.status_defaults())
                        .unwrap_or_else(|| {
                            crate::cdo_compiler::fallback_species_status_defaults(
                                &cls_name.to_ascii_lowercase(),
                            )
                        });
                    ark_gameplay::status::CharacterStatus::new(
                        defaults,
                        [0; ark_gameplay::status::STAT_COUNT],
                        is_tamed,
                        &self.gameplay.rules.stat_multipliers,
                    )
                });
                let mut combatant = ark_gameplay::combat_full::Combatant::new(
                    cid,
                    cls_name.clone(),
                    cls_name,
                    status,
                );
                combatant.position = ark_gameplay::Vec3::new(loc[0], loc[1], loc[2]);
                combatant.saddle_armor = self
                    .world
                    .objects()
                    .get_f32(oid, self.world.names(), "SaddleArmor")
                    .unwrap_or(0.0);
                net.live.combat.players.insert(
                    cid,
                    crate::rpc_combat::PlayerCombatState {
                        combatant,
                        weapon: ark_gameplay::combat_full::WeaponInstance::new(
                            ark_gameplay::combat_full::WeaponDef::stone_pick(),
                            100.0,
                        ),
                        reserve_ammo: 0,
                        grapple: None,
                        firing: false,
                    },
                );
            }
        }
        for (&dino_id, &oid) in &net.live.dino_world_ids {
            let cid = crate::live_world_sync::DINO_COMBATANT_ID_OFFSET + dino_id;
            let Some(cs) = net.live.combat.players.get_mut(&cid) else {
                continue;
            };
            if let Some(loc) = self.world.objects().location_of(oid) {
                cs.combatant.position = ark_gameplay::Vec3::new(loc[0], loc[1], loc[2]);
            }
        }
    }

    /// Mirrors combat subsystem damage, torpor DoT, unconsciousness (`bIsSleeping`), and
    /// death (`bIsDead`) from `net.live.combat` back into `self.gameplay` (`statuses` +
    /// `active_dinos`), `self.world`, and immediately onto the wire actor + status subobject.
    fn propagate_combat_events_to_dinos(
        &mut self,
        events: &[crate::live_world_sync::OutboundClientEvent],
        sim_now: f64,
    ) {
        use crate::live_world_sync::{DINO_COMBATANT_ID_OFFSET, OutboundClientEvent};
        use crate::rpc_combat::CombatClientEvent;

        let mut dirty_targets: Vec<u64> = Vec::new();
        // KO transition -> start unconscious-feeding taming tracking for wild
        // dinos (stock: torpor-full wild dino becomes tameable and eats from
        // its inventory). The tamer is the last attacker seen for the target.
        let mut ko_tamers: Vec<(u64, u64)> = Vec::new();
        let mut last_attacker: std::collections::HashMap<u64, u64> = std::collections::HashMap::new();
        for ev in events {
            let OutboundClientEvent::Combat(ce) = ev else {
                continue;
            };
            if let CombatClientEvent::HitNotify { attacker, target, .. } = ce
                && *attacker != 0
            {
                last_attacker.insert(*target, *attacker);
            }
            if let CombatClientEvent::KnockedOut { target, .. } = ce
                && *target >= DINO_COMBATANT_ID_OFFSET
            {
                ko_tamers.push((*target, last_attacker.get(target).copied().unwrap_or(0)));
            }
            let target = match ce {
                CombatClientEvent::HitNotify { target, .. }
                | CombatClientEvent::ProjectileHit { target, .. }
                | CombatClientEvent::KnockedOut { target, .. }
                | CombatClientEvent::WokeUp { target } => Some(*target),
                CombatClientEvent::Died { player, .. } => Some(*player),
                _ => None,
            };
            if let Some(t) = target
                && t >= DINO_COMBATANT_ID_OFFSET
                && !dirty_targets.contains(&t)
            {
                dirty_targets.push(t);
            }
        }
        if dirty_targets.is_empty() {
            return;
        }

        let mut synced_oids: Vec<ObjectId> = Vec::new();
        if let Some(ref net) = self.network {
            for target_id in dirty_targets {
                let dino_id = target_id - DINO_COMBATANT_ID_OFFSET;
                let Some(&oid) = net.live.dino_world_ids.get(&dino_id) else {
                    continue;
                };
                let Some(cs) = net.live.combat.players.get(&target_id) else {
                    continue;
                };
                let st = &cs.combatant.status;
                let hp = st.current_values[0].max(0.0);
                let torpor = st.current_values[2].max(0.0);
                let max_torpor = st.max_values[2].max(1.0);
                let sleeping = st.flags.unconscious || torpor >= max_torpor;
                let dead = cs.combatant.dead || hp <= 0.0;

                self.gameplay.statuses.insert(oid, st.clone());
                if let Some(ai) = self.gameplay.active_dinos.get_mut(&oid) {
                    ai.health = hp;
                    ai.torpor = torpor;
                    ai.config.max_torpor = max_torpor;
                }
                let set_f = |w: &mut World, prop: &str, v: f32| {
                    let n = w.names_mut().intern(prop);
                    let ty = w.names_mut().intern("FloatProperty");
                    w.objects_mut().set_property(
                        oid,
                        ue_archive::tagged::Property {
                            name: n,
                            ty,
                            size: 4,
                            index: 0,
                            tag: ue_archive::tagged::Tag::None,
                            value: v.to_le_bytes().to_vec(),
                        },
                    );
                };
                let set_b = |w: &mut World, prop: &str, v: bool| {
                    let n = w.names_mut().intern(prop);
                    let ty = w.names_mut().intern("BoolProperty");
                    w.objects_mut().set_property(
                        oid,
                        ue_archive::tagged::Property {
                            name: n,
                            ty,
                            size: 0,
                            index: 0,
                            tag: ue_archive::tagged::Tag::Bool(u8::from(v)),
                            value: Vec::new(),
                        },
                    );
                };
                set_f(&mut self.world, "ReplicatedCurrentHealth", hp);
                set_f(&mut self.world, "ReplicatedCurrentTorpor", torpor);
                set_b(&mut self.world, "bIsSleeping", sleeping);
                set_b(&mut self.world, "bIsDead", dead);
                synced_oids.push(oid);
                // Start (or keep) unconscious taming tracking on KO.
                if sleeping
                    && !dead
                    && self.gameplay.dino_stubs.get(&oid).is_some_and(|s| !s.is_tamed)
                {
                    let tamer_from_ko = ko_tamers
                        .iter()
                        .find(|(t, _)| *t == target_id)
                        .map(|(_, a)| *a)
                        .unwrap_or(0);
                    let tamer_cid = if tamer_from_ko > 0 {
                        tamer_from_ko as u32
                    } else {
                        net.player_guids.keys().next().copied().unwrap_or(0)
                    };
                    self.gameplay
                        .taming_progress
                        .entry(oid)
                        .or_insert((0.0, tamer_cid));
                }
            }
        }
        if let Some(ref mut net) = self.network {
            for oid in synced_oids {
                let tp = self.gameplay.taming_progress.get(&oid).map(|(p, _)| *p);
                net.sync_dino_state_immediate(&self.world, &self.gameplay, oid, tp, sim_now);
            }
        }
    }

    /// 1 Hz unconscious wild dino feeding & taming tick: drains food on sleeping wild dinos,
    /// consumes matching food (`berry`/`crops`/`kibble` for herbivores, `meat`/`kibble` for
    /// carnivores) from their hydrated `net.live.container_inventories`, advances
    /// `TameProgress` scaled by `rules.taming_speed_multiplier`, and completes `tame_dino`
    /// once progress reaches `1.0`.
    fn tick_unconscious_dino_taming(&mut self, dt_secs: f32, sim_now: f64) {
        let candidates: Vec<(ObjectId, u32)> = self
            .gameplay
            .taming_progress
            .iter()
            .map(|(&oid, &(_, cid))| (oid, cid))
            .collect();
        if candidates.is_empty() {
            return;
        }
        let tame_mult = self.gameplay.rules.taming_speed_multiplier.max(0.1);
        let mut completed: Vec<(ObjectId, u32)> = Vec::new();
        let mut updated: Vec<(ObjectId, f32)> = Vec::new();

        for (oid, tamer_cid) in candidates {
            let is_wild = self
                .gameplay
                .dino_stubs
                .get(&oid)
                .is_some_and(|s| !s.is_tamed);
            if !is_wild {
                self.gameplay.taming_progress.remove(&oid);
                continue;
            }
            let sleeping = self
                .world
                .objects()
                .get_bool(oid, self.world.names(), "bIsSleeping")
                .unwrap_or(false)
                || self
                    .gameplay
                    .statuses
                    .get(&oid)
                    .is_some_and(|st| st.flags.unconscious);
            if !sleeping {
                continue;
            }
            let cls_name = self
                .world
                .objects()
                .class_of(oid)
                .map(|r| self.world.names().resolve(r))
                .unwrap_or_default();
            let carnivore = self
                .gameplay
                .cdos
                .compile_species(&cls_name)
                .is_some_and(|c| c.b_is_carnivore);

            // Drain food slightly while unconscious so food items get eaten cleanly.
            let food_deficit = if let Some(st) = self.gameplay.statuses.get_mut(&oid) {
                let max_food = st.max_values[4].max(50.0);
                st.current_values[4] = (st.current_values[4] - 5.0 * dt_secs).max(0.0);
                max_food - st.current_values[4]
            } else {
                25.0
            };
            if food_deficit < 10.0 {
                continue;
            }

            let consumed = if let Some(ref mut net) = self.network {
                let c_oid = resolve_live_container_oid(&self.world, &net.live, oid);
                if let Some(c_oid) = c_oid
                    && let Some(full) = net.live.container_inventories.get_mut(&c_oid)
                {
                    let idx = full.inv.items.iter().position(|it| {
                        let c = &it.class_name;
                        if crate::cdo_compiler::name_has_token(c, "kibble") {
                            return true;
                        }
                        if carnivore {
                            crate::cdo_compiler::name_has_any_token(c, &["meat", "fish", "mutton"])
                        } else {
                            crate::cdo_compiler::name_has_any_token(
                                c,
                                &["berry", "berries", "veggie", "crop", "savoroot", "longrass", "rockarrot", "citronal"],
                            )
                        }
                    });
                    if let Some(i) = idx {
                        let food_id = full.inv.items[i].id;
                        let rem = if full.inv.items[i].quantity > 1 {
                            full.inv.items[i].quantity -= 1;
                            full.inv.items[i].quantity
                        } else {
                            full.inv.items.remove(i);
                            0
                        };
                        if let Some(g) = net.player_guids.get(&tamer_cid).copied()
                            && let Some(&inv_guid) = net.world_to_inv_guid.get(&oid)
                        {
                            let (id1, id2) = split_item_id(food_id);
                            if rem > 0 {
                                let _ = net.udp.net.send_client_update_item_quantity(
                                    tamer_cid,
                                    g.player_controller,
                                    inv_guid,
                                    id1,
                                    id2,
                                    rem as i32,
                                );
                            } else {
                                let _ = net.udp.net.send_client_remove_actor_item(
                                    tamer_cid,
                                    g.player_controller,
                                    inv_guid,
                                    id1,
                                    id2,
                                    false,
                                );
                            }
                        }
                        true
                    } else {
                        false
                    }
                } else {
                    false
                }
            } else {
                false
            };

            if !consumed {
                continue;
            }
            if let Some(st) = self.gameplay.statuses.get_mut(&oid) {
                let max_food = st.max_values[4].max(50.0);
                st.current_values[4] = (st.current_values[4] + 25.0).min(max_food);
            }
            let step = (0.05 * tame_mult).clamp(0.02, 1.0);
            let new_prog = {
                let entry = self.gameplay.taming_progress.entry(oid).or_insert((0.0, tamer_cid));
                entry.0 = (entry.0 + step).min(1.0);
                entry.0
            };
            if new_prog >= 1.0 {
                completed.push((oid, tamer_cid));
            } else {
                updated.push((oid, new_prog));
            }
        }

        for (oid, prog) in updated {
            if let Some(ref mut net) = self.network {
                net.sync_dino_state_immediate(&self.world, &self.gameplay, oid, Some(prog), sim_now);
            }
        }
        for (oid, tamer_cid) in completed {
            self.gameplay.taming_progress.remove(&oid);
            if let Some(st) = self.gameplay.statuses.get_mut(&oid) {
                st.current_values[2] = 0.0;
                st.flags.unconscious = false;
            }
            if let Some(ai) = self.gameplay.active_dinos.get_mut(&oid) {
                ai.torpor = 0.0;
            }
            let _ = self
                .gameplay
                .tame_dino(&mut self.world, &self.physics, tamer_cid, Some(oid), None);
            if let Some(ref mut net) = self.network {
                if let Some((&did, _)) = net
                    .live
                    .dino_world_ids
                    .iter()
                    .find(|(_, wid)| **wid == oid)
                    && let Some(cs) = net.live.combat.players.get_mut(
                        &(crate::live_world_sync::DINO_COMBATANT_ID_OFFSET + did),
                    )
                {
                    cs.combatant.status.current_values[2] = 0.0;
                    cs.combatant.status.flags.unconscious = false;
                }
                net.sync_dino_state_immediate(&self.world, &self.gameplay, oid, Some(1.0), sim_now);
            }
        }
    }

    /// Test hook: runs one combat/projectile + unconscious-dino-taming step cleanly without
    /// spawning the real UDP server loop.
    #[doc(hidden)]
    pub fn debug_step_combat_and_taming(&mut self, dt_secs: f32, sim_now: f64, run_taming: bool) {
        self.sync_combat_dinos_before_tick();
        let evs = if let Some(ref mut net) = self.network {
            crate::live_world_sync::tick_live_subsystems(
                &mut net.live,
                &mut self.world,
                dt_secs,
                sim_now,
            )
        } else {
            Vec::new()
        };
        if !evs.is_empty() {
            self.propagate_combat_events_to_dinos(&evs, sim_now);
        }
        if let Some(ref mut net) = self.network {
            let wt = self.world.clock().world_time_seconds();
            reconcile_finished_reloads(net, &mut self.gameplay, wt);
        }
        if run_taming {
            self.tick_unconscious_dino_taming(dt_secs, sim_now);
        }
    }

    /// Test hook: joins a player on the live booted network without a UDP handshake.
    #[doc(hidden)]
    pub fn debug_join_player(
        &mut self,
        connection_id: u32,
        steam_id: u64,
        player_name: &str,
    ) -> Result<(), String> {
        self.on_player_joined(connection_id, steam_id, player_name.to_string())
    }

    /// Test hook: drains the live network RPC queue through the real dispatcher.
    #[doc(hidden)]
    pub fn debug_drain_rpcs(&mut self, sim_now: f64) -> Result<(), String> {
        let rpcs = self
            .network
            .as_ref()
            .map(|net| net.drain_rpcs())
            .unwrap_or_default();
        for rpc in rpcs {
            self.dispatch_pending_rpc(rpc, sim_now)?;
        }
        Ok(())
    }

    /// Test hook: flushes live mutations + player state and returns `.ark` v9 save bytes.
    #[doc(hidden)]
    pub fn debug_export_save_bytes(&mut self) -> Vec<u8> {
        if let Some(ref mut net) = self.network {
            let _ = crate::live_world_sync::flush_live_mutations_to_world(
                &mut self.world,
                &mut net.live,
            );
        }
        self.gameplay
            .persist_all_players(&mut self.world, &self.launch.map_name);
        self.export_stock_compatible_save_bytes()
    }
}

fn write_file_atomic(path: &std::path::Path, bytes: &[u8]) -> Result<(), String> {
    static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("create dir {}: {e}", parent.display()))?;
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("ark.{}.{seq}.tmp", std::process::id()));
    std::fs::write(&tmp, bytes).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path)
        .map_err(|e| format!("rename {} -> {}: {e}", tmp.display(), path.display()))
}

#[cfg(test)]
mod tests {
    use super::is_arkmods_command;

    #[test]
    fn arkmods_command_detection_requires_the_word() {
        assert!(is_arkmods_command("arkmods hello"));
        assert!(is_arkmods_command("arkmods cap 1"));
        assert!(is_arkmods_command("ARKMODS"));
        assert!(is_arkmods_command("  arkmods have 3  "));
        assert!(!is_arkmods_command("arkmodsmith"));
        assert!(!is_arkmods_command("say arkmods hello"));
        assert!(!is_arkmods_command(""));
    }
}
