use super::*;

/// Live subsystem dispatchers mounted on `NetworkRuntime` (Stage 88.46): the four
/// typed gameplay RPC dispatchers plus per-connection inventories, structure world,
/// and the `BpRpcBridge`. `runtime.rs` ticks them every frame and routes every
/// generic `StockServerRpc` through here; the dedicated typed `PendingRpc` routes
/// (move/chat/craft/place/transfer/...) keep their existing authoritative paths.
pub struct LiveDispatchers {
    pub inventory: crate::rpc_inventory::InventoryRpcDispatcher,
    pub inventories: HashMap<u32, ark_gameplay::inventory_ops::FullInventory>,
    pub structures: crate::rpc_structures::StructureRpcDispatcher,
    pub structure_world: ark_gameplay::structures::StructureWorld,
    pub tribes: ark_gameplay::structures::TribeRegistry,
    pub combat: crate::rpc_combat::CombatRpcDispatcher,
    pub dinos: crate::rpc_dinos_cluster::DinoClusterRpcDispatcher,
    /// Stage 88.56 tribe/alliance governance, tribe log, MOTD, admin auth/exec,
    /// emote/paint. Shares `tribes` (above) as the membership store.
    pub tribe_social: crate::rpc_tribe_social::TribeSocialRpcDispatcher,
    pub bp: crate::bp_rpc_bridge::BpRpcBridge,
    /// RPCs dispatched per name (all categories).
    pub handled_counts: HashMap<String, u64>,
    /// Typed client events produced by the dispatchers (counts only; the dedicated
    /// typed routes emit their own wire events through `gameplay_world`).
    pub events_emitted: u64,
    /// Stage 88.47: typed client events queued for outbound wire emission
    /// (`live_world_sync::emit_queued_client_events` drains this every tick).
    pub outbound: VecDeque<(u32, crate::live_world_sync::OutboundClientEvent)>,
    /// Stage 88.47 world-sync maps: dispatcher id -> `.ark` `ObjectId`.
    pub structure_world_ids: HashMap<ark_gameplay::structures::StructureId, ObjectId>,
    pub dino_world_ids: HashMap<u64, ObjectId>,
    pub inventory_world_ids: HashMap<u32, ObjectId>,
    pub item_world_ids: HashMap<u64, ObjectId>,
    /// Boot-hydrated container inventories keyed by their `.ark` inventory `ObjectId`
    /// (player containers move into `inventories` on join via `hydrate_player_into_live`).
    pub container_inventories: HashMap<ObjectId, ark_gameplay::inventory_ops::FullInventory>,
    /// Lock state per structure (`ToggleLock` mutates no `Structure` field, so the sync
    /// layer owns it and flushes `bIsLocked` from here).
    pub structure_locked: HashMap<ark_gameplay::structures::StructureId, bool>,
    /// Hydration baselines: flush diffs live state against these snapshots.
    pub baseline_structures: HashMap<ark_gameplay::structures::StructureId, ark_gameplay::structures::Structure>,
    pub baseline_turrets: HashMap<ark_gameplay::structures::StructureId, ark_gameplay::structures_full::Turret>,
    pub baseline_beds: HashMap<ark_gameplay::structures::StructureId, ark_gameplay::structures_full::Bed>,
    pub baseline_activated: HashMap<ark_gameplay::structures::StructureId, bool>,
    pub baseline_locked: HashMap<ark_gameplay::structures::StructureId, bool>,
    pub baseline_dinos: HashMap<u64, ark_gameplay::dinos_breeding_cluster::DinoRecord>,
    pub baseline_inventories: HashMap<u32, crate::live_world_sync::InventoryBaseline>,
    pub baseline_containers: HashMap<ObjectId, crate::live_world_sync::InventoryBaseline>,
    /// Owners whose death bag was already flushed into `World` (spawn-once guard).
    pub spawned_death_bags: HashSet<u64>,
    /// Owners with a `DeathBagSpawned` event seen but not yet flushed.
    pub spawned_death_bag_events: HashSet<u64>,
    /// Stage 88.48: per-player spawn transform used to resolve a cryopod
    /// release whose wire call omitted impact coords — `player_id ->
    /// (location [x,y,z], yaw degrees)`. `live_world_sync` turns a missing
    /// release point into the grounded 250 cm player-forward fallback via
    /// [`crate::live_world_sync::cryo_release_fallback`]; producers without
    /// a player transform leave it unset and the snapshot transform wins.
    pub cryo_release_spawns: HashMap<u64, ([f32; 3], f32)>,
    /// Stage 88.53: wire `NetworkGuid -> .ark ObjectId` mirror of
    /// `NetworkRuntime::net_guid_to_world`, synced via
    /// [`LiveDispatchers::sync_net_guid_map`] so generic RPC dispatch can
    /// resolve structure/dino/remote-inventory `Object` args to live ids
    /// without the frozen `handle_stock_rpc` signature changing. Empty until
    /// the runtime syncs it; resolution then fails closed (logged rejection).
    pub net_guid_to_world: HashMap<NetworkGuid, ObjectId>,
    /// Stage 88.53: per-connection currently-open remote inventory
    /// (`ServerActorViewRemoteInventory` object arg), cleared on close.
    /// Remote ops whose wire call omits the inventory object resolve here.
    pub open_remote_inventories: HashMap<u32, ObjectId>,
    /// Stage 88.53: per-connection selected dino order group
    /// (`ServerSetSelectedDinoOrderGroup` `newGroup` Int), applied to group
    /// whistles instead of inventing `None`/`0`.
    pub selected_order_groups: HashMap<u32, u8>,
    /// Stage 88.53: last `ServerRequestRespawnAtPoint` spawn-point id/region
    /// per connection (wire Int @0/@1), preserved for the respawn consumer.
    pub last_requested_spawn_point_id: HashMap<u32, i32>,
    /// Saved survivor identity for structure ownership, independent of temporary connection IDs.
    pub survivor_ids: HashMap<u32, u64>,
    pub last_requested_spawn_region_index: HashMap<u32, i32>,
    /// Stage 88.53: queued `ServerRequestMySpawnPoints` responses: connection
    /// -> real owned/tribe bed structure ids collected from the live beds.
    pub pending_spawn_point_lists: HashMap<u32, Vec<ark_gameplay::structures::StructureId>>,
    /// Stage 88.53: bounded log of dispatcher rejections (rpc name + reason).
    /// Replaces the old silent `.unwrap_or_default()` swallow: every rejected
    /// generic RPC is `eprintln!`ed here and counted in `handled_counts`.
    pub rejection_log: VecDeque<String>,
    /// Stage 88.58: save directory for the `.arktribe` flush
    /// ([`crate::live_world_sync::flush_tribes_to_dir`]); set by save paths
    /// that own a directory, flushed alongside
    /// [`crate::live_world_sync::flush_live_mutations_to_world`] when set.
    pub tribe_save_dir: Option<std::path::PathBuf>,
}

impl Default for LiveDispatchers {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveDispatchers {
    pub fn new() -> Self {
        Self {
            inventory: crate::rpc_inventory::InventoryRpcDispatcher::new(),
            inventories: HashMap::new(),
            structures: crate::rpc_structures::StructureRpcDispatcher::new(true),
            structure_world: ark_gameplay::structures::StructureWorld::new(),
            tribes: ark_gameplay::structures::TribeRegistry::new(),
            combat: crate::rpc_combat::CombatRpcDispatcher::new(),
            dinos: crate::rpc_dinos_cluster::DinoClusterRpcDispatcher::new(
                ark_gameplay::dinos_breeding_cluster::ClusterTransferService::default(),
            ),
            tribe_social: crate::rpc_tribe_social::TribeSocialRpcDispatcher::new(None),
            bp: crate::bp_rpc_bridge::BpRpcBridge::new(),
            handled_counts: HashMap::new(),
            events_emitted: 0,
            outbound: VecDeque::new(),
            structure_world_ids: HashMap::new(),
            dino_world_ids: HashMap::new(),
            inventory_world_ids: HashMap::new(),
            item_world_ids: HashMap::new(),
            container_inventories: HashMap::new(),
            structure_locked: HashMap::new(),
            baseline_structures: HashMap::new(),
            baseline_turrets: HashMap::new(),
            baseline_beds: HashMap::new(),
            baseline_activated: HashMap::new(),
            baseline_locked: HashMap::new(),
            baseline_dinos: HashMap::new(),
            baseline_inventories: HashMap::new(),
            baseline_containers: HashMap::new(),
            spawned_death_bags: HashSet::new(),
            spawned_death_bag_events: HashSet::new(),
            cryo_release_spawns: HashMap::new(),
            net_guid_to_world: HashMap::new(),
            open_remote_inventories: HashMap::new(),
            selected_order_groups: HashMap::new(),
            last_requested_spawn_point_id: HashMap::new(),
            survivor_ids: HashMap::new(),
            last_requested_spawn_region_index: HashMap::new(),
            pending_spawn_point_lists: HashMap::new(),
            rejection_log: VecDeque::new(),
            tribe_save_dir: None,
        }
    }

    /// Stage 88.53: mirrors `NetworkRuntime::net_guid_to_world` into this
    /// dispatcher so positional `Object` wire args resolve to live
    /// structures/dinos/container inventories. Callers on the runtime side
    /// sync it whenever the net-guid map changes (backwards-compatible:
    /// existing callers that never sync simply get logged rejections for
    /// guid-typed args instead of silently-wrong id `0`).
    pub fn sync_net_guid_map(&mut self, map: &HashMap<NetworkGuid, ObjectId>) {
        self.net_guid_to_world.clone_from(map);
    }

    pub(super) fn note_rejection(&mut self, connection_id: u32, rpc_name: &str, reason: &str) {
        let line = format!("conn {connection_id} {rpc_name}: {reason}");
        eprintln!("net_bridge: rejected {line}");
        if self.rejection_log.len() >= 64 {
            self.rejection_log.pop_front();
        }
        self.rejection_log.push_back(line);
    }

    pub(super) fn world_id_of_guid(&self, guid: NetworkGuid) -> Option<ObjectId> {
        self.net_guid_to_world.get(&guid).copied()
    }

    /// Structure id for a wire `Object` guid: guid -> world `ObjectId` ->
    /// reverse `structure_world_ids`. Legacy plain-`UInt32` structure ids at
    /// the same arg slot are accepted only when a live structure with that
    /// id exists (never a blind `0`).
    pub(super) fn structure_id_of_guid_at(
        &self,
        args: &[PropValue],
        idx: usize,
    ) -> Option<ark_gameplay::structures::StructureId> {
        if let Some(guid) = arg_guid_at(args, idx)
            && guid.is_valid()
            && let Some(oid) = self.world_id_of_guid(guid)
            && let Some((sid, _)) = self.structure_world_ids.iter().find(|(_, o)| **o == oid)
        {
            return Some(*sid);
        }
        let raw = arg_u32_at(args, idx)?;
        self.structure_world.structures.contains_key(&raw).then_some(raw)
    }

    /// Live dino id for a wire `Object` guid: guid -> world `ObjectId` ->
    /// reverse `dino_world_ids`, falling back to the hydration convention
    /// (`id = oid.index + 1`, `live_world_sync`) only when that dino record
    /// actually exists in the live cluster.
    pub(super) fn dino_id_of_guid_at(&self, args: &[PropValue], idx: usize) -> Option<u64> {
        let guid = arg_guid_at(args, idx)?;
        if !guid.is_valid() {
            return None;
        }
        let oid = self.world_id_of_guid(guid)?;
        if let Some((did, _)) = self.dino_world_ids.iter().find(|(_, o)| **o == oid) {
            return Some(*did);
        }
        let hydrated = u64::from(oid.index.saturating_add(1)).max(1);
        self.dinos.dinos.iter().any(|d| d.id == hydrated).then_some(hydrated)
    }

    /// Combatant/dino target id for a wire `Object` guid (attack-target and
    /// melee-style args): dino resolution first, then the hydration
    /// `oid.index + 1` combatant id when such a live combatant exists.
    pub(super) fn combat_target_id_of_guid_at(&self, args: &[PropValue], idx: usize) -> Option<u64> {
        if let Some(did) = self.dino_id_of_guid_at(args, idx) {
            return Some(did);
        }
        let guid = arg_guid_at(args, idx)?;
        let oid = self.world_id_of_guid(guid)?;
        let hydrated = u64::from(oid.index.saturating_add(1)).max(1);
        self.combat.players.contains_key(&hydrated).then_some(hydrated)
    }

    /// Remote container `ObjectId` for an inventory RPC: the wire inventory
    /// `Object` arg at `idx` resolved through the guid map (must be a tracked
    /// container inventory), else the connection's currently-open remote
    /// inventory. `None` means the caller must not fabricate a remote.
    pub(super) fn remote_oid_at(&self, connection_id: u32, args: &[PropValue], idx: usize) -> Option<ObjectId> {
        if let Some(guid) = arg_guid_at(args, idx)
            && guid.is_valid()
            && let Some(oid) = self.world_id_of_guid(guid)
            && self.container_inventories.contains_key(&oid)
        {
            return Some(oid);
        }
        self.open_remote_inventories.get(&connection_id).copied()
    }

    /// Real tribe id of a connection's player (`0` = no tribe / personal
    /// ownership, which `can_receive_whistle` matches via the commander id).
    pub(super) fn tribe_id_of(&self, player: u64) -> u64 {
        self.tribes
            .tribe_of(player as ark_gameplay::structures::PlayerId)
            .unwrap_or(0)
            .max(0) as u64
    }

    /// Stage 88.56: real `ClientSetArkTributeLimits` payload (stock params
    /// `LimitItems,LimitDinos,LimitCharacters,MaxItems,MaxDinos,MaxCharacters`)
    /// derived from the live cluster config: `NoTributeDownloads` zeroes all
    /// maxima, otherwise the stock 50-slot caps apply.
    pub fn ark_tribute_limits_payload(&self) -> String {
        let blocked = self.dinos.cluster.config.no_tribute_downloads;
        let element_blocked = !self.dinos.cluster.config.allow_element_transfer;
        let max_items = if blocked { 0 } else { ark_gameplay::dinos_breeding_cluster::CLUSTER_MAX_ITEM_SLOTS_PER_PLAYER as i32 };
        let max_dinos = if blocked { 0 } else { 50 };
        let max_chars = if blocked { 0 } else { 50 };
        format!(
            "ClientSetArkTributeLimits:limitItems={blocked},limitDinos={blocked},limitCharacters={blocked},maxItems={max_items},maxDinos={max_dinos},maxCharacters={max_chars},allowElementTransfer={}",
            !element_blocked
        )
    }

    /// Uploaded-dino listing payload (`ClientUploadedDinosLoaded` data):
    /// sorted `key|species|level|dragWeight|expiry` entries from the live
    /// cluster store (never an empty placeholder when uploads exist).
    pub fn uploaded_dinos_listing_payload(&self) -> String {
        let mut entries: Vec<(&String, &ark_gameplay::dinos_breeding_cluster::DinoUpload)> =
            self.dinos.cluster.store.dinos.iter().collect();
        entries.sort_by(|a, b| a.0.cmp(b.0));
        let body = entries
            .iter()
            .map(|(k, u)| format!("{}|{}|{}|{}|{}", k, u.snapshot.dino.species, u.snapshot.dino.level.max(1), u.snapshot.dino.drag_weight, u.uploaded_at))
            .collect::<Vec<_>>()
            .join(";");
        format!("ClientUploadedDinosLoaded:count={};{body}", entries.len())
    }

    pub fn uploaded_characters_listing_payload(&self) -> String {
        let mut ids: Vec<u64> = self.dinos.cluster.store.survivors.keys().copied().collect();
        ids.sort_unstable();
        let body = ids.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(";");
        format!("ClientUploadedCharactersLoaded:count={};{body}", ids.len())
    }

    /// Stage 88.56 boss-teleport gate (obelisk terminal `ServerMultiUse` path):
    /// builds the candidate from live state — tribe members in `combat.players`
    /// plus the tribe's tamed dinos with their real `drag_weight` — validates
    /// 10 players / 20 dinos / `DragWeight <= 560` via
    /// `ark_gameplay::validate_boss_entry`, and only then starts the arena
    /// teleport countdown. Returns the typed events (also queued outbound).
    pub fn handle_boss_teleport(&mut self, connection_id: u32, now: f64) -> Vec<crate::rpc_dinos_cluster::DinoClusterClientEvent> {
        use crate::rpc_dinos_cluster::DinoClusterClientEvent as E;
        let player = u64::from(connection_id.max(1));
        let tribe = self.tribes.tribe_of(player as ark_gameplay::structures::PlayerId);
        let mut player_ids: Vec<u64> = self
            .combat
            .players
            .keys()
            .copied()
            .filter(|id| tribe.is_some_and(|t| self.tribes.tribe_of(*id as ark_gameplay::structures::PlayerId) == Some(t)))
            .collect();
        if player_ids.is_empty() {
            player_ids.push(player);
        }
        player_ids.sort_unstable();
        let dinos: Vec<(u64, f32)> = self
            .dinos
            .dinos
            .iter()
            .filter(|d| d.tamed && tribe.is_some_and(|t| t.max(0) as u64 == d.tribe_id))
            .map(|d| (d.id, d.drag_weight))
            .collect();
        let candidate = ark_gameplay::dinos_breeding_cluster::BossEntryCandidate { player_ids, dinos };
        if let Err(e) = ark_gameplay::dinos_breeding_cluster::validate_boss_entry(&candidate) {
            let reason = format!("{e:?}");
            self.outbound.push_back((connection_id, crate::live_world_sync::OutboundClientEvent::BpNotification(format!("ClientMessage:BossTeleportRejected:{reason}"))));
            return vec![E::Rejected { reason }];
        }
        let evs = self.dinos.handle(crate::rpc_dinos_cluster::DinoClusterRequest::BossTeleport { now });
        for e in &evs {
            self.outbound.push_back((connection_id, crate::live_world_sync::OutboundClientEvent::DinoCluster(e.clone())));
        }
        self.outbound.push_back((connection_id, crate::live_world_sync::OutboundClientEvent::BpNotification(format!(
            "BossTeleportStarted:players={},dinos={},maxDragWeight<={}",
            candidate.player_ids.len(),
            candidate.dinos.len(),
            ark_gameplay::dinos_breeding_cluster::BOSS_MAX_DRAG_WEIGHT_PER_DINO
        ))));
        evs
    }

    /// Stage 88.56: positional wire-arg translation for the tribe/social/admin
    /// surface into [`crate::rpc_tribe_social::TribeSocialRpcDispatcher`].
    /// Param indices cite `gen_layouts.rs` order per RPC (see module docs in
    /// `rpc_tribe_social.rs`); missing args are logged rejections, never zeros.
    pub(super) fn handle_tribe_social_rpc(&mut self, connection_id: u32, player: u64, rpc_name: &str, args: &[PropValue], now: f64) -> u64 {
        use crate::rpc_tribe_social::{TribeGovernmentState, TribeSocialRequest as R};
        self.tribe_social.note_online(player);
        let gov_from_arg0 = |args: &[PropValue]| -> Option<TribeGovernmentState> {
            match args.first() {
                Some(PropValue::Struct(fields)) if fields.len() >= 5 => {
                    let n = |i: usize| match fields.get(i) {
                        Some(PropValue::Int32(v)) => Some(*v),
                        Some(PropValue::UInt32(v)) => Some(*v as i32),
                        _ => None,
                    };
                    Some(TribeGovernmentState {
                        pin_code_mode: n(0)?,
                        dino_ownership_mode: n(1)?,
                        structure_ownership_mode: n(2)?,
                        dino_taming_mode: n(3)?,
                        dino_unclaim_admin_only: n(4)?,
                    })
                }
                Some(PropValue::Int32(v)) => {
                    // Int form (`ServerRequestSetTribeGovernment`): bitmask
                    // bit0=PIN, bit1=DinoOwnership, bit2=StructureOwnership,
                    // bit3=DinoTaming, bit4=DinoUnclaimAdminOnly.
                    let bit = |b: i32| (v >> b) & 1;
                    Some(TribeGovernmentState {
                        pin_code_mode: bit(0),
                        dino_ownership_mode: bit(1),
                        structure_ownership_mode: bit(2),
                        dino_taming_mode: bit(3),
                        dino_unclaim_admin_only: bit(4),
                    })
                }
                _ => None,
            }
        };
        let mut reject: Option<String> = None;
        let req: Option<R> = if rpc_name == "ServerRequestPromotePlayerInMyTribe" {
            match arg_i32_at(args, 0) { Some(i) => Some(R::PromoteByIndex { caller: player, player_index: i }), None => { reject = Some("PromotePlayerInMyTribe missing PlayerIndexInTribe Int@0".into()); None } }
        } else if rpc_name == "ServerRequestDemotePlayerInMyTribe" {
            match arg_i32_at(args, 0) { Some(i) => Some(R::DemoteByIndex { caller: player, player_index: i }), None => { reject = Some("DemotePlayerInMyTribe missing PlayerIndexInTribe Int@0".into()); None } }
        } else if rpc_name == "ServerRequestRemovePlayerIndexFromMyTribe" {
            match arg_i32_at(args, 0) { Some(i) => Some(R::KickByIndex { caller: player, player_index: i }), None => { reject = Some("RemovePlayerIndexFromMyTribe missing PlayerIndexInTribe Int@0".into()); None } }
        } else if rpc_name == "ServerRequestTransferOwnershipInMyTribe" {
            match arg_i32_at(args, 0) { Some(i) => Some(R::TransferOwnershipByIndex { caller: player, player_index: i }), None => { reject = Some("TransferOwnership missing PlayerIndexInTribe Int@0".into()); None } }
        } else if rpc_name == "ServerRequestRenameTribe" {
            match arg_str_at(args, 0) { Some(s) => Some(R::RenameTribe { caller: player, new_name: s }), None => { reject = Some("RenameTribe missing name Str@0".into()); None } }
        } else if rpc_name == "ServerRequestSetTribeGovernment" {
            match gov_from_arg0(args) { Some(g) => Some(R::SetGovernment { caller: player, government: g }), None => { reject = Some("SetTribeGovernment missing TribeGovernment Struct/Int@0".into()); None } }
        } else if rpc_name == "ServerRequestSetTribeMemberGroupRank" {
            match (arg_i32_at(args, 0), arg_i32_at(args, 1)) {
                (Some(i), Some(g)) => Some(R::SetMemberGroupRank { caller: player, player_index: i, rank_group_index: g }),
                _ => { reject = Some("SetTribeMemberGroupRank missing PlayerIndexInTribe@0/RankGroupIndex@1".into()); None }
            }
        } else if rpc_name == "ServerTribeRequestAddRankGroup" {
            match arg_str_at(args, 0) { Some(s) => Some(R::AddRankGroup { caller: player, group_name: s }), None => { reject = Some("AddRankGroup missing GroupName Str@0".into()); None } }
        } else if rpc_name == "ServerTribeRequestApplyRankGroupSettings" {
            let idx = arg_i32_at(args, 0);
            let settings = arg_str_at(args, 1).or_else(|| match args.get(1) {
                Some(PropValue::Struct(fields)) => {
                    let nums: Vec<String> = fields.iter().filter_map(|f| match f { PropValue::Int32(v) => Some(v.to_string()), PropValue::UInt32(v) => Some(v.to_string()), _ => None }).collect();
                    (!nums.is_empty()).then(|| nums.join(","))
                }
                _ => None,
            });
            match (idx, settings) {
                (Some(i), Some(s)) => Some(R::ApplyRankGroupSettings { caller: player, rank_group_index: i, settings: s }),
                _ => { reject = Some("ApplyRankGroupSettings missing RankGroupIndex@0/newGroupSettings@1".into()); None }
            }
        } else if rpc_name == "ServerTribeRequestRemoveRankGroup" {
            match arg_i32_at(args, 0) { Some(i) => Some(R::RemoveRankGroup { caller: player, rank_group_index: i }), None => { reject = Some("RemoveRankGroup missing RankGroupIndex Int@0".into()); None } }
        } else if rpc_name == "ServerTribeRequestNewAlliance" {
            match arg_str_at(args, 0) {
                Some(name) => {
                    let caller_tribe = self.tribes.tribe_of(player as ark_gameplay::structures::PlayerId);
                    let mut others: Vec<ark_gameplay::structures::TribeId> = self.tribes.tribes.keys().copied().filter(|t| Some(*t) != caller_tribe).collect();
                    others.sort_unstable();
                    match others.first().copied() {
                        Some(target) => Some(R::NewAlliance { caller: player, alliance_name: name, target_tribe: target }),
                        None => { reject = Some("NewAlliance: no target tribe exists on the server".into()); None }
                    }
                }
                None => { reject = Some("NewAlliance missing AllianceName Str@0".into()); None }
            }
        } else if rpc_name == "ServerRequestLeaveAlliance" {
            match arg_u32_at(args, 0) { Some(id) => Some(R::LeaveAlliance { caller: player, alliance_id: id }), None => { reject = Some("LeaveAlliance missing AllianceID U32@0".into()); None } }
        } else if rpc_name == "ServerRequestPromoteAllianceMember" {
            match (arg_u32_at(args, 0), arg_u32_at(args, 1)) {
                (Some(a), Some(m)) => Some(R::PromoteAllianceMember { caller: player, alliance_id: a, member_id: m }),
                _ => { reject = Some("PromoteAllianceMember missing AllianceID@0/MemberID@1".into()); None }
            }
        } else if rpc_name == "ServerRequestRemoveAllianceMember" {
            match (arg_u32_at(args, 0), arg_u32_at(args, 1)) {
                (Some(a), Some(m)) => Some(R::RemoveAllianceMember { caller: player, alliance_id: a, member_id: m }),
                _ => { reject = Some("RemoveAllianceMember missing AllianceID@0/MemberID@1".into()); None }
            }
        } else if rpc_name == "ServerRequestCreateNewTribe" {
            match (arg_str_at(args, 0), gov_from_arg0(&args[1.min(args.len())..])) {
                (Some(name), Some(g)) => Some(R::CreateTribe { player, name, government: g }),
                (Some(name), None) if args.len() < 2 => Some(R::CreateTribe { player, name, government: TribeGovernmentState::default() }),
                _ => { reject = Some("CreateNewTribe missing TribeName Str@0/TribeGovernment Struct@1".into()); None }
            }
        } else if rpc_name == "ServerRequestLeaveTribe" {
            Some(R::LeaveTribe { player })
        } else if rpc_name == "ServerRequestTribeLog" {
            Some(R::RequestTribeLog { player, now })
        } else if rpc_name == "ServerRequestMyTribeOnlineList" {
            Some(R::RequestOnlineList { player })
        } else if rpc_name == "ServerDeclareTribeWar" {
            match (
                arg_i32_at(args, 0),
                arg_i32_at(args, 1),
                arg_i32_at(args, 2),
                arg_f32_at(args, 3),
                arg_f32_at(args, 4),
            ) {
                (Some(enemy_team_id), Some(start_day), Some(end_day), Some(start_time), Some(end_time)) => {
                    Some(R::DeclareTribeWar {
                        player,
                        enemy_team_id,
                        start_day,
                        end_day,
                        start_time,
                        end_time,
                    })
                }
                _ => {
                    reject = Some("DeclareTribeWar missing EnemyTeamID/StartDay/EndDay/StartTime/EndTime".into());
                    None
                }
            }
        } else if rpc_name == "ServerAcceptTribeWar" {
            match arg_i32_at(args, 0) {
                Some(enemy_team_id) => Some(R::AcceptTribeWar { player, enemy_team_id }),
                None => { reject = Some("AcceptTribeWar missing EnemyTeamID".into()); None }
            }
        } else if rpc_name == "ServerRejectTribeWar" {
            match arg_i32_at(args, 0) {
                Some(enemy_team_id) => Some(R::RejectTribeWar { player, enemy_team_id }),
                None => { reject = Some("RejectTribeWar missing EnemyTeamID".into()); None }
            }
        } else if rpc_name == "CheckCheatsPassword" {
            match arg_str_at(args, 0) { Some(s) => Some(R::CheckCheatsPassword { player, password: s }), None => { reject = Some("CheckCheatsPassword missing pass Str@0".into()); None } }
        } else if rpc_name == "ServerExec" || rpc_name == "ServerCheat" {
            match arg_str_at(args, 0) { Some(s) => Some(R::ServerExec { player, command: s }), None => { reject = Some("ServerExec missing Msg Str@0".into()); None } }
        } else if rpc_name == "ServerSetMessageOfTheDay" {
            match arg_str_at(args, 0) { Some(s) => Some(R::SetMotd { player, message: s }), None => { reject = Some("SetMessageOfTheDay missing Message Str@0".into()); None } }
        } else if rpc_name == "ServerReadMessageOFTheDay" {
            Some(R::ReadMotd { player })
        } else if rpc_name == "ServerGetMessageOfTheDay" {
            Some(R::GetMotd { player })
        } else if rpc_name == "ServerShowMessageOfTheDay" {
            Some(R::ShowMotd { player })
        } else if rpc_name == "PlayEmoteAnimation" {
            match arg_byte_at(args, 0).or_else(|| arg_i32_at(args, 0).and_then(|v| u8::try_from(v).ok())) {
                Some(i) => Some(R::PlayEmote { player, emote_index: i }),
                None => { reject = Some("PlayEmoteAnimation missing EmoteIndex Byte@0".into()); None }
            }
        } else if rpc_name == "InitCharacterPainting" {
            match arg_guid_at(args, 0) {
                Some(g) => Some(R::InitPainting { player, char_id: u64::from(g.0) }),
                None => { reject = Some("InitCharacterPainting missing Char Object@0".into()); None }
            }
        } else if rpc_name == "ServerPaint" {
            let structure_id = arg_guid_at(args, 0).map(|g| u64::from(g.0));
            let paint_count = match args.get(1) { Some(PropValue::Array(v)) => v.len() as u32, _ => 0 };
            let last_batch = arg_bool_at(args, 2).unwrap_or(false);
            match structure_id {
                Some(sid) => Some(R::Paint { player, structure_id: sid, paint_count, last_batch }),
                None => { reject = Some("ServerPaint missing Structure Object@0".into()); None }
            }
        } else {
            // Other TribeSocial-classified names (tribe war etc.) keep the
            // explicit remaining-handler accounting, not a silent zero.
            self.note_rejection(connection_id, rpc_name, "no tribe/social dispatcher op for this RPC");
            return 0;
        };
        if let Some(reason) = reject {
            self.note_rejection(connection_id, rpc_name, &reason);
            self.outbound.push_back((connection_id, crate::live_world_sync::OutboundClientEvent::BpNotification(format!("ClientMessage:{reason}"))));
            self.events_emitted += 1;
            return 1;
        }
        let Some(req) = req else { return 0 };
        self.dispatch_tribe_social_request(connection_id, player, req, None, now)
    }

    /// Reserve for `ReloadWeapon`: quantity of the LOADED ammo template class
    /// in the mirror inventory (stock `RefreshAmmoItemQuantity`), or `None`
    /// when no template was ever loaded (caller falls back to its legacy sum).
    pub(super) fn loaded_class_reserve(&self, connection_id: u32, player: u64) -> Option<u32> {
        let loaded = self
            .combat
            .weapon_contracts
            .get(&player)
            .and_then(|c| c.loaded_ammo_class.clone())?;
        Some(
            self.inventories
                .get(&connection_id)
                .map(|inv| crate::combat_ammo::quantity_of_ammo_class(&inv.inv.items, &loaded))
                .unwrap_or(0),
        )
    }

    pub(super) fn ensure_combatant(&mut self, connection_id: u32) {
        let id = u64::from(connection_id.max(1));
        if !self.combat.players.contains_key(&id) {
            use ark_gameplay::status::{CharacterStatus, STAT_COUNT, StatMultipliers, StatusSpeciesDefaults};
            let status = CharacterStatus::new(
                StatusSpeciesDefaults::human_player(),
                [0; STAT_COUNT],
                false,
                &StatMultipliers::official_defaults(),
            );
            let combatant = ark_gameplay::combat_full::Combatant::new(
                id,
                format!("connection-{connection_id}"),
                "Player",
                status,
            );
            self.combat.register_player(
                combatant,
                ark_gameplay::combat_full::WeaponDef::simple_pistol(),
                24,
                100.0,
            );
        }
    }

    pub(super) fn reject_family_rpc(&mut self, connection_id: u32, rpc_name: &str, reason: &str) -> u64 {
        self.note_rejection(connection_id, rpc_name, reason);
        self.outbound.push_back((
            connection_id,
            crate::live_world_sync::OutboundClientEvent::BpNotification(format!(
                "ClientMessage:{rpc_name} rejected: {reason}"
            )),
        ));
        self.events_emitted += 1;
        1
    }

    pub(super) fn dino_for_player(&self, connection_id: u32) -> Option<u64> {
        let player = u64::from(connection_id.max(1));
        let tribe = self.tribes.tribe_of(player as ark_gameplay::structures::PlayerId);
        let owned = |d: &ark_gameplay::dinos_breeding_cluster::DinoRecord| {
            d.tamed
                && (d.owner_player_id == player
                    || (tribe.is_some() && Some(d.tribe_id) == tribe.map(|t| t.max(0) as u64)))
        };
        self.dinos
            .dinos
            .iter()
            .find(|d| owned(d) && d.has_rider)
            .or_else(|| self.dinos.dinos.iter().find(|d| owned(d)))
            .map(|d| d.id)
    }


    /// Per-tick subsystem step (Stage 88.46): crafting queues + spoil lifetimes,
    /// turret fuel/targeting ticks, combat reloads + projectiles, baby maturation
    /// and cryopod charge. All loops are empty at idle, so overhead is ~0.
    pub fn tick_live_subsystems(&mut self, dt: f32, now: f64) -> u64 {
        let mut events: u64 = 0;
        for inv in self.inventories.values_mut() {
            let (completed, _progress) = inv.tick_crafting(dt, self.inventory.crafting_speed_display);
            events += u64::from(completed);
            events += u64::from(inv.tick_spoilage(dt, 1.0));
        }
        // Stage 88.53: real live targets for turrets (was `&[]`, so turrets
        // never acquired/fired). Candidates are every live combatant and dino;
        // each turret's own range/targeting/team filters decide engagement
        // (`targeting_matches` never targets its own team). `LiveDispatchers`
        // has no occlusion query, so line-of-sight is asserted (range and
        // targeting filters still apply exactly); dinos with the unknown
        // `[0,0,0]` hydrated-nowhere location are skipped rather than
        // falsely targeted at the origin.
        if !self.structures.turrets.is_empty() {
            let mut targets: Vec<ark_gameplay::structures_full::TurretTarget> = Vec::new();
            for (id, state) in self.combat.players.iter() {
                if state.combatant.dead {
                    continue;
                }
                let team = self.tribes.tribe_of(*id as ark_gameplay::structures::PlayerId).unwrap_or(0);
                targets.push(ark_gameplay::structures_full::TurretTarget::new(
                    *id,
                    ark_gameplay::structures_full::TargetCategory::PlayerOnFoot,
                    team,
                    state.combatant.position,
                    true,
                ));
            }
            for dino in self.dinos.dinos.iter() {
                if dino.location == [0.0; 3] {
                    continue;
                }
                let (category, team) = if dino.tamed {
                    (
                        ark_gameplay::structures_full::TargetCategory::TamedDino,
                        i32::try_from(dino.tribe_id).unwrap_or(0),
                    )
                } else {
                    (ark_gameplay::structures_full::TargetCategory::WildDino, 0)
                };
                targets.push(ark_gameplay::structures_full::TurretTarget::new(
                    dino.id,
                    category,
                    team,
                    ark_gameplay::Vec3::new(dino.location[0], dino.location[1], dino.location[2]),
                    true,
                ));
            }
            for turret in self.structures.turrets.values_mut() {
                if matches!(
                    turret.tick(dt, &targets),
                    ark_gameplay::structures_full::FireDecision::Fired { .. }
                ) {
                    events += 1;
                }
            }
        }
        for e in self.combat.tick_reloads(now) {
            events += 1;
            self.outbound.push_back((0, crate::live_world_sync::OutboundClientEvent::Combat(e)));
        }
        for e in self.combat.tick_projectiles(dt, now) {
            events += 1;
            self.outbound.push_back((0, crate::live_world_sync::OutboundClientEvent::Combat(e)));
        }
        // Breeding (mating/gestation/incubation/baby age + imprint decay/
        // walk care) and cryopod charge live in the dispatcher tick with
        // per-species CDO rates + ini multipliers — never age babies twice
        // here with hardcoded rates (Stage 150-B divergence).
        for e in self.dinos.tick_breeding(dt, now) {
            events += 1;
            self.outbound.push_back((0, crate::live_world_sync::OutboundClientEvent::DinoCluster(e)));
        }
        self.events_emitted += events;
        events
    }
}


mod families;
mod stock_rpc;
