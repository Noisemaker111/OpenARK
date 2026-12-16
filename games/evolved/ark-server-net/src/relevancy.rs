//! UE 4.5 actor relevancy (`AActor::IsNetRelevantFor`) and bandwidth-capped priority scheduler
//! (`UNetDriver::ServerReplicateActors` / `AActor::GetNetPriority`).
//!
//! Preserves 1:1 stock UE 4.5 semantics:
//! - Relevancy: `always_relevant`, `only_relevant_to_owner`, owner check, distance squared vs
//!   `net_cull_distance_sq`, dormancy skipping when no dirty state exists.
//! - Priority: `net_priority * (now - last_update_time) * distance_factor`, throttled by
//!   `net_update_frequency` and capped by per-tick connection bandwidth so lower-priority actors
//!   age smoothly without starvation.

use crate::bitstream::Vec3;
use crate::net_guid::NetworkGuid;

/// Network replication metadata for one world actor.
#[derive(Clone, Debug)]
pub struct NetActorInfo {
    pub guid: NetworkGuid,
    pub location: Vec3,
    pub owner_conn_id: Option<u64>,
    pub always_relevant: bool,
    pub only_relevant_to_owner: bool,
    /// Squared relevancy cutoff distance in UE units (cm^2; UE4 default = 15000^2 = 2.25e8).
    pub net_cull_distance_sq: f32,
    /// Target updates per second (`AActor::NetUpdateFrequency`, e.g., 100.0 for players, 10.0 for dinos).
    pub net_update_frequency: f32,
    /// Relative scheduling weight (`AActor::NetPriority`, default 1.0, PlayerController 3.0).
    pub net_priority: f32,
    /// World timestamp of last replication pass for this actor on this viewer.
    pub last_update_time: f64,
    /// True if the actor is currently net-dormant with no pending dirty properties.
    pub dormant: bool,
    /// Estimated serialized update size in bytes (used by the bandwidth cap before exact encoding).
    pub estimated_bytes: usize,
}

impl Default for NetActorInfo {
    fn default() -> Self {
        Self {
            guid: NetworkGuid::INVALID,
            location: Vec3::ZERO,
            owner_conn_id: None,
            always_relevant: false,
            only_relevant_to_owner: false,
            net_cull_distance_sq: 15_000.0 * 15_000.0,
            net_update_frequency: 20.0,
            net_priority: 1.0,
            last_update_time: 0.0,
            dormant: false,
            estimated_bytes: 64,
        }
    }
}

/// Per-connection viewer position and bandwidth cap (`FNetViewer`).
#[derive(Clone, Copy, Debug)]
pub struct ViewerState {
    pub conn_id: u64,
    pub view_location: Vec3,
    pub view_direction: Vec3,
    /// Maximum bytes allowed for actor replication during this tick.
    pub tick_byte_budget: usize,
}

/// Evaluates UE 4.5 `AActor::IsNetRelevantFor` for `actor` relative to `viewer`.
pub fn is_actor_relevant(actor: &NetActorInfo, viewer: &ViewerState) -> bool {
    if actor.only_relevant_to_owner {
        return actor.owner_conn_id == Some(viewer.conn_id);
    }
    if actor.always_relevant {
        return true;
    }
    if actor.owner_conn_id == Some(viewer.conn_id) {
        return true;
    }
    actor.location.dist_sq(viewer.view_location) <= actor.net_cull_distance_sq
}

/// Computes UE 4.5 `AActor::GetNetPriority`:
/// scales `net_priority * elapsed_time` with an owner boost and gentle distance falloff.
pub fn compute_net_priority(actor: &NetActorInfo, viewer: &ViewerState, now_secs: f64) -> f32 {
    let dt = (now_secs - actor.last_update_time).max(0.001) as f32;
    let mut priority = actor.net_priority * dt;
    if actor.owner_conn_id == Some(viewer.conn_id) {
        priority *= 4.0;
    } else if !actor.always_relevant {
        let dist_sq = actor.location.dist_sq(viewer.view_location);
        let dist = dist_sq.sqrt();
        // Close actors get full priority; distant actors scale smoothly down to 0.25x.
        let factor = if dist <= 500.0 {
            1.0
        } else {
            (500.0 / dist).clamp(0.25, 1.0)
        };
        priority *= factor;
    }
    priority
}

/// Scheduled actor entry returned by [`schedule_replications`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScheduledActor {
    pub guid: NetworkGuid,
    pub priority: f32,
}

/// Filters `actors` by relevancy and `net_update_frequency`, sorts by descending UE 4.5 priority,
/// and selects actors up to `viewer.tick_byte_budget` (always allowing at least one actor when the
/// budget is non-zero so large actors never starve).
pub fn schedule_replications(
    actors: &[NetActorInfo],
    viewer: &ViewerState,
    now_secs: f64,
) -> Vec<ScheduledActor> {
    if viewer.tick_byte_budget == 0 {
        return Vec::new();
    }

    let mut candidates: Vec<(usize, f32)> = Vec::new();
    for (idx, actor) in actors.iter().enumerate() {
        if actor.dormant || !is_actor_relevant(actor, viewer) {
            continue;
        }
        let min_interval = if actor.net_update_frequency > 0.0 {
            1.0 / f64::from(actor.net_update_frequency)
        } else {
            0.0
        };
        if now_secs - actor.last_update_time < min_interval {
            continue;
        }
        let prio = compute_net_priority(actor, viewer, now_secs);
        candidates.push((idx, prio));
    }

    candidates.sort_by(|a, b| b.1.total_cmp(&a.1));

    let mut chosen = Vec::new();
    let mut used_bytes = 0usize;
    for (idx, priority) in candidates {
        let cost = actors[idx].estimated_bytes.max(1);
        if !chosen.is_empty() && used_bytes + cost > viewer.tick_byte_budget {
            continue;
        }
        used_bytes += cost;
        chosen.push(ScheduledActor { guid: actors[idx].guid, priority });
        if used_bytes >= viewer.tick_byte_budget {
            break;
        }
    }
    chosen
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relevancy_enforces_owner_always_relevant_and_cull_distance() {
        let viewer = ViewerState {
            conn_id: 1,
            view_location: Vec3::new(0.0, 0.0, 0.0),
            view_direction: Vec3::new(1.0, 0.0, 0.0),
            tick_byte_budget: 2048,
        };
        let near = NetActorInfo { guid: NetworkGuid(2), location: Vec3::new(1000.0, 0.0, 0.0), ..Default::default() };
        let far = NetActorInfo { guid: NetworkGuid(4), location: Vec3::new(50_000.0, 0.0, 0.0), ..Default::default() };
        let global = NetActorInfo {
            guid: NetworkGuid(6),
            location: Vec3::new(99_000.0, 0.0, 0.0),
            always_relevant: true,
            ..Default::default()
        };
        let private_mine = NetActorInfo {
            guid: NetworkGuid(8),
            location: Vec3::new(99_000.0, 0.0, 0.0),
            owner_conn_id: Some(1),
            only_relevant_to_owner: true,
            ..Default::default()
        };
        let private_other = NetActorInfo {
            guid: NetworkGuid(10),
            location: Vec3::new(10.0, 0.0, 0.0),
            owner_conn_id: Some(2),
            only_relevant_to_owner: true,
            ..Default::default()
        };

        assert!(is_actor_relevant(&near, &viewer));
        assert!(!is_actor_relevant(&far, &viewer));
        assert!(is_actor_relevant(&global, &viewer));
        assert!(is_actor_relevant(&private_mine, &viewer));
        assert!(!is_actor_relevant(&private_other, &viewer));
    }

    #[test]
    fn priority_scheduler_caps_bandwidth_and_prevents_starvation() {
        let viewer = ViewerState {
            conn_id: 1,
            view_location: Vec3::ZERO,
            view_direction: Vec3::new(1.0, 0.0, 0.0),
            tick_byte_budget: 128, // fits 2 actors of 64 bytes per tick
        };
        let mut actors = vec![
            NetActorInfo {
                guid: NetworkGuid(2),
                owner_conn_id: Some(1),
                net_priority: 3.0,
                net_update_frequency: 100.0,
                estimated_bytes: 64,
                ..Default::default()
            },
            NetActorInfo {
                guid: NetworkGuid(4),
                location: Vec3::new(200.0, 0.0, 0.0),
                net_priority: 1.5,
                net_update_frequency: 20.0,
                estimated_bytes: 64,
                ..Default::default()
            },
            NetActorInfo {
                guid: NetworkGuid(6),
                location: Vec3::new(4000.0, 0.0, 0.0),
                net_priority: 1.0,
                net_update_frequency: 10.0,
                estimated_bytes: 64,
                ..Default::default()
            },
        ];

        // Tick 1 at t=0.2s: top 2 actors (owned + near) fit in 128 bytes; distant actor deferred.
        let batch1 = schedule_replications(&actors, &viewer, 0.2);
        assert_eq!(batch1.len(), 2);
        assert_eq!(batch1[0].guid, NetworkGuid(2));
        assert_eq!(batch1[1].guid, NetworkGuid(4));
        actors[0].last_update_time = 0.2;
        actors[1].last_update_time = 0.2;

        // Tick 2 at t=0.22s: distant actor (last_update=0.0) aged past near actor (freq throttled) and gets scheduled!
        let batch2 = schedule_replications(&actors, &viewer, 0.22);
        assert!(batch2.iter().any(|s| s.guid == NetworkGuid(6)));
    }
}
