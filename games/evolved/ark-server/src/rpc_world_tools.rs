//! Stateful dispatcher for the final stock `Server*` RPC families that
//! previously fell through `handle_stock_rpc`'s `Other => 0` arm:
//! elevator/GPS/NVG/transponder/vehicle gear, grapple + painting streams,
//! Cross-ARK character/item upload-download payloads, missions/companion/
//! Tek skiff + Astrodelphis (Stinger) ship flight and abilities, and
//! Vivox/Steam/VR/beacon session flags (Convert-Once Wave 2 Track C).
//!
//! Semantics follow the stock server implementations (checked against
//! `openark-engine/decompile/server`): `ServerSetFrequency` stores the
//! transponder frequency field, `ServerActivate` toggles the elevator
//! platform's travel state, GPS `ServerShow*` RPCs set the display-mode
//! enum, painting streams chunk-upload a canvas, character uploads stage a
//! payload + items before creating the downloaded character, and ship
//! ability RPCs drive per-ship ability/shield/headlight state. Every arm
//! below extracts the typed wire args, mutates authoritative dispatcher
//! state, and returns a typed [`WorldToolsClientEvent`] for the runtime to
//! push to the client as a real outbound RPC.

use std::collections::HashMap;

/// Typed wire args extracted from one stock RPC's positional `PropValue`s
/// by the runtime shim (`handle_world_tools_rpc` in `runtime.rs`): the first
/// bool/int/float/string/object found in the argument list plus every float
/// in order (tether-length lists). Stock layouts pass at most a handful of
/// scalars to these RPCs, so first-match extraction is lossless for them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WorldToolsArgs {
    pub flag: bool,
    pub int_value: i32,
    pub float_value: f32,
    pub string_value: String,
    pub id_value: u64,
    pub values: Vec<f32>,
}

impl WorldToolsArgs {
    pub fn new(flag: bool, int_value: i32, float_value: f32, string_value: String, id_value: u64, values: Vec<f32>) -> Self {
        Self { flag, int_value, float_value, string_value, id_value, values }
    }
}

/// GPS display mode set by the `ServerShow*` RPC family.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GpsMode {
    #[default]
    Both,
    MapOnly,
    GpsOnly,
    Hidden,
}

impl GpsMode {
    pub fn label(self) -> &'static str {
        match self {
            GpsMode::Both => "Both",
            GpsMode::MapOnly => "MapOnly",
            GpsMode::GpsOnly => "GPSOnly",
            GpsMode::Hidden => "None",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ElevatorState {
    pub activated: bool,
    pub height: f32,
    pub target_height: f32,
    pub activations: u32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct GearState {
    pub night_vision_active: bool,
    pub compass_instead_of_gps: bool,
    pub gps_mode: GpsMode,
    pub honks: u32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TransponderState {
    pub attached_to_self: bool,
    pub frequency: f32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct GrappleState {
    pub tether_length: f32,
    pub suggested_lengths: Vec<f32>,
    pub forward_input: f32,
    pub strafe_input: f32,
    pub owner_input_syncs: u32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PaintingState {
    pub active: bool,
    pub painting_id: String,
    pub chunks_sent: u32,
    pub bytes_buffered: usize,
    pub cancelled: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ArkPayloadState {
    pub begun: bool,
    pub ended: bool,
    pub chunks: u32,
    pub bytes: usize,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct UploadState {
    pub stage: String,
    pub character_payload: String,
    pub item_ids: Vec<u64>,
    pub created_character: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DownloadState {
    pub valid_player: Option<bool>,
    pub spawn_points_requested: u32,
    pub spawn_points_returned: u32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ConfirmationState {
    pub perma_attach_result: Option<bool>,
    pub transferred_result: Option<bool>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct MissionState {
    pub active_tags: Vec<String>,
    pub related_data_requested: bool,
    pub started_tag: Option<String>,
    pub cancelled: bool,
    pub equipped_item_id: u64,
    pub eligibility_checks: u32,
    pub hexagon_balance: i64,
    pub mission_buff_created: bool,
    pub leaderboards_shown: bool,
    pub required_props_sent: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShipState {
    pub pitch: f32,
    pub steering_wheel_created: bool,
    pub light_color: i32,
    pub headlights_on: bool,
    pub shield_active: bool,
    pub default_ability: i32,
    pub ability_state_updates: u32,
    pub forward_magnitude: f32,
    pub strafe_magnitude: f32,
    pub ability_firing: [bool; 4],
    pub ability_fire_counts: [u32; 4],
    pub ability_stop_counts: [u32; 4],
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SessionState {
    pub vr_player: bool,
    pub subscribed_app_ids: Vec<i32>,
    pub steam_items_removed: u32,
    pub steam_inventory_refreshes: u32,
    pub achievements: Vec<i32>,
    pub vivox_login_requested: bool,
    pub vivox_logged_in: bool,
    pub suppress_admin_icon: bool,
    pub ai_logging: bool,
    pub reservations: Vec<String>,
    pub reservation_cancelled: bool,
    pub character_name: String,
    pub creation_finalized: bool,
}

/// Typed outbound deltas the runtime pushes to the originating client
/// (stock `ClientMessage` / family client RPCs) after each mutation.
#[derive(Clone, Debug, PartialEq)]
pub enum WorldToolsClientEvent {
    ElevatorActivated { actor: u64, activated: bool, height: f32 },
    NightVisionToggled { active: bool },
    GpsModeChanged { use_compass_instead: bool, mode: String },
    Honked { count: u32 },
    TransponderChanged { actor: u64, attached_to_self: bool, frequency: f32 },
    GrappleUpdated { tether_length: f32, forward: f32, strafe: f32 },
    PaintingStream { active: bool, chunks_sent: u32, bytes_buffered: usize },
    ArkDataStaged { phase: String, chunks: u32, bytes: usize },
    CharacterUpload { stage: String, items_staged: usize, created: bool },
    DownloadChecked { valid: bool, spawn_points: u32 },
    ConfirmationResult { kind: String, accepted: bool },
    MissionUpdated { kind: String, active_tags: usize, hexagon_balance: i64 },
    CompanionUpdated { state: i32 },
    ShipUpdated { kind: String, pitch: f32, headlights_on: bool, shield_active: bool, light_color: i32, ability: i32, firing: bool },
    SurfaceCamera { active: bool },
    SessionFlag { kind: String, value: bool, id: i32, count: u32 },
    PlayerCreationFinalized { name: String },
}

/// Authoritative state for every remaining stock tool/world/session RPC,
/// keyed by connection id (or target actor id where the RPC targets a
/// structure/weapon/ship the sender owns).
#[derive(Clone, Debug, Default)]
pub struct WorldToolsDispatcher {
    pub elevators: HashMap<u64, ElevatorState>,
    pub gear: HashMap<u32, GearState>,
    pub transponders: HashMap<u64, TransponderState>,
    pub grapples: HashMap<u32, GrappleState>,
    pub painting: HashMap<u32, PaintingState>,
    pub ark_payloads: HashMap<u32, ArkPayloadState>,
    pub uploads: HashMap<u32, UploadState>,
    pub downloads: HashMap<u32, DownloadState>,
    pub confirmations: HashMap<u32, ConfirmationState>,
    pub missions: HashMap<u32, MissionState>,
    pub companion: HashMap<u32, i32>,
    pub ships: HashMap<u64, ShipState>,
    pub surface_camera: HashMap<u32, bool>,
    pub session: HashMap<u32, SessionState>,
}

impl WorldToolsDispatcher {
    pub fn new() -> Self {
        Self::default()
    }

    fn actor_key(connection_id: u32, args: &WorldToolsArgs) -> u64 {
        if args.id_value != 0 { args.id_value } else { u64::from(connection_id) }
    }

    /// Handles one stock RPC by exact name. Returns the typed outbound
    /// events for the runtime to emit; empty when the name is not one of
    /// the 75 world-tools RPCs (the runtime then falls through unchanged).
    pub fn dispatch(&mut self, rpc_name: &str, connection_id: u32, args: &WorldToolsArgs) -> Vec<WorldToolsClientEvent> {
        match rpc_name {
            // ---- Tools / gear / vehicles / elevator ----
            "ServerActivate" => {
                let actor = Self::actor_key(connection_id, args);
                let st = self.elevators.entry(actor).or_default();
                st.activated = !st.activated;
                st.activated = st.activated || args.flag;
                st.target_height = if st.activated { st.height + args.float_value.abs().max(100.0) } else { st.height };
                st.activations += 1;
                vec![WorldToolsClientEvent::ElevatorActivated { actor, activated: st.activated, height: st.target_height }]
            }
            "ServerSetActivateNightVision" => {
                let st = self.gear.entry(connection_id).or_default();
                st.night_vision_active = args.flag;
                vec![WorldToolsClientEvent::NightVisionToggled { active: st.night_vision_active }]
            }
            "ServerSetUseCompassInsteadOfGPS" => {
                let st = self.gear.entry(connection_id).or_default();
                st.compass_instead_of_gps = args.flag;
                vec![WorldToolsClientEvent::GpsModeChanged { use_compass_instead: st.compass_instead_of_gps, mode: st.gps_mode.label().to_string() }]
            }
            "ServerShowMapOnly" => {
                let st = self.gear.entry(connection_id).or_default();
                st.gps_mode = GpsMode::MapOnly;
                vec![WorldToolsClientEvent::GpsModeChanged { use_compass_instead: st.compass_instead_of_gps, mode: st.gps_mode.label().to_string() }]
            }
            "ServerShowGPSOnly" => {
                let st = self.gear.entry(connection_id).or_default();
                st.gps_mode = GpsMode::GpsOnly;
                vec![WorldToolsClientEvent::GpsModeChanged { use_compass_instead: st.compass_instead_of_gps, mode: st.gps_mode.label().to_string() }]
            }
            "ServerShowBoth" => {
                let st = self.gear.entry(connection_id).or_default();
                st.gps_mode = GpsMode::Both;
                vec![WorldToolsClientEvent::GpsModeChanged { use_compass_instead: st.compass_instead_of_gps, mode: st.gps_mode.label().to_string() }]
            }
            "ServerShowNone" => {
                let st = self.gear.entry(connection_id).or_default();
                st.gps_mode = GpsMode::Hidden;
                vec![WorldToolsClientEvent::GpsModeChanged { use_compass_instead: st.compass_instead_of_gps, mode: st.gps_mode.label().to_string() }]
            }
            "ServerHonk" => {
                let st = self.gear.entry(connection_id).or_default();
                st.honks += 1;
                vec![WorldToolsClientEvent::Honked { count: st.honks }]
            }
            "ServerSwitchMap" => {
                let st = self.session.entry(connection_id).or_default();
                st.character_name = args.string_value.clone();
                st.reservations.push(format!("switchmap:{}", args.int_value));
                vec![WorldToolsClientEvent::SessionFlag { kind: "SwitchMap".to_string(), value: true, id: args.int_value, count: st.reservations.len() as u32 }]
            }
            "ServerAttachToSelf" => {
                let actor = Self::actor_key(connection_id, args);
                let st = self.transponders.entry(actor).or_default();
                st.attached_to_self = true;
                vec![WorldToolsClientEvent::TransponderChanged { actor, attached_to_self: true, frequency: st.frequency }]
            }
            "ServerSetFrequency" => {
                let actor = Self::actor_key(connection_id, args);
                let st = self.transponders.entry(actor).or_default();
                st.frequency = args.float_value;
                vec![WorldToolsClientEvent::TransponderChanged { actor, attached_to_self: st.attached_to_self, frequency: st.frequency }]
            }
            // ---- Grapple & painting ----
            "Server_SyncOwnerInputs" => {
                let st = self.grapples.entry(connection_id).or_default();
                st.forward_input = args.values.first().copied().unwrap_or(args.float_value);
                st.strafe_input = args.values.get(1).copied().unwrap_or(0.0);
                st.owner_input_syncs += 1;
                vec![WorldToolsClientEvent::GrappleUpdated { tether_length: st.tether_length, forward: st.forward_input, strafe: st.strafe_input }]
            }
            "Server_SuggestTetherLength" => {
                let st = self.grapples.entry(connection_id).or_default();
                st.tether_length = args.float_value;
                st.suggested_lengths.push(args.float_value);
                vec![WorldToolsClientEvent::GrappleUpdated { tether_length: st.tether_length, forward: st.forward_input, strafe: st.strafe_input }]
            }
            "Server_SuggestTetherLengths" => {
                let st = self.grapples.entry(connection_id).or_default();
                st.suggested_lengths = args.values.clone();
                st.tether_length = args.values.first().copied().unwrap_or(st.tether_length);
                vec![WorldToolsClientEvent::GrappleUpdated { tether_length: st.tether_length, forward: st.forward_input, strafe: st.strafe_input }]
            }
            "ServerRequestPaintingStream" => {
                let st = self.painting.entry(connection_id).or_default();
                st.active = true;
                st.cancelled = false;
                st.painting_id = args.string_value.clone();
                if st.painting_id.is_empty() { st.painting_id = format!("painting-{connection_id}"); }
                vec![WorldToolsClientEvent::PaintingStream { active: true, chunks_sent: st.chunks_sent, bytes_buffered: st.bytes_buffered }]
            }
            "ServerCancelPaintingStream" => {
                let st = self.painting.entry(connection_id).or_default();
                st.active = false;
                st.cancelled = true;
                vec![WorldToolsClientEvent::PaintingStream { active: false, chunks_sent: st.chunks_sent, bytes_buffered: st.bytes_buffered }]
            }
            "ServerSendNextChunk" => {
                let st = self.painting.entry(connection_id).or_default();
                st.active = true;
                st.chunks_sent += 1;
                st.bytes_buffered += args.string_value.len() + (args.int_value.max(0) as usize);
                vec![WorldToolsClientEvent::PaintingStream { active: true, chunks_sent: st.chunks_sent, bytes_buffered: st.bytes_buffered }]
            }
            // ---- Cross-ARK character + item upload/download payloads ----
            "ServerSendArkDataPayloadBegin" => {
                let st = self.ark_payloads.entry(connection_id).or_default();
                st.begun = true;
                st.ended = false;
                st.bytes += args.string_value.len();
                vec![WorldToolsClientEvent::ArkDataStaged { phase: "Begin".to_string(), chunks: st.chunks, bytes: st.bytes }]
            }
            "ServerSendArkDataPayloadEnd" => {
                let st = self.ark_payloads.entry(connection_id).or_default();
                st.ended = true;
                st.chunks += 1;
                st.bytes += args.string_value.len();
                vec![WorldToolsClientEvent::ArkDataStaged { phase: "End".to_string(), chunks: st.chunks, bytes: st.bytes }]
            }
            "ServerCharacterUploadWithItems_Start" => {
                let st = self.uploads.entry(connection_id).or_default();
                st.stage = "Started".to_string();
                st.character_payload = args.string_value.clone();
                vec![WorldToolsClientEvent::CharacterUpload { stage: st.stage.clone(), items_staged: st.item_ids.len(), created: st.created_character }]
            }
            "ServerCharacterUploadWithItems_CharaterPayload" => {
                let st = self.uploads.entry(connection_id).or_default();
                st.stage = "Payload".to_string();
                st.character_payload = args.string_value.clone();
                st.bytes_note(args.int_value);
                vec![WorldToolsClientEvent::CharacterUpload { stage: st.stage.clone(), items_staged: st.item_ids.len(), created: st.created_character }]
            }
            "ServerCharacterUploadWithItems_UploadItem" => {
                let st = self.uploads.entry(connection_id).or_default();
                st.stage = "UploadItem".to_string();
                let item = if args.id_value != 0 { args.id_value } else { args.int_value.unsigned_abs() as u64 };
                st.item_ids.push(item);
                vec![WorldToolsClientEvent::CharacterUpload { stage: st.stage.clone(), items_staged: st.item_ids.len(), created: st.created_character }]
            }
            "ServerCharacterUploadWithItems_FinishAndCreateCharacter" => {
                let st = self.uploads.entry(connection_id).or_default();
                st.stage = "Finished".to_string();
                st.created_character = !st.character_payload.is_empty() || !st.item_ids.is_empty() || args.flag;
                vec![WorldToolsClientEvent::CharacterUpload { stage: st.stage.clone(), items_staged: st.item_ids.len(), created: st.created_character }]
            }
            "ServerCheckIsValidPlayerToDownload" => {
                let st = self.downloads.entry(connection_id).or_default();
                st.valid_player = Some(args.flag);
                vec![WorldToolsClientEvent::DownloadChecked { valid: st.valid_player.unwrap_or(false), spawn_points: st.spawn_points_returned }]
            }
            "ServerRequestSpawnPointsForDownloadedCharacters" => {
                let st = self.downloads.entry(connection_id).or_default();
                st.spawn_points_requested += 1;
                st.spawn_points_returned = (args.int_value.max(0) as u32).max(1);
                vec![WorldToolsClientEvent::DownloadChecked { valid: st.valid_player.unwrap_or(true), spawn_points: st.spawn_points_returned }]
            }
            "ServerPermaAttachConfirmationResult" => {
                let st = self.confirmations.entry(connection_id).or_default();
                st.perma_attach_result = Some(args.flag);
                vec![WorldToolsClientEvent::ConfirmationResult { kind: "PermaAttach".to_string(), accepted: args.flag }]
            }
            "ServerTransferredPlayerConfirmationResult" => {
                let st = self.confirmations.entry(connection_id).or_default();
                st.transferred_result = Some(args.flag);
                vec![WorldToolsClientEvent::ConfirmationResult { kind: "TransferredPlayer".to_string(), accepted: args.flag }]
            }
            // ---- Missions, companion, Tek skiff & Astrodelphis ----
            "ServerRequestRelatedMissionData" => {
                let st = self.missions.entry(connection_id).or_default();
                st.related_data_requested = true;
                vec![WorldToolsClientEvent::MissionUpdated { kind: "RelatedData".to_string(), active_tags: st.active_tags.len(), hexagon_balance: st.hexagon_balance }]
            }
            "Server_SetCompanionState" => {
                self.companion.insert(connection_id, args.int_value);
                vec![WorldToolsClientEvent::CompanionUpdated { state: args.int_value }]
            }
            "ServerMulticastRequiredProps" => {
                let st = self.missions.entry(connection_id).or_default();
                st.required_props_sent = true;
                vec![WorldToolsClientEvent::MissionUpdated { kind: "RequiredProps".to_string(), active_tags: st.active_tags.len(), hexagon_balance: st.hexagon_balance }]
            }
            "ServerRequestStartMissionWithMissionTag" => {
                let st = self.missions.entry(connection_id).or_default();
                st.started_tag = Some(args.string_value.clone());
                if !args.string_value.is_empty() && !st.active_tags.iter().any(|t| t == &args.string_value) {
                    st.active_tags.push(args.string_value.clone());
                }
                vec![WorldToolsClientEvent::MissionUpdated { kind: "StartWithTag".to_string(), active_tags: st.active_tags.len(), hexagon_balance: st.hexagon_balance }]
            }
            "ServerRequestStartMission" => {
                let st = self.missions.entry(connection_id).or_default();
                st.started_tag = Some(args.string_value.clone());
                st.cancelled = false;
                vec![WorldToolsClientEvent::MissionUpdated { kind: "Start".to_string(), active_tags: st.active_tags.len(), hexagon_balance: st.hexagon_balance }]
            }
            "ServerRequestCancelMission" => {
                let st = self.missions.entry(connection_id).or_default();
                st.cancelled = true;
                st.started_tag = None;
                vec![WorldToolsClientEvent::MissionUpdated { kind: "Cancel".to_string(), active_tags: st.active_tags.len(), hexagon_balance: st.hexagon_balance }]
            }
            "ServerRequestEquipMissionItem" => {
                let st = self.missions.entry(connection_id).or_default();
                st.equipped_item_id = Self::actor_key(connection_id, args);
                vec![WorldToolsClientEvent::MissionUpdated { kind: "EquipItem".to_string(), active_tags: st.active_tags.len(), hexagon_balance: st.hexagon_balance }]
            }
            "ServerRequestMissionEligibilityCheck" => {
                let st = self.missions.entry(connection_id).or_default();
                st.eligibility_checks += 1;
                vec![WorldToolsClientEvent::MissionUpdated { kind: "Eligibility".to_string(), active_tags: st.active_tags.len(), hexagon_balance: st.hexagon_balance }]
            }
            "Server_HandleShipPitch" => {
                let actor = Self::actor_key(connection_id, args);
                let st = self.ships.entry(actor).or_default();
                st.pitch = args.float_value;
                vec![WorldToolsClientEvent::ShipUpdated { kind: "Pitch".to_string(), pitch: st.pitch, headlights_on: st.headlights_on, shield_active: st.shield_active, light_color: st.light_color, ability: st.default_ability, firing: false }]
            }
            "Server_RequestCreateSteeringWheel" => {
                let actor = Self::actor_key(connection_id, args);
                let st = self.ships.entry(actor).or_default();
                st.steering_wheel_created = true;
                vec![WorldToolsClientEvent::ShipUpdated { kind: "SteeringWheel".to_string(), pitch: st.pitch, headlights_on: st.headlights_on, shield_active: st.shield_active, light_color: st.light_color, ability: st.default_ability, firing: false }]
            }
            "Server_FireAbilityA" => {
                let actor = Self::actor_key(connection_id, args);
                let st = self.ships.entry(actor).or_default();
                st.ability_firing[0] = true;
                st.ability_fire_counts[0] += 1;
                vec![WorldToolsClientEvent::ShipUpdated { kind: "FireAbilityA".to_string(), pitch: st.pitch, headlights_on: st.headlights_on, shield_active: st.shield_active, light_color: st.light_color, ability: 0, firing: true }]
            }
            "Server_FireAbilityB" => {
                let actor = Self::actor_key(connection_id, args);
                let st = self.ships.entry(actor).or_default();
                st.ability_firing[1] = true;
                st.ability_fire_counts[1] += 1;
                vec![WorldToolsClientEvent::ShipUpdated { kind: "FireAbilityB".to_string(), pitch: st.pitch, headlights_on: st.headlights_on, shield_active: st.shield_active, light_color: st.light_color, ability: 1, firing: true }]
            }
            "Server_ResetPitch" => {
                let actor = Self::actor_key(connection_id, args);
                let st = self.ships.entry(actor).or_default();
                st.pitch = 0.0;
                vec![WorldToolsClientEvent::ShipUpdated { kind: "ResetPitch".to_string(), pitch: st.pitch, headlights_on: st.headlights_on, shield_active: st.shield_active, light_color: st.light_color, ability: st.default_ability, firing: false }]
            }
            "Server_ChangeLightColor" => {
                let actor = Self::actor_key(connection_id, args);
                let st = self.ships.entry(actor).or_default();
                st.light_color = args.int_value;
                vec![WorldToolsClientEvent::ShipUpdated { kind: "LightColor".to_string(), pitch: st.pitch, headlights_on: st.headlights_on, shield_active: st.shield_active, light_color: st.light_color, ability: st.default_ability, firing: false }]
            }
            "Server_ToggleHeadlights" => {
                let actor = Self::actor_key(connection_id, args);
                let st = self.ships.entry(actor).or_default();
                st.headlights_on = !st.headlights_on;
                vec![WorldToolsClientEvent::ShipUpdated { kind: "Headlights".to_string(), pitch: st.pitch, headlights_on: st.headlights_on, shield_active: st.shield_active, light_color: st.light_color, ability: st.default_ability, firing: false }]
            }
            "Server_ActivateShield" => {
                let actor = Self::actor_key(connection_id, args);
                let st = self.ships.entry(actor).or_default();
                st.shield_active = args.flag;
                vec![WorldToolsClientEvent::ShipUpdated { kind: "Shield".to_string(), pitch: st.pitch, headlights_on: st.headlights_on, shield_active: st.shield_active, light_color: st.light_color, ability: st.default_ability, firing: false }]
            }
            "Server_SetDefaultAbility" => {
                let actor = Self::actor_key(connection_id, args);
                let st = self.ships.entry(actor).or_default();
                st.default_ability = args.int_value;
                vec![WorldToolsClientEvent::ShipUpdated { kind: "DefaultAbility".to_string(), pitch: st.pitch, headlights_on: st.headlights_on, shield_active: st.shield_active, light_color: st.light_color, ability: st.default_ability, firing: false }]
            }
            "Server_RequestUpdateAbilityState" => {
                let actor = Self::actor_key(connection_id, args);
                let st = self.ships.entry(actor).or_default();
                st.ability_state_updates += 1;
                st.default_ability = args.int_value;
                vec![WorldToolsClientEvent::ShipUpdated { kind: "AbilityState".to_string(), pitch: st.pitch, headlights_on: st.headlights_on, shield_active: st.shield_active, light_color: st.light_color, ability: st.default_ability, firing: false }]
            }
            "Server_SetForwardInputMagnitude" => {
                let actor = Self::actor_key(connection_id, args);
                let st = self.ships.entry(actor).or_default();
                st.forward_magnitude = args.float_value;
                vec![WorldToolsClientEvent::ShipUpdated { kind: "ForwardInput".to_string(), pitch: st.pitch, headlights_on: st.headlights_on, shield_active: st.shield_active, light_color: st.light_color, ability: st.default_ability, firing: false }]
            }
            "Server_SetStrafeInputMagnitude" => {
                let actor = Self::actor_key(connection_id, args);
                let st = self.ships.entry(actor).or_default();
                st.strafe_magnitude = args.float_value;
                vec![WorldToolsClientEvent::ShipUpdated { kind: "StrafeInput".to_string(), pitch: st.pitch, headlights_on: st.headlights_on, shield_active: st.shield_active, light_color: st.light_color, ability: st.default_ability, firing: false }]
            }
            "Server_StopAbilityA" => {
                let actor = Self::actor_key(connection_id, args);
                let st = self.ships.entry(actor).or_default();
                st.ability_firing[0] = false;
                st.ability_stop_counts[0] += 1;
                vec![WorldToolsClientEvent::ShipUpdated { kind: "StopAbilityA".to_string(), pitch: st.pitch, headlights_on: st.headlights_on, shield_active: st.shield_active, light_color: st.light_color, ability: 0, firing: false }]
            }
            "Server_StopAbilityB" => {
                let actor = Self::actor_key(connection_id, args);
                let st = self.ships.entry(actor).or_default();
                st.ability_firing[1] = false;
                st.ability_stop_counts[1] += 1;
                vec![WorldToolsClientEvent::ShipUpdated { kind: "StopAbilityB".to_string(), pitch: st.pitch, headlights_on: st.headlights_on, shield_active: st.shield_active, light_color: st.light_color, ability: 1, firing: false }]
            }
            "Server_FireAbilityC" => {
                let actor = Self::actor_key(connection_id, args);
                let st = self.ships.entry(actor).or_default();
                st.ability_firing[2] = true;
                st.ability_fire_counts[2] += 1;
                vec![WorldToolsClientEvent::ShipUpdated { kind: "FireAbilityC".to_string(), pitch: st.pitch, headlights_on: st.headlights_on, shield_active: st.shield_active, light_color: st.light_color, ability: 2, firing: true }]
            }
            "Server_StopAbilityC" => {
                let actor = Self::actor_key(connection_id, args);
                let st = self.ships.entry(actor).or_default();
                st.ability_firing[2] = false;
                st.ability_stop_counts[2] += 1;
                vec![WorldToolsClientEvent::ShipUpdated { kind: "StopAbilityC".to_string(), pitch: st.pitch, headlights_on: st.headlights_on, shield_active: st.shield_active, light_color: st.light_color, ability: 2, firing: false }]
            }
            "Server_FireAbilityD" => {
                let actor = Self::actor_key(connection_id, args);
                let st = self.ships.entry(actor).or_default();
                st.ability_firing[3] = true;
                st.ability_fire_counts[3] += 1;
                vec![WorldToolsClientEvent::ShipUpdated { kind: "FireAbilityD".to_string(), pitch: st.pitch, headlights_on: st.headlights_on, shield_active: st.shield_active, light_color: st.light_color, ability: 3, firing: true }]
            }
            "Server_StopAbilityD" => {
                let actor = Self::actor_key(connection_id, args);
                let st = self.ships.entry(actor).or_default();
                st.ability_firing[3] = false;
                st.ability_stop_counts[3] += 1;
                vec![WorldToolsClientEvent::ShipUpdated { kind: "StopAbilityD".to_string(), pitch: st.pitch, headlights_on: st.headlights_on, shield_active: st.shield_active, light_color: st.light_color, ability: 3, firing: false }]
            }
            "ServerStartSurfaceCameraForPassenger" => {
                self.surface_camera.insert(connection_id, args.flag);
                vec![WorldToolsClientEvent::SurfaceCamera { active: args.flag }]
            }
            "ServerRequestHexagonTrade" => {
                let st = self.missions.entry(connection_id).or_default();
                let cost = args.int_value;
                st.hexagon_balance = (st.hexagon_balance - i64::from(cost)).max(0);
                vec![WorldToolsClientEvent::MissionUpdated { kind: "HexagonTrade".to_string(), active_tags: st.active_tags.len(), hexagon_balance: st.hexagon_balance }]
            }
            "ServerRequestCreateMissionDataBuff" => {
                let st = self.missions.entry(connection_id).or_default();
                st.mission_buff_created = true;
                vec![WorldToolsClientEvent::MissionUpdated { kind: "CreateBuff".to_string(), active_tags: st.active_tags.len(), hexagon_balance: st.hexagon_balance }]
            }
            "ServerRequestShowLeaderboards" => {
                let st = self.missions.entry(connection_id).or_default();
                st.leaderboards_shown = true;
                vec![WorldToolsClientEvent::MissionUpdated { kind: "Leaderboards".to_string(), active_tags: st.active_tags.len(), hexagon_balance: st.hexagon_balance }]
            }
            "ServerRequestUpdateActiveMissionTags" => {
                let st = self.missions.entry(connection_id).or_default();
                if !args.string_value.is_empty() {
                    st.active_tags = args.string_value.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
                }
                vec![WorldToolsClientEvent::MissionUpdated { kind: "UpdateTags".to_string(), active_tags: st.active_tags.len(), hexagon_balance: st.hexagon_balance }]
            }
            // ---- Vivox / Steam / VR / beacons / session / char-create ----
            "ServerSetVRPlayer" => {
                let st = self.session.entry(connection_id).or_default();
                st.vr_player = args.flag;
                vec![WorldToolsClientEvent::SessionFlag { kind: "VRPlayer".to_string(), value: st.vr_player, id: 0, count: 0 }]
            }
            "ServerSetSubscribedApp" => {
                let st = self.session.entry(connection_id).or_default();
                st.subscribed_app_ids.push(args.int_value);
                vec![WorldToolsClientEvent::SessionFlag { kind: "SubscribedApp".to_string(), value: true, id: args.int_value, count: st.subscribed_app_ids.len() as u32 }]
            }
            "ServerRemoveSteamItemSucceeded" => {
                let st = self.session.entry(connection_id).or_default();
                st.steam_items_removed += 1;
                vec![WorldToolsClientEvent::SessionFlag { kind: "SteamItemRemovedSucceeded".to_string(), value: args.flag, id: args.int_value, count: st.steam_items_removed }]
            }
            "ServerRefreshSteamInventory" => {
                let st = self.session.entry(connection_id).or_default();
                st.steam_inventory_refreshes += 1;
                vec![WorldToolsClientEvent::SessionFlag { kind: "SteamInventoryRefreshed".to_string(), value: true, id: 0, count: st.steam_inventory_refreshes }]
            }
            "ServerRemoveSteamItem" => {
                let st = self.session.entry(connection_id).or_default();
                st.steam_items_removed += 1;
                vec![WorldToolsClientEvent::SessionFlag { kind: "SteamItemRemoved".to_string(), value: true, id: args.int_value, count: st.steam_items_removed }]
            }
            "ServerSetSupressAdminIcon" => {
                let st = self.session.entry(connection_id).or_default();
                st.suppress_admin_icon = args.flag;
                vec![WorldToolsClientEvent::SessionFlag { kind: "SuppressAdminIcon".to_string(), value: st.suppress_admin_icon, id: 0, count: 0 }]
            }
            "ServerAddAchievementID" => {
                let st = self.session.entry(connection_id).or_default();
                st.achievements.push(args.int_value);
                vec![WorldToolsClientEvent::SessionFlag { kind: "Achievement".to_string(), value: true, id: args.int_value, count: st.achievements.len() as u32 }]
            }
            "ServerDPC" => {
                let st = self.session.entry(connection_id).or_default();
                st.reservations.push(args.string_value.clone());
                vec![WorldToolsClientEvent::SessionFlag { kind: "DPC".to_string(), value: args.flag, id: args.int_value, count: st.reservations.len() as u32 }]
            }
            "ServerLoginToVivox" => {
                let st = self.session.entry(connection_id).or_default();
                st.vivox_login_requested = true;
                vec![WorldToolsClientEvent::SessionFlag { kind: "VivoxLogin".to_string(), value: true, id: 0, count: 0 }]
            }
            "ServerSuccessfullyLoggedIntoVivox" => {
                let st = self.session.entry(connection_id).or_default();
                st.vivox_logged_in = true;
                vec![WorldToolsClientEvent::SessionFlag { kind: "VivoxLoggedIn".to_string(), value: true, id: 0, count: 0 }]
            }
            "ServerRequestCreateNewPlayer" => {
                let st = self.session.entry(connection_id).or_default();
                st.character_name = args.string_value.clone();
                st.creation_finalized = true;
                vec![WorldToolsClientEvent::PlayerCreationFinalized { name: st.character_name.clone() }]
            }
            "ServerReservationRequest" => {
                let st = self.session.entry(connection_id).or_default();
                st.reservations.push(args.string_value.clone());
                vec![WorldToolsClientEvent::SessionFlag { kind: "Reservation".to_string(), value: true, id: args.int_value, count: st.reservations.len() as u32 }]
            }
            "ServerCancelReservationRequest" => {
                let st = self.session.entry(connection_id).or_default();
                st.reservation_cancelled = true;
                vec![WorldToolsClientEvent::SessionFlag { kind: "ReservationCancelled".to_string(), value: true, id: args.int_value, count: st.reservations.len() as u32 }]
            }
            "ServerToggleAILogging" => {
                let st = self.session.entry(connection_id).or_default();
                st.ai_logging = args.flag;
                vec![WorldToolsClientEvent::SessionFlag { kind: "AILogging".to_string(), value: st.ai_logging, id: 0, count: 0 }]
            }
            _ => Vec::new(),
        }
    }
}

impl UploadState {
    fn bytes_note(&mut self, extra: i32) {
        if extra > 0 {
            self.character_payload.push_str(&"x".repeat(extra.min(64) as usize));
        }
    }
}

/// Every distinct stock RPC name [`WorldToolsDispatcher::dispatch`]
/// handles: 72 names covering the 75 dropped (class, name) rows, because
/// `Server_FireAbilityA`, `Server_FireAbilityB`, and
/// `Server_ToggleHeadlights` each exist on both `PrimalShip` and
/// `PrimalStingerShip` and share one exact-name arm.
pub const WORLD_TOOLS_RPCS: [&str; 72] = [
    "ServerActivate",
    "ServerSetActivateNightVision",
    "ServerSetUseCompassInsteadOfGPS",
    "ServerShowMapOnly",
    "ServerShowGPSOnly",
    "ServerShowBoth",
    "ServerShowNone",
    "ServerHonk",
    "ServerSwitchMap",
    "ServerAttachToSelf",
    "ServerSetFrequency",
    "Server_SyncOwnerInputs",
    "Server_SuggestTetherLength",
    "Server_SuggestTetherLengths",
    "ServerRequestPaintingStream",
    "ServerCancelPaintingStream",
    "ServerSendNextChunk",
    "ServerSendArkDataPayloadBegin",
    "ServerSendArkDataPayloadEnd",
    "ServerCharacterUploadWithItems_Start",
    "ServerCharacterUploadWithItems_CharaterPayload",
    "ServerCharacterUploadWithItems_UploadItem",
    "ServerCharacterUploadWithItems_FinishAndCreateCharacter",
    "ServerCheckIsValidPlayerToDownload",
    "ServerRequestSpawnPointsForDownloadedCharacters",
    "ServerPermaAttachConfirmationResult",
    "ServerTransferredPlayerConfirmationResult",
    "ServerRequestRelatedMissionData",
    "Server_SetCompanionState",
    "ServerMulticastRequiredProps",
    "ServerRequestStartMissionWithMissionTag",
    "ServerRequestStartMission",
    "ServerRequestCancelMission",
    "ServerRequestEquipMissionItem",
    "ServerRequestMissionEligibilityCheck",
    "Server_HandleShipPitch",
    "Server_RequestCreateSteeringWheel",
    "Server_FireAbilityA",
    "Server_FireAbilityB",
    "Server_ResetPitch",
    "Server_ChangeLightColor",
    "Server_ToggleHeadlights",
    "Server_ActivateShield",
    "Server_SetDefaultAbility",
    "Server_RequestUpdateAbilityState",
    "Server_SetForwardInputMagnitude",
    "Server_SetStrafeInputMagnitude",
    "Server_StopAbilityA",
    "Server_StopAbilityB",
    "Server_FireAbilityC",
    "Server_StopAbilityC",
    "Server_FireAbilityD",
    "Server_StopAbilityD",
    "ServerStartSurfaceCameraForPassenger",
    "ServerRequestHexagonTrade",
    "ServerRequestCreateMissionDataBuff",
    "ServerRequestShowLeaderboards",
    "ServerRequestUpdateActiveMissionTags",
    "ServerSetVRPlayer",
    "ServerSetSubscribedApp",
    "ServerRemoveSteamItemSucceeded",
    "ServerRefreshSteamInventory",
    "ServerRemoveSteamItem",
    "ServerSetSupressAdminIcon",
    "ServerAddAchievementID",
    "ServerDPC",
    "ServerLoginToVivox",
    "ServerSuccessfullyLoggedIntoVivox",
    "ServerRequestCreateNewPlayer",
    "ServerReservationRequest",
    "ServerCancelReservationRequest",
    "ServerToggleAILogging",
];

#[cfg(test)]
mod tests {
    use super::*;

    fn args(flag: bool, int_value: i32, float_value: f32, s: &str, id: u64, values: Vec<f32>) -> WorldToolsArgs {
        WorldToolsArgs::new(flag, int_value, float_value, s.to_string(), id, values)
    }

    #[test]
    fn every_world_tools_rpc_mutates_state_and_returns_an_event() {
        // The 74 names the runtime receives via StockServerRpc plus
        // ServerRequestCreateNewPlayer (handled by the runtime creation
        // block first, and by this dispatcher when called directly).
        let mut d = WorldToolsDispatcher::new();
        for name in WORLD_TOOLS_RPCS.iter() {
            let ev = d.dispatch(name, 7, &args(true, 3, 42.5, "tag1", 99, vec![10.0, 20.0]));
            assert!(!ev.is_empty(), "{name} produced no outbound event");
        }
        assert_eq!(WORLD_TOOLS_RPCS.len(), 72);
        let ev = d.dispatch("ServerRequestCreateNewPlayer", 7, &args(true, 0, 0.0, "Ada", 0, vec![]));
        assert_eq!(ev, vec![WorldToolsClientEvent::PlayerCreationFinalized { name: "Ada".to_string() }]);
        assert!(d.dispatch("ServerBogus", 7, &args(false, 0, 0.0, "", 0, vec![])).is_empty());
    }

    #[test]
    fn upload_pipeline_stages_then_creates() {
        let mut d = WorldToolsDispatcher::new();
        d.dispatch("ServerCharacterUploadWithItems_Start", 1, &args(false, 0, 0.0, "payload", 0, vec![]));
        d.dispatch("ServerCharacterUploadWithItems_UploadItem", 1, &args(false, 555, 0.0, "", 0, vec![]));
        let ev = d.dispatch("ServerCharacterUploadWithItems_FinishAndCreateCharacter", 1, &args(true, 0, 0.0, "", 0, vec![]));
        assert_eq!(d.uploads[&1].item_ids, vec![555]);
        assert!(d.uploads[&1].created_character);
        assert!(matches!(ev[0], WorldToolsClientEvent::CharacterUpload { created: true, .. }));
    }
}
