//! UE 4.5 actor relevancy and bandwidth-capped priority scheduler
//! (`UNetDriver::ServerReplicateActors_BuildConsiderList` / `PrioritizeActors` / `ProcessPrioritizedActors`).
//!
//! Preserves 1:1 UE 4.5 relevancy semantics:
//! - `bAlwaysRelevant`: relevant to every joined connection regardless of distance.
//! - `bOnlyRelevantToOwner`: relevant strictly to the owning connection.
//! - Owner match: an actor owned by a connection is always relevant to that connection.
//! - `NetCullDistanceSquared`: squared 3D distance check from the connection's viewer location.
//! - `NetDormancy`: `DormantAll` / `Initial` actors skip updates until flushed/woken.
//! - Priority: `NetPriority * (time_since_last_update / min_update_interval)` with viewer-direction
//!   weighting, sorted descending, replicating until the connection's bandwidth budget saturates.

use crate::bitstream::Vec3;
use crate::netguid::NetworkGuid;
use std::collections::HashMap;

/// UE 4.5 `ENetDormancy`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NetDormancy {
    Never,
    #[default]
    Awake,
    DormantAll,
    DormantPartial,
    Initial,
}

/// UNetDriver::ServerReplicateActors queries the component octree with a
/// viewer-scaled box. A positive actor multiplier adds a second, radial test.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StasisBounds {
    pub extent: Vec3,
    pub range_multiplier: f32,
}

impl StasisBounds {
    pub const VIEW_HALF_SIZE: f32 = 22_000.0;

    pub fn overlaps(self, location: Vec3, viewer: Vec3, scale: f32) -> bool {
        let d = location.sub(viewer);
        let half = Self::VIEW_HALF_SIZE * scale;
        d.x.abs() <= half + self.extent.x
            && d.y.abs() <= half + self.extent.y
            && d.z.abs() <= half + self.extent.z
            && (self.range_multiplier <= 0.0 || d.len_sq() <= (half * self.range_multiplier).powi(2))
    }
}

/// Network relevancy & scheduling metadata for one replicated world actor.
#[derive(Clone, Debug)]
pub struct NetActorMeta {
    pub actor_guid: NetworkGuid,
    /// Full cooked package name for actors in streamed levels.
    pub streamed_level: Option<std::sync::Arc<str>>,
    pub location: Vec3,
    pub owner_connection: Option<u32>,
    pub always_relevant: bool,
    pub only_relevant_to_owner: bool,
    /// Squared cull distance in Unreal units (cm^2). UE4 default: `225_000_000.0` (150 m).
    pub net_cull_distance_sq: f32,
    /// Present only for verified spatialized actors with known component bounds.
    pub stasis_bounds: Option<StasisBounds>,
    /// Base `NetPriority` (default 1.0; PlayerController/Pawn typically 3.0).
    pub net_priority: f32,
    /// Target `NetUpdateFrequency` in Hz (default 100.0; slow actors 2.0-10.0).
    pub net_update_frequency: f32,
    pub dormancy: NetDormancy,
    /// Set by `ForceNetUpdate()` to bypass dormancy/frequency delay for one pass.
    pub force_net_update: bool,
}

impl NetActorMeta {
    pub fn new(actor_guid: NetworkGuid, location: Vec3) -> Self {
        Self {
            actor_guid,
            streamed_level: None,
            location,
            owner_connection: None,
            always_relevant: false,
            only_relevant_to_owner: false,
            net_cull_distance_sq: 225_000_000.0, // 15,000 cm = 150 m
            stasis_bounds: None,
            net_priority: 1.0,
            net_update_frequency: 30.0,
            dormancy: NetDormancy::Awake,
            force_net_update: false,
        }
    }

    /// Evaluates `AActor::IsNetRelevantFor` for `viewer`.
    pub fn is_relevant_for(&self, viewer: &Viewer) -> bool {
        if self.owner_connection == Some(viewer.connection_id) {
            return true;
        }
        // Stock `AActor::IsNetRelevantFor` (decompile `AActor.c`): a
        // PlayerController that has not yet acknowledged receiving its
        // actor (`bAcknowledgedClientReceivedActor == 0`, set by
        // `ServerReceivedPlayerControllerAck_Implementation`) makes every
        // actor irrelevant to it. Owned actors stay exempt here (the
        // PlayerController itself must replicate pre-ack so the client can
        // send the ack; stock opens that channel directly at Welcome), and
        // `bAlwaysRelevant` singletons (GameState/WorldSettings) keep
        // flowing through the caller's pre-PC-open gate.
        if !viewer.client_received_actor_ack && !self.always_relevant {
            return false;
        }
        if self.only_relevant_to_owner {
            return false;
        }
        if self.always_relevant {
            return true;
        }
        if let Some(bounds) = self.stasis_bounds {
            return bounds.overlaps(self.location, viewer.location, viewer.stasis_range_scale);
        }
        self.location.dist_sq(viewer.location) <= self.net_cull_distance_sq
    }

    /// True if this actor should skip replication due to dormancy.
    pub fn is_dormant_for(&self, has_open_channel: bool) -> bool {
        if self.force_net_update {
            return false;
        }
        match self.dormancy {
            NetDormancy::Never | NetDormancy::Awake => false,
            NetDormancy::Initial => !has_open_channel,
            NetDormancy::DormantAll | NetDormancy::DormantPartial => true,
        }
    }
}

/// Connection viewpoint (`FNetViewer`).
#[derive(Clone, Copy, Debug)]
pub struct Viewer {
    pub connection_id: u32,
    pub location: Vec3,
    /// Unit forward direction vector of the player's camera/controller.
    pub view_dir: Vec3,
    pub stasis_range_scale: f32,
    /// Stock `bAcknowledgedClientReceivedActor` on the viewer's
    /// PlayerController: false until the client sends
    /// `ServerReceivedPlayerControllerAck`.
    pub client_received_actor_ack: bool,
}

impl Viewer {
    pub fn new(connection_id: u32, location: Vec3, view_dir: Vec3) -> Self {
        Self { connection_id, location, view_dir, stasis_range_scale: 1.0, client_received_actor_ack: false }
    }
}

/// One prioritized actor candidate for a connection in a replication tick.
#[derive(Clone, Copy, Debug)]
pub struct PrioritizedActor {
    pub actor_guid: NetworkGuid,
    pub priority: f32,
}

/// Result of scheduling one tick for one connection.
#[derive(Clone, Debug, Default)]
pub struct SchedulePlan {
    /// Actors to replicate this tick, ordered highest priority first, capped by bandwidth budget.
    pub replicate_now: Vec<PrioritizedActor>,
    /// Relevant actors deferred to a later tick because bandwidth was saturated (starvation-tracked).
    pub deferred: Vec<PrioritizedActor>,
    /// Open actor channels that are no longer relevant and should be closed (or made dormant).
    pub become_irrelevant: Vec<NetworkGuid>,
}

/// UE 4.5 relevancy and bandwidth-capped priority scheduler.
#[derive(Clone, Debug, Default)]
pub struct RelevancyScheduler {
    /// Last replication timestamp (`(connection_id, actor_guid) -> sim_time_secs`).
    last_replicated: HashMap<(u32, NetworkGuid), f64>,
}

impl RelevancyScheduler {
    pub fn new() -> Self {
        Self::default()
    }

    /// Computes UE4 `AActor::GetNetPriority` for `actor` relative to `viewer`.
    pub fn compute_priority(&self, actor: &NetActorMeta, viewer: &Viewer, now_secs: f64) -> f32 {
        let last = self.last_replicated.get(&(viewer.connection_id, actor.actor_guid)).copied();
        let time_since = match last {
            Some(t) => (now_secs - t).max(0.001) as f32,
            // Never replicated to this client yet -> boost so initial spawns win.
            None => 1.0,
        };
        let min_interval = if actor.net_update_frequency > 0.0 {
            1.0 / actor.net_update_frequency
        } else {
            1.0
        };
        let mut prio = actor.net_priority * (time_since / min_interval).min(10.0);

        if actor.owner_connection == Some(viewer.connection_id) {
            prio *= 2.0;
        }

        // Distance & view-cone weighting (UE4 `AActor::GetNetPriority`):
        // actors directly in front and close get up to 2x weight; far behind get 0.2x.
        let delta = actor.location.sub(viewer.location);
        let dist_sq = delta.len_sq();
        if dist_sq > 1.0 {
            let dist = dist_sq.sqrt();
            let dir_dot = (delta.dot(viewer.view_dir)) / dist;
            if dir_dot > 0.7 {
                prio *= 1.5;
            } else if dir_dot < -0.2 {
                prio *= 0.4;
            }
            if dist > 4000.0 {
                prio *= (4000.0 / dist).max(0.2);
            }
        }
        prio
    }

    /// Builds the prioritized replication plan for `viewer` under a `bit_budget` cap.
    ///
    /// `open_channels` lists actors currently open on this connection.
    /// `estimated_bits_per_actor` estimates per-actor wire cost when budgeting before encoding
    /// (live replication also updates actual `NetConnection::queued_bits`).
    pub fn schedule_connection(
        &self,
        viewer: &Viewer,
        actors: &[NetActorMeta],
        open_channels: &[NetworkGuid],
        now_secs: f64,
        bit_budget: i64,
        estimated_bits_per_actor: i64,
    ) -> SchedulePlan {
        self.schedule_pending(viewer, actors, open_channels, now_secs, bit_budget, estimated_bits_per_actor, |_| true, |_| true)
    }

    // Already replicated actors still participate in relevancy and channel
    // closure, but consume no bandwidth when the generation has not changed.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn schedule_pending(
        &self, viewer: &Viewer, actors: &[NetActorMeta], open_channels: &[NetworkGuid],
        now_secs: f64, bit_budget: i64, estimated_bits_per_actor: i64,
        level_initialized: impl Fn(&NetActorMeta) -> bool,
        pending: impl Fn(NetworkGuid) -> bool,
    ) -> SchedulePlan {
        let mut plan = SchedulePlan::default();
        let open_set: std::collections::HashSet<NetworkGuid> =
            open_channels.iter().copied().collect();
        let mut relevant_set = std::collections::HashSet::with_capacity(actors.len());
        let mut candidates = Vec::new();

        for actor in actors {
            let is_open = open_set.contains(&actor.actor_guid);
            if !level_initialized(actor) || !actor.is_relevant_for(viewer) {
                continue;
            }
            relevant_set.insert(actor.actor_guid);
            if actor.is_dormant_for(is_open) || !pending(actor.actor_guid) {
                continue;
            }
            // Frequency gate: skip if updated more recently than `1 / net_update_frequency`
            // (unless never sent or forced).
            if !actor.force_net_update && actor.net_update_frequency > 0.0
                && let Some(&last) = self.last_replicated.get(&(viewer.connection_id, actor.actor_guid))
            {
                let min_dt = 1.0 / f64::from(actor.net_update_frequency);
                if now_secs - last + 1e-6 < min_dt {
                    continue;
                }
            }
            let priority = self.compute_priority(actor, viewer, now_secs);
            candidates.push(PrioritizedActor { actor_guid: actor.actor_guid, priority });
        }

        // Open channels no longer relevant -> close/dormant candidates.
        for &guid in open_channels {
            if !relevant_set.contains(&guid) {
                plan.become_irrelevant.push(guid);
            }
        }

        // Sort descending by priority (deterministic tie-break by NetGUID).
        candidates.sort_by(|a, b| {
            b.priority
                .total_cmp(&a.priority)
                .then_with(|| a.actor_guid.cmp(&b.actor_guid))
        });

        let cost = estimated_bits_per_actor.max(1);
        let mut remaining = bit_budget;
        for cand in candidates {
            if remaining > 0 {
                plan.replicate_now.push(cand);
                remaining -= cost;
            } else {
                plan.deferred.push(cand);
            }
        }
        plan
    }

    /// Marks `actor_guid` as replicated to `connection_id` at `now_secs`.
    pub fn record_replicated(&mut self, connection_id: u32, actor_guid: NetworkGuid, now_secs: f64) {
        self.last_replicated.insert((connection_id, actor_guid), now_secs);
    }

    /// Clears tracking for a closed connection or destroyed actor.
    pub fn remove_connection(&mut self, connection_id: u32) {
        self.last_replicated.retain(|&(cid, _), _| cid != connection_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stasis_box_is_per_viewer_and_includes_the_component_extent() {
        let mut viewer = Viewer::new(1, Vec3::ZERO, Vec3::ZERO);
        let mut actor = NetActorMeta::new(NetworkGuid(2), Vec3::new(22_016.0, 22_016.0, 22_016.0));
        actor.stasis_bounds = Some(StasisBounds { extent: Vec3::new(16.0, 16.0, 16.0), range_multiplier: 0.0 });
        assert!(!actor.is_relevant_for(&viewer));
        viewer.client_received_actor_ack = true;
        assert!(actor.is_relevant_for(&viewer)); // beyond even the old 360 m sphere
        let mut other = Viewer { connection_id: 2, location: Vec3::new(0.0, -1.0, 0.0), ..viewer };
        let plan = RelevancyScheduler::new().schedule_connection(&other, &[actor.clone()], &[actor.actor_guid], 1.0, 10000, 256);
        assert_eq!(plan.become_irrelevant, [actor.actor_guid]);
        other.stasis_range_scale = 2.0;
        assert!(actor.is_relevant_for(&other));
        actor.stasis_bounds.as_mut().unwrap().range_multiplier = 1.0;
        assert!(!actor.is_relevant_for(&viewer));
        actor.owner_connection = Some(1);
        assert!(actor.is_relevant_for(&viewer));
        actor.owner_connection = None;
        actor.always_relevant = true;
        assert!(actor.is_relevant_for(&viewer));
    }

    #[test]
    fn relevancy_filters_owner_distance_always_relevant_and_dormancy() {
        let mut viewer = Viewer::new(1, Vec3::ZERO, Vec3::new(1.0, 0.0, 0.0));
        let mut always = NetActorMeta::new(NetworkGuid(2), Vec3::new(999_999.0, 0.0, 0.0));
        always.always_relevant = true;

        let mut owner_only_mine = NetActorMeta::new(NetworkGuid(4), Vec3::new(500_000.0, 0.0, 0.0));
        owner_only_mine.only_relevant_to_owner = true;
        owner_only_mine.owner_connection = Some(1);

        let mut owner_only_other = NetActorMeta::new(NetworkGuid(6), Vec3::ZERO);
        owner_only_other.only_relevant_to_owner = true;
        owner_only_other.owner_connection = Some(2);

        let near = NetActorMeta::new(NetworkGuid(8), Vec3::new(1000.0, 0.0, 0.0));
        let far = NetActorMeta::new(NetworkGuid(10), Vec3::new(50_000.0, 0.0, 0.0));
        let mut dormant = NetActorMeta::new(NetworkGuid(12), Vec3::new(100.0, 0.0, 0.0));
        dormant.dormancy = NetDormancy::DormantAll;

        let actors = vec![always, owner_only_mine, owner_only_other, near, far, dormant];
        // Stock `IsNetRelevantFor`: before the client acks its
        // PlayerController, non-owned non-always-relevant actors are
        // irrelevant — but always-relevant singletons still flow.
        let pre_ack = RelevancyScheduler::new().schedule_connection(&viewer, &actors, &[], 1.0, 100_000, 256);
        let pre_ack_sent: Vec<NetworkGuid> =
            pre_ack.replicate_now.iter().map(|p| p.actor_guid).collect();
        assert!(pre_ack_sent.contains(&NetworkGuid(2)), "always_relevant flows pre-ack");
        assert!(!pre_ack_sent.contains(&NetworkGuid(8)), "near world actor gated pre-ack");
        viewer.client_received_actor_ack = true;
        let sched = RelevancyScheduler::new();
        let plan = sched.schedule_connection(&viewer, &actors, &[NetworkGuid(10)], 1.0, 100_000, 256);

        let sent: Vec<NetworkGuid> = plan.replicate_now.iter().map(|p| p.actor_guid).collect();
        assert!(sent.contains(&NetworkGuid(2)), "always_relevant included");
        assert!(sent.contains(&NetworkGuid(4)), "owner_only for self included");
        assert!(!sent.contains(&NetworkGuid(6)), "owner_only for other excluded");
        assert!(sent.contains(&NetworkGuid(8)), "within cull distance included");
        assert!(!sent.contains(&NetworkGuid(10)), "beyond cull distance excluded");
        assert!(!sent.contains(&NetworkGuid(12)), "dormant excluded");
        assert_eq!(plan.become_irrelevant, vec![NetworkGuid(10)]);
    }

    #[test]
    fn unchanged_channels_stay_open_without_spending_the_spawn_budget() {
        let mut viewer = Viewer::new(1, Vec3::ZERO, Vec3::new(1.0, 0.0, 0.0));
        viewer.client_received_actor_ack = true;
        let actors = [NetActorMeta::new(NetworkGuid(2), Vec3::ZERO),
                      NetActorMeta::new(NetworkGuid(4), Vec3::ZERO)];
        let plan = RelevancyScheduler::new().schedule_pending(&viewer, &actors, &[NetworkGuid(2)],
            1.0, 256, 256, |_| true, |g| g != NetworkGuid(2));
        assert_eq!(plan.replicate_now[0].actor_guid, NetworkGuid(4));
        assert!(plan.become_irrelevant.is_empty());
    }

    #[test]
    fn bandwidth_cap_defers_low_priority_and_starvation_promotes_next_tick() {
        let mut viewer = Viewer::new(1, Vec3::ZERO, Vec3::new(1.0, 0.0, 0.0));
        viewer.client_received_actor_ack = true;
        let mut high = NetActorMeta::new(NetworkGuid(2), Vec3::new(100.0, 0.0, 0.0));
        high.net_priority = 3.0;
        high.net_update_frequency = 20.0;
        let mut low = NetActorMeta::new(NetworkGuid(4), Vec3::new(100.0, 0.0, 0.0));
        low.net_priority = 1.0;
        low.net_update_frequency = 20.0;

        let actors = vec![high, low];
        let mut sched = RelevancyScheduler::new();

        // Tick 1: budget fits only 1 actor -> high wins, low deferred.
        let p1 = sched.schedule_connection(&viewer, &actors, &[], 1.0, 256, 256);
        assert_eq!(p1.replicate_now.len(), 1);
        assert_eq!(p1.replicate_now[0].actor_guid, NetworkGuid(2));
        assert_eq!(p1.deferred[0].actor_guid, NetworkGuid(4));
        sched.record_replicated(1, NetworkGuid(2), 1.0);

        // Tick 2 (10 ms later): high was just updated (within 50 ms min interval), so low now wins!
        let p2 = sched.schedule_connection(&viewer, &actors, &[], 1.01, 256, 256);
        assert_eq!(p2.replicate_now.len(), 1);
        assert_eq!(p2.replicate_now[0].actor_guid, NetworkGuid(4));
    }
}
