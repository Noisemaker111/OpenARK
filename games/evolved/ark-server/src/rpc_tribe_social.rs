//! Stage 88.56: tribe/alliance governance, tribe log, MOTD, admin auth/exec and
//! emote/paint social RPCs (Stage 88.51 Top-25 #16/#25).
//!
//! Stock wire shapes (from `ark-server-net/src/gen_layouts.rs`):
//! - `AShooterPlayerState`: `ServerRequestCreateNewTribe(TribeName Str,
//!   TribeGovernment Struct{TribeGovern_PINCode,DinoOwnership,StructureOwnership,
//!   DinoTaming,DinoUnclaimAdminOnly Int})`, `ServerRequestDemote/Promote/
//!   RemovePlayerIndexFromMyTribe(PlayerIndexInTribe Int)`,
//!   `ServerRequestRenameTribe(Str)`, `ServerRequestSetTribeGovernment(Int)`
//!   (Struct form accepted too), `ServerRequestSetTribeMemberGroupRank
//!   (PlayerIndexInTribe Int, RankGroupIndex Int)`,
//!   `ServerRequestTransferOwnershipInMyTribe(PlayerIndexInTribe Int)`,
//!   `ServerTribeRequestAddRankGroup(GroupName Str)`,
//!   `ServerTribeRequestApplyRankGroupSettings(RankGroupIndex Int,
//!   newGroupSettings Str)`, `ServerTribeRequestRemoveRankGroup(Int)`,
//!   `ServerTribeRequestNewAlliance(AllianceName Str)`,
//!   `ServerRequestLeaveAlliance(AllianceID U32)`,
//!   `ServerRequestPromote/RemoveAllianceMember(AllianceID U32, MemberID U32)`.
//! - `AShooterPlayerController`: `CheckCheatsPassword(pass Str)`,
//!   `ServerCheat/ServerExec(Msg Str)`, `ServerReadMessageOFTheDay` /
//!   `ServerSetMessageOfTheDay(Message Str)` / `ServerGetMessageOfTheDay` /
//!   `ServerShowMessageOfTheDay`, `ServerRequestTribeLog()` ->
//!   `ClientStartReceivingTribeLog` + `ClientReceiveTribeLog(LogString)` xN +
//!   `ClientEndReceivingTribeLog` (decompile `ServerRequestTribeLog_Implementation`
//!   `0x140eac1b0`, 1 s throttle, 300-char line truncation),
//!   `ServerRequestMyTribeOnlineList()` -> `ClientReceiveMyTribeOnlineList`,
//!   `InitCharacterPainting(Char Object)`, `ServerPaint(Structure Object,
//!   Paints Array, bLastBatch Bool, bFromLoadFile Bool)`.
//! - `AShooterCharacter`: `PlayEmoteAnimation(EmoteIndex Byte)` (multicast).
//!
//! Stock has no `Server*` invite/accept RPC (tribe invites travel as the
//! client-side `SendTribeInviteData` UI payload), so invite/accept/decline are
//! typed dispatcher requests here; every RPC that does exist on the wire is
//! routed from `net_bridge.rs` into this dispatcher with positional args.
//!
//! Tribe membership itself lives in the shared
//! [`ark_gameplay::structures::TribeRegistry`] (passed in per call so the
//! live-world sync, persistence and structure-permission paths see the same
//! state); this dispatcher owns the governance/rank-group/alliance/log/admin
//! adjunct state stock keeps beside it.

use ark_gameplay::structures::{TribeGovernance, TribeId, TribeRegistry};
use std::collections::{HashMap, HashSet, VecDeque};

/// Stock tribe-log FIFO capacity (entries kept per tribe).
pub const TRIBE_LOG_MAX_ENTRIES: usize = 400;
/// Stock `ServerRequestTribeLog` truncates lines longer than 300 chars.
pub const TRIBE_LOG_MAX_LINE_CHARS: usize = 300;
/// Rank-group indices are `0..=10` (stock `FTribeRankGroup` slots).
pub const MAX_RANK_GROUP_INDEX: i32 = 10;
/// Member ranks are `0..=10`.
pub const MAX_RANK: u8 = 10;

/// Five stock `TribeGovern_*` int knobs (`gen_layouts` sub-fields).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TribeGovernmentState {
    pub pin_code_mode: i32,
    pub dino_ownership_mode: i32,
    pub structure_ownership_mode: i32,
    pub dino_taming_mode: i32,
    pub dino_unclaim_admin_only: i32,
}

impl TribeGovernmentState {
    /// Mirror into the registry's compact governance (tribe-owned structures
    /// unless personal mode `1`; admins-only demolish implied by unclaim-admin
    /// mode `1`).
    pub fn to_registry_governance(&self) -> TribeGovernance {
        TribeGovernance {
            tribe_owned_structures: self.structure_ownership_mode != 1,
            only_admins_can_demolish: self.dino_unclaim_admin_only == 1,
            default_structure_access_rank: 0,
        }
    }
    /// Parse `"pin,dino,structure,taming,unclaim"` (extra fields ignored).
    pub fn parse_csv(s: &str) -> Option<Self> {
        let v: Vec<i32> = s.split(',').filter_map(|p| p.trim().parse().ok()).collect();
        if v.len() < 5 {
            return None;
        }
        Some(Self { pin_code_mode: v[0], dino_ownership_mode: v[1], structure_ownership_mode: v[2], dino_taming_mode: v[3], dino_unclaim_admin_only: v[4] })
    }
}

/// One stock `FTribeRankGroup`: activation/inventory/riding/demolish/invite.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RankGroup {
    pub name: String,
    pub activation_rank: u8,
    pub inventory_rank: u8,
    pub riding_rank: u8,
    pub demolish_rank: u8,
    pub invite_rank: u8,
}

impl RankGroup {
    pub fn new(name: impl Into<String>) -> Self {
        Self { name: name.into(), activation_rank: 0, inventory_rank: 0, riding_rank: 0, demolish_rank: 0, invite_rank: 0 }
    }
    /// Parse `"activation,inventory,riding,demolish,invite"`; each `0..=10`.
    pub fn parse_settings(&self, s: &str) -> Option<Self> {
        let v: Vec<i64> = s.split(',').filter_map(|p| p.trim().parse().ok()).collect();
        if v.len() < 5 || v[..5].iter().any(|n| !(0..=10).contains(n)) {
            return None;
        }
        let mut g = self.clone();
        g.activation_rank = v[0] as u8;
        g.inventory_rank = v[1] as u8;
        g.riding_rank = v[2] as u8;
        g.demolish_rank = v[3] as u8;
        g.invite_rank = v[4] as u8;
        Some(g)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum TribeSocialRequest {
    CreateTribe { player: u64, name: String, government: TribeGovernmentState },
    /// Typed-only (no stock `Server*` invite RPC): invite `invitee` to caller's tribe.
    InviteMember { inviter: u64, invitee: u64 },
    AcceptInvite { player: u64 },
    DeclineInvite { player: u64 },
    PromoteByIndex { caller: u64, player_index: i32 },
    DemoteByIndex { caller: u64, player_index: i32 },
    KickByIndex { caller: u64, player_index: i32 },
    LeaveTribe { player: u64 },
    RenameTribe { caller: u64, new_name: String },
    SetGovernment { caller: u64, government: TribeGovernmentState },
    SetMemberGroupRank { caller: u64, player_index: i32, rank_group_index: i32 },
    TransferOwnershipByIndex { caller: u64, player_index: i32 },
    AddRankGroup { caller: u64, group_name: String },
    ApplyRankGroupSettings { caller: u64, rank_group_index: i32, settings: String },
    RemoveRankGroup { caller: u64, rank_group_index: i32 },
    /// Create a named alliance from caller's tribe, inviting `target_tribe`.
    NewAlliance { caller: u64, alliance_name: String, target_tribe: TribeId },
    AcceptAlliance { caller: u64, alliance_id: u32 },
    LeaveAlliance { caller: u64, alliance_id: u32 },
    PromoteAllianceMember { caller: u64, alliance_id: u32, member_id: u32 },
    RemoveAllianceMember { caller: u64, alliance_id: u32, member_id: u32 },
    /// Append one line to a tribe's log (server events + tests).
    AppendLog { tribe: TribeId, line: String },
    RequestTribeLog { player: u64, now: f64 },
    RequestOnlineList { player: u64 },
    CheckCheatsPassword { player: u64, password: String },
    ServerExec { player: u64, command: String },
    ReadMotd { player: u64 },
    GetMotd { player: u64 },
    ShowMotd { player: u64 },
    SetMotd { player: u64, message: String },
    PlayEmote { player: u64, emote_index: u8 },
    InitPainting { player: u64, char_id: u64 },
    Paint { player: u64, structure_id: u64, paint_count: u32, last_batch: bool },
}

#[derive(Clone, Debug, PartialEq)]
pub enum TribeSocialClientEvent {
    TribeCreated { tribe_id: TribeId, name: String },
    MemberInvited { tribe_id: TribeId, inviter: u64, invitee: u64 },
    MemberJoined { tribe_id: TribeId, player: u64 },
    InviteDeclined { player: u64 },
    Promoted { tribe_id: TribeId, player: u64, rank: u8 },
    Demoted { tribe_id: TribeId, player: u64, rank: u8 },
    Kicked { tribe_id: TribeId, player: u64 },
    LeftTribe { tribe_id: TribeId, player: u64 },
    Renamed { tribe_id: TribeId, name: String },
    GovernmentSet { tribe_id: TribeId, government: TribeGovernmentState },
    MemberGroupRankSet { tribe_id: TribeId, player: u64, rank_group_index: i32 },
    OwnershipTransferred { tribe_id: TribeId, from: u64, to: u64 },
    RankGroupAdded { tribe_id: TribeId, index: usize, name: String },
    RankGroupApplied { tribe_id: TribeId, index: i32, group: RankGroup },
    RankGroupRemoved { tribe_id: TribeId, index: i32 },
    AllianceCreated { alliance_id: u32, name: String, from: TribeId, to: TribeId },
    AllianceInvite { alliance_id: u32, name: String, from: TribeId, to: TribeId },
    AllianceJoined { alliance_id: u32, tribe_id: TribeId },
    AllianceLeft { alliance_id: u32, tribe_id: TribeId },
    AllianceMemberPromoted { alliance_id: u32, member_id: u32 },
    AllianceMemberRemoved { alliance_id: u32, member_id: u32 },
    TribeLogStarted { tribe_id: TribeId },
    TribeLogLine { tribe_id: TribeId, line: String },
    TribeLogEnded { tribe_id: TribeId },
    TribeOnlineList { tribe_id: TribeId, player_ids: Vec<u64> },
    AdminAuthenticated { player: u64 },
    AdminPasswordRejected { player: u64 },
    ServerExecExecuted { player: u64, command: String, output: String },
    Motd { message: String },
    MotdSet { player: u64, message: String },
    EmotePlayed { player: u64, emote_index: u8 },
    PaintingStarted { player: u64, char_id: u64 },
    PaintBatch { player: u64, structure_id: u64, paint_count: u32, finished: bool },
    Rejected { reason: String },
}

impl TribeSocialClientEvent {
    /// Stock client RPC name this event maps to on the wire (for logging/tests).
    pub fn client_rpc_name(&self) -> &'static str {
        match self {
            Self::TribeCreated { .. } | Self::MemberJoined { .. } | Self::Promoted { .. } | Self::Demoted { .. } | Self::Kicked { .. } | Self::LeftTribe { .. } | Self::Renamed { .. } | Self::OwnershipTransferred { .. } => "NotifyTribeMemberJoined",
            Self::MemberInvited { .. } => "SendTribeInviteData",
            Self::InviteDeclined { .. } | Self::GovernmentSet { .. } | Self::MemberGroupRankSet { .. } | Self::RankGroupAdded { .. } | Self::RankGroupApplied { .. } | Self::RankGroupRemoved { .. } => "ClientMessage",
            Self::AllianceCreated { .. } | Self::AllianceJoined { .. } | Self::AllianceLeft { .. } | Self::AllianceMemberPromoted { .. } | Self::AllianceMemberRemoved { .. } => "ClientInviteToAlliance",
            Self::AllianceInvite { .. } => "ClientInviteToAlliance",
            Self::TribeLogStarted { .. } => "ClientStartReceivingTribeLog",
            Self::TribeLogLine { .. } => "ClientReceiveTribeLog",
            Self::TribeLogEnded { .. } => "ClientEndReceivingTribeLog",
            Self::TribeOnlineList { .. } => "ClientReceiveMyTribeOnlineList",
            Self::AdminAuthenticated { .. } | Self::AdminPasswordRejected { .. } | Self::ServerExecExecuted { .. } => "ClientMessage",
            Self::Motd { .. } => "ClientGetMessageOfTheDay",
            Self::MotdSet { .. } => "ClientNotifyMessageOfTheDay",
            Self::EmotePlayed { .. } => "PlayEmoteAnimation",
            Self::PaintingStarted { .. } => "ClientShowPaintingUI",
            Self::PaintBatch { finished, .. } => if *finished { "ClientNotifyPaintFinished" } else { "ClientMessage" },
            Self::Rejected { .. } => "ClientMessage",
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct TribeSocialRpcDispatcher {
    pub server_admin_password: Option<String>,
    pub motd: String,
    pub admins: HashSet<u64>,
    /// invitee player -> tribe id (pending, not yet accepted).
    pub pending_invites: HashMap<u64, TribeId>,
    /// alliance_id -> (name, tribe_a, tribe_b, accepted)
    pub alliances: HashMap<u32, (String, TribeId, TribeId, bool)>,
    pub next_alliance_id: u32,
    /// (sorted tribe pair) -> alliance_id, the registry-independent lookup.
    pub alliance_by_pair: HashMap<(TribeId, TribeId), u32>,
    pub governments: HashMap<TribeId, TribeGovernmentState>,
    pub rank_groups: HashMap<TribeId, Vec<RankGroup>>,
    /// member group-rank assignments: player -> rank-group index.
    pub member_group_ranks: HashMap<u64, i32>,
    pub logs: HashMap<TribeId, VecDeque<String>>,
    pub log_seq: HashMap<TribeId, u64>,
    pub last_log_request_at: HashMap<u64, f64>,
    pub exec_log: Vec<(u64, String, String)>,
    pub emotes: HashMap<u64, u8>,
    pub paintings: HashMap<u64, (u64, u32, bool)>,
    pub known_players: HashSet<u64>,
}

fn reject(reason: &str) -> Vec<TribeSocialClientEvent> {
    vec![TribeSocialClientEvent::Rejected { reason: reason.to_string() }]
}

impl TribeSocialRpcDispatcher {
    pub fn new(server_admin_password: Option<String>) -> Self {
        Self { server_admin_password, next_alliance_id: 1, ..Self::default() }
    }

    pub fn note_online(&mut self, player: u64) {
        self.known_players.insert(player);
    }

    pub fn is_admin(&self, player: u64) -> bool {
        self.admins.contains(&player)
    }

    pub fn tribe_log(&self, tribe: TribeId) -> Vec<String> {
        self.logs.get(&tribe).map(|q| q.iter().cloned().collect()).unwrap_or_default()
    }

    /// Exact 400-entry FIFO append (oldest evicted, sequence keeps counting).
    pub fn append_log_line(&mut self, tribe: TribeId, line: impl Into<String>) {
        let line = line.into();
        let truncated: String = line.chars().take(TRIBE_LOG_MAX_LINE_CHARS).collect();
        let q = self.logs.entry(tribe).or_default();
        q.push_back(truncated);
        while q.len() > TRIBE_LOG_MAX_ENTRIES {
            q.pop_front();
        }
        *self.log_seq.entry(tribe).or_insert(0) += 1;
    }

    fn member_ids_sorted(tribes: &TribeRegistry, tribe_id: TribeId) -> Option<Vec<u64>> {
        let t = tribes.tribes.get(&tribe_id)?;
        let mut ids: Vec<u64> = t.members.keys().copied().collect();
        ids.sort_unstable();
        Some(ids)
    }

    fn member_at_index(tribes: &TribeRegistry, tribe_id: TribeId, index: i32) -> Option<u64> {
        if index < 0 {
            return None;
        }
        Self::member_ids_sorted(tribes, tribe_id)?.get(index as usize).copied()
    }

    fn caller_tribe(tribes: &TribeRegistry, caller: u64) -> Option<TribeId> {
        tribes.tribe_of(caller)
    }

    fn caller_is_tribe_admin(tribes: &TribeRegistry, caller: u64) -> bool {
        let Some(tid) = Self::caller_tribe(tribes, caller) else { return false };
        tribes.tribes.get(&tid).is_some_and(|t| t.owner_id == caller || t.members.get(&caller).is_some_and(|m| m.is_admin))
    }

    fn require_admin_caller(tribes: &TribeRegistry, caller: u64) -> Result<TribeId, Vec<TribeSocialClientEvent>> {
        let Some(tid) = Self::caller_tribe(tribes, caller) else { return Err(reject("caller is not in a tribe")) };
        if !Self::caller_is_tribe_admin(tribes, caller) {
            return Err(reject("caller is not a tribe admin"));
        }
        Ok(tid)
    }

    pub fn handle(&mut self, req: TribeSocialRequest, tribes: &mut TribeRegistry) -> Vec<TribeSocialClientEvent> {
        match req {
            TribeSocialRequest::CreateTribe { player, name, government } => {
                self.note_online(player);
                if name.trim().is_empty() {
                    return reject("tribe name is empty");
                }
                if tribes.tribe_of(player).is_some() {
                    return reject("player is already in a tribe");
                }
                let tribe_id = tribes.tribes.keys().max().map_or(1, |m| m + 1);
                tribes.create_tribe(tribe_id, name.clone(), player, government.to_registry_governance());
                self.governments.insert(tribe_id, government);
                self.append_log_line(tribe_id, format!("Tribe '{name}' created by player {player}"));
                vec![TribeSocialClientEvent::TribeCreated { tribe_id, name }]
            }
            TribeSocialRequest::InviteMember { inviter, invitee } => {
                self.note_online(inviter);
                self.note_online(invitee);
                let tid = match Self::require_admin_caller(tribes, inviter) { Ok(t) => t, Err(e) => return e };
                if invitee == inviter {
                    return reject("cannot invite yourself");
                }
                if tribes.tribes.get(&tid).is_some_and(|t| t.members.contains_key(&invitee)) {
                    return reject("invitee is already in this tribe");
                }
                self.pending_invites.insert(invitee, tid);
                vec![TribeSocialClientEvent::MemberInvited { tribe_id: tid, inviter, invitee }]
            }
            TribeSocialRequest::AcceptInvite { player } => {
                self.note_online(player);
                let Some(tid) = self.pending_invites.remove(&player) else { return reject("no pending tribe invite") };
                if tribes.tribe_of(player).is_some() {
                    return reject("player is already in a tribe");
                }
                if !tribes.tribes.contains_key(&tid) {
                    return reject("inviting tribe no longer exists");
                }
                tribes.add_member(tid, player, false, 0);
                let name = tribes.tribes.get(&tid).map(|t| t.name.clone()).unwrap_or_default();
                self.append_log_line(tid, format!("Player {player} joined tribe '{name}'"));
                vec![TribeSocialClientEvent::MemberJoined { tribe_id: tid, player }]
            }
            TribeSocialRequest::DeclineInvite { player } => match self.pending_invites.remove(&player) {
                Some(_) => vec![TribeSocialClientEvent::InviteDeclined { player }],
                None => reject("no pending tribe invite"),
            },
            TribeSocialRequest::PromoteByIndex { caller, player_index } => self.promote_demote(tribes, caller, player_index, true),
            TribeSocialRequest::DemoteByIndex { caller, player_index } => self.promote_demote(tribes, caller, player_index, false),
            TribeSocialRequest::KickByIndex { caller, player_index } => {
                let tid = match Self::require_admin_caller(tribes, caller) { Ok(t) => t, Err(e) => return e };
                let Some(target) = Self::member_at_index(tribes, tid, player_index) else { return reject("player index out of range") };
                if Some(target) == tribes.tribes.get(&tid).map(|t| t.owner_id) {
                    return reject("cannot kick the tribe owner");
                }
                if let Some(t) = tribes.tribes.get_mut(&tid) {
                    t.members.remove(&target);
                }
                tribes.player_tribe.remove(&target);
                self.member_group_ranks.remove(&target);
                self.append_log_line(tid, format!("Player {target} was removed from the tribe by {caller}"));
                vec![TribeSocialClientEvent::Kicked { tribe_id: tid, player: target }]
            }
            TribeSocialRequest::LeaveTribe { player } => {
                let Some(tid) = Self::caller_tribe(tribes, player) else { return reject("player is not in a tribe") };
                if tribes.tribes.get(&tid).is_some_and(|t| t.owner_id == player) {
                    return reject("tribe owner cannot leave; transfer ownership first");
                }
                if let Some(t) = tribes.tribes.get_mut(&tid) {
                    t.members.remove(&player);
                }
                tribes.player_tribe.remove(&player);
                self.member_group_ranks.remove(&player);
                self.append_log_line(tid, format!("Player {player} left the tribe"));
                vec![TribeSocialClientEvent::LeftTribe { tribe_id: tid, player }]
            }
            TribeSocialRequest::RenameTribe { caller, new_name } => {
                let tid = match Self::require_admin_caller(tribes, caller) { Ok(t) => t, Err(e) => return e };
                if new_name.trim().is_empty() {
                    return reject("tribe name is empty");
                }
                if let Some(t) = tribes.tribes.get_mut(&tid) {
                    t.name = new_name.clone();
                }
                self.append_log_line(tid, format!("Tribe renamed to '{new_name}' by {caller}"));
                vec![TribeSocialClientEvent::Renamed { tribe_id: tid, name: new_name }]
            }
            TribeSocialRequest::SetGovernment { caller, government } => {
                let tid = match Self::require_admin_caller(tribes, caller) { Ok(t) => t, Err(e) => return e };
                self.governments.insert(tid, government);
                if let Some(t) = tribes.tribes.get_mut(&tid) {
                    t.governance = government.to_registry_governance();
                }
                vec![TribeSocialClientEvent::GovernmentSet { tribe_id: tid, government }]
            }
            TribeSocialRequest::SetMemberGroupRank { caller, player_index, rank_group_index } => {
                let tid = match Self::require_admin_caller(tribes, caller) { Ok(t) => t, Err(e) => return e };
                if !(0..=MAX_RANK_GROUP_INDEX).contains(&rank_group_index) {
                    return reject("rank group index out of range 0..10");
                }
                let groups_len = self.rank_groups.get(&tid).map(|g| g.len() as i32).unwrap_or(0);
                if rank_group_index >= groups_len {
                    return reject("rank group does not exist");
                }
                let Some(target) = Self::member_at_index(tribes, tid, player_index) else { return reject("player index out of range") };
                self.member_group_ranks.insert(target, rank_group_index);
                if let Some(t) = tribes.tribes.get_mut(&tid)
                    && let Some(m) = t.members.get_mut(&target)
                {
                    m.rank = rank_group_index.clamp(0, i32::from(MAX_RANK)) as u8;
                }
                vec![TribeSocialClientEvent::MemberGroupRankSet { tribe_id: tid, player: target, rank_group_index }]
            }
            TribeSocialRequest::TransferOwnershipByIndex { caller, player_index } => {
                let tid = match Self::require_admin_caller(tribes, caller) { Ok(t) => t, Err(e) => return e };
                if tribes.tribes.get(&tid).is_some_and(|t| t.owner_id != caller) {
                    return reject("only the tribe owner can transfer ownership");
                }
                let Some(target) = Self::member_at_index(tribes, tid, player_index) else { return reject("player index out of range") };
                if target == caller {
                    return reject("cannot transfer ownership to yourself");
                }
                if let Some(t) = tribes.tribes.get_mut(&tid) {
                    let old = t.owner_id;
                    t.owner_id = target;
                    if let Some(m) = t.members.get_mut(&old) {
                        m.is_admin = true;
                    }
                    if let Some(m) = t.members.get_mut(&target) {
                        m.is_admin = true;
                        m.rank = MAX_RANK;
                    }
                }
                vec![TribeSocialClientEvent::OwnershipTransferred { tribe_id: tid, from: caller, to: target }]
            }
            TribeSocialRequest::AddRankGroup { caller, group_name } => {
                let tid = match Self::require_admin_caller(tribes, caller) { Ok(t) => t, Err(e) => return e };
                if group_name.trim().is_empty() {
                    return reject("rank group name is empty");
                }
                let groups = self.rank_groups.entry(tid).or_default();
                if groups.len() as i32 > MAX_RANK_GROUP_INDEX {
                    return reject("rank group limit reached (0..10)");
                }
                let index = groups.len();
                groups.push(RankGroup::new(group_name.clone()));
                vec![TribeSocialClientEvent::RankGroupAdded { tribe_id: tid, index, name: group_name }]
            }
            TribeSocialRequest::ApplyRankGroupSettings { caller, rank_group_index, settings } => {
                let tid = match Self::require_admin_caller(tribes, caller) { Ok(t) => t, Err(e) => return e };
                let Some(groups) = self.rank_groups.get_mut(&tid) else { return reject("tribe has no rank groups") };
                let Some(slot) = groups.get_mut(rank_group_index.max(0) as usize).filter(|_| rank_group_index >= 0) else {
                    return reject("rank group index out of range");
                };
                let Some(parsed) = slot.parse_settings(&settings) else {
                    return reject("rank group settings must be five ints 0..10 (activation,inventory,riding,demolish,invite)");
                };
                *slot = parsed.clone();
                vec![TribeSocialClientEvent::RankGroupApplied { tribe_id: tid, index: rank_group_index, group: parsed }]
            }
            TribeSocialRequest::RemoveRankGroup { caller, rank_group_index } => {
                let tid = match Self::require_admin_caller(tribes, caller) { Ok(t) => t, Err(e) => return e };
                let Some(groups) = self.rank_groups.get_mut(&tid) else { return reject("tribe has no rank groups") };
                if rank_group_index < 0 || rank_group_index as usize >= groups.len() {
                    return reject("rank group index out of range");
                }
                groups.remove(rank_group_index as usize);
                vec![TribeSocialClientEvent::RankGroupRemoved { tribe_id: tid, index: rank_group_index }]
            }
            TribeSocialRequest::NewAlliance { caller, alliance_name, target_tribe } => {
                let from = match Self::require_admin_caller(tribes, caller) { Ok(t) => t, Err(e) => return e };
                if alliance_name.trim().is_empty() {
                    return reject("alliance name is empty");
                }
                if target_tribe == from || !tribes.tribes.contains_key(&target_tribe) {
                    return reject("target tribe does not exist");
                }
                let pair = (from.min(target_tribe), from.max(target_tribe));
                if self.alliance_by_pair.contains_key(&pair) {
                    return reject("alliance already exists between these tribes");
                }
                let id = self.next_alliance_id;
                self.next_alliance_id += 1;
                self.alliances.insert(id, (alliance_name.clone(), from, target_tribe, false));
                self.alliance_by_pair.insert(pair, id);
                vec![
                    TribeSocialClientEvent::AllianceCreated { alliance_id: id, name: alliance_name.clone(), from, to: target_tribe },
                    TribeSocialClientEvent::AllianceInvite { alliance_id: id, name: alliance_name, from, to: target_tribe },
                ]
            }
            TribeSocialRequest::AcceptAlliance { caller, alliance_id } => {
                let tid = match Self::caller_tribe(tribes, caller) { Some(t) => t, None => return reject("caller is not in a tribe") };
                let Some((_, a, b, accepted)) = self.alliances.get_mut(&alliance_id) else { return reject("unknown alliance id") };
                if *accepted {
                    return reject("alliance already accepted");
                }
                if tid != *b {
                    return reject("only the invited tribe can accept this alliance");
                }
                *accepted = true;
                let (a2, b2) = (*a, *b);
                tribes.form_alliance(a2, b2);
                vec![TribeSocialClientEvent::AllianceJoined { alliance_id, tribe_id: tid }]
            }
            TribeSocialRequest::LeaveAlliance { caller, alliance_id } => {
                let tid = match Self::caller_tribe(tribes, caller) { Some(t) => t, None => return reject("caller is not in a tribe") };
                let Some((_, a, b, _)) = self.alliances.remove(&alliance_id) else { return reject("unknown alliance id") };
                if tid != a && tid != b {
                    self.alliances.insert(alliance_id, (String::new(), a, b, true));
                    return reject("caller tribe is not in this alliance");
                }
                self.alliance_by_pair.remove(&(a.min(b), a.max(b)));
                if let Some(t) = tribes.tribes.get_mut(&a) {
                    t.allied_tribes.remove(&b);
                }
                if let Some(t) = tribes.tribes.get_mut(&b) {
                    t.allied_tribes.remove(&a);
                }
                vec![TribeSocialClientEvent::AllianceLeft { alliance_id, tribe_id: tid }]
            }
            TribeSocialRequest::PromoteAllianceMember { caller, alliance_id, member_id } => {
                self.note_online(caller);
                match self.alliance_member_check(tribes, caller, alliance_id, true) {
                    Ok(_) => {
                        self.append_log_line(Self::caller_tribe(tribes, caller).unwrap_or(0), format!("Alliance {alliance_id} member {member_id} promoted by {caller}"));
                        vec![TribeSocialClientEvent::AllianceMemberPromoted { alliance_id, member_id }]
                    }
                    Err(e) => e,
                }
            }
            TribeSocialRequest::RemoveAllianceMember { caller, alliance_id, member_id } => {
                self.note_online(caller);
                match self.alliance_member_check(tribes, caller, alliance_id, true) {
                    Ok(pair) => {
                        // member_id is a tribe id in the stock remove shape
                        // when it names an allied tribe; break that bond.
                        let mid = member_id as TribeId;
                        if (mid == pair.0 || mid == pair.1) && tribes.tribes.contains_key(&mid) {
                            if let Some(t) = tribes.tribes.get_mut(&pair.0) {
                                t.allied_tribes.remove(&pair.1);
                            }
                            if let Some(t) = tribes.tribes.get_mut(&pair.1) {
                                t.allied_tribes.remove(&pair.0);
                            }
                            self.alliances.remove(&alliance_id);
                            self.alliance_by_pair.remove(&(pair.0.min(pair.1), pair.0.max(pair.1)));
                        }
                        vec![TribeSocialClientEvent::AllianceMemberRemoved { alliance_id, member_id }]
                    }
                    Err(e) => e,
                }
            }
            TribeSocialRequest::AppendLog { tribe, line } => {
                // Stage 150-B: the emitted line is the stored (300-char
                // truncated) line, never the unbounded caller string.
                self.append_log_line(tribe, line);
                let stored = self.logs.get(&tribe).and_then(|q| q.back().cloned()).unwrap_or_default();
                vec![TribeSocialClientEvent::TribeLogLine { tribe_id: tribe, line: stored }]
            }
            TribeSocialRequest::RequestTribeLog { player, now } => {
                self.note_online(player);
                let Some(tid) = Self::caller_tribe(tribes, player) else { return reject("player is not in a tribe") };
                // Stock 1 s throttle (`LastTribeLogRequestTime`).
                if let Some(last) = self.last_log_request_at.get(&player)
                    && now - *last < 1.0
                {
                    return reject("tribe log requested too recently");
                }
                self.last_log_request_at.insert(player, now);
                let mut evs = vec![TribeSocialClientEvent::TribeLogStarted { tribe_id: tid }];
                for line in self.tribe_log(tid) {
                    evs.push(TribeSocialClientEvent::TribeLogLine { tribe_id: tid, line });
                }
                evs.push(TribeSocialClientEvent::TribeLogEnded { tribe_id: tid });
                evs
            }
            TribeSocialRequest::RequestOnlineList { player } => {
                self.note_online(player);
                let Some(tid) = Self::caller_tribe(tribes, player) else { return reject("player is not in a tribe") };
                let mut ids: Vec<u64> = Self::member_ids_sorted(tribes, tid).unwrap_or_default().into_iter().filter(|id| self.known_players.contains(id)).collect();
                if ids.is_empty() {
                    ids = Self::member_ids_sorted(tribes, tid).unwrap_or_default();
                }
                ids.sort_unstable();
                vec![TribeSocialClientEvent::TribeOnlineList { tribe_id: tid, player_ids: ids }]
            }
            TribeSocialRequest::CheckCheatsPassword { player, password } => {
                self.note_online(player);
                let configured = self.server_admin_password.clone().unwrap_or_default();
                if configured.is_empty() {
                    return vec![TribeSocialClientEvent::AdminPasswordRejected { player }];
                }
                if password == configured {
                    self.admins.insert(player);
                    vec![TribeSocialClientEvent::AdminAuthenticated { player }]
                } else {
                    vec![TribeSocialClientEvent::AdminPasswordRejected { player }]
                }
            }
            TribeSocialRequest::ServerExec { player, command } => {
                self.note_online(player);
                if !self.admins.contains(&player) {
                    return reject("ServerExec requires admin authentication (CheckCheatsPassword)");
                }
                if command.trim().is_empty() {
                    return reject("empty exec command");
                }
                let output = self.exec_command(&command, tribes);
                self.exec_log.push((player, command.clone(), output.clone()));
                vec![TribeSocialClientEvent::ServerExecExecuted { player, command, output }]
            }
            TribeSocialRequest::ReadMotd { player } | TribeSocialRequest::GetMotd { player } | TribeSocialRequest::ShowMotd { player } => {
                self.note_online(player);
                vec![TribeSocialClientEvent::Motd { message: self.motd.clone() }]
            }
            TribeSocialRequest::SetMotd { player, message } => {
                self.note_online(player);
                if !self.admins.contains(&player) && !Self::caller_is_tribe_admin(tribes, player) {
                    // Stock allows any player to set via the dedicated RPC only
                    // when server config permits; we require tribe/server admin.
                    return reject("setting the MOTD requires admin");
                }
                self.motd = message.clone();
                vec![TribeSocialClientEvent::MotdSet { player, message }]
            }
            TribeSocialRequest::PlayEmote { player, emote_index } => {
                self.note_online(player);
                self.emotes.insert(player, emote_index);
                vec![TribeSocialClientEvent::EmotePlayed { player, emote_index }]
            }
            TribeSocialRequest::InitPainting { player, char_id } => {
                self.note_online(player);
                self.paintings.insert(player, (char_id, 0, false));
                vec![TribeSocialClientEvent::PaintingStarted { player, char_id }]
            }
            TribeSocialRequest::Paint { player, structure_id, paint_count, last_batch } => {
                self.note_online(player);
                let entry = self.paintings.entry(player).or_insert((0, 0, false));
                entry.1 = entry.1.saturating_add(paint_count);
                entry.2 = last_batch;
                vec![TribeSocialClientEvent::PaintBatch { player, structure_id, paint_count: entry.1, finished: last_batch }]
            }
        }
    }

    fn promote_demote(&mut self, tribes: &mut TribeRegistry, caller: u64, player_index: i32, promote: bool) -> Vec<TribeSocialClientEvent> {
        let tid = match Self::require_admin_caller(tribes, caller) { Ok(t) => t, Err(e) => return e };
        let Some(target) = Self::member_at_index(tribes, tid, player_index) else { return reject("player index out of range") };
        let owner = tribes.tribes.get(&tid).map(|t| t.owner_id);
        if Some(target) == owner {
            return reject("cannot promote/demote the tribe owner");
        }
        let rank = if let Some(t) = tribes.tribes.get_mut(&tid)
            && let Some(m) = t.members.get_mut(&target)
        {
            if promote {
                m.is_admin = true;
                m.rank = m.rank.saturating_add(1).min(MAX_RANK);
            } else {
                m.is_admin = false;
                m.rank = m.rank.saturating_sub(1);
            }
            m.rank
        } else {
            return reject("target is not a tribe member");
        };
        if promote {
            vec![TribeSocialClientEvent::Promoted { tribe_id: tid, player: target, rank }]
        } else {
            vec![TribeSocialClientEvent::Demoted { tribe_id: tid, player: target, rank }]
        }
    }

    fn alliance_member_check(&self, tribes: &TribeRegistry, caller: u64, alliance_id: u32, _admin: bool) -> Result<(TribeId, TribeId), Vec<TribeSocialClientEvent>> {
        let tid = Self::caller_tribe(tribes, caller).ok_or_else(|| reject("caller is not in a tribe"))?;
        let Some((_, a, b, accepted)) = self.alliances.get(&alliance_id) else { return Err(reject("unknown alliance id")) };
        if !accepted || (tid != *a && tid != *b) {
            return Err(reject("caller tribe is not party to this alliance"));
        }
        Ok((*a, *b))
    }

    /// Small shared admin-exec surface (same verbs `ServerCheat` accepts for
    /// read/admin queries). Unknown verbs are named, never silently dropped.
    fn exec_command(&self, command: &str, tribes: &TribeRegistry) -> String {
        let mut parts = command.split_whitespace();
        let verb = parts.next().unwrap_or("").to_ascii_lowercase();
        match verb.as_str() {
            "help" => "commands: help, listplayers, listtribes, tribemembers <tribeId>, motd".to_string(),
            "listplayers" => {
                let mut ids: Vec<u64> = self.known_players.iter().copied().collect();
                ids.sort_unstable();
                format!("players={} ids={ids:?}", ids.len())
            }
            "listtribes" => {
                let mut ids: Vec<TribeId> = tribes.tribes.keys().copied().collect();
                ids.sort_unstable();
                format!("tribes={} ids={ids:?}", ids.len())
            }
            "tribemembers" => match parts.next().and_then(|s| s.parse::<TribeId>().ok()) {
                Some(tid) => match Self::member_ids_sorted(tribes, tid) {
                    Some(ids) => format!("tribe {tid} members={ids:?}"),
                    None => format!("unknown tribe {tid}"),
                },
                None => "usage: tribemembers <tribeId>".to_string(),
            },
            "motd" => self.motd.clone(),
            other => format!("unknown exec command '{other}' (try 'help')"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (TribeSocialRpcDispatcher, TribeRegistry) {
        let mut d = TribeSocialRpcDispatcher::new(Some("adminpw".into()));
        let mut t = TribeRegistry::new();
        d.handle(TribeSocialRequest::CreateTribe { player: 1, name: "Alpha".into(), government: TribeGovernmentState::default() }, &mut t);
        d.handle(TribeSocialRequest::InviteMember { inviter: 1, invitee: 2 }, &mut t);
        assert!(matches!(d.handle(TribeSocialRequest::AcceptInvite { player: 2 }, &mut t)[0], TribeSocialClientEvent::MemberJoined { .. }));
        (d, t)
    }

    #[test]
    fn tribe_governance_and_400_log_fifo() {
        let (mut d, mut t) = setup();
        // sorted member index: 1 -> player 1 (owner), 0 is also player 1.
        let ev = d.handle(TribeSocialRequest::PromoteByIndex { caller: 1, player_index: 1 }, &mut t);
        assert!(matches!(ev[0], TribeSocialClientEvent::Promoted { player: 2, .. }), "{ev:?}");
        let ev = d.handle(TribeSocialRequest::DemoteByIndex { caller: 1, player_index: 1 }, &mut t);
        assert!(matches!(ev[0], TribeSocialClientEvent::Demoted { player: 2, .. }), "{ev:?}");
        assert!(matches!(d.handle(TribeSocialRequest::KickByIndex { caller: 2, player_index: 0 }, &mut t)[0], TribeSocialClientEvent::Rejected { .. }), "non-admin kick rejected");
        for i in 0..450 {
            d.append_log_line(1, format!("line-{i}"));
        }
        let log = d.tribe_log(1);
        assert_eq!(log.len(), TRIBE_LOG_MAX_ENTRIES);
        assert_eq!(log[0], "line-50");
        assert_eq!(log[399], "line-449");
    }

    #[test]
    fn admin_password_and_exec_gate() {
        let (mut d, mut t) = setup();
        assert!(matches!(d.handle(TribeSocialRequest::CheckCheatsPassword { player: 9, password: "wrong".into() }, &mut t)[0], TribeSocialClientEvent::AdminPasswordRejected { .. }));
        assert!(matches!(d.handle(TribeSocialRequest::ServerExec { player: 9, command: "help".into() }, &mut t)[0], TribeSocialClientEvent::Rejected { .. }));
        assert!(matches!(d.handle(TribeSocialRequest::CheckCheatsPassword { player: 9, password: "adminpw".into() }, &mut t)[0], TribeSocialClientEvent::AdminAuthenticated { .. }));
        assert!(d.is_admin(9));
        let ev = d.handle(TribeSocialRequest::ServerExec { player: 9, command: "listtribes".into() }, &mut t);
        assert!(matches!(&ev[0], TribeSocialClientEvent::ServerExecExecuted { output, .. } if output.contains("tribes=1")), "{ev:?}");
    }

    #[test]
    fn rank_groups_and_alliance_flow() {
        let (mut d, mut t) = setup();
        d.handle(TribeSocialRequest::CreateTribe { player: 3, name: "Beta".into(), government: TribeGovernmentState::default() }, &mut t);
        let ev = d.handle(TribeSocialRequest::AddRankGroup { caller: 1, group_name: "Officers".into() }, &mut t);
        assert!(matches!(ev[0], TribeSocialClientEvent::RankGroupAdded { index: 0, .. }), "{ev:?}");
        let ev = d.handle(TribeSocialRequest::ApplyRankGroupSettings { caller: 1, rank_group_index: 0, settings: "1,2,3,4,5".into() }, &mut t);
        assert!(matches!(&ev[0], TribeSocialClientEvent::RankGroupApplied { group, .. } if group.riding_rank == 3 && group.invite_rank == 5), "{ev:?}");
        let ev = d.handle(TribeSocialRequest::NewAlliance { caller: 1, alliance_name: "Pact".into(), target_tribe: 2 }, &mut t);
        assert!(matches!(ev[0], TribeSocialClientEvent::AllianceCreated { alliance_id: 1, .. }), "{ev:?}");
        let ev = d.handle(TribeSocialRequest::AcceptAlliance { caller: 3, alliance_id: 1 }, &mut t);
        assert!(matches!(ev[0], TribeSocialClientEvent::AllianceJoined { .. }), "{ev:?}");
        assert!(t.is_same_or_allied(1, 2));
        assert!(matches!(d.handle(TribeSocialRequest::LeaveAlliance { caller: 1, alliance_id: 1 }, &mut t)[0], TribeSocialClientEvent::AllianceLeft { .. }));
        assert!(!t.is_same_or_allied(1, 2));
    }
}
