//! ASE saves the equipped actor separately from its inventory item. The
//! pawn and item must point at the same actor across export index remapping.
use super::*;

fn link(world: &mut World, from: ObjectId, field: &str, to: ObjectId) {
    let name = world.names_mut().intern(field);
    let ty = world.names_mut().intern("ObjectProperty");
    // Stock ObjectProperty is a reference kind followed by the save index.
    world.objects_mut().set_property(
        from,
        TaggedProp {
            name,
            ty,
            size: 8,
            index: 0,
            tag: TaggedTag::None,
            value: [0_i32.to_le_bytes(), (to.index as i32).to_le_bytes()].concat(),
        },
    );
}

fn target(world: &World, from: ObjectId, field: &str) -> Option<ObjectId> {
    let r = world.objects().get_obj_ref(from, world.names(), field)?;
    resolve_obj_ref_to_id(world, &r).or_else(|| {
        // Newly spawned actors have no source save index until the next load.
        let SavedObjRef::Index(idx) = r else { return None };
        let idx = u32::try_from(idx).ok()?;
        world
            .objects()
            .iter_ids()
            .find(|id| id.index == idx && world.objects().is_active(*id))
    })
}

pub(super) fn persist(
    gameplay: &GameplayWorld,
    world: &mut World,
    cid: u32,
    pawn: ObjectId,
    loc: [f32; 6],
    held: Option<(ObjectId, &PrimalItem)>,
) {
    let current = target(world, pawn, "CurrentWeapon");
    let owned = current.filter(|&w| target(world, w, "MyPawn") == Some(pawn));
    let previous = owned.and_then(|w| {
        let id = target(world, w, "AssociatedPrimalItem")?;
        (target(world, id, "AssociatedWeapon") == Some(w)).then_some((w, id))
    });
    let selected = held.and_then(|(item_id, item)| {
        let weapon = if let Some((w, _)) = previous.filter(|&(_, id)| id == item_id) {
            w
        } else {
            let (_, class) = gameplay
                .cdos
                .compile_item(&item.class_name)
                .and_then(|c| c.weapon_template)
                .or_else(|| crate::net_bridge::canonical_weapon_template(&item.class_name))?;
            let w = world.spawn_actor(&class, loc);
            link(world, w, "Owner", pawn);
            link(world, w, "MyPawn", pawn);
            link(world, w, "AssociatedPrimalItem", item_id);
            link(world, item_id, "AssociatedWeapon", w);
            link(world, pawn, "CurrentWeapon", w);
            w
        };
        let reserve = gameplay.reserve_ammo_for_weapon(cid, &item.class_name);
        for (field, value) in [
            ("CurrentAmmo", reserve),
            ("CurrentAmmoInClip", item.weapon_clip_ammo.min(i32::MAX as u32) as i32),
        ] {
            if world.objects().get_i32(weapon, world.names(), field).unwrap_or(0) != value {
                set_world_i32_prop(world, weapon, field, value);
            }
        }
        Some(weapon)
    });
    // Only retire an actor whose two ownership links and reverse item
    // link were confirmed. Never delete an unknown object by a stale index.
    if let Some((old, item)) = previous
        && selected != Some(old)
    {
        link(world, item, "AssociatedWeapon", ObjectId::NONE);
        world.destroy(old);
    }
    if selected.is_none() && current.is_some() {
        link(world, pawn, "CurrentWeapon", ObjectId::NONE);
    }
}
