//! Convert-Once Wave 2 Track C E2E proof: the 75 dropped `Server*` rows
//! (72 distinct names; `Server_FireAbilityA`/`B` and
//! `Server_ToggleHeadlights` each live on both ship classes) across the
//! five `rpc_world_tools` families dispatch through
//! [`WorldToolsDispatcher::dispatch`] with real authoritative state
//! mutation and typed outbound events for every name.

use ark_server::rpc_world_tools::{
    GpsMode, WorldToolsArgs, WorldToolsClientEvent, WorldToolsDispatcher, WORLD_TOOLS_RPCS,
};

fn args(flag: bool, int_value: i32, float_value: f32, s: &str, id: u64, values: Vec<f32>) -> WorldToolsArgs {
    WorldToolsArgs::new(flag, int_value, float_value, s.to_string(), id, values)
}

fn plain() -> WorldToolsArgs {
    args(true, 3, 42.5, "tag1", 99, vec![10.0, 20.0])
}

#[test]
fn every_world_tools_rpc_produces_an_outbound_event() {
    assert_eq!(WORLD_TOOLS_RPCS.len(), 72);
    let mut d = WorldToolsDispatcher::new();
    for name in WORLD_TOOLS_RPCS {
        let ev = d.dispatch(name, 7, &plain());
        assert!(!ev.is_empty(), "{name} produced no outbound event");
    }
    assert!(d.dispatch("ServerBogus", 7, &plain()).is_empty());
}

#[test]
fn gear_elevator_gps_nvg_transponder_and_honk_family() {
    let mut d = WorldToolsDispatcher::new();
    let ev = d.dispatch("ServerActivate", 1, &args(true, 0, 250.0, "", 4242, vec![]));
    let st = &d.elevators[&4242];
    assert!(st.activated);
    assert_eq!(st.activations, 1);
    assert!(st.target_height >= 250.0);
    assert!(matches!(ev[0], WorldToolsClientEvent::ElevatorActivated { actor: 4242, activated: true, .. }));

    d.dispatch("ServerSetActivateNightVision", 1, &args(true, 0, 0.0, "", 0, vec![]));
    assert!(d.gear[&1].night_vision_active);
    d.dispatch("ServerSetActivateNightVision", 1, &args(false, 0, 0.0, "", 0, vec![]));
    assert!(!d.gear[&1].night_vision_active);

    d.dispatch("ServerSetUseCompassInsteadOfGPS", 1, &args(true, 0, 0.0, "", 0, vec![]));
    assert!(d.gear[&1].compass_instead_of_gps);
    d.dispatch("ServerShowMapOnly", 1, &plain());
    assert_eq!(d.gear[&1].gps_mode, GpsMode::MapOnly);
    d.dispatch("ServerShowGPSOnly", 1, &plain());
    assert_eq!(d.gear[&1].gps_mode, GpsMode::GpsOnly);
    d.dispatch("ServerShowBoth", 1, &plain());
    assert_eq!(d.gear[&1].gps_mode, GpsMode::Both);
    let ev = d.dispatch("ServerShowNone", 1, &plain());
    assert_eq!(d.gear[&1].gps_mode, GpsMode::Hidden);
    assert!(matches!(ev[0], WorldToolsClientEvent::GpsModeChanged { mode: ref m, .. } if m == "None"));

    d.dispatch("ServerHonk", 1, &plain());
    let ev = d.dispatch("ServerHonk", 1, &plain());
    assert_eq!(d.gear[&1].honks, 2);
    assert_eq!(ev, vec![WorldToolsClientEvent::Honked { count: 2 }]);

    d.dispatch("ServerAttachToSelf", 1, &args(false, 0, 0.0, "", 777, vec![]));
    assert!(d.transponders[&777].attached_to_self);
    d.dispatch("ServerSetFrequency", 1, &args(false, 0, 87.5, "", 777, vec![]));
    assert_eq!(d.transponders[&777].frequency, 87.5);

    let ev = d.dispatch("ServerSwitchMap", 1, &args(false, 2, 0.0, "TheIsland", 0, vec![]));
    assert_eq!(d.session[&1].character_name, "TheIsland");
    assert!(matches!(ev[0], WorldToolsClientEvent::SessionFlag { ref kind, .. } if kind == "SwitchMap"));
}

#[test]
fn grapple_and_painting_stream_family() {
    let mut d = WorldToolsDispatcher::new();
    d.dispatch("Server_SuggestTetherLength", 2, &args(false, 0, 123.5, "", 0, vec![]));
    assert_eq!(d.grapples[&2].tether_length, 123.5);
    d.dispatch("Server_SuggestTetherLengths", 2, &args(false, 0, 0.0, "", 0, vec![50.0, 80.0, 120.0]));
    assert_eq!(d.grapples[&2].suggested_lengths, vec![50.0, 80.0, 120.0]);
    let ev = d.dispatch("Server_SyncOwnerInputs", 2, &args(false, 0, 0.0, "", 0, vec![0.75, -0.5]));
    assert_eq!(d.grapples[&2].forward_input, 0.75);
    assert_eq!(d.grapples[&2].strafe_input, -0.5);
    assert_eq!(d.grapples[&2].owner_input_syncs, 1);
    assert!(matches!(ev[0], WorldToolsClientEvent::GrappleUpdated { forward, strafe, .. } if forward == 0.75 && strafe == -0.5));

    d.dispatch("ServerRequestPaintingStream", 2, &args(false, 0, 0.0, "canvas-9", 0, vec![]));
    assert!(d.painting[&2].active);
    assert_eq!(d.painting[&2].painting_id, "canvas-9");
    d.dispatch("ServerSendNextChunk", 2, &args(false, 16, 0.0, "chunkdata", 0, vec![]));
    d.dispatch("ServerSendNextChunk", 2, &args(false, 16, 0.0, "chunkdata", 0, vec![]));
    assert_eq!(d.painting[&2].chunks_sent, 2);
    assert_eq!(d.painting[&2].bytes_buffered, 2 * ("chunkdata".len() + 16));
    let ev = d.dispatch("ServerCancelPaintingStream", 2, &plain());
    assert!(!d.painting[&2].active);
    assert!(d.painting[&2].cancelled);
    assert!(matches!(ev[0], WorldToolsClientEvent::PaintingStream { active: false, .. }));
}

#[test]
fn cross_ark_upload_download_payload_family() {
    let mut d = WorldToolsDispatcher::new();
    d.dispatch("ServerSendArkDataPayloadBegin", 3, &args(false, 0, 0.0, "begin", 0, vec![]));
    assert!(d.ark_payloads[&3].begun);
    let ev = d.dispatch("ServerSendArkDataPayloadEnd", 3, &args(false, 0, 0.0, "end", 0, vec![]));
    assert!(d.ark_payloads[&3].ended);
    assert!(matches!(ev[0], WorldToolsClientEvent::ArkDataStaged { ref phase, .. } if phase == "End"));

    d.dispatch("ServerCharacterUploadWithItems_Start", 3, &args(false, 0, 0.0, "char-payload", 0, vec![]));
    assert_eq!(d.uploads[&3].stage, "Started");
    d.dispatch("ServerCharacterUploadWithItems_CharaterPayload", 3, &args(false, 0, 0.0, "char-payload-v2", 0, vec![]));
    assert_eq!(d.uploads[&3].stage, "Payload");
    assert_eq!(d.uploads[&3].character_payload, "char-payload-v2");
    d.dispatch("ServerCharacterUploadWithItems_UploadItem", 3, &args(false, 0, 0.0, "", 1001, vec![]));
    d.dispatch("ServerCharacterUploadWithItems_UploadItem", 3, &args(false, 0, 0.0, "", 1002, vec![]));
    assert_eq!(d.uploads[&3].item_ids, vec![1001, 1002]);
    let ev = d.dispatch("ServerCharacterUploadWithItems_FinishAndCreateCharacter", 3, &plain());
    assert!(d.uploads[&3].created_character);
    assert!(matches!(ev[0], WorldToolsClientEvent::CharacterUpload { created: true, items_staged: 2, .. }));

    d.dispatch("ServerCheckIsValidPlayerToDownload", 3, &args(true, 0, 0.0, "", 0, vec![]));
    assert_eq!(d.downloads[&3].valid_player, Some(true));
    let ev = d.dispatch("ServerRequestSpawnPointsForDownloadedCharacters", 3, &args(false, 4, 0.0, "", 0, vec![]));
    assert_eq!(d.downloads[&3].spawn_points_requested, 1);
    assert!(matches!(ev[0], WorldToolsClientEvent::DownloadChecked { valid: true, spawn_points: 4 }));

    d.dispatch("ServerPermaAttachConfirmationResult", 3, &args(true, 0, 0.0, "", 0, vec![]));
    d.dispatch("ServerTransferredPlayerConfirmationResult", 3, &args(false, 0, 0.0, "", 0, vec![]));
    assert_eq!(d.confirmations[&3].perma_attach_result, Some(true));
    assert_eq!(d.confirmations[&3].transferred_result, Some(false));
}

#[test]
fn mission_companion_ship_and_stinger_family() {
    let mut d = WorldToolsDispatcher::new();
    d.dispatch("ServerRequestRelatedMissionData", 4, &plain());
    assert!(d.missions[&4].related_data_requested);
    d.dispatch("ServerMulticastRequiredProps", 4, &plain());
    assert!(d.missions[&4].required_props_sent);
    d.dispatch("ServerRequestStartMissionWithMissionTag", 4, &args(false, 0, 0.0, "MissionTagA", 0, vec![]));
    assert_eq!(d.missions[&4].active_tags, vec!["MissionTagA".to_string()]);
    d.dispatch("ServerRequestStartMission", 4, &args(false, 0, 0.0, "MissionB", 0, vec![]));
    assert_eq!(d.missions[&4].started_tag.as_deref(), Some("MissionB"));
    d.dispatch("ServerRequestEquipMissionItem", 4, &args(false, 0, 0.0, "", 314, vec![]));
    assert_eq!(d.missions[&4].equipped_item_id, 314);
    d.dispatch("ServerRequestMissionEligibilityCheck", 4, &plain());
    assert_eq!(d.missions[&4].eligibility_checks, 1);
    d.dispatch("ServerRequestCancelMission", 4, &plain());
    assert!(d.missions[&4].cancelled);
    assert_eq!(d.missions[&4].started_tag, None);
    d.dispatch("ServerRequestUpdateActiveMissionTags", 4, &args(false, 0, 0.0, "TagX,TagY", 0, vec![]));
    assert_eq!(d.missions[&4].active_tags, vec!["TagX".to_string(), "TagY".to_string()]);
    d.dispatch("ServerRequestCreateMissionDataBuff", 4, &plain());
    assert!(d.missions[&4].mission_buff_created);
    d.dispatch("ServerRequestShowLeaderboards", 4, &plain());
    assert!(d.missions[&4].leaderboards_shown);
    let ev = d.dispatch("ServerRequestHexagonTrade", 4, &args(false, 250, 0.0, "", 0, vec![]));
    assert_eq!(d.missions[&4].hexagon_balance, 0);
    assert!(matches!(ev[0], WorldToolsClientEvent::MissionUpdated { ref kind, .. } if kind == "HexagonTrade"));

    let ev = d.dispatch("Server_SetCompanionState", 4, &args(false, 7, 0.0, "", 0, vec![]));
    assert_eq!(d.companion[&4], 7);
    assert_eq!(ev, vec![WorldToolsClientEvent::CompanionUpdated { state: 7 }]);

    // Ship (PrimalShip) family keyed by actor id 9001.
    d.dispatch("Server_RequestCreateSteeringWheel", 4, &args(false, 0, 0.0, "", 9001, vec![]));
    assert!(d.ships[&9001].steering_wheel_created);
    d.dispatch("Server_HandleShipPitch", 4, &args(false, 0, -15.0, "", 9001, vec![]));
    assert_eq!(d.ships[&9001].pitch, -15.0);
    d.dispatch("Server_ResetPitch", 4, &args(false, 0, 0.0, "", 9001, vec![]));
    assert_eq!(d.ships[&9001].pitch, 0.0);
    d.dispatch("Server_ChangeLightColor", 4, &args(false, 3, 0.0, "", 9001, vec![]));
    assert_eq!(d.ships[&9001].light_color, 3);
    d.dispatch("Server_ToggleHeadlights", 4, &args(false, 0, 0.0, "", 9001, vec![]));
    assert!(d.ships[&9001].headlights_on);
    d.dispatch("Server_ActivateShield", 4, &args(true, 0, 0.0, "", 9001, vec![]));
    assert!(d.ships[&9001].shield_active);
    d.dispatch("Server_SetDefaultAbility", 4, &args(false, 2, 0.0, "", 9001, vec![]));
    assert_eq!(d.ships[&9001].default_ability, 2);
    d.dispatch("Server_RequestUpdateAbilityState", 4, &args(false, 1, 0.0, "", 9001, vec![]));
    assert_eq!(d.ships[&9001].ability_state_updates, 1);
    d.dispatch("Server_FireAbilityA", 4, &args(false, 0, 0.0, "", 9001, vec![]));
    d.dispatch("Server_FireAbilityB", 4, &args(false, 0, 0.0, "", 9001, vec![]));
    assert!(d.ships[&9001].ability_firing[0] && d.ships[&9001].ability_firing[1]);
    d.dispatch("Server_StopAbilityA", 4, &args(false, 0, 0.0, "", 9001, vec![]));
    d.dispatch("Server_StopAbilityB", 4, &args(false, 0, 0.0, "", 9001, vec![]));
    assert!(!d.ships[&9001].ability_firing[0] && !d.ships[&9001].ability_firing[1]);
    assert_eq!(d.ships[&9001].ability_stop_counts, [1, 1, 0, 0]);

    // Stinger (PrimalStingerShip) family keyed by actor id 9002.
    d.dispatch("Server_SetForwardInputMagnitude", 4, &args(false, 0, 0.8, "", 9002, vec![]));
    d.dispatch("Server_SetStrafeInputMagnitude", 4, &args(false, 0, -0.4, "", 9002, vec![]));
    assert_eq!(d.ships[&9002].forward_magnitude, 0.8);
    assert_eq!(d.ships[&9002].strafe_magnitude, -0.4);
    d.dispatch("Server_FireAbilityC", 4, &args(false, 0, 0.0, "", 9002, vec![]));
    d.dispatch("Server_FireAbilityD", 4, &args(false, 0, 0.0, "", 9002, vec![]));
    assert!(d.ships[&9002].ability_firing[2] && d.ships[&9002].ability_firing[3]);
    d.dispatch("Server_StopAbilityC", 4, &args(false, 0, 0.0, "", 9002, vec![]));
    d.dispatch("Server_StopAbilityD", 4, &args(false, 0, 0.0, "", 9002, vec![]));
    assert!(!d.ships[&9002].ability_firing[2] && !d.ships[&9002].ability_firing[3]);
    assert_eq!(d.ships[&9002].ability_fire_counts, [0, 0, 1, 1]);

    let ev = d.dispatch("ServerStartSurfaceCameraForPassenger", 4, &args(true, 0, 0.0, "", 0, vec![]));
    assert_eq!(d.surface_camera[&4], true);
    assert_eq!(ev, vec![WorldToolsClientEvent::SurfaceCamera { active: true }]);
}

#[test]
fn vivox_steam_vr_beacon_and_admin_icon_family() {
    let mut d = WorldToolsDispatcher::new();
    d.dispatch("ServerSetVRPlayer", 5, &args(true, 0, 0.0, "", 0, vec![]));
    assert!(d.session[&5].vr_player);
    d.dispatch("ServerSetSubscribedApp", 5, &args(false, 346110, 0.0, "", 0, vec![]));
    assert_eq!(d.session[&5].subscribed_app_ids, vec![346110]);
    d.dispatch("ServerRefreshSteamInventory", 5, &plain());
    assert_eq!(d.session[&5].steam_inventory_refreshes, 1);
    d.dispatch("ServerRemoveSteamItem", 5, &args(false, 42, 0.0, "", 0, vec![]));
    d.dispatch("ServerRemoveSteamItemSucceeded", 5, &args(true, 42, 0.0, "", 0, vec![]));
    assert_eq!(d.session[&5].steam_items_removed, 2);
    d.dispatch("ServerAddAchievementID", 5, &args(false, 101, 0.0, "", 0, vec![]));
    assert_eq!(d.session[&5].achievements, vec![101]);
    d.dispatch("ServerLoginToVivox", 5, &args(false, 0, 0.0, "user", 0, vec![]));
    assert!(d.session[&5].vivox_login_requested);
    d.dispatch("ServerSuccessfullyLoggedIntoVivox", 5, &plain());
    assert!(d.session[&5].vivox_logged_in);
    let ev = d.dispatch("ServerSetSupressAdminIcon", 5, &args(true, 0, 0.0, "", 0, vec![]));
    assert!(d.session[&5].suppress_admin_icon);
    assert!(matches!(ev[0], WorldToolsClientEvent::SessionFlag { ref kind, value: true, .. } if kind == "SuppressAdminIcon"));
    d.dispatch("ServerDPC", 5, &args(true, 9, 0.0, "dpc-payload", 0, vec![]));
    assert_eq!(d.session[&5].reservations, vec!["dpc-payload".to_string()]);
    d.dispatch("ServerReservationRequest", 5, &args(false, 1, 0.0, "beacon-1", 0, vec![]));
    assert_eq!(d.session[&5].reservations.len(), 2);
    d.dispatch("ServerCancelReservationRequest", 5, &plain());
    assert!(d.session[&5].reservation_cancelled);
    d.dispatch("ServerToggleAILogging", 5, &args(true, 0, 0.0, "", 0, vec![]));
    assert!(d.session[&5].ai_logging);

    let ev = d.dispatch("ServerRequestCreateNewPlayer", 5, &args(false, 0, 0.0, "SurvivorZed", 0, vec![]));
    assert!(d.session[&5].creation_finalized);
    assert_eq!(d.session[&5].character_name, "SurvivorZed");
    assert_eq!(ev, vec![WorldToolsClientEvent::PlayerCreationFinalized { name: "SurvivorZed".to_string() }]);
}
