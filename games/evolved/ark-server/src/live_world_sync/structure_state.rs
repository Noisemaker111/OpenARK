//! Stock structures have separate saved object references, network IDs, bed IDs,
//! and private access state. Never substitute one of these for another.
use super::*;
use ark_server_net::server::DedicatedNetServer;

pub(crate) fn saved_pin(world: &World, oid: ObjectId) -> Option<i32> {
    let store = world.objects();
    let code = store.get_i32(oid, world.names(), "CurrentPinCode")?;
    // An explicit flag distinguishes a valid all-zero PIN from an unset code.
    store
        .get_bool(oid, world.names(), "bIsPinLocked")
        .unwrap_or(code != 0)
        .then_some(code)
}

// APrimalStructureBed::GetSpawnPointInfo (Windows server RVA 0x98a770).
// The biome volume is not the bed actor. Leave unresolved references null.
pub(super) fn spawn_point_info_value(live: &LiveDispatchers, sid: StructureId) -> Option<PropValue> {
    let bed = live.structures.beds.get(&sid)?;
    let point = live.structures.spawn_point_id(sid)?;
    if live.structures.bed_for_spawn_point(point) != Some(sid) {
        return None;
    }
    let location = live
        .structure_world
        .structures
        .get(&sid)
        .map_or(PropValue::Vector(ark_server_net::bitstream::Vec3::ZERO), |s| {
            pv_vec(s.location)
        });
    let mut value = stock_struct_default("SpawnPointInfo");
    set_struct_field(&mut value, 0, PropValue::Int32(point));
    set_struct_field(&mut value, 1, PropValue::Str(bed.name.clone()));
    set_struct_field(&mut value, 2, PropValue::Object(NetworkGuid::INVALID));
    set_struct_field(&mut value, 3, PropValue::Object(NetworkGuid::INVALID));
    set_struct_field(&mut value, 4, location);
    set_struct_field(&mut value, 5, PropValue::Double(bed.next_allowed_use_time));
    set_struct_field(
        &mut value,
        6,
        PropValue::Bool(bed.next_allowed_use_time < live.structures.bed_world_time),
    );
    Some(value)
}

// APrimalStructureItemContainer::RefreshFuelState (server RVA 0x9be2e0)
// publishes availability from template quantity independently of activation.
pub(super) fn replicate_fuel(
    net: &mut DedicatedNetServer,
    live: &LiveDispatchers,
    guids: &HashMap<ObjectId, NetworkGuid>,
) {
    for (sid, &units) in &live.structures.generator_fuel_stacks {
        if let Some(&guid) = live.structure_world_ids.get(sid).and_then(|oid| guids.get(oid)) {
            net.set_actor_property(guid, "bHasFuel", PropValue::Bool(units > 0));
        }
    }
}

pub(super) fn replicate_change(net: &mut NetworkRuntime, event: &StructureClientEvent) {
    let updates = sync_structure_change(&mut net.udp.net, &net.live, &net.world_to_net_guid, event);
    // LinkedStructuresID is initial-only. Already open actor channels receive
    // ClientUpdateLinkedStructures with the surviving actor's complete list.
    for (guid, links) in updates {
        let clients: Vec<_> = net
            .udp
            .net
            .clients
            .keys()
            .copied()
            .filter(|&cid| net.udp.net.is_actor_channel_open(cid, guid))
            .collect();
        for cid in clients {
            if let Err(error) = net.send_stock_client_rpc(
                cid,
                guid,
                "PrimalStructure",
                "ClientUpdateLinkedStructures",
                std::slice::from_ref(&links),
            ) {
                eprintln!("ClientUpdateLinkedStructures failed for connection {cid}: {error}");
            }
        }
    }
}

/// Update shared actor state even if the requesting client left before the reply.
/// Only the public PIN-lock bit can enter a replication layout.
fn sync_structure_change(
    net: &mut DedicatedNetServer,
    live: &LiveDispatchers,
    guids: &HashMap<ObjectId, NetworkGuid>,
    event: &StructureClientEvent,
) -> Vec<(NetworkGuid, PropValue)> {
    use StructureClientEvent::*;
    let mut set = |sid: StructureId, name: &str, value: PropValue| {
        if let Some(&guid) = live.structure_world_ids.get(&sid).and_then(|oid| guids.get(oid)) {
            net.set_actor_property(guid, name, value);
        }
    };
    match *event {
        PinSet { structure_id: sid } => {
            if let Some(s) = live.structure_world.structures.get(&sid) {
                set(sid, "bIsPinLocked", PropValue::Bool(s.is_pin_locked()));
            }
        }
        LockToggled { structure_id, locked } => set(structure_id, "bIsLocked", PropValue::Bool(locked)),
        ActivationToggled { structure_id: sid, .. } => {
            if let Some(&active) = live.structures.activated.get(&sid) {
                set(sid, "bContainerActivated", PropValue::Bool(active));
            }
            if let Some(s) = live.structure_world.structures.get(&sid) {
                set(
                    sid,
                    "TribeGroupStructureRank",
                    PropValue::Byte(s.tribe_group_structure_rank),
                );
                set(
                    sid,
                    "bUseTribeGroupStructureRank",
                    PropValue::Bool(s.use_tribe_group_rank),
                );
            }
        }
        Renamed { structure_id: sid, .. } => {
            if let Some(bed) = live.structures.beds.get(&sid) {
                set(sid, "BedName", PropValue::Str(bed.name.clone()));
            } else if let Some(name) = live.structures.box_names.get(&sid) {
                set(sid, "BoxName", PropValue::Str(name.clone()));
            }
        }
        _ => {}
    }
    if matches!(event, BedSpawnAllowed { .. } | FastTravelCompleted { .. }) {
        // Sleeping bag use can also change the cooldown on sibling beds.
        for (&sid, bed) in &live.structures.beds {
            set(sid, "NextAllowedUseTime", PropValue::Double(bed.next_allowed_use_time));
        }
    }
    let mut updates = Vec::new();
    if matches!(
        event,
        Placed { .. } | Demolished { .. } | PickedUp { .. } | BedSpawnAllowed { .. }
    ) {
        for (&sid, s) in &live.structure_world.structures {
            let Some(&guid) = live.structure_world_ids.get(&sid).and_then(|oid| guids.get(oid)) else {
                continue;
            };
            let Some(actor) = net.actors.get(&guid) else { continue };
            let Some(layout) = net.layouts.get(&actor.class_name) else {
                continue;
            };
            let Some(previous) = layout.get_by_name(&actor.properties, "LinkedStructuresID") else {
                continue;
            };
            let unchanged = matches!(previous, PropValue::Array(ids) if ids.len()==s.linked_structures.len()
                && ids.iter().zip(&s.linked_structures).all(|(v,&id)| *v==PropValue::UInt32(id)));
            if unchanged {
                continue;
            }
            let links = PropValue::Array(s.linked_structures.iter().copied().map(PropValue::UInt32).collect());
            if net.set_actor_property(guid, "LinkedStructuresID", links.clone()) {
                updates.push((guid, links));
            }
        }
    }
    updates
}

/// Flush just the changed tags. A lock toggle must not materialize defaults,
/// change an original owner, or overwrite state maintained by another system.
pub(super) fn write_changes(world: &mut World, live: &LiveDispatchers, oid: ObjectId, s: &Structure) -> bool {
    let sid = s.id;
    let base = live.baseline_structures.get(&sid);
    let mut changed = false;
    macro_rules! field {
        ($field:ident, $set:ident, $name:literal, $value:expr) => {
            if base.is_none_or(|b| b.$field != s.$field) {
                changed |= $set(world, oid, $name, $value);
            }
        };
    }
    if base.is_none() {
        changed |= set_u32(world, oid, "StructureID", sid);
        changed |= set_str(world, oid, "OriginalOwnerName", &s.owner_name);
    }
    field!(targeting_team, set_i32, "TargetingTeam", s.targeting_team);
    field!(owner_name, set_str, "OwnerName", &s.owner_name);
    field!(
        original_placer_player_id,
        set_u32,
        "OriginalPlacerPlayerID",
        s.original_placer_player_id as u32
    );
    field!(health, set_f32, "Health", s.health);
    field!(max_health, set_f32, "MaxHealth", s.max_health);
    field!(
        was_placement_snapped,
        set_bool,
        "bWasPlacementSnapped",
        s.was_placement_snapped
    );
    field!(
        use_tribe_group_rank,
        set_bool,
        "bUseTribeGroupStructureRank",
        s.use_tribe_group_rank
    );
    field!(
        tribe_group_structure_rank,
        set_u8,
        "TribeGroupStructureRank",
        s.tribe_group_structure_rank
    );
    field!(
        force_personal_ownership,
        set_bool,
        "bForcePersonalStructureOwnership",
        s.force_personal_ownership
    );
    if let Some(label) = live.structures.box_names.get(&sid)
        && live.structures.baseline_box_names.get(&sid) != Some(label)
    {
        changed |= set_str(world, oid, "BoxName", label);
    }
    if base.and_then(|b| b.pin_code) != s.pin_code {
        changed |= set_u32(world, oid, "CurrentPinCode", s.pin_code.unwrap_or_default() as u32);
        changed |= set_bool(world, oid, "bIsPinLocked", s.is_pin_locked());
    }
    let locked = live.structure_locked.get(&sid).copied().unwrap_or(false);
    if live.baseline_locked.get(&sid).copied().unwrap_or(false) != locked {
        changed |= set_bool(world, oid, "bIsLocked", locked);
    }
    if let Some(&units) = live.structures.generator_fuel_stacks.get(&sid)
        && live
            .structures
            .baseline_fuel
            .get(&sid)
            .is_some_and(|&old| (old > 0) != (units > 0))
    {
        changed |= set_bool(world, oid, "bHasFuel", units > 0);
    }
    if let Some(&active) = live.structures.activated.get(&sid)
        && live.baseline_activated.get(&sid) != Some(&active)
    {
        changed |= set_bool(world, oid, "bContainerActivated", active);
    }
    if base.is_some_and(|b| b.location != s.location || b.rotation != s.rotation) {
        let loc = s.location;
        let rot = s.rotation;
        world
            .objects_mut()
            .set_location(oid, [loc.x, loc.y, loc.z, rot.pitch, rot.yaw, rot.roll]);
        changed = true;
    }
    if let Some(bed) = live.structures.beds.get(&sid) {
        let old = live.baseline_beds.get(&sid);
        if old.is_none() {
            if let Some(point) = live.structures.spawn_point_id(sid) {
                changed |= set_i32(world, oid, "BedID", point);
            }
            if bed.destroy_after_use() {
                changed |= set_u32(world, oid, "LinkedPlayerID", bed.owner as u32);
            }
        }
        if old.is_none_or(|b| b.name != bed.name) {
            changed |= set_str(world, oid, "BedName", &bed.name);
        }
        if old.is_none_or(|b| b.next_allowed_use_time.to_bits() != bed.next_allowed_use_time.to_bits()) {
            changed |= set_f64(world, oid, "NextAllowedUseTime", bed.next_allowed_use_time);
        }
    }
    changed
}

// SaveLoader loads in save-index order and remaps those indices (or the slot
// index of a new object) during export. Keep unresolved slots byte-for-byte.
pub(super) fn write_links(
    world: &mut World,
    oid: ObjectId,
    before: &[StructureId],
    after: &[StructureId],
    live: &LiveDispatchers,
) -> bool {
    let objects = &live.structure_world_ids;
    let index = |sid: &StructureId| i32::try_from(objects.get(sid)?.index).ok();
    let matches = |sid: &StructureId, idx: i32| {
        index(sid) == Some(idx)
            || live
                .structures
                .save_aliases
                .get(sid)
                .is_some_and(|aliases| aliases.iter().any(|oid| i32::try_from(oid.index).ok() == Some(idx)))
    };
    let Some(new) = after.iter().map(index).collect::<Option<Vec<_>>>() else {
        return false;
    };
    let mut value = vec![0; 4];
    let mut slots = 0_i32;
    let mut previous = before.iter().peekable();
    let mut current = after.iter().zip(new);
    let append = |out: &mut Vec<u8>, i: i32| {
        out.extend(0_i32.to_le_bytes());
        out.extend(i.to_le_bytes());
    };
    if let Some(prop) = world.objects().find_property(oid, world.names(), "LinkedStructures", 0) {
        let parsed = visit_structure_links(world.objects().property_bytes(&prop), |idx, raw| {
            if let (Some(i), Some(&sid)) = (idx, previous.peek())
                && matches(sid, i)
            {
                previous.next();
                let Some((next_sid, next)) = current.next() else { return };
                if sid == next_sid {
                    value.extend(raw);
                } else {
                    append(&mut value, next);
                }
            } else {
                value.extend(raw);
            }
            slots += 1;
        });
        if parsed.is_none() || previous.next().is_some() {
            return false;
        }
    }
    for (_, i) in current {
        append(&mut value, i);
        slots += 1;
    }
    value[..4].copy_from_slice(&slots.to_le_bytes());
    let name = world.names_mut().intern("LinkedStructures");
    let ty = world.names_mut().intern("ArrayProperty");
    let tag = ue_archive::tagged::Tag::Array(world.names_mut().intern("ObjectProperty"));
    world.objects_mut().set_property(
        oid,
        ue_archive::tagged::Property {
            name,
            ty,
            tag,
            index: 0,
            size: value.len() as i32,
            value,
        },
    )
}

#[cfg(test)]
mod tests;
