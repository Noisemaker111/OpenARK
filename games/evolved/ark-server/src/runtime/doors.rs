//! APrimalStructureDoor::TryMultiUse (0x98eef5) handles index 500 separately
//! from container activation. A door has no fuel or bContainerActivated state.
use super::{NetworkGuid, NetworkRuntime, ObjectId, PropValue, World, solo_targeting_team};
use crate::gameplay_world::GameplayWorld;
use ark_gameplay::structures::{PlayerId, Structure, TribeRegistry};
use ark_gameplay::structures_full::can_activate;

// TryMultiUse 0x98ef45..0x98f805. Forced inward wins. Otherwise compare
// the direction from the pawn to the door with the door's forward vector.
fn open_state(world: &World, gameplay: &GameplayWorld, connection: u32, door: &Structure, oid: ObjectId) -> i8 {
    let defaults = gameplay.cdos.compile_structure_or_fallback(&door.class_name);
    if world
        .objects()
        .get_bool(oid, world.names(), "bForceDoorOpenIn")
        .unwrap_or(defaults.force_door_open_in)
    {
        return 1;
    }
    if world
        .objects()
        .get_bool(oid, world.names(), "bForceDoorOpenOut")
        .unwrap_or(defaults.force_door_open_out)
    {
        return 2;
    }
    let Some(pawn) = gameplay.players.get(&connection) else {
        return 2;
    };
    let pos = pawn.movement.location;
    let dx = door.location.x - pos.x;
    let dy = door.location.y - pos.y;
    let dz = door.location.z - pos.z;
    let (sp, cp) = door.rotation.pitch.to_radians().sin_cos();
    let (sy, cy) = door.rotation.yaw.to_radians().sin_cos();
    // SafeNormal returns zero for coincident positions. Otherwise the
    // positive length divisor leaves the sign of the dot product intact.
    if dx * dx + dy * dy + dz * dz >= 1e-8 && dx * (cp * cy) + dy * (cp * sy) + dz * sp > 0.0 {
        1
    } else {
        2
    }
}

// CanOpen (0x98fb20) bypasses team/rank checks for an unlocked door.
// AllowStructureAccess (0x990a40) checks tribe ownership for admin-only doors.
fn can_open(tribes: &TribeRegistry, player: PlayerId, door: &Structure, locked: bool, admin_only: bool) -> bool {
    if !locked {
        return true;
    }
    if let Some(team) = tribes.tribe_of(player) {
        if team != door.targeting_team
            || (admin_only && !tribes.tribes.get(&team).is_some_and(|t| t.owner_id == player))
        {
            return false;
        }
        can_activate(tribes, player, door, None)
    } else {
        player != 0 && door.targeting_team == solo_targeting_team(player)
    }
}

pub(super) fn toggle(
    net: &mut NetworkRuntime,
    world: &mut World,
    gameplay: &GameplayWorld,
    connection: u32,
    guid: NetworkGuid,
    oid: ObjectId,
    now: f64,
) {
    let Some(actor) = net.udp.net.actors.get(&guid) else {
        return;
    };
    if actor.class_name != "PrimalStructureDoor" {
        return;
    }
    let Some(&player) = net.live.survivor_ids.get(&connection) else {
        return;
    };
    let Some((&sid, _)) = net.live.structure_world_ids.iter().find(|(_, id)| **id == oid) else {
        return;
    };
    let Some(door) = net.live.structure_world.structures.get(&sid) else {
        return;
    };
    let locked = net.live.structure_locked.get(&sid).copied().unwrap_or(true);
    let admin_only = world
        .objects()
        .get_bool(oid, world.names(), "bAdminOnlyAccess")
        .unwrap_or(false);
    if !can_open(&net.live.tribes, player, door, locked, admin_only) {
        return;
    }
    let current = world.objects().get_i8(oid, world.names(), "DoorOpenState").unwrap_or(0);
    let next = if current == 0 {
        open_state(world, gameplay, connection, door, oid)
    } else {
        0
    };
    let name = world.names_mut().intern("DoorOpenState");
    let ty = world.names_mut().intern("Int8Property");
    world.objects_mut().set_property(
        oid,
        ue_archive::tagged::Property {
            name,
            ty,
            size: 1,
            index: 0,
            tag: ue_archive::tagged::Tag::None,
            value: vec![next as u8],
        },
    );
    net.udp
        .net
        .set_actor_property(guid, "DoorOpenState", PropValue::Int8(next));
    let _ = net.udp.net.replicate_actor_for_client(connection, guid, now);
}
