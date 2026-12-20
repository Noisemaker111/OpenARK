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

    fn note_rejection(&mut self, connection_id: u32, rpc_name: &str, reason: &str) {
        let line = format!("conn {connection_id} {rpc_name}: {reason}");
        eprintln!("net_bridge: rejected {line}");
        if self.rejection_log.len() >= 64 {
            self.rejection_log.pop_front();
        }
        self.rejection_log.push_back(line);
    }

    fn world_id_of_guid(&self, guid: NetworkGuid) -> Option<ObjectId> {
        self.net_guid_to_world.get(&guid).copied()
    }

    /// Structure id for a wire `Object` guid: guid -> world `ObjectId` ->
    /// reverse `structure_world_ids`. Legacy plain-`UInt32` structure ids at
    /// the same arg slot are accepted only when a live structure with that
    /// id exists (never a blind `0`).
    fn structure_id_of_guid_at(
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
    fn dino_id_of_guid_at(&self, args: &[PropValue], idx: usize) -> Option<u64> {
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
    fn combat_target_id_of_guid_at(&self, args: &[PropValue], idx: usize) -> Option<u64> {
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
    fn remote_oid_at(&self, connection_id: u32, args: &[PropValue], idx: usize) -> Option<ObjectId> {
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
    fn tribe_id_of(&self, player: u64) -> u64 {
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
    fn handle_tribe_social_rpc(&mut self, connection_id: u32, player: u64, rpc_name: &str, args: &[PropValue], now: f64) -> u64 {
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
    fn loaded_class_reserve(&self, connection_id: u32, player: u64) -> Option<u32> {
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

    fn ensure_combatant(&mut self, connection_id: u32) {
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

    fn reject_family_rpc(&mut self, connection_id: u32, rpc_name: &str, reason: &str) -> u64 {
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

    fn dino_for_player(&self, connection_id: u32) -> Option<u64> {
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

    fn push_combat_family_events(
        &mut self,
        connection_id: u32,
        evs: Vec<crate::rpc_combat::CombatClientEvent>,
    ) -> u64 {
        let n = evs.len() as u64;
        for e in evs {
            self.outbound
                .push_back((connection_id, crate::live_world_sync::OutboundClientEvent::Combat(e)));
        }
        n
    }

    fn push_structure_family_events(
        &mut self,
        connection_id: u32,
        evs: Vec<crate::rpc_structures::StructureClientEvent>,
    ) -> u64 {
        let n = evs.len() as u64;
        for e in evs {
            self.outbound
                .push_back((connection_id, crate::live_world_sync::OutboundClientEvent::Structure(e)));
        }
        n
    }

    fn push_dino_family_events(
        &mut self,
        connection_id: u32,
        evs: Vec<crate::rpc_dinos_cluster::DinoClusterClientEvent>,
    ) -> u64 {
        let n = evs.len() as u64;
        for e in evs {
            self.outbound
                .push_back((connection_id, crate::live_world_sync::OutboundClientEvent::DinoCluster(e)));
        }
        n
    }

    /// Family 1 (`rpc_combat.rs`): exact-name dispatch for the weapon/projectile/
    /// reload/accessory/shoot-FX contract surface. Every branch extracts positional
    /// wire args, mutates `CombatRpcDispatcher` state and queues typed outbound events.
    fn handle_combat_family_rpc(
        &mut self,
        connection_id: u32,
        rpc_name: &str,
        args: &[PropValue],
        now: f64,
    ) -> u64 {
        use crate::rpc_combat::CombatServerRpc as R;
        self.ensure_combatant(connection_id);
        let player = u64::from(connection_id.max(1));
        let mut reject: Option<String> = None;
        let rpc: Option<R> = if rpc_name == "ServerFireProjectile" {
            match (arg_vec3_at(args, 0), arg_vec3_at(args, 1)) {
                (Some(o), Some(d)) => Some(R::FireProjectile {
                    player,
                    origin: ark_gameplay::Vec3::new(o[0], o[1], o[2]),
                    direction: ark_gameplay::Vec3::new(d[0], d[1], d[2]),
                }),
                _ => {
                    reject = Some("FireProjectile missing Origin/ShootDir vectors".into());
                    None
                }
            }
        } else if rpc_name == "ServerFireProjectileEx" {
            match (
                arg_vec3_at(args, 0),
                arg_vec3_at(args, 1),
                arg_f32_at(args, 2),
                arg_i32_at(args, 3),
            ) {
                (Some(o), Some(d), Some(speed), Some(seed)) => Some(R::FireProjectileEx {
                    player,
                    origin: ark_gameplay::Vec3::new(o[0], o[1], o[2]),
                    direction: ark_gameplay::Vec3::new(d[0], d[1], d[2]),
                    speed,
                    random_seed: seed,
                }),
                (Some(o), Some(d), Some(speed), None) => Some(R::FireProjectileEx {
                    player,
                    origin: ark_gameplay::Vec3::new(o[0], o[1], o[2]),
                    direction: ark_gameplay::Vec3::new(d[0], d[1], d[2]),
                    speed,
                    random_seed: 0,
                }),
                _ => {
                    reject = Some("FireProjectileEx missing Origin/ShootDir/Speed".into());
                    None
                }
            }
        } else if rpc_name == "ServerHit" {
            Some(R::Hit { player })
        } else if rpc_name == "ServerPreFire" {
            match (arg_vec3_at(args, 0), arg_vec3_at(args, 1)) {
                (Some(s), Some(e)) => Some(R::PreFire {
                    player,
                    start: ark_gameplay::Vec3::new(s[0], s[1], s[2]),
                    end: ark_gameplay::Vec3::new(e[0], e[1], e[2]),
                }),
                _ => {
                    reject = Some("PreFire missing StartLocation/EndLocation vectors".into());
                    None
                }
            }
        } else if rpc_name == "ServerNotifyShotOrigin" {
            match (arg_vec3_at(args, 0), arg_array_len_at(args, 1), arg_array_len_at(args, 2)) {
                (Some(o), Some(impacts), Some(dirs)) => Some(R::NotifyShotOrigin {
                    player,
                    origin: ark_gameplay::Vec3::new(o[0], o[1], o[2]),
                    impacts: impacts as u32,
                    shoot_dirs: dirs as u32,
                }),
                _ => {
                    reject = Some("NotifyShotOrigin missing Origin/Impacts/ShootDirs".into());
                    None
                }
            }
        } else if rpc_name == "ServerStopWeaponFire" {
            Some(R::StopWeaponFire { player, alt: false })
        } else if rpc_name == "ServerStopWeaponAltFire" {
            Some(R::StopWeaponFire { player, alt: true })
        } else if rpc_name == "ServerToggleAccessory" {
            Some(R::ToggleAccessory { player })
        } else if rpc_name == "ServerActivateWeapon" {
            match (arg_bool_at(args, 0), arg_i32_at(args, 1)) {
                (Some(activate), Some(activation_id)) => {
                    Some(R::ActivateWeapon { player, activate, activation_id })
                }
                _ => {
                    reject = Some("ActivateWeapon missing bActivate/ActivationID".into());
                    None
                }
            }
        } else if rpc_name == "ServerCancelActivation" {
            Some(R::CancelActivation { player })
        } else if rpc_name == "ServerSwitchAmmoType" {
            Some(R::SwitchAmmoType { player })
        } else if rpc_name == "ServerSetTargeting" {
            match arg_bool_at(args, 0) {
                Some(targeting) => Some(R::SetTargeting { player, targeting }),
                None => {
                    reject = Some("SetTargeting missing bNewTargeting".into());
                    None
                }
            }
        } else if rpc_name == "ServerSetPullString" {
            match arg_bool_at(args, 0) {
                Some(pulling) => Some(R::SetPullString { player, pulling }),
                None => {
                    reject = Some("SetPullString missing bIsPulling".into());
                    None
                }
            }
        } else if rpc_name == "ServerSetCharging" {
            match arg_f64_at(args, 0) {
                Some(start_time) => Some(R::SetCharging { player, start_time }),
                None => {
                    reject = Some("SetCharging missing StartTime".into());
                    None
                }
            }
        } else if rpc_name == "ServerDetonateExplosives" {
            Some(R::DetonateExplosives { player })
        } else if rpc_name == "ServerRequestToggleWeapon" {
            Some(R::RequestToggleWeapon { player })
        } else if rpc_name == "ServerGiveDefaultWeapon" {
            Some(R::GiveDefaultWeapon { player })
        } else if rpc_name == "ServerClearSwitchingWeapon" {
            Some(R::ClearSwitchingWeapon {
                player,
                only_if_default: arg_bool_at(args, 0).unwrap_or(false),
                client_request_next: arg_bool_at(args, 1).unwrap_or(false),
            })
        } else if rpc_name == "ServerBeginShootFX" {
            Some(R::BeginShootFX { player })
        } else if rpc_name == "ServerTickShootFX" {
            Some(R::TickShootFX { player })
        } else if rpc_name == "ServerStopShootFX" {
            Some(R::StopShootFX { player })
        } else if rpc_name == "ServerStartReload" {
            let reserve = self
                .loaded_class_reserve(connection_id, player)
                .or_else(|| {
                    self.inventories
                        .get(&connection_id)
                        .map(|inv| {
                            inv.inv
                                .items
                                .iter()
                                .filter(|i| {
                                    crate::cdo_compiler::name_has_exact_token(&i.class_name, "ammo")
                                        || crate::cdo_compiler::name_has_exact_token(&i.class_name, "primalitemammo")
                                })
                                .map(|i| i.quantity)
                                .sum::<u32>()
                        })
                        .filter(|q| *q > 0)
                })
                .or_else(|| self.combat.players.get(&player).map(|s| s.reserve_ammo))
                .unwrap_or(0);
            Some(R::Reload { player, reserve_ammo: reserve })
        } else if rpc_name == "ServerNotifyShot" {
            match (arg_array_len_at(args, 0), arg_array_len_at(args, 1)) {
                (Some(impacts), Some(dirs)) => Some(R::NotifyShot {
                    player,
                    impacts: impacts as u32,
                    shoot_dirs: dirs as u32,
                }),
                _ => {
                    reject = Some("NotifyShot missing Impacts/ShootDirs".into());
                    None
                }
            }
        } else {
            None
        };
        if let Some(reason) = reject {
            self.note_rejection(connection_id, rpc_name, &reason);
            let evs = vec![crate::rpc_combat::CombatClientEvent::FireRejected {
                player,
                reason,
            }];
            return self.push_combat_family_events(connection_id, evs);
        }
        let Some(r) = rpc else {
            return self.reject_family_rpc(connection_id, rpc_name, "no combat family op for this RPC");
        };
        let evs = self.combat.dispatch(r, now);
        self.push_combat_family_events(connection_id, evs)
    }

    /// Family 2 (`rpc_dinos_cluster.rs`): mounted dino combat/flight/attack/taming.
    fn handle_dino_family_rpc(
        &mut self,
        connection_id: u32,
        rpc_name: &str,
        args: &[PropValue],
        now: f64,
    ) -> u64 {
        use crate::rpc_dinos_cluster::DinoClusterRequest as R;
        let player_id = u64::from(connection_id.max(1));
        let tribe_id = self.tribe_id_of(player_id);
        let family_dino = self.dino_for_player(connection_id);
        let mut reject: Option<String> = None;
        let req: Option<R> = if rpc_name == "ServerRequestAttack" {
            match (arg_i32_at(args, 0), family_dino) {
                (Some(attack_index), Some(dino_id)) => {
                    Some(R::DinoAttack { player_id, dino_id, attack_index })
                }
                (None, _) => {
                    reject = Some("RequestAttack missing AttackIndex".into());
                    None
                }
                (_, None) => {
                    reject = Some("RequestAttack: no mounted/owned dino".into());
                    None
                }
            }
        } else if rpc_name == "ServerToClientsPlayAttackAnimation" {
            match (
                arg_byte_at(args, 0),
                arg_byte_at(args, 1),
                arg_f32_at(args, 2),
                family_dino,
            ) {
                (Some(info), Some(anim), Some(rate), Some(dino_id)) => Some(R::PlayAttackAnimation {
                    player_id,
                    dino_id,
                    attack_info_index: info,
                    animation_index: anim,
                    play_rate: rate,
                }),
                _ => {
                    reject = Some("ToClientsPlayAttackAnimation missing indices/rate or dino".into());
                    None
                }
            }
        } else if rpc_name == "ServerUpdateAttackTargets" {
            let target_id = self
                .dino_id_of_guid_at(args, 0)
                .or_else(|| self.combat_target_id_of_guid_at(args, 0));
            let location = if args.len() > 1 {
                match arg_vec3_at(args, 1) {
                    Some(v) => Some(v),
                    None => {
                        reject = Some("UpdateAttackTargets invalid AttackLocation".into());
                        None
                    }
                }
            } else {
                None
            };
            if reject.is_some() {
                None
            } else {
                match family_dino {
                    Some(dino_id) => Some(R::UpdateAttackTargets {
                        player_id,
                        dino_id,
                        target_id,
                        location,
                    }),
                    None => {
                        reject = Some("UpdateAttackTargets: no mounted/owned dino".into());
                        None
                    }
                }
            }
        } else if rpc_name == "ServerDinoOrder" {
            let dino_id = self.dino_id_of_guid_at(args, 0).or(family_dino);
            let target_id = self
                .dino_id_of_guid_at(args, 2)
                .or_else(|| self.combat_target_id_of_guid_at(args, 2));
            match (dino_id, arg_byte_at(args, 1)) {
                (Some(dino_id), Some(order_type)) => Some(R::DinoOrder {
                    player_id,
                    tribe_id,
                    dino_id,
                    order_type,
                    target_id,
                }),
                (None, _) => {
                    reject = Some("DinoOrder aDino guid unresolved".into());
                    None
                }
                (_, None) => {
                    reject = Some("DinoOrder missing OrderType Byte".into());
                    None
                }
            }
        } else if rpc_name == "ServerRequestToggleFlight" {
            family_dino.map(|dino_id| R::ToggleFlight { player_id, dino_id })
        } else if rpc_name == "ServerInterruptLanding" {
            family_dino.map(|dino_id| R::InterruptLanding { player_id, dino_id })
        } else if rpc_name == "ServerFinishedLanding" {
            family_dino.map(|dino_id| R::FinishedLanding { player_id, dino_id })
        } else if rpc_name == "ServerRequestWaterSurfaceJump" {
            family_dino.map(|dino_id| R::WaterSurfaceJump { player_id, dino_id })
        } else if rpc_name == "ServerTryPoop" {
            family_dino.map(|dino_id| R::TryPoop { player_id, dino_id, now })
        } else if rpc_name == "ServerToggleCharging" {
            family_dino.map(|dino_id| R::ToggleDinoCharging { player_id, dino_id })
        } else if rpc_name == "ServerRequestBraking" {
            match (arg_bool_at(args, 0), family_dino) {
                (Some(wants_to_brake), Some(dino_id)) => {
                    Some(R::RequestBraking { player_id, dino_id, wants_to_brake })
                }
                _ => {
                    reject = Some("RequestBraking missing bWantsToBrake or dino".into());
                    None
                }
            }
        } else if rpc_name == "ServerLaunchMountedDino" {
            family_dino.map(|dino_id| R::LaunchMountedDino { player_id, dino_id })
        } else if rpc_name == "ServerPrepareMountedDinoForLaunch" {
            match (arg_vec3_at(args, 0), arg_vec3_at(args, 1), family_dino) {
                (Some(view_loc), Some(view_dir), Some(dino_id)) => {
                    Some(R::PrepareMountedDinoForLaunch {
                        player_id,
                        dino_id,
                        view_loc,
                        view_dir,
                    })
                }
                _ => {
                    reject = Some("PrepareMountedDinoForLaunch missing view vectors or dino".into());
                    None
                }
            }
        } else if rpc_name == "ServerRemovePassenger" {
            family_dino.map(|dino_id| R::RemovePassenger { player_id, dino_id })
        } else if rpc_name == "ServerSetRiderMountedWeaponRotation" {
            match (arg_vec3_at(args, 0), family_dino) {
                (Some(rotation), Some(dino_id)) => {
                    Some(R::SetRiderMountedWeaponRotation { player_id, dino_id, rotation })
                }
                _ => {
                    reject = Some("SetRiderMountedWeaponRotation missing InVal Rotator or dino".into());
                    None
                }
            }
        } else if rpc_name == "ServerRequestDinoCharStats" {
            let dino_id = self.dino_id_of_guid_at(args, 0).or(family_dino);
            match dino_id {
                Some(dino_id) => Some(R::RequestDinoCharStats { player_id, dino_id }),
                None => {
                    reject = Some("RequestDinoCharStats theDinoChar guid unresolved".into());
                    None
                }
            }
        } else if rpc_name == "ServerRequestDinoAncestors" {
            let dino_id = self.dino_id_of_guid_at(args, 0).or(family_dino);
            match dino_id {
                Some(dino_id) => Some(R::RequestDinoAncestors { player_id, dino_id }),
                None => {
                    reject = Some("RequestDinoAncestors ForDino guid unresolved".into());
                    None
                }
            }
        } else if rpc_name == "ServerRequestTamingInfoList" {
            Some(R::RequestTamingInfoList { player_id })
        } else if rpc_name == "ServerRequestRemoveDinoFromTamingListByID" {
            match (arg_u32_at(args, 0), arg_i32_at(args, 1)) {
                (Some(id1), Some(id2)) if id2 >= 0 => Some(R::RemoveDinoFromTamingListByID {
                    player_id,
                    id1,
                    id2: id2 as u32,
                }),
                _ => {
                    reject = Some("RequestRemoveDinoFromTamingListByID missing InID1/InID2".into());
                    None
                }
            }
        } else if rpc_name == "ServerCaptureDermis" {
            match self.dino_id_of_guid_at(args, 0) {
                Some(dino_id) => Some(R::CaptureDermis { player_id, dino_id }),
                None => {
                    reject = Some("CaptureDermis Target guid unresolved to live dino".into());
                    None
                }
            }
        } else if rpc_name == "ServerRequestDrag" {
            family_dino.map(|dino_id| R::RequestDrag { player_id, dino_id })
        } else if rpc_name == "ServerClearRider" {
            match family_dino {
                Some(dino_id) => Some(R::ClearRider {
                    player_id,
                    dino_id,
                    override_unboard_dir: arg_i32_at(args, 0).unwrap_or(0),
                }),
                None => {
                    reject = Some("ClearRider: no mounted/owned dino".into());
                    None
                }
            }
        } else {
            None
        };
        if let Some(reason) = reject {
            self.note_rejection(connection_id, rpc_name, &reason);
            let evs = vec![crate::rpc_dinos_cluster::DinoClusterClientEvent::Rejected { reason }];
            return self.push_dino_family_events(connection_id, evs);
        }
        let Some(req) = req else {
            return self.reject_family_rpc(connection_id, rpc_name, "no dino family op for this RPC");
        };
        let evs = self.dinos.handle(req);
        let mut n = self.push_dino_family_events(connection_id, evs);
        if matches!(
            rpc_name,
            "ServerRequestDinoCharStats"
                | "ServerRequestDinoAncestors"
                | "ServerRequestTamingInfoList"
                | "ServerRequestRemoveDinoFromTamingListByID"
        ) {
            let text = format!(
                "ClientMessage:{rpc_name}:taming_list={:?}",
                self.dinos.taming_list
            );
            self.outbound.push_back((
                connection_id,
                crate::live_world_sync::OutboundClientEvent::BpNotification(text),
            ));
            n += 1;
        }
        n
    }

    /// Family 3 (`rpc_inventory.rs`): exact-name inventory/gear/fuel/container
    /// contract dispatch. Remote-container ops require a resolvable live container.
    fn handle_inventory_family_rpc(
        &mut self,
        connection_id: u32,
        rpc_name: &str,
        args: &[PropValue],
        _now: f64,
    ) -> u64 {
        use crate::rpc_inventory::InventoryServerRpc as R;
        let player = u64::from(connection_id.max(1));
        let mut reject: Option<String> = None;
        let mut need_remote = false;
        let rpc: Option<R> = if rpc_name == "ServerRequestInventorySwapItems" {
            need_remote = true;
            match (arg_item_id_at(args, 1), arg_item_id_at(args, 2)) {
                (Some(item1), Some(item2)) => Some(R::SwapItems { item1, item2 }),
                _ => {
                    reject = Some("RequestInventorySwapItems missing ItemID1/ItemID2".into());
                    None
                }
            }
        } else if rpc_name == "ServerRequestRemoveWeaponAccessoryOnly" {
            need_remote = true;
            match arg_item_id_at(args, 1) {
                Some(item_id) => Some(R::RemoveWeaponAccessoryOnly { item_id }),
                None => {
                    reject = Some("RequestRemoveWeaponAccessoryOnly missing ItemId".into());
                    None
                }
            }
        } else if rpc_name == "ServerRequestRemoveWeaponClipAmmo" {
            need_remote = true;
            match arg_item_id_at(args, 1) {
                Some(item_id) => Some(R::RemoveWeaponClipAmmo { item_id }),
                None => {
                    reject = Some("RequestRemoveWeaponClipAmmo missing ItemId".into());
                    None
                }
            }
        } else if rpc_name == "ServerRequestForceInventoryRefresh" {
            Some(R::ForceInventoryRefresh)
        } else if rpc_name == "ServerRequestConsumeFuel" {
            Some(R::ConsumeFuel { give_item: arg_bool_at(args, 0).unwrap_or(false) })
        } else if rpc_name == "ServerSelectedCustomItemAction" {
            need_remote = true;
            match (arg_item_id_at(args, 1), arg_str_at(args, 2)) {
                (Some(item_id), Some(option)) => Some(R::SelectedCustomItemAction {
                    player,
                    item_id,
                    option,
                }),
                _ => {
                    reject = Some("SelectedCustomItemAction missing ItemId/SelectedOption".into());
                    None
                }
            }
        } else if rpc_name == "ServerSetDefaultItemSlotClass" {
            match (
                arg_i32_at(args, 0),
                arg_class_name_at(args, 1),
                arg_bool_at(args, 2),
            ) {
                (Some(slot), Some(class_name), Some(is_engram)) => {
                    Some(R::SetDefaultItemSlotClass { player, slot, class_name, is_engram })
                }
                _ => {
                    reject = Some("SetDefaultItemSlotClass missing slotNum/ItemClass/bIsEngram".into());
                    None
                }
            }
        } else if rpc_name == "ServerSetColorizeRegion" {
            match (arg_i32_at(args, 0), arg_bool_at(args, 1)) {
                (Some(region_index), Some(enabled)) => Some(R::SetColorizeRegion {
                    player,
                    region_index,
                    enabled,
                }),
                _ => {
                    reject = Some("SetColorizeRegion missing RegionIndex/bEnabled".into());
                    None
                }
            }
        } else if rpc_name == "ServerSetItemBalloonLocation" {
            let loc = args.get(1).and_then(|v| match v {
                PropValue::Struct(fields) if fields.len() >= 3 => {
                    let n = |x: &PropValue| match x {
                        PropValue::Float(f) => Some(*f),
                        PropValue::Double(f) => Some(*f as f32),
                        _ => None,
                    };
                    Some([n(&fields[0])?, n(&fields[1])?, n(&fields[2])?])
                }
                _ => arg_vec3_at(args, 1),
            });
            Some(R::SetItemBalloonLocation {
                player,
                location: loc,
                marker: arg_str_at(args, 0).unwrap_or_default(),
            })
        } else if rpc_name == "ServerAddItemFromArkInventory" {
            need_remote = true;
            match (arg_item_id_at(args, 1), arg_i32_at(args, 2)) {
                (Some(item_id), Some(quantity)) => {
                    Some(R::AddItemFromArkInventory { item_id, quantity })
                }
                _ => {
                    reject = Some("AddItemFromArkInventory missing ItemId/RequestedQuantity".into());
                    None
                }
            }
        } else if rpc_name == "ServerAddItemToArkInventory" {
            need_remote = true;
            match (arg_item_id_at(args, 1), arg_i32_at(args, 2)) {
                (Some(item_id), Some(quantity)) => {
                    Some(R::AddItemToArkInventory { item_id, quantity })
                }
                _ => {
                    reject = Some("AddItemToArkInventory missing ItemId/RequestedQuantity".into());
                    None
                }
            }
        } else if rpc_name == "ServerLoadArkInventoryItems"
            || rpc_name == "ServerAsyncLoadArkInventoryItems"
        {
            match arg_array_len_at(args, 0) {
                Some(count) => {
                    let final_batch = arg_bool_at(args, 1).unwrap_or(true);
                    Some(if rpc_name == "ServerLoadArkInventoryItems" {
                        R::LoadArkInventoryItems { count, final_batch }
                    } else {
                        R::AsyncLoadArkInventoryItems { count, final_batch }
                    })
                }
                None => {
                    reject = Some(format!("{rpc_name} missing ArkInventoryItems array"));
                    None
                }
            }
        } else if rpc_name == "ServerRemovePawnItem" {
            match arg_item_id_at(args, 0) {
                Some(item_id) => Some(R::UnequipItem { item_id }),
                None => {
                    reject = Some("RemovePawnItem missing ItemId".into());
                    None
                }
            }
        } else if rpc_name == "ServerCheckDrinkingWater" {
            self.inventory.record_water_check();
            self.outbound.push_back((
                connection_id,
                crate::live_world_sync::OutboundClientEvent::BpNotification(format!(
                    "ClientMessage:ServerCheckDrinkingWater:checks={}",
                    self.inventory.water_checks
                )),
            ));
            return 1;
        } else {
            None
        };
        if let Some(reason) = reject {
            return self.reject_family_rpc(connection_id, rpc_name, &reason);
        }
        let Some(r) = rpc else {
            return self.reject_family_rpc(connection_id, rpc_name, "no inventory family op for this RPC");
        };
        let remote_oid = if need_remote {
            match self.remote_oid_at(connection_id, args, 0) {
                Some(oid) => Some(oid),
                None => {
                    return self.reject_family_rpc(
                        connection_id,
                        rpc_name,
                        "no resolvable live remote container inventory",
                    );
                }
            }
        } else {
            None
        };
        let result = {
            let LiveDispatchers { inventory, inventories, container_inventories, .. } = self;
            let inv = inventories.entry(connection_id).or_insert_with(|| {
                ark_gameplay::inventory_ops::FullInventory::new(
                    120,
                    300.0,
                    ark_gameplay::inventory::ContainerSpoilPreset::PlayerOrGround,
                )
            });
            let remote = remote_oid.and_then(|oid| container_inventories.get_mut(&oid));
            inventory.dispatch(inv, remote, &r)
        };
        match result {
            Ok(evs) => {
                let n = evs.len() as u64;
                for e in evs {
                    self.outbound.push_back((
                        connection_id,
                        crate::live_world_sync::OutboundClientEvent::Inventory(e),
                    ));
                }
                if n == 0 {
                    self.outbound.push_back((
                        connection_id,
                        crate::live_world_sync::OutboundClientEvent::BpNotification(format!(
                            "ClientMessage:{rpc_name}:ok"
                        )),
                    ));
                    1
                } else {
                    n
                }
            }
            Err(e) => self.reject_family_rpc(connection_id, rpc_name, &format!("{e:?}")),
        }
    }

    /// Family 4 (`rpc_structures.rs`): placement verification, floor lists, bed
    /// fast-travel, sign edit text, seating, ladders and place-structure requests.
    fn handle_structure_family_rpc(
        &mut self,
        connection_id: u32,
        rpc_name: &str,
        args: &[PropValue],
        now: f64,
    ) -> u64 {
        use crate::rpc_structures::StructureServerRpc as R;
        let pid = u64::from(connection_id.max(1)) as ark_gameplay::structures::PlayerId;
        let mut reject: Option<String> = None;
        let r: Option<R> = if rpc_name == "ServerVerifyStructurePlacementItemData" {
            match arg_item_id_at(args, 0) {
                Some(item_id) => Some(R::VerifyStructurePlacementItemData { player_id: pid, item_id }),
                None => {
                    reject = Some("VerifyStructurePlacementItemData missing PlaceUsingItemID".into());
                    None
                }
            }
        } else if rpc_name == "ServerRequestStructuresPlacedOnFloor" {
            let requested_count = arg_array_len_at(args, 0).unwrap_or(0) as u32;
            Some(R::RequestStructuresPlacedOnFloor { player_id: pid, requested_count })
        } else if rpc_name == "ServerRequestFastTravelToPoint" {
            let pid = self.survivor_ids.get(&connection_id).copied().unwrap_or(pid);
            match (arg_i32_at(args, 0), arg_i32_at(args, 1)) {
                (Some(from), Some(to)) if from >= 0 && to >= 0 => {
                    let player_team = self
                        .tribes
                        .tribe_of(pid)
                        .map(|t| t.max(0))
                        .unwrap_or(0);
                    Some(R::RequestFastTravelToPoint {
                        player_id: pid,
                        player_team,
                        from_spawn_point: from,
                        to_spawn_point: to,
                        at_time: now,
                    })
                }
                _ => {
                    reject = Some("RequestFastTravelToPoint missing fromSpawnPointID/SpawnPointID".into());
                    None
                }
            }
        } else if rpc_name == "ServerNotifyEditText" {
            let text = arg_str_at(args, 0);
            let extra1 = arg_u32_at(args, 3).unwrap_or(0);
            let extra2 = arg_u32_at(args, 4).unwrap_or(0);
            let structure_id = self.structure_id_of_guid_at(args, 5).or_else(|| {
                let raw = extra1;
                self.structure_world
                    .structures
                    .contains_key(&raw)
                    .then_some(raw)
            });
            match text {
                Some(text) => Some(R::NotifyEditText {
                    player_id: pid,
                    structure_id,
                    extra_id1: extra1,
                    extra_id2: extra2,
                    text,
                }),
                None => {
                    reject = Some("NotifyEditText missing TextToUse Str".into());
                    None
                }
            }
        } else if rpc_name == "ServerSeatingStructureAction" {
            match arg_byte_at(args, 0) {
                Some(action) => Some(R::SeatingStructureAction { player_id: pid, action }),
                None => {
                    reject = Some("SeatingStructureAction missing ActionNumber".into());
                    None
                }
            }
        } else if rpc_name == "ServerReleaseSeatingStructure" {
            Some(R::ReleaseSeatingStructure { player_id: pid })
        } else if rpc_name == "ServerNetEndClimbingLadder" {
            match (arg_vec3_at(args, 1), arg_f32_at(args, 2)) {
                (Some(loc), Some(right_dir)) => Some(R::NetEndClimbingLadder {
                    player_id: pid,
                    climb_over: arg_bool_at(args, 0).unwrap_or(false),
                    climb_over_loc: loc,
                    right_dir,
                }),
                _ => {
                    reject = Some("NetEndClimbingLadder missing ClimbOverLoc/RightDir".into());
                    None
                }
            }
        } else if rpc_name == "ServerReleaseClimbingAnchor" {
            match arg_vec3_at(args, 1) {
                Some(anchor_normal) => Some(R::ReleaseClimbingAnchor {
                    player_id: pid,
                    is_climbing: arg_bool_at(args, 0).unwrap_or(false),
                    anchor_normal,
                    immediate: arg_bool_at(args, 2).unwrap_or(false),
                }),
                None => {
                    reject = Some("ReleaseClimbingAnchor missing AnchorNormal".into());
                    None
                }
            }
        } else if rpc_name == "ServerRequestClimbMove" {
            match (arg_byte_at(args, 0), arg_vec3_at(args, 1)) {
                (Some(climbing_mode), Some(move_location)) => Some(R::RequestClimbMove {
                    player_id: pid,
                    climbing_mode,
                    move_location,
                    immediate: arg_bool_at(args, 2).unwrap_or(false),
                }),
                _ => {
                    reject = Some("RequestClimbMove missing ClimbingMode/MoveLocation".into());
                    None
                }
            }
        } else if rpc_name == "ServerPerformTurn" {
            match arg_bool_at(args, 0) {
                Some(turn_left) => Some(R::PerformTurn { player_id: pid, turn_left }),
                None => {
                    reject = Some("PerformTurn missing bTurnLeft".into());
                    None
                }
            }
        } else if rpc_name == "ServerSetClimbingLeftArm" {
            match arg_bool_at(args, 0) {
                Some(left_arm) => Some(R::SetClimbingLeftArm { player_id: pid, left_arm }),
                None => {
                    reject = Some("SetClimbingLeftArm missing bLeftArm".into());
                    None
                }
            }
        } else if rpc_name == "ServerRequestPlaceStructure" {
            match (
                arg_vec3_at(args, 1),
                arg_vec3_at(args, 2),
                arg_item_id_at(args, 8),
            ) {
                (Some(loc), Some(rot), Some(item_id)) => Some(R::RequestPlaceStructure {
                    player_id: pid,
                    structure_index: arg_i32_at(args, 0).unwrap_or(0),
                    build_location: loc,
                    build_rotation: rot,
                    item_id,
                    snapped: arg_bool_at(args, 9).unwrap_or(false),
                }),
                _ => {
                    reject = Some("RequestPlaceStructure missing BuildLocation/Rotation/PlaceUsingItemID".into());
                    None
                }
            }
        } else {
            None
        };
        if let Some(reason) = reject {
            return self.reject_family_rpc(connection_id, rpc_name, &reason);
        }
        let Some(r) = r else {
            return self.reject_family_rpc(connection_id, rpc_name, "no structure family op for this RPC");
        };
        let evs = self.structures.handle(r, &self.tribes, &mut self.structure_world, now);
        let mut n = self.push_structure_family_events(connection_id, evs);
        if n == 0 {
            self.outbound.push_back((
                connection_id,
                crate::live_world_sync::OutboundClientEvent::BpNotification(format!(
                    "ClientMessage:{rpc_name}:ok"
                )),
            ));
            n = 1;
        }
        n
    }

    /// Family 5 Other-category RPCs: player core, admin, spectator, vehicle/ping/voice.
    fn handle_social_other_rpc(
        &mut self,
        connection_id: u32,
        rpc_name: &str,
        args: &[PropValue],
        _now: f64,
    ) -> u64 {
        use crate::rpc_tribe_social::TribeSocialRequest as R;
        let player = u64::from(connection_id.max(1));
        let mut reject: Option<String> = None;
        let req: Option<R> = if rpc_name == "ServerRestartPlayer" {
            Some(R::RestartPlayer { player })
        } else if rpc_name == "ServerChangeName" {
            match arg_str_at(args, 0) {
                Some(name) => Some(R::ChangeName { player, name }),
                None => {
                    reject = Some("ChangeName missing S Str".into());
                    None
                }
            }
        } else if rpc_name == "ServerCheckUnfreeze" {
            Some(R::CheckUnfreeze { player })
        } else if rpc_name == "ServerJumpOutOfWater" {
            match (arg_vec3_at(args, 0), arg_byte_at(args, 1)) {
                (Some(location), Some(movement_mode)) => {
                    Some(R::JumpOutOfWater { player, location, movement_mode })
                }
                _ => {
                    reject = Some("JumpOutOfWater missing InLocation/InMovementMode".into());
                    None
                }
            }
        } else if rpc_name == "ServerGetOriginalHairColor" {
            Some(R::GetOriginalHairColor { player })
        } else if rpc_name == "ServerUnlockPerMapExplorerNote" {
            match arg_i32_at(args, 0) {
                Some(explorer_note_index) => Some(R::UnlockPerMapExplorerNote {
                    player,
                    explorer_note_index,
                    avoid_buff: arg_bool_at(args, 1).unwrap_or(false),
                }),
                None => {
                    reject = Some("UnlockPerMapExplorerNote missing ExplorerNoteIndex".into());
                    None
                }
            }
        } else if rpc_name == "ServerSendDirectMessage" {
            match (arg_str_at(args, 0), arg_str_at(args, 1)) {
                (Some(target_steam_id), Some(message)) => {
                    Some(R::SendDirectMessage { player, target_steam_id, message })
                }
                _ => {
                    reject = Some("SendDirectMessage missing PlayerSteamID/Message".into());
                    None
                }
            }
        } else if rpc_name == "ServerListPlayers" {
            Some(R::ListPlayers { player })
        } else if rpc_name == "ServerKickPlayer" {
            match (arg_str_at(args, 0), arg_str_at(args, 1)) {
                (Some(steam_name), Some(steam_id)) => {
                    Some(R::KickPlayer { player, steam_name, steam_id })
                }
                _ => {
                    reject = Some("KickPlayer missing PlayerSteamName/PlayerSteamID".into());
                    None
                }
            }
        } else if rpc_name == "ServerBanPlayer" {
            match (arg_str_at(args, 0), arg_str_at(args, 1)) {
                (Some(steam_name), Some(steam_id)) => {
                    Some(R::BanPlayer { player, steam_name, steam_id })
                }
                _ => {
                    reject = Some("BanPlayer missing PlayerSteamName/PlayerSteamID".into());
                    None
                }
            }
        } else if rpc_name == "ServerUnbanPlayer" {
            match (arg_str_at(args, 0), arg_str_at(args, 1)) {
                (Some(steam_name), Some(steam_id)) => {
                    Some(R::UnbanPlayer { player, steam_name, steam_id })
                }
                _ => {
                    reject = Some("UnbanPlayer missing PlayerSteamName/PlayerSteamID".into());
                    None
                }
            }
        } else if rpc_name == "ServerAllowPlayerToJoinNoCheck" {
            match arg_str_at(args, 0) {
                Some(player_id) => Some(R::AllowPlayerToJoinNoCheck { player, player_id }),
                None => {
                    reject = Some("AllowPlayerToJoinNoCheck missing PlayerId".into());
                    None
                }
            }
        } else if rpc_name == "ServerDisallowPlayerToJoinNoCheck" {
            match arg_str_at(args, 0) {
                Some(player_id) => Some(R::DisallowPlayerToJoinNoCheck { player, player_id }),
                None => {
                    reject = Some("DisallowPlayerToJoinNoCheck missing PlayerId".into());
                    None
                }
            }
        } else if rpc_name == "ServerGetAllPlayerNamesAndLocations" {
            Some(R::GetAllPlayerNamesAndLocations { player })
        } else if rpc_name == "ServerGetAlivePlayerConnectedData" {
            Some(R::GetAlivePlayerConnectedData { player })
        } else if rpc_name == "ServerGetPlayerConnectedData" {
            Some(R::GetPlayerConnectedData { player })
        } else if rpc_name == "ServerGetServerOptions" {
            Some(R::GetServerOptions { player })
        } else if rpc_name == "ServerGetPlayerBannedData" {
            Some(R::GetPlayerBannedData { player })
        } else if rpc_name == "ServerGetPlayerWhiteListedData" {
            Some(R::GetPlayerWhiteListedData { player })
        } else if rpc_name == "ServerStopSpectating" {
            Some(R::StopSpectating { player })
        } else if rpc_name == "ServerCycleSpectator" {
            match arg_bool_at(args, 0) {
                Some(next) => Some(R::CycleSpectator { player, next }),
                None => {
                    reject = Some("CycleSpectator missing bNext".into());
                    None
                }
            }
        } else if rpc_name == "ServerSpectateToPlayerByID" {
            match arg_u64_at(args, 0) {
                Some(target_player_id) => {
                    Some(R::SpectateToPlayerByID { player, target_player_id })
                }
                None => {
                    reject = Some("SpectateToPlayerByID missing PlayerId".into());
                    None
                }
            }
        } else if rpc_name == "ServerSetSpectatorLocation" {
            match arg_vec3_at(args, 0) {
                Some(new_loc) => Some(R::SetSpectatorLocation { player, new_loc }),
                None => {
                    reject = Some("SetSpectatorLocation missing NewLoc vector".into());
                    None
                }
            }
        } else if rpc_name == "ServerRecieveSpectatorLocationAndRotation" {
            match (arg_vec3_at(args, 0), arg_vec3_at(args, 1)) {
                (Some(location), Some(rotation)) => {
                    Some(R::ReceiveSpectatorLocationAndRotation { player, location, rotation })
                }
                _ => {
                    reject = Some("RecieveSpectatorLocationAndRotation missing location/rotation".into());
                    None
                }
            }
        } else if rpc_name == "ServerViewNextPlayer" {
            Some(R::ViewNextPlayer { player })
        } else if rpc_name == "ServerViewPrevPlayer" {
            Some(R::ViewPrevPlayer { player })
        } else if rpc_name == "ServerViewSelf" {
            Some(R::ViewSelf { player })
        } else if rpc_name == "ServerCamera" {
            match arg_str_at(args, 0) {
                Some(mode) => Some(R::SetCamera { player, mode }),
                None => {
                    reject = Some("ServerCamera missing NewMode Name".into());
                    None
                }
            }
        } else if rpc_name == "ServerVerifyViewTarget" {
            Some(R::VerifyViewTarget { player })
        } else if rpc_name == "ServerCheckClientPossession" {
            Some(R::CheckClientPossession { player })
        } else if rpc_name == "ServerUpdateState" {
            match (
                arg_f32_at(args, 0),
                arg_f32_at(args, 1),
                arg_f32_at(args, 2),
                arg_f32_at(args, 3),
                arg_i32_at(args, 4),
            ) {
                (Some(steering), Some(throttle), Some(brake), Some(handbrake), Some(gear)) => {
                    Some(R::UpdateVehicleState { player, steering, throttle, brake, handbrake, gear })
                }
                _ => {
                    reject = Some("UpdateState missing steering/throttle/brake/handbrake/gear".into());
                    None
                }
            }
        } else if rpc_name == "ServerUpdateLevelVisibility" {
            match (arg_str_at(args, 0), arg_bool_at(args, 1)) {
                (Some(package_name), Some(is_visible)) => {
                    Some(R::UpdateLevelVisibility { player, package_name, is_visible })
                }
                _ => {
                    reject = Some("UpdateLevelVisibility missing PackageName/bIsVisible".into());
                    None
                }
            }
        } else if rpc_name == "ServerPause" {
            Some(R::Pause { player })
        } else if rpc_name == "Server_Ping" {
            match arg_summary_at(args, 0) {
                Some(ping_data) => Some(R::Ping { player, ping_data }),
                None => {
                    reject = Some("Server_Ping missing WithPingData struct".into());
                    None
                }
            }
        } else if rpc_name == "Server_RespondToPing" {
            match arg_summary_at(args, 0) {
                Some(ping_data) => Some(R::RespondToPing { player, ping_data }),
                None => {
                    reject = Some("Server_RespondToPing missing RespondToPingData struct".into());
                    None
                }
            }
        } else if rpc_name == "ServerMutePlayer" {
            match arg_netid_string_at(args, 0) {
                Some(target_id) => Some(R::MutePlayer { player, target_id }),
                None => {
                    reject = Some("MutePlayer missing PlayerId struct".into());
                    None
                }
            }
        } else if rpc_name == "ServerUnmutePlayer" {
            match arg_netid_string_at(args, 0) {
                Some(target_id) => Some(R::UnmutePlayer { player, target_id }),
                None => {
                    reject = Some("UnmutePlayer missing PlayerId struct".into());
                    None
                }
            }
        } else if rpc_name == "ServerSetIsVoiceActive" {
            match arg_bool_at(args, 0) {
                Some(is_active) => Some(R::SetIsVoiceActive { player, is_active }),
                None => {
                    reject = Some("SetIsVoiceActive missing IsActive Bool".into());
                    None
                }
            }
        } else if rpc_name == "ServerUpdateCurrentVoiceModeAsUInt32" {
            match arg_u32_at(args, 0) {
                Some(new_value) => Some(R::UpdateCurrentVoiceMode { player, new_value }),
                None => {
                    reject = Some("UpdateCurrentVoiceModeAsUInt32 missing newValue".into());
                    None
                }
            }
        } else {
            None
        };
        if let Some(reason) = reject {
            return self.reject_family_rpc(connection_id, rpc_name, &reason);
        }
        let Some(req) = req else {
            return self.reject_family_rpc(connection_id, rpc_name, "no social family op for this RPC");
        };
        self.dispatch_tribe_social_request(connection_id, player, req, None, _now)
    }

    fn dispatch_tribe_social_request(
        &mut self,
        connection_id: u32,
        _player: u64,
        req: crate::rpc_tribe_social::TribeSocialRequest,
        reject: Option<String>,
        _now: f64,
    ) -> u64 {
        if let Some(reason) = reject {
            self.note_rejection(connection_id, "tribe_social", &reason);
            self.outbound.push_back((
                connection_id,
                crate::live_world_sync::OutboundClientEvent::BpNotification(format!(
                    "ClientMessage:{reason}"
                )),
            ));
            self.events_emitted += 1;
            return 1;
        }
        let evs = self.tribe_social.handle(req, &mut self.tribes);
        self.queue_tribe_social_events(connection_id, evs)
    }

    fn queue_tribe_social_events(
        &mut self,
        connection_id: u32,
        evs: Vec<crate::rpc_tribe_social::TribeSocialClientEvent>,
    ) -> u64 {
        use crate::rpc_tribe_social::TribeSocialClientEvent as E;
        let n = evs.len() as u64;
        for e in &evs {
            let text = match e {
                E::TribeLogLine { tribe_id, line } => format!("ClientReceiveTribeLog:tribe={tribe_id}:{line}"),
                E::TribeLogStarted { tribe_id } => format!("ClientStartReceivingTribeLog:tribe={tribe_id}"),
                E::TribeLogEnded { tribe_id } => format!("ClientEndReceivingTribeLog:tribe={tribe_id}"),
                E::TribeOnlineList { tribe_id, player_ids } => format!("ClientReceiveMyTribeOnlineList:tribe={tribe_id}:count={}:{player_ids:?}", player_ids.len()),
                E::Motd { message } => format!("ClientGetMessageOfTheDay:{message}"),
                E::AdminAuthenticated { player: p } => format!("ClientMessage:AdminAuthenticated:player={p}"),
                E::AdminPasswordRejected { player: p } => format!("ClientMessage:AdminPasswordRejected:player={p}"),
                E::ServerExecExecuted { command, output, .. } => format!("ClientMessage:ServerExec:{command} -> {output}"),
                E::AllianceInvite { alliance_id, name, from, to } => format!("ClientInviteToAlliance:alliance={alliance_id}:name={name}:from={from}:to={to}"),
                // Stock UE4 `ServerUpdateLevelVisibility` updates server streaming visibility
                // silently without sending a `ClientMessage` back to the client.
                E::LevelVisibilityUpdated { package_name, visible, .. } => {
                    self.outbound.push_back((connection_id, crate::live_world_sync::OutboundClientEvent::LevelVisibility {
                        package: package_name.clone(),
                        visible: *visible,
                    }));
                    continue;
                }
                other => format!("{}:{other:?}", other.client_rpc_name()),
            };
            self.outbound.push_back((connection_id, crate::live_world_sync::OutboundClientEvent::BpNotification(text)));
            if let E::MemberInvited { invitee, .. } = e {
                self.outbound.push_back((*invitee as u32, crate::live_world_sync::OutboundClientEvent::BpNotification(format!("SendTribeInviteData:{e:?}"))));
            }
        }
        self.events_emitted += n;
        n
    }

    /// Routes one generic stock server RPC into its category dispatcher.
    /// Returns the number of typed client events produced (0 when the dispatcher
    /// legitimately rejects against empty live state — still *handled*, never
    /// an unknown-RPC fallthrough).
    ///
    /// Stage 88.53: every argument is extracted positionally from the
    /// `gen_layouts.rs` param order for the named RPC (cited per branch);
    /// missing/unresolvable args become logged rejections
    /// ([`LiveDispatchers::rejection_log`]) instead of invented zeros, and
    /// remote-inventory ops receive the real resolved `Some(remote)`.
    pub fn handle_stock_rpc(
        &mut self,
        connection_id: u32,
        rpc_name: &str,
        args: &[PropValue],
        now: f64,
    ) -> u64 {
        *self.handled_counts.entry(rpc_name.to_string()).or_default() += 1;
        let player = u64::from(connection_id.max(1));

        // `ServerRequestMySpawnPoints` (ShooterPlayerState: IgnoreBedID Int @0,
        // FilterClass Class @1) classifies as Other; handle it cleanly here:
        // collect the real owned/tribe beds from the live bed table and queue
        // the spawn-point list for this connection.
        if rpc_name == "ServerRequestMySpawnPoints" {
            let player = self.survivor_ids.get(&connection_id).copied().unwrap_or(player);
            let tribe = self.tribes.tribe_of(player as ark_gameplay::structures::PlayerId);
            let ignore = arg_i32_at(args, 0);
            let mut beds: Vec<ark_gameplay::structures::StructureId> = self
                .structures
                .beds
                .iter()
                .filter(|(_, bed)| {
                    bed.owner == player as ark_gameplay::structures::PlayerId
                        || (tribe.is_some() && tribe == Some(bed.team))
                })
                .filter(|(sid, _)| self.structures.spawn_point_id(**sid).is_some_and(|point| {
                    Some(point) != ignore && self.structures.bed_for_spawn_point(point) == Some(**sid)
                }))
                .map(|(sid, _)| *sid)
                .collect();
            beds.sort_unstable();
            self.pending_spawn_point_lists.insert(connection_id, beds.clone());
            self.outbound.push_back((
                connection_id,
                crate::live_world_sync::OutboundClientEvent::BpNotification(format!(
                    "ClientReceiveSpawnPoints:{beds:?}"
                )),
            ));
            self.events_emitted += 1;
            return 1;
        }

        // Stage 88.58/151-A: `ServerRequestDinoOrderGroups` (no wire params) reaches the live
        // dispatchers. One `OrderGroupSet` event triggers `ClientRefreshDinoOrderGroup`,
        // which `DedicatedNetServer::send_client_rpc` expands into stock's 10-group
        // refresh burst (`groupIndex=0..=9`, clean empty data).
        if rpc_name == "ServerRequestDinoOrderGroups" {
            self.outbound.push_back((
                connection_id,
                crate::live_world_sync::OutboundClientEvent::DinoCluster(
                    crate::rpc_dinos_cluster::DinoClusterClientEvent::OrderGroupSet { dino_id: 0, group: 0 },
                ),
            ));
            self.events_emitted += 1;
            return 1;
        }

        // Exact-name pre-dispatch for the ported contract families whose stock
        // names classify into the generic `Other` bucket (never substring-guessed).
        if rpc_name == "ServerFireProjectile"
            || rpc_name == "ServerFireProjectileEx"
            || rpc_name == "ServerHit"
            || rpc_name == "ServerPreFire"
            || rpc_name == "ServerNotifyShotOrigin"
            || rpc_name == "ServerToggleAccessory"
            || rpc_name == "ServerCancelActivation"
            || rpc_name == "ServerSwitchAmmoType"
            || rpc_name == "ServerSetTargeting"
            || rpc_name == "ServerSetPullString"
            || rpc_name == "ServerDetonateExplosives"
            || rpc_name == "ServerBeginShootFX"
            || rpc_name == "ServerTickShootFX"
            || rpc_name == "ServerStopShootFX"
            || rpc_name == "ServerStartReload"
            || rpc_name == "ServerNotifyShot"
        {
            let n = self.handle_combat_family_rpc(connection_id, rpc_name, args, now);
            self.events_emitted += n;
            return n;
        }
        if rpc_name == "ServerToClientsPlayAttackAnimation"
            || rpc_name == "ServerUpdateAttackTargets"
            || rpc_name == "ServerRequestToggleFlight"
            || rpc_name == "ServerInterruptLanding"
            || rpc_name == "ServerFinishedLanding"
            || rpc_name == "ServerRequestWaterSurfaceJump"
            || rpc_name == "ServerTryPoop"
            || rpc_name == "ServerRequestBraking"
            || rpc_name == "ServerCaptureDermis"
            || rpc_name == "ServerRequestDrag"
            || rpc_name == "ServerClearRider"
        {
            let n = self.handle_dino_family_rpc(connection_id, rpc_name, args, now);
            self.events_emitted += n;
            return n;
        }
        if rpc_name == "ServerRemovePawnItem"
            || rpc_name == "ServerRequestConsumeFuel"
            || rpc_name == "ServerSetColorizeRegion"
            || rpc_name == "ServerSetItemBalloonLocation"
            || rpc_name == "ServerCheckDrinkingWater"
        {
            let n = self.handle_inventory_family_rpc(connection_id, rpc_name, args, now);
            self.events_emitted += n;
            return n;
        }
        if rpc_name == "ServerNotifyEditText"
            || rpc_name == "ServerNetEndClimbingLadder"
            || rpc_name == "ServerReleaseClimbingAnchor"
            || rpc_name == "ServerRequestClimbMove"
            || rpc_name == "ServerPerformTurn"
            || rpc_name == "ServerSetClimbingLeftArm"
        {
            let n = self.handle_structure_family_rpc(connection_id, rpc_name, args, now);
            self.events_emitted += n;
            return n;
        }
        if rpc_name == "ServerRestartPlayer"
            || rpc_name == "ServerChangeName"
            || rpc_name == "ServerCheckUnfreeze"
            || rpc_name == "ServerJumpOutOfWater"
            || rpc_name == "ServerGetOriginalHairColor"
            || rpc_name == "ServerUnlockPerMapExplorerNote"
            || rpc_name == "ServerSendDirectMessage"
            || rpc_name == "ServerListPlayers"
            || rpc_name == "ServerKickPlayer"
            || rpc_name == "ServerBanPlayer"
            || rpc_name == "ServerUnbanPlayer"
            || rpc_name == "ServerAllowPlayerToJoinNoCheck"
            || rpc_name == "ServerDisallowPlayerToJoinNoCheck"
            || rpc_name == "ServerGetAllPlayerNamesAndLocations"
            || rpc_name == "ServerGetAlivePlayerConnectedData"
            || rpc_name == "ServerGetPlayerConnectedData"
            || rpc_name == "ServerGetServerOptions"
            || rpc_name == "ServerGetPlayerBannedData"
            || rpc_name == "ServerGetPlayerWhiteListedData"
            || rpc_name == "ServerStopSpectating"
            || rpc_name == "ServerCycleSpectator"
            || rpc_name == "ServerSpectateToPlayerByID"
            || rpc_name == "ServerSetSpectatorLocation"
            || rpc_name == "ServerRecieveSpectatorLocationAndRotation"
            || rpc_name == "ServerViewNextPlayer"
            || rpc_name == "ServerViewPrevPlayer"
            || rpc_name == "ServerViewSelf"
            || rpc_name == "ServerCamera"
            || rpc_name == "ServerVerifyViewTarget"
            || rpc_name == "ServerCheckClientPossession"
            || rpc_name == "ServerUpdateState"
            || rpc_name == "ServerUpdateLevelVisibility"
            || rpc_name == "ServerPause"
            || rpc_name == "Server_Ping"
            || rpc_name == "Server_RespondToPing"
            || rpc_name == "ServerMutePlayer"
            || rpc_name == "ServerUnmutePlayer"
            || rpc_name == "ServerSetIsVoiceActive"
            || rpc_name == "ServerUpdateCurrentVoiceModeAsUInt32"
        {
            return self.handle_social_other_rpc(connection_id, rpc_name, args, now);
        }

        let events = match classify_server_rpc(rpc_name) {
            ServerRpcCategory::Bp => {
                // Runtime resolves Bp category through `BpRpcBridge` with live
                // world/bp_host borrows; here we only account the route.
                0
            }
            ServerRpcCategory::Inventory => {
                if rpc_name == "ServerRequestInventorySwapItems"
                    || rpc_name == "ServerRequestRemoveWeaponAccessoryOnly"
                    || rpc_name == "ServerRequestRemoveWeaponClipAmmo"
                    || rpc_name == "ServerRequestForceInventoryRefresh"
                    || rpc_name == "ServerSelectedCustomItemAction"
                    || rpc_name == "ServerSetDefaultItemSlotClass"
                    || rpc_name == "ServerAddItemFromArkInventory"
                    || rpc_name == "ServerAddItemToArkInventory"
                    || rpc_name == "ServerLoadArkInventoryItems"
                    || rpc_name == "ServerAsyncLoadArkInventoryItems"
                {
                    let n = self.handle_inventory_family_rpc(connection_id, rpc_name, args, now);
                    self.events_emitted += n;
                    return n;
                }
                use crate::rpc_inventory::InventoryServerRpc as R;
                let mut reject: Option<String> = None;
                let mut need_remote = false;
                let mut is_view_remote = false;
                let mut is_close_remote = false;
                // Positional wire layouts (`gen_layouts` param order):
                // Split(ItemId U32 @0, Amount Int @1); ForceMerge(Item1 U32 @0,
                // Item2 U32 @1); Merge(ItemId U32 @0); AddItemToSlot(ItemId
                // Struct @0, SlotIndex Int @1); RemoveItemFromSlot(ItemId
                // Struct @0); CraftItem(InventoryComp Obj @0, ItemId Struct
                // @1); RepairItem(InventoryComp Obj @0, ItemId U32 @1);
                // UseInventoryItem(InvComp Obj @0, ItemId Struct @1);
                // GrindItemInRemote(InvComp Obj @0, ItemId U32 @1);
                // EquipToRemote(InvComp Obj @0, ItemId U32 @1);
                // EquipPawnItem(ItemId Struct @0); RemovePawnItem(ItemId U32
                // @0, Bool @1); TransferTo(InvComp Obj @0, ItemId Struct @1,
                // Bool @2, Quantity Int @3); TransferFrom(InvComp Obj @0,
                // ItemId U32 @1, Quantity Int @2, ToSlot Int @3, Bool @4);
                // TransferAll(InvComp Obj @0, QuickMove Bool @1) — the stock
                // wire carries no include/exclude filters, so the dispatcher
                // filters stay empty (= move all, its documented semantics);
                // DropFromRemote(InvComp Obj @0, ItemId U32 @1);
                // RequestDropAll(Filter Str @0, NameFilter Str @1);
                // RequestRemoteDropAll(InvComp Obj @0, Filter Str @1,
                // NameFilter Str @2); Add/DeleteFolder variants carry the
                // folder Str @1 and ItemId U32 @3 (delete-folder: Str @1);
                // View/CloseRemote(InvComp Obj @0); RemoveItemSkin(InvComp
                // Obj @0, ItemId U32 @1).
                let item_class = |id: u64| {
                    self.inventories
                        .get(&connection_id)
                        .and_then(|inv| inv.find_item(id))
                        .map(|i| i.class_name.clone())
                };
                let rpc = if rpc_name == "ServerForceMergeItemStack" {
                    match (arg_item_id_at(args, 0), arg_item_id_at(args, 1)) {
                        (Some(src), Some(dst)) => Some(R::ForceMergeItemStack { src, dst }),
                        _ => { reject = Some("ForceMerge missing Item1ID/Item2ID".into()); None }
                    }
                } else if rpc_name == "ServerSplitItemStack" {
                    match arg_item_id_at(args, 0) {
                        // Amount @1; absent AmountToSplit is stock 0 (= split half).
                        Some(item_id) => Some(R::SplitItemStack { item_id, amount: arg_i32_at(args, 1).unwrap_or(0) }),
                        None => { reject = Some("Split missing ItemId".into()); None }
                    }
                } else if rpc_name == "ServerMergeItemStack" {
                    match arg_item_id_at(args, 0) {
                        Some(item_id) => Some(R::MergeItemStack { item_id }),
                        None => { reject = Some("Merge missing ItemId".into()); None }
                    }
                } else if rpc_name == "ServerEquipToRemoteInventory" || rpc_name == "ServerEquipPawnItem" {
                    need_remote = rpc_name == "ServerEquipToRemoteInventory";
                    match arg_item_id_at(args, if need_remote { 1 } else { 0 }) {
                        Some(item_id) => Some(R::EquipItem { item_id }),
                        None => { reject = Some("Equip missing ItemId".into()); None }
                    }
                } else if rpc_name == "ServerRemovePawnItem" {
                    match arg_item_id_at(args, 0) {
                        Some(item_id) => Some(R::UnequipItem { item_id }),
                        None => { reject = Some("RemovePawnItem missing ItemId".into()); None }
                    }
                } else if rpc_name == "ServerAddItemToSlot" {
                    match (arg_item_id_at(args, 0), arg_i32_at(args, 1)) {
                        (Some(item_id), Some(slot)) if slot >= 0 => Some(R::SetHotbarSlot { slot: slot as usize, item_id }),
                        _ => { reject = Some("AddItemToSlot missing ItemId/SlotIndex".into()); None }
                    }
                } else if rpc_name == "ServerRemoveItemFromSlot" {
                    match arg_item_id_at(args, 0) {
                        Some(item_id) => {
                            // Wire carries only the item; the slot is the live
                            // hotbar slot currently holding it (real lookup).
                            let slot = self.inventories.get(&connection_id).and_then(|inv| {
                                inv.hotbar.iter().position(|s| *s == Some(item_id))
                            });
                            match slot {
                                Some(slot) => Some(R::ClearHotbarSlot { slot }),
                                None => { reject = Some(format!("RemoveItemFromSlot item {item_id} not in hotbar")); None }
                            }
                        }
                        None => { reject = Some("RemoveItemFromSlot missing ItemId".into()); None }
                    }
                } else if rpc_name == "ServerCraftItem" {
                    need_remote = true;
                    match arg_item_id_at(args, 1) {
                        Some(item_id) => {
                            // Stock wire has no recipe index/count: the recipe
                            // is the registered recipe producing the crafted
                            // item's class; count is one per click.
                            let idx = item_class(item_id).and_then(|class| {
                                self.inventory.recipes.iter().position(|r| r.recipe.output_class == class)
                            });
                            match idx {
                                Some(recipe_index) => Some(R::CraftItem { recipe_index, count: 1 }),
                                None => { reject = Some(format!("CraftItem item {item_id} has no registered recipe")); None }
                            }
                        }
                        None => { reject = Some("CraftItem missing ItemId".into()); None }
                    }
                } else if rpc_name == "ServerMakeRecipeItem" {
                    reject = Some("MakeRecipeItem (custom recipe) has no dispatcher op".into());
                    None
                } else if rpc_name == "ServerInventoryClearCraftQueue" {
                    Some(R::ClearCraftQueue)
                } else if rpc_name == "ServerRepairItem" {
                    match arg_item_id_at(args, 1) {
                        Some(item_id) => {
                            // Stock derives repair requirements from the item's
                            // crafting recipe (scaled 0.5x by the engine), never
                            // an empty requirement list (free repair).
                            let reqs = item_class(item_id).and_then(|class| {
                                self.inventory.recipes.iter()
                                    .find(|r| r.recipe.output_class == class)
                                    .map(|r| r.recipe.requirements.clone())
                            });
                            match reqs {
                                Some(requirements) => Some(R::RepairItem { item_id, requirements }),
                                None => { reject = Some(format!("RepairItem item {item_id} has no recipe requirements")); None }
                            }
                        }
                        None => { reject = Some("RepairItem missing ItemId".into()); None }
                    }
                } else if rpc_name == "ServerGrindItemInRemoteInventory" {
                    need_remote = true;
                    match arg_item_id_at(args, 1) {
                        Some(item_id) => Some(R::GrindItem { item_id }),
                        None => { reject = Some("GrindItem missing ItemId".into()); None }
                    }
                } else if rpc_name == "ServerTransferAllToRemoteInventory" {
                    need_remote = true;
                    Some(R::TransferAllToRemote { include: Vec::new(), exclude: Vec::new() })
                } else if rpc_name == "ServerTransferAllFromRemoteInventory" {
                    need_remote = true;
                    Some(R::TransferAllFromRemote { include: Vec::new(), exclude: Vec::new() })
                } else if rpc_name == "ServerTransferToRemoteInventory" {
                    need_remote = true;
                    match (arg_item_id_at(args, 1), arg_i32_at(args, 3)) {
                        (Some(item_id), Some(q)) => Some(R::TransferToRemote { item_id, quantity: q.max(0) as u32 }),
                        _ => { reject = Some("TransferToRemote missing itemID/requestedQuantity".into()); None }
                    }
                } else if rpc_name == "ServerTransferFromRemoteInventory" {
                    need_remote = true;
                    match (arg_item_id_at(args, 1), arg_i32_at(args, 2)) {
                        (Some(item_id), Some(q)) => Some(R::TransferFromRemote { item_id, quantity: q.max(0) as u32 }),
                        _ => { reject = Some("TransferFromRemote missing ItemId/RequestedQuantity".into()); None }
                    }
                } else if rpc_name == "ServerRequestRemoteDropAllItems"
                    || rpc_name == "ServerDropFromRemoteInventory"
                {
                    need_remote = true;
                    let filter = arg_str_at(args, 1).filter(|s| !s.is_empty());
                    Some(R::DropAll { filter, remote: true })
                } else if rpc_name == "ServerRequestDropAllItems"
                    || rpc_name == "ServerDropAllNotReadyForUploadItems"
                {
                    let filter = arg_str_at(args, 0).filter(|s| !s.is_empty());
                    Some(R::DropAll { filter, remote: false })
                } else if rpc_name == "ServerRequestInventoryUseItem"
                    || rpc_name == "ServerRequestInventoryUseItemWithActor"
                    || rpc_name == "ServerRequestInventoryUseItemWithItem"
                    || rpc_name == "ServerRequestInventoryUseItemWithTransform"
                {
                    match arg_item_id_at(args, 1).or_else(|| arg_item_id_at(args, 0)) {
                        Some(item_id) => Some(R::UseItem { item_id }),
                        None => { reject = Some("UseItem missing ItemId".into()); None }
                    }
                } else if rpc_name == "ServerDropAllNotReadyForUploadItems"
                    || rpc_name == "ServerDropFromRemoteInventory"
                    || rpc_name == "ServerRequestDropAllItems"
                    || rpc_name == "ServerRequestRemoteDropAllItems"
                {
                    match arg_item_id_at(args, 1).or_else(|| arg_item_id_at(args, 0)) {
                        Some(item_id) => Some(R::DropItem { item_id }),
                        None => { reject = Some("Drop missing ItemId".into()); None }
                    }
                } else if rpc_name == "ServerAddItemToCustomFolder" {
                    match (arg_item_id_at(args, 3), arg_str_at(args, 1)) {
                        (Some(item_id), Some(folder)) => Some(R::AssignFolder { item_id, folder }),
                        _ => { reject = Some("AddItemToCustomFolder missing CFolderName/ItemId".into()); None }
                    }
                } else if rpc_name == "ServerDeleteItemFromCustomFolder" {
                    match arg_item_id_at(args, 3) {
                        Some(item_id) => Some(R::RemoveFromFolder { item_id }),
                        None => { reject = Some("DeleteItemFromCustomFolder missing ItemId".into()); None }
                    }
                } else if rpc_name == "ServerDeleteCustomFolder" {
                    match arg_str_at(args, 1) {
                        Some(name) => Some(R::DeleteFolder { name }),
                        None => { reject = Some("DeleteCustomFolder missing CFolderName".into()); None }
                    }
                } else if rpc_name == "ServerSetViewingInventory" {
                    // Player toggled their own inventory UI (`I`): not a remote container open.
                    if matches!(args.first(), Some(PropValue::Bool(false))) {
                        self.open_remote_inventories.remove(&connection_id);
                    }
                    None
                } else if rpc_name == "ServerActorViewRemoteInventory" {
                    need_remote = true;
                    is_view_remote = true;
                    Some(R::ViewRemoteInventory)
                } else if rpc_name == "ServerActorCloseRemoteInventory" {
                    is_close_remote = true;
                    Some(R::CloseRemoteInventory)
                } else if rpc_name == "ServerRequestRemoveItemSkin"
                    || rpc_name == "ServerRequestRemoveItemSkinOnly"
                {
                    match arg_item_id_at(args, 1) {
                        Some(item_id) => Some(R::RemoveSkin { item_id }),
                        None => { reject = Some("RemoveItemSkin missing ItemId".into()); None }
                    }
                } else {
                    reject = Some("no inventory dispatcher op for this RPC".into());
                    None
                };
                if let Some(reason) = reject {
                    self.note_rejection(connection_id, rpc_name, &reason);
                    0
                } else {
                    match rpc {
                        Some(r) => {
                            // Real remote resolution: wire InventoryComp guid
                            // -> tracked container, else the connection's open
                            // remote inventory. Only remote ops receive it.
                            let remote_oid = if need_remote {
                                self.remote_oid_at(connection_id, args, 0)
                            } else {
                                None
                            };
                            if is_view_remote {
                                if let Some(oid) = remote_oid {
                                    self.open_remote_inventories.insert(connection_id, oid);
                                } else {
                                    self.note_rejection(connection_id, rpc_name, "ViewRemoteInventory: no resolvable remote inventory");
                                    return 0;
                                }
                            }
                            let result = {
                                let LiveDispatchers { inventory, inventories, container_inventories, .. } = self;
                                let inv = inventories.entry(connection_id).or_insert_with(|| {
                                    ark_gameplay::inventory_ops::FullInventory::new(
                                        120,
                                        300.0,
                                        ark_gameplay::inventory::ContainerSpoilPreset::PlayerOrGround,
                                    )
                                });
                                let remote = remote_oid.and_then(|oid| container_inventories.get_mut(&oid));
                                inventory.dispatch(inv, remote, &r)
                            };
                            match result {
                                Ok(evs) => {
                                    if is_close_remote {
                                        self.open_remote_inventories.remove(&connection_id);
                                    }
                                    let n = evs.len() as u64;
                                    for e in evs {
                                        self.outbound.push_back((connection_id, crate::live_world_sync::OutboundClientEvent::Inventory(e)));
                                    }
                                    n
                                }
                                Err(e) => {
                                    self.note_rejection(connection_id, rpc_name, &format!("{e:?}"));
                                    0
                                }
                            }
                        }
                        None => 0,
                    }
                }
            }
            ServerRpcCategory::Structure => {
                if rpc_name == "ServerVerifyStructurePlacementItemData"
                    || rpc_name == "ServerRequestStructuresPlacedOnFloor"
                    || rpc_name == "ServerRequestFastTravelToPoint"
                    || rpc_name == "ServerSeatingStructureAction"
                    || rpc_name == "ServerReleaseSeatingStructure"
                    || rpc_name == "ServerRequestPlaceStructure"
                {
                    let n = self.handle_structure_family_rpc(connection_id, rpc_name, args, now);
                    self.events_emitted += n;
                    return n;
                }
                use crate::rpc_structures::StructureServerRpc as R;
                if rpc_name == "ServerFireBallistaProjectile" {
                    // ServerFireBallistaProjectile(Origin Vector @0, ShootDir
                    // Vector @1) on ShooterCharacter: a real projectile launch.
                    self.ensure_combatant(connection_id);
                    match (arg_vec3_at(args, 0), arg_vec3_at(args, 1)) {
                        (Some(origin), Some(dir)) => {
                            let evs = self.combat.dispatch(
                                crate::rpc_combat::CombatServerRpc::FireProjectile {
                                    player,
                                    origin: ark_gameplay::Vec3::new(origin[0], origin[1], origin[2]),
                                    direction: ark_gameplay::Vec3::new(dir[0], dir[1], dir[2]),
                                },
                                now,
                            );
                            let n = evs.len() as u64;
                            for e in evs {
                                self.outbound.push_back((connection_id, crate::live_world_sync::OutboundClientEvent::Combat(e)));
                            }
                            n
                        }
                        _ => {
                            self.note_rejection(connection_id, rpc_name, "FireBallistaProjectile missing Origin/ShootDir vectors");
                            0
                        }
                    }
                } else {
                    let pid = player as ark_gameplay::structures::PlayerId;
                    let mut reject: Option<String> = None;
                    // Positional layouts: ServerRequestSetPin(forTarget Obj @0,
                    // PinValue Int @1, bIsSetting Bool @2, CustomIndex Int @3);
                    // EnterPin-shaped calls (Obj @0, pin Int/Str @1);
                    // TurretTargeting(Obj @0, mode Int/Byte @1) with the
                    // live_world_sync wire table 0=All,1=PlayersAndTamed,
                    // 2=PlayersOnly,3=PlayersAndMounted,4=WildOnly;
                    // TurretRange(Obj @0, range Float cm @1 or Int enum
                    // 0=Low/1=Medium/2=High @1); TurretWarning(Obj @0, secs
                    // Float @1); ServerSetBallistaTargeting(StartTargeting
                    // Bool @0, no object); ServerSetBallistaNewRotation
                    // (Pitch Float @0, Yaw Float @1, no object).
                    let rpc = if rpc_name == "ServerRequestSetPin" {
                        match self.structure_id_of_guid_at(args, 0) {
                            Some(sid) => {
                                let setting = arg_bool_at(args, 2).unwrap_or(true);
                                let pin = if setting {
                                    arg_i32_at(args, 1)
                                        .or_else(|| arg_str_at(args, 1).and_then(|s| s.parse::<i32>().ok()))
                                } else {
                                    None
                                };
                                Some(R::SetPin { player_id: pid, structure_id: sid, pin })
                            }
                            None => { reject = Some("SetPin: forTarget guid does not resolve to a live structure".into()); None }
                        }
                    } else if rpc_name == "ServerRequestEnterPIN" {
                        match self.structure_id_of_guid_at(args, 0) {
                            Some(sid) => {
                                match arg_i32_at(args, 1).or_else(|| arg_str_at(args, 1).and_then(|s| s.parse::<i32>().ok())) {
                                    Some(pin) => Some(R::EnterPin { player_id: pid, structure_id: sid, pin }),
                                    None => { reject = Some("EnterPin missing pin value".into()); None }
                                }
                            }
                            None => { reject = Some("EnterPin: target guid does not resolve to a live structure".into()); None }
                        }
                    } else if rpc_name == "ServerSetBallistaNewRotation" {
                        // Rotation (Pitch/Yaw floats) is aiming, never a turret
                        // range: no dispatcher op models it, so reject loudly
                        // instead of the old hardcoded SetTurretRange::Medium.
                        reject = Some("ballista rotation is not a turret range".into());
                        None
                    } else if rpc_name == "ServerNotifyBallistaShot"
                        || rpc_name == "ServerPlayFireBallistaAnimation"
                        || rpc_name == "ServerStopFireBallista"
                        || rpc_name == "ServerSwitchBallistaAmmo"
                        || rpc_name == "ServerToClientsPlayFireBallistaAnimation"
                    {
                        // Client-side ballista presentation RPCs have no server dispatcher op.
                        None
                    } else if rpc_name == "ServerSetBallistaTargeting" {
                        match (arg_bool_at(args, 0), self.structure_id_of_guid_at(args, 0)) {
                            (Some(start), Some(sid)) => Some(R::SetTurretTargeting {
                                player_id: pid,
                                structure_id: sid,
                                targeting: if start {
                                    ark_gameplay::structures_full::TurretTargeting::All
                                } else {
                                    ark_gameplay::structures_full::TurretTargeting::PlayersOnly
                                },
                            }),
                            _ => { reject = Some("BallistaTargeting: no resolvable structure object arg".into()); None }
                        }
                    } else if name_has_token(rpc_name, "turret") && name_has_token(rpc_name, "targeting") {
                        match self.structure_id_of_guid_at(args, 0) {
                            Some(sid) => {
                                let mode = arg_i32_at(args, 1).unwrap_or(0);
                                let targeting = match mode {
                                    1 => ark_gameplay::structures_full::TurretTargeting::PlayersAndTamed,
                                    2 => ark_gameplay::structures_full::TurretTargeting::PlayersOnly,
                                    3 => ark_gameplay::structures_full::TurretTargeting::PlayersAndMounted,
                                    4 => ark_gameplay::structures_full::TurretTargeting::WildOnly,
                                    _ => ark_gameplay::structures_full::TurretTargeting::All,
                                };
                                Some(R::SetTurretTargeting { player_id: pid, structure_id: sid, targeting })
                            }
                            None => { reject = Some("TurretTargeting: target guid unresolved".into()); None }
                        }
                    } else if name_has_token(rpc_name, "turret") && name_has_token(rpc_name, "range") {
                        match self.structure_id_of_guid_at(args, 0) {
                            Some(sid) => {
                                let cm_range = match args.get(1) {
                                    Some(PropValue::Float(cm)) => Some(*cm),
                                    Some(PropValue::Double(cm)) => Some(*cm as f32),
                                    _ => None,
                                };
                                let range = match cm_range {
                                    Some(cm) => {
                                        if cm <= 2100.0 {
                                            ark_gameplay::structures_full::TurretRange::Low
                                        } else if cm <= 4200.0 {
                                            ark_gameplay::structures_full::TurretRange::Medium
                                        } else {
                                            ark_gameplay::structures_full::TurretRange::High
                                        }
                                    }
                                    _ => match arg_i32_at(args, 1).unwrap_or(1) {
                                        0 => ark_gameplay::structures_full::TurretRange::Low,
                                        2 => ark_gameplay::structures_full::TurretRange::High,
                                        _ => ark_gameplay::structures_full::TurretRange::Medium,
                                    },
                                };
                                Some(R::SetTurretRange { player_id: pid, structure_id: sid, range })
                            }
                            None => { reject = Some("TurretRange: target guid unresolved".into()); None }
                        }
                    } else if name_has_token(rpc_name, "turret") && name_has_token(rpc_name, "warning") {
                        match (self.structure_id_of_guid_at(args, 0), arg_f32_at(args, 1)) {
                            (Some(sid), Some(warning_secs)) => Some(R::SetTurretWarning { player_id: pid, structure_id: sid, warning_secs }),
                            _ => { reject = Some("TurretWarning missing structure/warning secs".into()); None }
                        }
                    } else {
                        // Placement/demolish/pickup/bed/fast-travel stock names keep their
                        // dedicated typed routes in runtime; record-only here.
                        None
                    };
                    if let Some(reason) = reject {
                        self.note_rejection(connection_id, rpc_name, &reason);
                        0
                    } else {
                        match rpc {
                            Some(r) => {
                                let evs = self.structures.handle(r, &self.tribes, &mut self.structure_world, now);
                                let n = evs.len() as u64;
                                for e in evs {
                                    if let crate::rpc_structures::StructureClientEvent::LockToggled { structure_id, locked } = &e {
                                        self.structure_locked.insert(*structure_id, *locked);
                                    }
                                    self.outbound.push_back((connection_id, crate::live_world_sync::OutboundClientEvent::Structure(e)));
                                }
                                n
                            }
                            None => 0,
                        }
                    }
                }
            }
            ServerRpcCategory::Combat => {
                if rpc_name == "ServerRequestAttack"
                    || rpc_name == "ServerToggleCharging"
                    || rpc_name == "ServerSetRiderMountedWeaponRotation"
                {
                    let n = self.handle_dino_family_rpc(connection_id, rpc_name, args, now);
                    self.events_emitted += n;
                    return n;
                }
                if rpc_name == "ServerStopWeaponFire"
                    || rpc_name == "ServerStopWeaponAltFire"
                    || rpc_name == "ServerActivateWeapon"
                    || rpc_name == "ServerSetCharging"
                    || rpc_name == "ServerRequestToggleWeapon"
                    || rpc_name == "ServerGiveDefaultWeapon"
                    || rpc_name == "ServerClearSwitchingWeapon"
                {
                    let n = self.handle_combat_family_rpc(connection_id, rpc_name, args, now);
                    self.events_emitted += n;
                    return n;
                }
                use crate::rpc_combat::CombatServerRpc as R;
                self.ensure_combatant(connection_id);
                let mut reject: Option<String> = None;
                // Positional layouts: ServerRequestLevelUp(forStatusComp Obj
                // @0, ValueType Byte enum @1); ServerStartWeaponFire/
                // AltFire(weapon Obj @0); grapple-detach shapes carry Bool/
                // Float args only (anchor, when a sender provides one, is the
                // first Vector arg).
                let rpc = if rpc_name == "ServerSuicide" {
                    Some(R::Suicide { player })
                } else if rpc_name == "ServerRequestRespawnAtPoint" {
                    // Preserve the real bed/spawn-point choice (Int @0/@1)
                    // for the respawn consumer; PendingRpc shape unchanged.
                    if let Some(id) = arg_i32_at(args, 0) {
                        self.last_requested_spawn_point_id.insert(connection_id, id);
                    }
                    if let Some(region) = arg_i32_at(args, 1) {
                        self.last_requested_spawn_region_index.insert(connection_id, region);
                    }
                    Some(R::RequestRespawn { player })
                } else if rpc_name == "ServerRequestRespawn" {
                    Some(R::RequestRespawn { player })
                } else if rpc_name == "ServerRequestLevelUp" {
                    match arg_byte_at(args, 1).or_else(|| arg_i32_at(args, 1).and_then(|v| u8::try_from(v).ok())) {
                        Some(idx) => match ark_gameplay::status::Stat::from_index(usize::from(idx)) {
                            Some(stat) => Some(R::LevelUpStat { player, stat }),
                            None => { reject = Some(format!("LevelUp stat index {idx} out of range")); None }
                        },
                        None => { reject = Some("LevelUp missing ValueType byte".into()); None }
                    }
                } else if rpc_name == "ServerDetachGrapHookCable" || rpc_name == "ServerReleaseGrapHookCable" {
                    Some(R::GrappleDetach { player })
                } else if rpc_name == "Server_SetGrappleState" {
                    match arg_first_vec3(args) {
                        Some(a) => Some(R::GrappleFire { player, anchor: ark_gameplay::Vec3::new(a[0], a[1], a[2]) }),
                        None => { reject = Some("Grapple fire without an anchor vector arg".into()); None }
                    }
                } else if rpc_name == "ServerStartWeaponFire"
                    || rpc_name == "ServerStartWeaponAltFire"
                    || rpc_name == "ServerStartAltFire"
                    || rpc_name == "ServerStartSecondaryAction"
                    || rpc_name == "ServerStartFire"
                {
                    Some(R::StartFire { player })
                } else if rpc_name == "ServerStopWeaponFire"
                    || rpc_name == "ServerStopWeaponAltFire"
                    || rpc_name == "ServerStopAltFire"
                    || rpc_name == "ServerStopSecondaryAction"
                    || rpc_name == "ServerStopFire"
                    || rpc_name == "ServerStopFireAnim"
                    || rpc_name == "ServerStopFireBallista"
                {
                    Some(R::StopFire { player })
                } else if rpc_name == "ServerReloadWeapon"
                    || rpc_name == "ServerStartReload"
                    || rpc_name == "ServerRequestRemoveWeaponClipAmmo"
                {
                    // Real reserve: quantity of the LOADED template class in
                    // the player's live inventory (`RefreshAmmoItemQuantity`),
                    // else the dispatcher's tracked reserve.
                    let reserve = self.loaded_class_reserve(connection_id, player)
                        .or_else(|| self.inventories.get(&connection_id)
                        .map(|inv| {
                            inv.inv.items.iter()
                                .filter(|i| {
                            crate::cdo_compiler::name_has_exact_token(&i.class_name, "ammo")
                                || crate::cdo_compiler::name_has_exact_token(&i.class_name, "primalitemammo")
                        })
                                .map(|i| i.quantity)
                                .sum::<u32>()
                        })
                        .filter(|q| *q > 0))
                        .or_else(|| self.combat.players.get(&player).map(|s| s.reserve_ammo))
                        .unwrap_or(0);
                    Some(R::Reload { player, reserve_ammo: reserve })
                } else if name_has_token(rpc_name, "melee") {
                    match self.combat_target_id_of_guid_at(args, 0) {
                        Some(target) => {
                            let yaw = arg_f32_at(args, 1).unwrap_or_else(|| {
                                let from = self.combat.players.get(&player).map(|s| s.combatant.position);
                                let to = self.combat.players.get(&target).map(|s| s.combatant.position);
                                match (from, to) {
                                    (Some(a), Some(b)) => (b.y - a.y).atan2(b.x - a.x).to_degrees(),
                                    _ => 0.0,
                                }
                            });
                            Some(R::MeleeAttack { attacker: player, target, attacker_yaw_deg: yaw, bone: ark_gameplay::combat_full::HitBone::Body })
                        }
                        None => { reject = Some("Melee target guid unresolved".into()); None }
                    }
                } else if rpc_name == "ServerFireProjectile"
                    || rpc_name == "ServerFireProjectileEx"
                    || rpc_name == "ServerFireBallistaProjectile"
                {
                    match (arg_vec3_at(args, 0), arg_vec3_at(args, 1)) {
                        (Some(o), Some(d)) => Some(R::FireProjectile {
                            player,
                            origin: ark_gameplay::Vec3::new(o[0], o[1], o[2]),
                            direction: ark_gameplay::Vec3::new(d[0], d[1], d[2]),
                        }),
                        _ => { reject = Some("Projectile missing origin/direction vectors".into()); None }
                    }
                } else if name_has_token(rpc_name, "bola") {
                    match self.combat_target_id_of_guid_at(args, 0) {
                        Some(target) => Some(R::ThrowBola { attacker: player, target }),
                        None => { reject = Some("Bola target guid unresolved".into()); None }
                    }
                } else if name_has_token(rpc_name, "c4") && name_has_token(rpc_name, "detonate") {
                    match arg_item_id_at(args, 0).or_else(|| arg_u32_at(args, 0).map(u64::from)) {
                        Some(charge_id) => Some(R::DetonateC4 { player, charge_id }),
                        None => { reject = Some("DetonateC4 missing charge id".into()); None }
                    }
                } else if name_has_token(rpc_name, "c4") {
                    match arg_first_vec3(args) {
                        Some(p) => Some(R::PlaceC4 {
                            player,
                            charge_id: arg_item_id_at(args, 0).unwrap_or(player),
                            pos: ark_gameplay::Vec3::new(p[0], p[1], p[2]),
                        }),
                        None => { reject = Some("PlaceC4 missing position vector".into()); None }
                    }
                } else if name_has_token(rpc_name, "consum") {
                    let kind = if name_has_token(rpc_name, "narcoberry") {
                        Some(ark_gameplay::combat_full::Consumable::Narcoberry)
                    } else if name_has_token(rpc_name, "stimberry") {
                        Some(ark_gameplay::combat_full::Consumable::Stimberry)
                    } else if name_has_token(rpc_name, "narcotic") {
                        Some(ark_gameplay::combat_full::Consumable::Narcotic)
                    } else {
                        None
                    };
                    match kind {
                        Some(kind) => Some(R::UseConsumable { player, kind }),
                        None => { reject = Some("Consumable kind not named on the wire".into()); None }
                    }
                } else {
                    None
                };
                if let Some(reason) = reject {
                    self.note_rejection(connection_id, rpc_name, &reason);
                    0
                } else {
                    match rpc {
                        Some(r) => {
                            let evs = self.combat.dispatch(r, now);
                            let n = evs.len() as u64;
                            for e in evs {
                                self.outbound.push_back((connection_id, crate::live_world_sync::OutboundClientEvent::Combat(e)));
                            }
                            n
                        }
                        None => 0,
                    }
                }
            }
            ServerRpcCategory::DinoCluster => {
                if rpc_name == "ServerDinoOrder"
                    || rpc_name == "ServerLaunchMountedDino"
                    || rpc_name == "ServerPrepareMountedDinoForLaunch"
                    || rpc_name == "ServerRemovePassenger"
                    || rpc_name == "ServerRequestDinoCharStats"
                    || rpc_name == "ServerRequestDinoAncestors"
                    || rpc_name == "ServerRequestTamingInfoList"
                    || rpc_name == "ServerRequestRemoveDinoFromTamingListByID"
                {
                    let n = self.handle_dino_family_rpc(connection_id, rpc_name, args, now);
                    self.events_emitted += n;
                    return n;
                }
                use ark_gameplay::dinos_breeding_cluster::Whistle;
                use crate::rpc_dinos_cluster::DinoClusterRequest as R;
                let mut reject: Option<String> = None;
                let tribe_id = self.tribe_id_of(player);
                let group = self.selected_order_groups.get(&connection_id).copied();
                // Positional layouts (PrimalCharacter/PlayerController/State):
                // Call*One(ForDinoChar Obj @0); CallMoveTo(MoveToLoc Vector
                // @0); CallAttackTarget(TheTarget Obj @0); group Call* carry
                // no args (tribe/group come from live registry/selection);
                // DinoOrderGroup_AddOrRemoveDinoCharacter(groupIndex Int @0,
                // DinoCharacter Obj @1, bAdd Bool @2); SetSelectedDinoOrder-
                // Group(newGroup Int @0); UploadDino(DownloadedDino Obj @0 —
                // no key string on the wire); RequestDownloadDino(
                // DownloadedDino Int @0 = listing index); DownloadTransferred-
                // Player(SpawnPointID Int @0, region Int @1).
                let req = if rpc_name == "ServerSetSelectedDinoOrderGroup" {
                    match arg_i32_at(args, 0) {
                        Some(g) if (0..=255).contains(&g) => {
                            self.selected_order_groups.insert(connection_id, g as u8);
                            None
                        }
                        _ => { reject = Some("SetSelectedDinoOrderGroup missing newGroup".into()); None }
                    }
                } else if rpc_name.starts_with("ServerCall") {
                    let single = |live: &LiveDispatchers| live.dino_id_of_guid_at(args, 0);
                    let (whistle, single_target): (Option<Whistle>, Option<u64>) = if rpc_name == "ServerCallMoveTo" {
                        match arg_vec3_at(args, 0) {
                            Some(v) => (Some(Whistle::MoveTo { x: v[0], y: v[1], z: v[2] }), None),
                            None => { reject = Some("CallMoveTo missing MoveToLoc vector".into()); (None, None) }
                        }
                    } else if rpc_name == "ServerCallAttackTarget" {
                        match self.combat_target_id_of_guid_at(args, 0) {
                            Some(target_id) => (Some(Whistle::AttackMyTarget { target_id }), None),
                            None => { reject = Some("CallAttackTarget: TheTarget guid unresolved".into()); (None, None) }
                        }
                    } else if rpc_name == "ServerCallFollowDistanceCycleOne" {
                        match single(self) {
                            Some(id) => (Some(Whistle::CycleFollowDistance), Some(id)),
                            None => { reject = Some("CallFollowDistanceCycleOne: ForDinoChar guid unresolved".into()); (None, None) }
                        }
                    } else if rpc_name == "ServerCallFollowOne" {
                        match single(self) {
                            Some(id) => (Some(Whistle::FollowOne), Some(id)),
                            None => { reject = Some("CallFollowOne: ForDinoChar guid unresolved".into()); (None, None) }
                        }
                    } else if rpc_name == "ServerCallStayOne" {
                        match single(self) {
                            Some(id) => (Some(Whistle::StopOne), Some(id)),
                            None => { reject = Some("CallStayOne: ForDinoChar guid unresolved".into()); (None, None) }
                        }
                    } else if rpc_name == "ServerCallLandFlyerOne" {
                        match single(self) {
                            Some(id) => (Some(Whistle::LandFlyer), Some(id)),
                            None => { reject = Some("CallLandFlyerOne: ForDinoChar guid unresolved".into()); (None, None) }
                        }
                    } else if rpc_name == "ServerCallPassiveFlee" {
                        (Some(Whistle::PassiveFlee), None)
                    } else if rpc_name == "ServerCallPassive" {
                        (Some(Whistle::Passive), None)
                    } else if rpc_name == "ServerCallAggressive" || rpc_name == "ServerCallSetAggressive" {
                        (Some(Whistle::Aggressive), None)
                    } else if rpc_name == "ServerCallNeutral" {
                        (Some(Whistle::Neutral), None)
                    } else if rpc_name == "ServerCallFollow" {
                        (Some(Whistle::FollowAll), None)
                    } else if rpc_name == "ServerCallStay" {
                        (Some(Whistle::StopAll), None)
                    } else {
                        reject = Some("unknown ServerCall whistle (no StopAll default)".into());
                        (None, None)
                    };
                    whistle.map(|whistle| R::Whistle { commander: player, tribe_id, group: if single_target.is_some() { None } else { group }, whistle, single_target })
                } else if rpc_name == "ServerDinoOrderGroup_AddOrRemoveDinoCharacter"
                    || rpc_name == "ServerDinoOrderGroup_AddOrRemoveDinoClass"
                {
                    match (arg_i32_at(args, 0), self.dino_id_of_guid_at(args, 1), arg_bool_at(args, 2)) {
                        (Some(g), Some(dino_id), Some(true)) if (0..=255).contains(&g) => {
                            Some(R::SetOrderGroup { dino_id, group: g as u8 })
                        }
                        (Some(_), Some(_), Some(false)) => {
                            reject = Some("DinoOrderGroup remove (bAdd=false) has no dispatcher op".into());
                            None
                        }
                        _ => { reject = Some("DinoOrderGroup_AddOrRemove missing groupIndex/DinoCharacter/bAdd".into()); None }
                    }
                } else if rpc_name == "ServerDinoOrderGroup_Clear"
                    || rpc_name == "ServerDinoOrderGroup_RemoveEntryByIndex"
                    || rpc_name == "ServerSetDinoGroupName"
                    || rpc_name == "ServerRequestDinoOrderGroups"
                {
                    reject = Some("order-group clear/remove/name has no dispatcher op".into());
                    None
                } else if rpc_name == "ServerUploadDino" {
                    match self.dino_id_of_guid_at(args, 0) {
                        Some(dino_id) => {
                            // Stock wire carries only the dino object; the
                            // cluster key is derived from the live record.
                            let key = self.dinos.dino(dino_id).map_or_else(
                                || format!("dino#{dino_id}"),
                                |d| {
                                    let base = if d.name.is_empty() { d.species.clone() } else { d.name.clone() };
                                    format!("{base}#{dino_id}")
                                },
                            );
                            Some(R::UploadDino { key, dino_id, now })
                        }
                        None => { reject = Some("UploadDino: DownloadedDino guid unresolved".into()); None }
                    }
                } else if rpc_name == "ServerRequestDownloadDino" {
                    let key = arg_str_at(args, 0).filter(|s| !s.is_empty()).filter(|s| s.parse::<i32>().is_err())
                        .or_else(|| {
                            arg_i32_at(args, 0).and_then(|idx| {
                                let mut keys: Vec<&String> = self.dinos.cluster.store.dinos.keys().collect();
                                keys.sort();
                                keys.get(idx.max(0) as usize).map(|k| (*k).clone())
                            })
                        });
                    match key {
                        Some(key) => Some(R::DownloadDino { key, now }),
                        None => { reject = Some("DownloadDino: no uploaded dino at the wire index".into()); None }
                    }
                } else if rpc_name == "ServerLoadUploadedDinos" {
                    Some(R::LoadUploadedDinos)
                } else if rpc_name == "ServerLoadUploadedCharacters" {
                    Some(R::LoadUploadedCharacters)
                } else if rpc_name == "ServerUploadCurrentCharacterAndItems"
                    || rpc_name == "ServerUploadCharaterDataToArk"
                    || rpc_name == "ServerCharacterUploadWithItems_CharaterPayload"
                    || rpc_name == "ServerCharacterUploadWithItems_FinishAndCreateCharacter"
                    || rpc_name == "ServerCharacterUploadWithItems_Start"
                    || rpc_name == "ServerCharacterUploadWithItems_UploadItem"
                {
                    // Wire carries only InventoryComp (@0); the stored profile
                    // is built from the player's real live inventory classes.
                    let profile = self.inventories.get(&connection_id)
                        .map(|inv| inv.inv.items.iter().map(|i| i.class_name.clone()).collect::<Vec<_>>().join("\n").into_bytes())
                        .unwrap_or_default();
                    Some(R::UploadSurvivor { player_id: player, profile, now })
                } else if rpc_name == "ServerDownloadTransferredPlayer"
                    || rpc_name == "ServerRequestDownloadPlayerCharacter"
                {
                    if let Some(id) = arg_i32_at(args, 0) {
                        self.last_requested_spawn_point_id.insert(connection_id, id);
                    }
                    if let Some(region) = arg_i32_at(args, 1) {
                        self.last_requested_spawn_region_index.insert(connection_id, region);
                    }
                    Some(R::DownloadTransferredPlayer { player_id: player, now })
                } else if name_has_token(rpc_name, "renamedino") {
                    let dino_id = self.dino_id_of_guid_at(args, 0).or_else(|| arg_item_id_at(args, 0));
                    let name = arg_str_at(args, 1).or_else(|| arg_str_at(args, 0));
                    match (dino_id, name) {
                        (Some(dino_id), Some(name)) => Some(R::Rename { dino_id, name }),
                        _ => { reject = Some("RenameDino missing dino/name".into()); None }
                    }
                } else {
                    None
                };
                if let Some(reason) = reject {
                    self.note_rejection(connection_id, rpc_name, &reason);
                    0
                } else {
                    match req {
                        Some(r) => {
                            let evs = self.dinos.handle(r);
                            let n = evs.len() as u64;
                            // Stage 88.56: real obelisk listing/tribute payloads
                            // beside the typed events (stock sends the listing
                            // structs + `ClientSetArkTributeLimits` on open).
                            let payloads: Vec<String> = if rpc_name == "ServerLoadUploadedDinos" {
                                vec![self.uploaded_dinos_listing_payload(), self.ark_tribute_limits_payload()]
                            } else if rpc_name == "ServerLoadUploadedCharacters" {
                                vec![self.uploaded_characters_listing_payload(), self.ark_tribute_limits_payload()]
                            } else if rpc_name == "ServerUploadDino" {
                                vec!["ClientOnArkTributeItemsAdded:dinos".to_string(), self.uploaded_dinos_listing_payload()]
                            } else if rpc_name == "ServerRequestDownloadDino" {
                                vec!["ClientDownloadDinoRequestFinished:success=true".to_string(), self.uploaded_dinos_listing_payload()]
                            } else if rpc_name == "ServerUploadCurrentCharacterAndItems"
                                || rpc_name == "ServerUploadCharaterDataToArk"
                            {
                                vec!["ClientOnArkTributeItemsAdded:character+items".to_string(), self.ark_tribute_limits_payload()]
                            } else if name_has_token(rpc_name, "arktribute") {
                                vec![self.ark_tribute_limits_payload()]
                            } else {
                                Vec::new()
                            };
                            for e in evs {
                                self.outbound.push_back((connection_id, crate::live_world_sync::OutboundClientEvent::DinoCluster(e)));
                            }
                            for p in payloads {
                                self.outbound.push_back((connection_id, crate::live_world_sync::OutboundClientEvent::BpNotification(p)));
                            }
                            n
                        }
                        None => 0,
                    }
                }
            }
            ServerRpcCategory::TribeSocial => self.handle_tribe_social_rpc(connection_id, player, rpc_name, args, now),
            ServerRpcCategory::Other => 0,
        };
        self.events_emitted += events;
        events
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
