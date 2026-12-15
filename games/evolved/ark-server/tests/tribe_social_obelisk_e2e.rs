//! Stage 88.56 E2E proof (< 2 s): tribe/alliance governance, 400-entry FIFO
//! tribe log, MOTD, admin `CheckCheatsPassword`/`ServerExec`, emote/paint, and
//! obelisk upload/list/download + tribute limits + boss-teleport validation.
//!
//! Drives the real wire route (`LiveDispatchers::handle_stock_rpc`, the same
//! function the runtime `StockServerRpc` arm calls) with positional
//! `gen_layouts` args, and asserts the real outbound `Client*` payload texts
//! queued for emission. Invite/accept have no stock `Server*` RPC (stock sends
//! them as UI data), so those two steps use the typed dispatcher requests.
//! A loopback UDP round-trip with 4096-byte buffers (>= the 2048-byte floor)
//! proves the payloads fit the transport untouched.

use ark_gameplay::dinos_breeding_cluster::{DinoRecord, Sex};
use ark_server::net_bridge::LiveDispatchers;
use ark_server::rpc_tribe_social::{TribeSocialClientEvent, TribeSocialRequest};
use ark_server_net::netguid::NetworkGuid;
use ark_server_net::replayout::PropValue;
use ark_world::store::ObjectId;
use std::net::UdpSocket;
use std::time::{Duration, Instant};

const RECV_BUF: usize = 4096;
const ADMIN_PW: &str = "adminpw";

fn outbound_texts(live: &LiveDispatchers) -> Vec<String> {
    live.outbound
        .iter()
        .map(|(_, e)| match e {
            ark_server::live_world_sync::OutboundClientEvent::BpNotification(t) => t.clone(),
            ark_server::live_world_sync::OutboundClientEvent::DinoCluster(e) => format!("DinoCluster({e:?})"),
            other => other.describe(),
        })
        .collect()
}

fn gov_struct(pin: i32, dino: i32, structure: i32, taming: i32, unclaim: i32) -> PropValue {
    PropValue::Struct(vec![
        PropValue::Int32(pin),
        PropValue::Int32(dino),
        PropValue::Int32(structure),
        PropValue::Int32(taming),
        PropValue::Int32(unclaim),
    ])
}

#[test]
fn tribe_social_obelisk_e2e_all_flows() {
    let wall = Instant::now();
    const { assert!(RECV_BUF >= 2048) };
    let mut live = LiveDispatchers::new();
    live.tribe_social.server_admin_password = Some(ADMIN_PW.to_string());

    // --- Tribe create (wire: TribeName Str@0, TribeGovernment Struct@1) ---
    let n = live.handle_stock_rpc(1, "ServerRequestCreateNewTribe", &[PropValue::Str("Alpha".into()), gov_struct(0, 0, 0, 0, 1)], 0.0);
    assert!(n >= 1, "create tribe events: {n}");
    let tribe1 = live.tribes.tribe_of(1).expect("player1 in tribe");
    assert_eq!(live.tribes.tribes[&tribe1].name, "Alpha");
    assert!(outbound_texts(&live).iter().any(|t| t.contains("TribeCreated")), "created payload: {:?}", outbound_texts(&live));

    // --- Invite/accept (typed; no stock Server* RPC exists) ---
    let ev = live.tribe_social.handle(TribeSocialRequest::InviteMember { inviter: 1, invitee: 2 }, &mut live.tribes);
    assert!(matches!(ev[0], TribeSocialClientEvent::MemberInvited { .. }), "{ev:?}");
    let ev = live.tribe_social.handle(TribeSocialRequest::AcceptInvite { player: 2 }, &mut live.tribes);
    assert!(matches!(ev[0], TribeSocialClientEvent::MemberJoined { player: 2, .. }), "{ev:?}");
    // Decline path: invite player 9, decline.
    live.tribe_social.handle(TribeSocialRequest::InviteMember { inviter: 1, invitee: 9 }, &mut live.tribes);
    assert!(matches!(live.tribe_social.handle(TribeSocialRequest::DeclineInvite { player: 9 }, &mut live.tribes)[0], TribeSocialClientEvent::InviteDeclined { .. }));

    // --- Promote/demote by sorted member index (wire Int@0; members [1,2]) ---
    assert!(live.handle_stock_rpc(1, "ServerRequestPromotePlayerInMyTribe", &[PropValue::Int32(1)], 0.0) >= 1);
    assert!(live.tribes.tribes[&tribe1].members[&2].is_admin, "player2 promoted to admin");
    assert!(live.handle_stock_rpc(1, "ServerRequestDemotePlayerInMyTribe", &[PropValue::Int32(1)], 0.0) >= 1);
    assert!(!live.tribes.tribes[&tribe1].members[&2].is_admin, "player2 demoted");

    // --- Rank groups 0..10 (wire) ---
    assert!(live.handle_stock_rpc(1, "ServerTribeRequestAddRankGroup", &[PropValue::Str("Officers".into())], 0.0) >= 1);
    assert!(live.handle_stock_rpc(1, "ServerTribeRequestApplyRankGroupSettings", &[PropValue::Int32(0), PropValue::Str("1,2,3,4,5".into())], 0.0) >= 1);
    let g = &live.tribe_social.rank_groups[&tribe1][0];
    assert_eq!((g.activation_rank, g.inventory_rank, g.riding_rank, g.demolish_rank, g.invite_rank), (1, 2, 3, 4, 5));
    assert!(live.handle_stock_rpc(1, "ServerRequestSetTribeMemberGroupRank", &[PropValue::Int32(1), PropValue::Int32(0)], 0.0) >= 1);
    assert_eq!(live.tribe_social.member_group_ranks[&2], 0);
    // Out-of-range settings rejected, not clamped silently.
    let before = live.tribe_social.rank_groups[&tribe1][0].clone();
    live.handle_stock_rpc(1, "ServerTribeRequestApplyRankGroupSettings", &[PropValue::Int32(0), PropValue::Str("99,0,0,0,0".into())], 0.0);
    assert_eq!(live.tribe_social.rank_groups[&tribe1][0], before);
    assert!(live.handle_stock_rpc(1, "ServerTribeRequestRemoveRankGroup", &[PropValue::Int32(0)], 0.0) >= 1);
    assert!(live.tribe_social.rank_groups[&tribe1].is_empty(), "rank group removed");

    // --- Government (wire Int bitmask@0) + rename (wire Str@0) ---
    assert!(live.handle_stock_rpc(1, "ServerRequestSetTribeGovernment", &[PropValue::Int32(0b10101)], 0.0) >= 1);
    let gov = live.tribe_social.governments[&tribe1];
    assert_eq!((gov.pin_code_mode, gov.structure_ownership_mode, gov.dino_unclaim_admin_only), (1, 1, 1));
    assert!(live.handle_stock_rpc(1, "ServerRequestRenameTribe", &[PropValue::Str("AlphaPrime".into())], 0.0) >= 1);
    assert_eq!(live.tribes.tribes[&tribe1].name, "AlphaPrime");

    // --- Second tribe + alliance (wire new, typed accept, wire promote/leave) ---
    assert!(live.handle_stock_rpc(3, "ServerRequestCreateNewTribe", &[PropValue::Str("Beta".into()), gov_struct(0, 0, 0, 0, 0)], 0.0) >= 1);
    let tribe2 = live.tribes.tribe_of(3).expect("player3 in tribe2");
    assert_ne!(tribe1, tribe2);
    assert!(live.handle_stock_rpc(1, "ServerTribeRequestNewAlliance", &[PropValue::Str("Pact".into())], 0.0) >= 1);
    let ev = live.tribe_social.handle(TribeSocialRequest::AcceptAlliance { caller: 3, alliance_id: 1 }, &mut live.tribes);
    assert!(matches!(ev[0], TribeSocialClientEvent::AllianceJoined { alliance_id: 1, .. }), "{ev:?}");
    assert!(live.tribes.is_same_or_allied(tribe1, tribe2));
    assert!(live.handle_stock_rpc(1, "ServerRequestPromoteAllianceMember", &[PropValue::UInt32(1), PropValue::UInt32(3)], 0.0) >= 1);
    assert!(outbound_texts(&live).iter().any(|t| t.contains("AllianceMemberPromoted")), "alliance promote payload");
    assert!(live.handle_stock_rpc(1, "ServerRequestLeaveAlliance", &[PropValue::UInt32(1)], 0.0) >= 1);
    assert!(!live.tribes.is_same_or_allied(tribe1, tribe2));

    // --- Kick (wire index) + leave (wire) ---
    live.tribe_social.handle(TribeSocialRequest::InviteMember { inviter: 1, invitee: 4 }, &mut live.tribes);
    live.tribe_social.handle(TribeSocialRequest::AcceptInvite { player: 4 }, &mut live.tribes);
    // members sorted [1,2,4]; index 2 = player4
    assert!(live.handle_stock_rpc(1, "ServerRequestRemovePlayerIndexFromMyTribe", &[PropValue::Int32(2)], 0.0) >= 1);
    assert!(live.tribes.tribe_of(4).is_none(), "player4 kicked");
    assert!(live.handle_stock_rpc(2, "ServerRequestLeaveTribe", &[], 0.0) >= 1);
    assert!(live.tribes.tribe_of(2).is_none(), "player2 left");

    // --- Ownership transfer (wire index @0): 1 -> 5 -> back to 1 ---
    live.tribe_social.handle(TribeSocialRequest::InviteMember { inviter: 1, invitee: 5 }, &mut live.tribes);
    live.tribe_social.handle(TribeSocialRequest::AcceptInvite { player: 5 }, &mut live.tribes);
    assert!(live.handle_stock_rpc(1, "ServerRequestTransferOwnershipInMyTribe", &[PropValue::Int32(1)], 0.0) >= 1);
    assert_eq!(live.tribes.tribes[&tribe1].owner_id, 5, "ownership transferred to player5");
    assert!(live.handle_stock_rpc(5, "ServerRequestTransferOwnershipInMyTribe", &[PropValue::Int32(0)], 0.0) >= 1);
    assert_eq!(live.tribes.tribes[&tribe1].owner_id, 1, "ownership transferred back");

    // --- 400-entry FIFO tribe log (wire request) ---
    for i in 0..450 {
        live.tribe_social.handle(TribeSocialRequest::AppendLog { tribe: tribe1, line: format!("line-{i}") }, &mut live.tribes);
    }
    let log = live.tribe_social.tribe_log(tribe1);
    assert_eq!(log.len(), 400);
    assert_eq!(log[0], "line-50");
    assert_eq!(log[399], "line-449");
    let mark = live.outbound.len();
    assert!(live.handle_stock_rpc(1, "ServerRequestTribeLog", &[], 10.0) >= 400);
    let texts: Vec<String> = live.outbound.iter().skip(mark).filter_map(|(_, e)| match e { ark_server::live_world_sync::OutboundClientEvent::BpNotification(t) => Some(t.clone()), _ => None }).collect();
    assert!(texts.iter().any(|t| t.contains("ClientStartReceivingTribeLog")), "log start");
    assert!(texts.iter().any(|t| t.contains("ClientReceiveTribeLog:tribe=") && t.contains("line-50")), "log first retained line sent");
    assert!(texts.iter().any(|t| t.contains("ClientEndReceivingTribeLog")), "log end");
    // 1 s throttle: immediate re-request rejects.
    let throttled_before = live.outbound.len();
    live.handle_stock_rpc(1, "ServerRequestTribeLog", &[], 10.5);
    let throttled: Vec<String> = live.outbound.iter().skip(throttled_before).filter_map(|(_, e)| match e { ark_server::live_world_sync::OutboundClientEvent::BpNotification(t) => Some(t.clone()), _ => None }).collect();
    assert!(!throttled.iter().any(|t| t.contains("ClientReceiveTribeLog")), "throttled re-request sends no log lines: {throttled:?}");

    // --- Online list (wire) ---
    assert!(live.handle_stock_rpc(1, "ServerRequestMyTribeOnlineList", &[], 0.0) >= 1);
    assert!(outbound_texts(&live).iter().any(|t| t.contains("ClientReceiveMyTribeOnlineList")), "online list payload");

    // --- Admin auth + ServerExec (wire Str@0) ---
    live.handle_stock_rpc(1, "ServerExec", &[PropValue::Str("listtribes".into())], 0.0);
    assert!(outbound_texts(&live).iter().any(|t| t.contains("requires admin")), "non-admin exec rejected before auth");
    live.handle_stock_rpc(1, "CheckCheatsPassword", &[PropValue::Str("wrong".into())], 0.0);
    assert!(!live.tribe_social.is_admin(1));
    assert!(live.handle_stock_rpc(1, "CheckCheatsPassword", &[PropValue::Str(ADMIN_PW.into())], 0.0) >= 1);
    assert!(live.tribe_social.is_admin(1), "correct password marks admin");
    assert!(live.handle_stock_rpc(1, "ServerExec", &[PropValue::Str("listtribes".into())], 0.0) >= 1);
    assert!(outbound_texts(&live).iter().any(|t| t.contains("ServerExec:listtribes") && t.contains("tribes=2")), "exec output payload: {:?}", outbound_texts(&live));

    // --- MOTD set/read/get (wire) ---
    assert!(live.handle_stock_rpc(1, "ServerSetMessageOfTheDay", &[PropValue::Str("Welcome to AlphaPrime!".into())], 0.0) >= 1);
    assert_eq!(live.tribe_social.motd, "Welcome to AlphaPrime!");
    assert!(live.handle_stock_rpc(1, "ServerReadMessageOFTheDay", &[PropValue::Object(NetworkGuid::INVALID), PropValue::Bool(true), PropValue::Bool(true)], 0.0) >= 1);
    assert!(outbound_texts(&live).iter().any(|t| t.contains("ClientGetMessageOfTheDay:Welcome to AlphaPrime!")), "MOTD read payload");
    assert!(live.handle_stock_rpc(1, "ServerGetMessageOfTheDay", &[], 0.0) >= 1);

    // --- Emote + painting (wire) ---
    assert!(live.handle_stock_rpc(1, "PlayEmoteAnimation", &[PropValue::Byte(7)], 0.0) >= 1);
    assert_eq!(live.tribe_social.emotes[&1], 7);
    assert!(live.handle_stock_rpc(1, "InitCharacterPainting", &[PropValue::Object(NetworkGuid(9001))], 0.0) >= 1);
    assert_eq!(live.tribe_social.paintings[&1].0, 9001);
    let paints = vec![PropValue::Int32(1), PropValue::Int32(2), PropValue::Int32(3)];
    assert!(live.handle_stock_rpc(1, "ServerPaint", &[PropValue::Object(NetworkGuid(4242)), PropValue::Array(paints), PropValue::Bool(true), PropValue::Bool(false)], 0.0) >= 1);
    assert!(outbound_texts(&live).iter().any(|t| t.contains("ClientNotifyPaintFinished") || t.contains("PaintBatch")), "paint payload");

    // --- Obelisk: upload dino (wire Object guid@0) -> listing -> download ---
    let mut rex = DinoRecord::new(10, "Rex_Character_BP_C", Sex::Female);
    rex.name = "Rexy".into();
    rex.tamed = true;
    rex.owner_player_id = 1;
    rex.tribe_id = tribe1.max(0) as u64;
    rex.drag_weight = 100.0;
    rex.level = 88;
    live.dinos.dinos.push(rex);
    let oid = ObjectId { index: 10, generation: 0 };
    let dino_guid = NetworkGuid(777);
    live.net_guid_to_world.insert(dino_guid, oid);
    live.dino_world_ids.insert(10, oid);
    assert!(live.handle_stock_rpc(1, "ServerUploadDino", &[PropValue::Object(dino_guid)], 100.0) >= 1, "upload dino events");
    assert_eq!(live.dinos.cluster.store.dinos.len(), 1, "dino stored in cluster");
    let key = live.dinos.cluster.store.dinos.keys().next().cloned().unwrap();
    assert!(key.contains("Rexy"), "cluster key from live record: {key}");

    live.outbound.clear();
    assert!(live.handle_stock_rpc(1, "ServerLoadUploadedDinos", &[], 101.0) >= 1);
    let texts = outbound_texts(&live);
    assert!(texts.iter().any(|t| t.contains("ClientUploadedDinosLoaded:count=1") && t.contains("Rex_Character_BP_C")), "real dino listing payload: {texts:?}");
    assert!(texts.iter().any(|t| t.contains("ClientSetArkTributeLimits") && t.contains("maxItems=50") && t.contains("maxDinos=50")), "tribute limits payload: {texts:?}");

    // Survivor upload -> characters listing.
    live.handle_stock_rpc(1, "ServerUploadCurrentCharacterAndItems", &[PropValue::Object(NetworkGuid(31))], 102.0);
    live.outbound.clear();
    live.handle_stock_rpc(1, "ServerLoadUploadedCharacters", &[], 103.0);
    assert!(outbound_texts(&live).iter().any(|t| t.contains("ClientUploadedCharactersLoaded:count=1")), "character listing payload");

    // Download by wire listing index (Int@0).
    live.outbound.clear();
    assert!(live.handle_stock_rpc(1, "ServerRequestDownloadDino", &[PropValue::Int32(0)], 104.0) >= 1);
    assert!(live.dinos.cluster.store.dinos.is_empty(), "download consumed the upload");
    assert!(outbound_texts(&live).iter().any(|t| t.contains("ClientDownloadDinoRequestFinished:success=true")), "download finished payload");

    // Tribute limits gate: NoTributeDownloads zeroes maxima and blocks download.
    // (re-upload, block, assert payload + rejection, unblock, download)
    assert!(live.handle_stock_rpc(1, "ServerUploadDino", &[PropValue::Object(dino_guid)], 105.0) >= 1);
    live.dinos.handle(ark_server::rpc_dinos_cluster::DinoClusterRequest::SetArkTributeLimits { no_tribute_downloads: true, allow_element_transfer: false });
    live.outbound.clear();
    live.handle_stock_rpc(1, "ServerLoadUploadedDinos", &[], 106.0);
    assert!(outbound_texts(&live).iter().any(|t| t.contains("maxItems=0") && t.contains("allowElementTransfer=false")), "blocked tribute payload");
    live.handle_stock_rpc(1, "ServerRequestDownloadDino", &[PropValue::Int32(0)], 107.0);
    assert_eq!(live.dinos.cluster.store.dinos.len(), 1, "blocked download keeps upload stored");
    live.dinos.handle(ark_server::rpc_dinos_cluster::DinoClusterRequest::SetArkTributeLimits { no_tribute_downloads: false, allow_element_transfer: true });
    live.handle_stock_rpc(1, "ServerRequestDownloadDino", &[PropValue::Int32(0)], 108.0);
    assert!(live.dinos.cluster.store.dinos.is_empty());

    // --- Boss teleport validation: 10 players / 20 dinos / drag <= 560 ---
    let evs = live.handle_boss_teleport(1, 200.0);
    assert!(matches!(evs[0], ark_server::rpc_dinos_cluster::DinoClusterClientEvent::BossTeleportStarted { .. }), "boss teleport started: {evs:?}");
    assert!(outbound_texts(&live).iter().any(|t| t.contains("BossTeleportStarted:players=1,dinos=")), "boss payload with live party counts");
    // Drag-weight gate: one 600-weight dino rejects the whole teleport.
    let mut heavy = DinoRecord::new(11, "Mammoth_Character_BP_C", Sex::Male);
    heavy.tamed = true;
    heavy.tribe_id = tribe1.max(0) as u64;
    heavy.drag_weight = 600.0;
    live.dinos.dinos.push(heavy);
    let evs = live.handle_boss_teleport(1, 201.0);
    assert!(matches!(&evs[0], ark_server::rpc_dinos_cluster::DinoClusterClientEvent::Rejected { reason } if reason.contains("DragWeightExceeded")), "drag gate: {evs:?}");
    // Dino-count gate: >20 tamed tribe dinos rejects.
    live.dinos.dinos.retain(|d| d.id != 11);
    for i in 0..25u64 {
        let mut d = DinoRecord::new(100 + i, "Dodo_Character_BP_C", Sex::Female);
        d.tamed = true;
        d.tribe_id = tribe1.max(0) as u64;
        d.drag_weight = 10.0;
        live.dinos.dinos.push(d);
    }
    let evs = live.handle_boss_teleport(1, 202.0);
    assert!(matches!(&evs[0], ark_server::rpc_dinos_cluster::DinoClusterClientEvent::Rejected { reason } if reason.contains("BossDinoLimit")), "dino-count gate: {evs:?}");
    live.dinos.dinos.retain(|d| d.id < 100);

    // --- UDP transport: payloads survive a 4096-byte (>=2048) loopback round-trip ---
    live.handle_stock_rpc(1, "ServerReadMessageOFTheDay", &[], 300.0);
    let payload = outbound_texts(&live).into_iter().find(|t| t.contains("ClientGetMessageOfTheDay")).expect("MOTD payload present");
    let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
    let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
    receiver.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    sender.send_to(payload.as_bytes(), receiver.local_addr().unwrap()).unwrap();
    let mut buf = vec![0u8; RECV_BUF];
    let (n, _) = receiver.recv_from(&mut buf).unwrap();
    assert_eq!(&buf[..n], payload.as_bytes(), "payload intact over UDP");

    let elapsed = wall.elapsed().as_secs_f64();
    eprintln!("tribe_social_obelisk_e2e wall={elapsed:.3}s");
    assert!(elapsed < 2.0, "must finish < 2 s, took {elapsed:.3} s");
}
