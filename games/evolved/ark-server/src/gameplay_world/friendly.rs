//! AShooterGameMode::Tick -> APrimalCharacter::TagFriendlyStructures.
//! The decay sweep and the network relevancy radius do not drive this clock.
use super::{GameplayWorld, GpVec3, ObjectId, TaggedProp, TaggedTag, World};
use ark_gameplay::structures_full::{
    FRIENDLY_HALF_EXTENT_CM, FriendlyComponent, STRUCTURE_STASIS_FLAG, TAMED_STASIS_FLAG,
};
use std::collections::{HashMap, HashSet};

const TIME: &str = "LastInAllyRangeTime";

pub(super) fn restored_time(world: &World, id: ObjectId) -> f64 {
    let saved = world.objects().find_property(id, world.names(), TIME, 0);
    saved
        .filter(|p| world.names().eq_base_ignore_ascii_case(p.ty, "DoubleProperty"))
        .and_then(|p| world.objects().property_bytes(&p).try_into().ok())
        .map(f64::from_le_bytes)
        .filter(|t| t.is_finite() && *t != 0.0)
        .unwrap_or_else(|| world.clock().world_time_seconds())
}

#[derive(Default)]
pub(super) struct FriendlyTimers {
    // WorldSettings.ActorLists[8] is an array, not connection ID or hash order.
    controllers: Vec<u32>,
    last_frame: Option<u64>,
    tames: HashMap<ObjectId, f64>,
    changed: HashSet<ObjectId>,
    components: HashMap<ObjectId, FriendlyComponent>,
    max_extent: f32,
}

impl FriendlyTimers {
    pub(super) fn add_controller(&mut self, cid: u32) {
        self.remove_controller(cid);
        self.controllers.push(cid);
    }

    pub(super) fn remove_controller(&mut self, cid: u32) {
        // AShooterPlayerController::Destroyed uses RemoveAtSwap.
        if let Some(i) = self.controllers.iter().position(|&c| c == cid) {
            self.controllers.swap_remove(i);
        }
    }

    pub(super) fn reset_world(&mut self) {
        *self = Self {
            controllers: std::mem::take(&mut self.controllers),
            ..Default::default()
        };
    }

    pub(super) fn restore_tame(&mut self, world: &World, id: ObjectId) {
        self.tames.insert(id, restored_time(world, id));
    }
}

impl GameplayWorld {
    /// Effective live component when registration supplies a Blueprint override
    /// or non-default bounds. A zero mask represents an absent/unregistered component.
    pub fn set_friendly_component(&mut self, id: ObjectId, component: FriendlyComponent) {
        let e = component.extent;
        if ![e.x, e.y, e.z].iter().all(|v| v.is_finite() && *v >= 0.0) {
            self.friendly.components.insert(
                id,
                FriendlyComponent {
                    octree_mask: 0,
                    extent: GpVec3::ZERO,
                    ..component
                },
            );
            return;
        }
        self.friendly.max_extent = self.friendly.max_extent.max(e.x).max(e.y).max(e.z);
        self.friendly.components.insert(id, component);
    }

    /// Live double for replication. World properties are only flushed at save time.
    pub fn last_in_ally_range_time(&self, id: ObjectId) -> Option<f64> {
        self.structures
            .get(&id)
            .map(|s| s.last_in_ally_range_time)
            .or_else(|| self.friendly.tames.get(&id).copied())
    }

    pub fn tick_friendly_range(&mut self, world: &World) {
        let frame = world.clock().frame_counter();
        let count = self.friendly.controllers.len();
        if count == 0 || self.disable_save_load || self.friendly.last_frame == Some(frame) {
            return;
        }
        self.friendly.last_frame = Some(frame);
        let cid = self.friendly.controllers[(frame % count as u64) as usize];
        let Some(player) = self.players.get(&cid) else { return };
        let objects = world.objects();
        if !objects.is_active(player.world_controller_id) || !objects.is_active(player.world_pawn_id) {
            return;
        }
        let team = player.targeting_team;
        let p = player.movement.location;
        let pos = GpVec3::new(p.x, p.y, p.z);
        // The spatial hash indexes actor centers. Expand the broad phase for
        // registered extents, then test the individual component box in XYZ.
        let half = FRIENDLY_HALF_EXTENT_CM + self.structure_bounds.max_extent.max(self.friendly.max_extent);
        let now = world.clock().world_time_seconds();
        for id in objects.query_aabb(
            [p.x - half, p.y - half, p.z - half],
            [p.x + half, p.y + half, p.z + half],
        ) {
            let (owner_team, flag, time) = if let Some(s) = self.structures.get_mut(&id) {
                (s.targeting_team, STRUCTURE_STASIS_FLAG, &mut s.last_in_ally_range_time)
            } else if let Some(d) = self.dino_stubs.get(&id).filter(|d| d.is_tamed) {
                let Some(time) = self.friendly.tames.get_mut(&id) else {
                    continue;
                };
                (d.team.raw_team_id() as i32, TAMED_STASIS_FLAG, time)
            } else {
                continue;
            };
            if owner_team != team {
                continue;
            }
            let Some([x, y, z, ..]) = objects.location_of(id) else {
                continue;
            };
            let component = self.friendly.components.get(&id).copied().unwrap_or_else(|| {
                // AActor::PostInitializeComponents copies the owner's flags to
                // StasisComponent. APrimalTargetableActor and APawn both set
                // bCanBeDamaged (RVAs 00a6a18a and 0261ae99). Saved false wins.
                // With no resolved extent only test centers inside the query.
                let extent = self
                    .structure_bounds
                    .actors
                    .get(&id)
                    .map_or(GpVec3::ZERO, |b| GpVec3::new(b.extent.x, b.extent.y, b.extent.z));
                FriendlyComponent {
                    octree_mask: flag,
                    can_be_damaged: objects.get_bool(id, world.names(), "bCanBeDamaged").unwrap_or(true),
                    extent,
                }
            });
            if component.in_range(team, pos, owner_team, GpVec3::new(x, y, z)) {
                *time = now;
                self.friendly.changed.insert(id);
            }
        }
    }

    /// ObjectStore appends property bytes on every write. Coalesce all frames
    /// since the last save, including the final frame before a disconnect.
    pub fn persist_ally_range_times(&mut self, world: &mut World) {
        if self.disable_save_load || self.friendly.changed.is_empty() {
            return;
        }
        let name = world.names_mut().intern(TIME);
        let ty = world.names_mut().intern("DoubleProperty");
        for id in std::mem::take(&mut self.friendly.changed) {
            if world.objects().is_active(id)
                && let Some(time) = self.last_in_ally_range_time(id)
            {
                world.objects_mut().set_property(
                    id,
                    TaggedProp {
                        name,
                        ty,
                        index: 0,
                        size: 8,
                        tag: TaggedTag::None,
                        value: time.to_le_bytes().to_vec(),
                    },
                );
            }
        }
    }
}

#[cfg(test)]
mod tests;
