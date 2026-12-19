//! Schema-driven generic replicated-property sync from a live [`World`] object onto a
//! [`DedicatedNetServer`] actor or subobject.
//!
//! Instead of hand-writing `set_actor_property` calls for each replicated class, this module
//! walks the target's registered [`RepLayout`] properties and reads matching tagged properties
//! from the world object (`world.objects()`), converting each World value to a [`PropValue`]
//! according to the layout's PDB-derived [`PropType`]. Cooked CDO defaults can be overlaid first
//! so a class's default map, save overrides, and live mutations all flow through one engine.

use std::collections::HashMap;

use ark_server_net::bitstream::{NetName, Rotator, Vec3};
use ark_server_net::netguid::NetworkGuid;
use ark_server_net::replayout::{PropType, PropValue, RepProperty, RepLayout};
use ark_server_net::server::DedicatedNetServer;
use ark_world::store::{PackedProperty, SavedObjRef};
use ark_world::{ObjectId, World};
use crate::cdo_compiler::CdoRegistry;
use ue_archive::Reader;
use ue_archive::tagged::Tag;

/// Overlay of cooked Class Default Object values keyed by replicated property name (for
/// static arrays, index 0 uses the base name and later indices use `Name[i]`, matching layouts).
pub type ReplicatedDefaults = HashMap<String, PropValue>;

/// Indexed references are loaded in save order but actors enter replication
/// in distance order. Keep only actual links, never a second actor snapshot.
#[derive(Default)]
pub(crate) struct SavedActorRefs(Vec<SavedLink>);

struct SavedLink {
    owner: NetworkGuid,
    field: String,
    target: ObjectId,
    previous: NetworkGuid,
}

impl SavedActorRefs {
    pub(crate) fn track(
        &mut self,
        net: &DedicatedNetServer,
        world: &World,
        id: ObjectId,
        owner: NetworkGuid,
        aliases: &HashMap<ObjectId, ObjectId>,
    ) {
        let Some(actor) = net.actors.get(&owner) else { return };
        let Some(layout) = net.layouts.get(&actor.class_name) else { return };
        for prop in &layout.properties {
            if !matches!(prop.ty, PropType::Object) { continue; }
            let (name, index) = split_array_name(&prop.name);
            let Some(p) = world.objects().find_property(id, world.names(), name, index.unwrap_or(prop.array_index) as i32) else { continue };
            let Some(SavedObjRef::Index(i)) = decode_obj_ref(world, world.objects().property_bytes(&p)) else { continue };
            let Some(target) = world.objects().resolve_save_index(i) else { continue };
            let Some(&PropValue::Object(previous)) = layout.get_by_name(&actor.properties, &prop.name) else { continue };
            self.0.push(SavedLink {
                owner, field: prop.name.clone(), target: aliases.get(&target).copied().unwrap_or(target), previous,
            });
        }
    }

    pub(crate) fn refresh(&mut self, net: &mut DedicatedNetServer, guids: &HashMap<ObjectId, NetworkGuid>) {
        self.0.retain_mut(|link| {
            let Some(actor) = net.actors.get(&link.owner) else { return false };
            let Some(layout) = net.layouts.get(&actor.class_name) else { return false };
            // A live mutation supersedes a saved attachment permanently.
            if layout.get_by_name(&actor.properties, &link.field) != Some(&PropValue::Object(link.previous)) {
                return false;
            }
            let target = guids.get(&link.target).copied().unwrap_or(NetworkGuid::INVALID);
            if target != link.previous {
                net.set_actor_property(link.owner, &link.field, PropValue::Object(target));
                link.previous = target;
            }
            true
        });
    }
}

/// AShooterCharacter and APrimalDinoCharacter copy the saved actor's creation
/// clock in BeginPlay. It is independent of last ally contact and join time.
/// Fresh pawns keep the spawn path's clock if no saved creation time exists.
pub(crate) fn seed_upload_time(
    net: &mut DedicatedNetServer,
    world: &World,
    id: ObjectId,
    guid: NetworkGuid,
) {
    let Some(actor) = net.actors.get(&guid) else { return };
    if actor.class_name != "ShooterCharacter" && net.dino_prevents_upload(guid) != Some(false) {
        return;
    }
    let Some(p) = world.objects().find_property(id, world.names(), "OriginalCreationTime", 0) else {
        return;
    };
    if world.names().resolve(p.ty) != "DoubleProperty" {
        return;
    }
    if let Ok(bytes) = world.objects().property_bytes(&p).try_into() {
        let time = f64::from_le_bytes(bytes);
        if time.is_finite() {
            net.set_actor_property(guid, "UploadEarliestValidTime", PropValue::Double(time));
        }
    }
}

/// Syncs one world object's properties onto a replicated actor using its registered schema.
pub fn sync_world_object_to_actor(
    net: &mut DedicatedNetServer,
    world: &World,
    obj_id: ObjectId,
    actor_guid: NetworkGuid,
    world_to_guid: &HashMap<ObjectId, NetworkGuid>,
) -> usize {
    sync_world_object_to_actor_with_defaults(net, world, obj_id, actor_guid, world_to_guid, &ReplicatedDefaults::new())
}

/// Same as [`sync_world_object_to_actor`], overlaying cooked CDO defaults before live World
/// properties (the World property wins when both exist).
pub fn sync_world_object_to_actor_with_defaults(
    net: &mut DedicatedNetServer,
    world: &World,
    obj_id: ObjectId,
    actor_guid: NetworkGuid,
    world_to_guid: &HashMap<ObjectId, NetworkGuid>,
    defaults: &ReplicatedDefaults,
) -> usize {
    let Some(actor) = net.actors.get(&actor_guid) else { return 0 };
    let class_name = actor.class_name.clone();
    let Some(layout) = net.layouts.get(&class_name) else { return 0 };
    let updates = collect_updates(layout, world, obj_id, world_to_guid, defaults);
    let mut written = 0;
    for (name, value) in updates {
        if net.set_actor_property(actor_guid, &name, value) {
            written += 1;
        }
    }
    written
}

/// Syncs a dino actor and its optional character-status subobject from live World objects.
pub fn sync_dino_and_status_from_world(
    net: &mut DedicatedNetServer,
    world: &World,
    dino_obj: ObjectId,
    dino_guid: NetworkGuid,
    status_obj: Option<ObjectId>,
    status_guid: Option<NetworkGuid>,
    world_to_guid: &HashMap<ObjectId, NetworkGuid>,
) -> usize {
    let mut written =
        sync_world_object_to_actor(net, world, dino_obj, dino_guid, world_to_guid);
    if let (Some(status_obj), Some(status_guid)) = (status_obj, status_guid) {
        written += sync_world_object_to_subobject(
            net,
            world,
            status_obj,
            dino_guid,
            status_guid,
            world_to_guid,
        );
    }
    written
}

/// Syncs a dropped-item actor from its live World object.
pub fn sync_dropped_item_from_world(
    net: &mut DedicatedNetServer,
    world: &World,
    obj: ObjectId,
    guid: NetworkGuid,
    world_to_guid: &HashMap<ObjectId, NetworkGuid>,
) -> usize {
    sync_world_object_to_actor(net, world, obj, guid, world_to_guid)
}

/// Syncs a structure actor, overlaying cooked `CompiledStructureCdo` defaults before live
/// World properties (world values win when both exist).
pub fn sync_structure_with_cdo_defaults(
    net: &mut DedicatedNetServer,
    world: &World,
    cdo: &CdoRegistry,
    obj: ObjectId,
    guid: NetworkGuid,
    world_to_guid: &HashMap<ObjectId, NetworkGuid>,
) -> usize {
    let class_name = world
        .objects()
        .class_of(obj)
        .map(|c| world.names().resolve(c).to_string())
        .or_else(|| net.actors.get(&guid).map(|a| a.class_name.clone()))
        .unwrap_or_default();
    let facts = cdo.compile_structure_or_fallback(&class_name);
    let mut defaults = ReplicatedDefaults::new();
    defaults.insert("bIsLocked".into(), PropValue::Bool(facts.locked_by_default));
    // CurrentPinCode is private. A saved flag wins over an inferred flag.
    if crate::live_world_sync::saved_pin(world, obj).is_some() {
        defaults.insert("bIsPinLocked".into(), PropValue::Bool(true));
    }
    if let Some(max_health) = facts.max_health {
        defaults.insert("MaxHealth".to_string(), PropValue::Float(max_health));
        defaults.insert("ReplicatedHealth".to_string(), PropValue::Float(max_health));
    }
    defaults.insert(
        "bIsFoundation".to_string(),
        PropValue::Bool(facts.is_foundation_flag || facts.is_foundation()),
    );
    if let Some(max_items) = facts.max_inventory_items {
        defaults.insert("MaxItemCount".to_string(), PropValue::Int32(max_items));
    }
    sync_world_object_to_actor_with_defaults(
        net,
        world,
        obj,
        guid,
        world_to_guid,
        &defaults,
    )
}

/// Syncs one world object's properties onto a replicated subobject on `actor_guid`.
pub fn sync_world_object_to_subobject(
    net: &mut DedicatedNetServer,
    world: &World,
    obj_id: ObjectId,
    actor_guid: NetworkGuid,
    subobject_guid: NetworkGuid,
    world_to_guid: &HashMap<ObjectId, NetworkGuid>,
) -> usize {
    sync_world_object_to_subobject_with_defaults(
        net,
        world,
        obj_id,
        actor_guid,
        subobject_guid,
        world_to_guid,
        &ReplicatedDefaults::new(),
    )
}

/// Same as [`sync_world_object_to_subobject`], overlaying cooked CDO defaults before live World properties.
pub fn sync_world_object_to_subobject_with_defaults(
    net: &mut DedicatedNetServer,
    world: &World,
    obj_id: ObjectId,
    actor_guid: NetworkGuid,
    subobject_guid: NetworkGuid,
    world_to_guid: &HashMap<ObjectId, NetworkGuid>,
    defaults: &ReplicatedDefaults,
) -> usize {
    let Some(actor) = net.actors.get(&actor_guid) else { return 0 };
    let Some(sub) = actor.subobjects.iter().find(|s| s.guid == subobject_guid) else { return 0 };
    let class_name = sub.class_name.clone();
    let Some(layout) = net.layouts.get(&class_name) else { return 0 };
    let updates = collect_updates(layout, world, obj_id, world_to_guid, defaults);
    let mut written = 0;
    for (name, value) in updates {
        if net.set_subobject_property(actor_guid, subobject_guid, &name, value) {
            written += 1;
        }
    }
    written
}

fn collect_updates(
    layout: &RepLayout,
    world: &World,
    obj_id: ObjectId,
    world_to_guid: &HashMap<ObjectId, NetworkGuid>,
    defaults: &ReplicatedDefaults,
) -> Vec<(String, PropValue)> {
    let mut updates = Vec::new();
    for prop in &layout.properties {
        if let Some(value) = resolve_property(world, obj_id, prop, world_to_guid, defaults) {
            updates.push((prop.name.clone(), value));
        }
    }
    updates
}

fn split_array_name(name: &str) -> (&str, Option<u32>) {
    if let Some(open) = name.rfind('[')
        && name.ends_with(']')
        && let Ok(index) = name[open + 1..name.len() - 1].parse::<u32>()
    {
        return (&name[..open], Some(index));
    }
    (name, None)
}

fn resolve_property(
    world: &World,
    obj_id: ObjectId,
    prop: &RepProperty,
    world_to_guid: &HashMap<ObjectId, NetworkGuid>,
    defaults: &ReplicatedDefaults,
) -> Option<PropValue> {
    let (base, suffix_index) = split_array_name(&prop.name);
    if base.eq_ignore_ascii_case("CurrentPinCode") {
        return None;
    }
    let array_index = suffix_index.unwrap_or(prop.array_index);
    let default = defaults.get(&prop.name).or_else(|| {
        if array_index == 0 {
            defaults.get(base)
        } else {
            None
        }
    });
    let packed = world
        .objects()
        .find_property(obj_id, world.names(), base, array_index as i32);
    let from_world = packed.and_then(|p| decode_packed_property(world, &p, &prop.ty, world_to_guid));
    from_world.or_else(|| default.cloned())
}

fn decode_packed_property(
    world: &World,
    packed: &PackedProperty,
    ty: &PropType,
    world_to_guid: &HashMap<ObjectId, NetworkGuid>,
) -> Option<PropValue> {
    if matches!(ty, PropType::Bool) {
        return match packed.tag {
            Tag::Bool(v) => Some(PropValue::Bool(v != 0)),
            _ => world.objects().property_bytes(packed).first().map(|&b| PropValue::Bool(b != 0)),
        };
    }
    let bytes = world.objects().property_bytes(packed);
    decode_value_bytes(world, bytes, ty, world_to_guid)
}

fn decode_value_bytes(
    world: &World,
    bytes: &[u8],
    ty: &PropType,
    world_to_guid: &HashMap<ObjectId, NetworkGuid>,
) -> Option<PropValue> {
    match ty {
        PropType::Bool => bytes.first().map(|&b| PropValue::Bool(b != 0)),
        PropType::Byte | PropType::Enum { .. } => decode_byte(bytes).map(PropValue::Byte),
        PropType::Int8 => bytes.first().map(|&b| PropValue::Int8(b as i8)),
        PropType::Int16 => read_le::<2>(bytes).map(|b| PropValue::Int16(i16::from_le_bytes(b))),
        PropType::Int32 => read_le::<4>(bytes).map(|b| PropValue::Int32(i32::from_le_bytes(b))),
        PropType::Int64 => read_le::<8>(bytes).map(|b| PropValue::Int64(i64::from_le_bytes(b))),
        PropType::UInt16 => read_le::<2>(bytes).map(|b| PropValue::UInt16(u16::from_le_bytes(b))),
        PropType::UInt32 => read_le::<4>(bytes).map(|b| PropValue::UInt32(u32::from_le_bytes(b))),
        PropType::UInt64 => read_le::<8>(bytes).map(|b| PropValue::UInt64(u64::from_le_bytes(b))),
        PropType::Float => read_le::<4>(bytes).map(|b| PropValue::Float(f32::from_le_bytes(b))),
        PropType::Double => read_le::<8>(bytes).map(|b| PropValue::Double(f64::from_le_bytes(b))),
        PropType::Str => {
            let mut r = Reader::new(bytes);
            r.string().ok().map(|s| PropValue::Str(s.to_string_lossy()))
        }
        PropType::Name => {
            let mut r = Reader::new(bytes);
            let name_ref = r.name().ok()?;
            let base = world
                .names()
                .raw(name_ref)
                .map(|s| s.to_string_lossy())
                .unwrap_or_else(|| world.names().resolve(name_ref));
            Some(PropValue::Name(NetName::Dynamic { name: base, number: name_ref.instance }))
        }
        PropType::Object => {
            let saved = decode_obj_ref(world, bytes)?;
            Some(PropValue::Object(resolve_obj_guid(world, world_to_guid, saved)))
        }
        PropType::Vector | PropType::QuantizeVector(_) | PropType::NormalVector => {
            (bytes.len() >= 12).then(|| {
                let x = f32::from_le_bytes(bytes[0..4].try_into().unwrap());
                let y = f32::from_le_bytes(bytes[4..8].try_into().unwrap());
                let z = f32::from_le_bytes(bytes[8..12].try_into().unwrap());
                PropValue::Vector(Vec3::new(x, y, z))
            })
        }
        PropType::Vector2D => (bytes.len() >= 8).then(|| {
            let x = f32::from_le_bytes(bytes[0..4].try_into().unwrap());
            let y = f32::from_le_bytes(bytes[4..8].try_into().unwrap());
            PropValue::Vector2D(x, y)
        }),
        PropType::Rotator { .. } | PropType::RotatorSmartPitch => (bytes.len() >= 12).then(|| {
            let pitch = f32::from_le_bytes(bytes[0..4].try_into().unwrap());
            let yaw = f32::from_le_bytes(bytes[4..8].try_into().unwrap());
            let roll = f32::from_le_bytes(bytes[8..12].try_into().unwrap());
            PropValue::Rotator(Rotator::new(pitch, yaw, roll))
        }),
        PropType::Struct { fields, .. } => decode_struct_bytes(world, bytes, fields, world_to_guid),
        PropType::DynamicArray(inner) => decode_array_bytes(world, bytes, inner, world_to_guid),
        _ => None,
    }
}

fn decode_byte(bytes: &[u8]) -> Option<u8> {
    match bytes.len() {
        1 => Some(bytes[0]),
        2 => Some(u16::from_le_bytes([bytes[0], bytes[1]]) as u8),
        4 => Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as u8),
        8 => Some(u64::from_le_bytes(bytes[..8].try_into().ok()?) as u8),
        _ => None,
    }
}

fn read_le<const N: usize>(bytes: &[u8]) -> Option<[u8; N]> {
    bytes.get(..N)?.try_into().ok()
}

fn decode_obj_ref(world: &World, bytes: &[u8]) -> Option<SavedObjRef> {
    if bytes.len() == 4 {
        let idx = i32::from_le_bytes(bytes.try_into().ok()?);
        return Some(SavedObjRef::Index(idx));
    }
    let mut r = Reader::new(bytes);
    match r.i32().ok()? {
        0 => r.i32().ok().map(SavedObjRef::Index),
        1 => r.name().ok().map(|n| SavedObjRef::Path(world.names().resolve(n))),
        _ => None,
    }
}

fn resolve_obj_guid(
    world: &World,
    world_to_guid: &HashMap<ObjectId, NetworkGuid>,
    saved: SavedObjRef,
) -> NetworkGuid {
    match saved {
        SavedObjRef::Index(idx) => {
            if idx >= 0 {
                if let Some(oid) = world.objects().resolve_save_index(idx) {
                    return world_to_guid.get(&oid).copied().unwrap_or(NetworkGuid::INVALID);
                }
                if let Some((_, &guid)) =
                    world_to_guid.iter().find(|(oid, _)| oid.index == idx as u32)
                {
                    return guid;
                }
            }
            NetworkGuid::INVALID
        }
        SavedObjRef::Path(path) => world_to_guid
            .iter()
            .find_map(|(oid, guid)| {
                let full = world.objects().full_name(*oid, world.names())?;
                (full == path || full.ends_with(&path) || path.ends_with(full.as_str())).then_some(*guid)
            })
            .unwrap_or(NetworkGuid::INVALID),
    }
}

fn fixed_byte_len(ty: &PropType) -> Option<usize> {
    Some(match ty {
        PropType::Byte | PropType::Enum { .. } | PropType::Int8 => 1,
        PropType::Int16 | PropType::UInt16 => 2,
        PropType::Int32 | PropType::UInt32 | PropType::Float => 4,
        PropType::Int64 | PropType::UInt64 | PropType::Double => 8,
        PropType::Name => 8,
        PropType::Object => 4,
        PropType::Vector | PropType::QuantizeVector(_) | PropType::NormalVector => 12,
        PropType::Vector2D => 8,
        PropType::Rotator { .. } | PropType::RotatorSmartPitch => 12,
        PropType::Struct { fields, .. } => {
            let mut total = 0usize;
            for (_, fty) in fields {
                total = total.checked_add(fixed_byte_len(fty)?)?;
            }
            total
        }
        _ => return None,
    })
}

fn decode_struct_bytes(
    world: &World,
    bytes: &[u8],
    fields: &[(String, PropType)],
    world_to_guid: &HashMap<ObjectId, NetworkGuid>,
) -> Option<PropValue> {
    let mut offset = 0usize;
    let mut values = Vec::with_capacity(fields.len());
    for (_, fty) in fields {
        let len = fixed_byte_len(fty)?;
        let slice = bytes.get(offset..offset + len)?;
        values.push(decode_value_bytes(world, slice, fty, world_to_guid)?);
        offset += len;
    }
    (offset == bytes.len()).then_some(PropValue::Struct(values))
}

fn decode_array_bytes(
    world: &World,
    bytes: &[u8],
    inner: &PropType,
    world_to_guid: &HashMap<ObjectId, NetworkGuid>,
) -> Option<PropValue> {
    let len_len = 4usize;
    if bytes.len() < len_len {
        return None;
    }
    let count = i32::from_le_bytes(bytes[..4].try_into().ok()?);
    if count < 0 {
        return None;
    }
    let elem_len = fixed_byte_len(inner)?;
    let count = count as usize;
    let total = len_len.checked_add(count.checked_mul(elem_len)?)?;
    if total != bytes.len() {
        return None;
    }
    let mut values = Vec::with_capacity(count);
    let mut offset = len_len;
    for _ in 0..count {
        let slice = &bytes[offset..offset + elem_len];
        values.push(decode_value_bytes(world, slice, inner, world_to_guid)?);
        offset += elem_len;
    }
    Some(PropValue::Array(values))
}
