use super::*;

/// Walks the Blueprint class inheritance chain on `host` looking for the first matching function name.
pub fn find_bp_class_function(
    host: &ArkNativeHost,
    class_name: &str,
    candidates: &[&str],
) -> Option<(String, Rc<CompiledFunction>)> {
    let mut cur = Some(class_name.to_ascii_lowercase());
    for _ in 0..64 {
        let cls_key = cur?;
        let def = host.memory.classes.get(&cls_key)?;
        for &cand in candidates {
            if let Some(f) = def.functions.get(cand) {
                return Some((f.name.clone(), Rc::clone(f)));
            }
        }
        cur = def.super_class.as_ref().map(|s| s.to_ascii_lowercase());
    }
    None
}

pub(super) fn build_default_bp_args(func: &CompiledFunction) -> Vec<VmValue> {
    func.params
        .iter()
        .filter(|p| p.is_parm() && !p.is_return())
        .map(|p| match p.prop_class.as_str() {
            "BoolProperty" => VmValue::Bool(false),
            "ByteProperty" => VmValue::Byte(0),
            "IntProperty" | "Int8Property" | "Int16Property" | "UInt16Property" | "UInt32Property" => {
                VmValue::Int(0)
            }
            "Int64Property" | "UInt64Property" => VmValue::Int64(0),
            "FloatProperty" => VmValue::Float(0.0),
            "DoubleProperty" => VmValue::Double(0.0),
            "StrProperty" => VmValue::Str(String::new()),
            "NameProperty" => VmValue::Name("None".into()),
            "ArrayProperty" => VmValue::Array(Vec::new()),
            "ObjectProperty" | "WeakObjectProperty" => VmValue::Object(None),
            "ClassProperty" => VmValue::Class(None),
            _ => VmValue::None,
        })
        .collect()
}

#[test]
pub(super) fn saved_structure_ids_survive_missing_and_duplicate_neighbors() {
    let mut world = World::new();
    let ids: Vec<_> = (0..4).map(|_| world.spawn_actor("Floor_Wood_C", [0.0; 6])).collect();
    for (index, value) in [(1, 1), (2, 1), (3, 3_900_000_001)] {
        set_world_u32_prop(&mut world, ids[index], "StructureID", value);
    }
    let (keys, aliases) = crate::live_world_sync::structure_ids(&world, &ids);
    assert!(aliases.is_empty(), "shared positions are not duplicate identities");
    assert_eq!(keys[&ids[1]], 1);
    assert_eq!(keys[&ids[3]], 3_900_000_001);
    assert_eq!(keys.values().collect::<HashSet<_>>().len(), 4);
    assert!(!keys.values().any(|&id| id == 0));
}

pub(super) fn set_world_u32_prop(world: &mut World, id: ObjectId, prop_name: &str, value: u32) {
    let name = world.names_mut().intern(prop_name);
    let ty = world.names_mut().intern("UInt32Property");
    let _ = world.objects_mut().set_property(
        id,
        TaggedProp {
            name,
            ty,
            size: 4,
            index: 0,
            tag: TaggedTag::None,
            value: value.to_le_bytes().to_vec(),
        },
    );
}

/// Reads an integer property as `u64` regardless of its saved width (`u64`/`i64` 8-byte or
/// `u32`/`i32` 4-byte storage), sign-extending 4-byte and 8-byte signed values.
pub(super) fn prop_u64_value(world: &World, id: ObjectId, prop_name: &str) -> Option<u64> {
    let p = world.objects().find_property(id, world.names(), prop_name, 0)?;
    let b = world.objects().property_bytes(&p);
    match b.len() {
        8 => Some(i64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]) as u64),
        4 => Some(i64::from(i32::from_le_bytes([b[0], b[1], b[2], b[3]])) as u64),
        _ => None,
    }
}

/// True when integer property `prop_name` on `id` equals `target` under any saved width.
pub(super) fn prop_u64_matches(world: &World, id: ObjectId, prop_name: &str, target: u64) -> bool {
    let Some(p) = world.objects().find_property(id, world.names(), prop_name, 0) else {
        return false;
    };
    let b = world.objects().property_bytes(&p);
    match b.len() {
        8 => {
            let raw = [b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]];
            u64::from_le_bytes(raw) == target || i64::from_le_bytes(raw) as u64 == target
        }
        4 => {
            let raw = [b[0], b[1], b[2], b[3]];
            u64::from(u32::from_le_bytes(raw)) == target
                || i64::from(i32::from_le_bytes(raw)) as u64 == target
        }
        _ => false,
    }
}

/// Reads an integer property as `i32` regardless of its saved width (`i32` 4-byte or
/// `i64` 8-byte storage), returning `None` for non-integer widths.
pub(super) fn world_i32_value(world: &World, id: ObjectId, prop_name: &str) -> Option<i32> {
    let p = world.objects().find_property(id, world.names(), prop_name, 0)?;
    let b = world.objects().property_bytes(&p);
    match b.len() {
        4 => Some(i32::from_le_bytes([b[0], b[1], b[2], b[3]])),
        8 => i32::try_from(i64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])).ok(),
        _ => None,
    }
}

/// Resolves a saved object reference to a live `ObjectId`: `Index` goes through
/// `resolve_save_index` first (real `.ark` loads), falling back to the direct
/// runtime index (in-memory synthetic saves); `Path` matches by full object name.
pub(super) fn resolve_obj_ref_to_id(world: &World, r: &SavedObjRef) -> Option<ObjectId> {
    match r {
        SavedObjRef::Index(idx) if *idx >= 0 => world
            .objects()
            .resolve_save_index(*idx)
            .or_else(|| {
                let direct = ObjectId {
                    index: *idx as u32,
                    generation: 0,
                };
                world.objects().is_active(direct).then_some(direct)
            }),
        SavedObjRef::Path(path) => world
            .objects()
            .iter_ids()
            .find(|&id| {
                world.objects().is_active(id)
                    && world
                        .objects()
                        .full_name(id, world.names())
                        .is_some_and(|full| full == *path || path.ends_with(&full) || full.ends_with(path.as_str()))
            }),
        _ => None,
    }
}

/// True when two saved object references denote the same object (equal indices/paths,
/// or both resolving to the same live id).
pub(super) fn obj_refs_match(world: &World, a: &SavedObjRef, b: &SavedObjRef) -> bool {
    match (a, b) {
        (SavedObjRef::Index(x), SavedObjRef::Index(y)) if x == y => true,
        (SavedObjRef::Path(x), SavedObjRef::Path(y)) if x == y => true,
        _ => match (resolve_obj_ref_to_id(world, a), resolve_obj_ref_to_id(world, b)) {
            (Some(x), Some(y)) => x.index == y.index,
            _ => false,
        },
    }
}

/// Resolves a pawn's saved status component: the `MyCharacterStatusComponent`
/// object reference first, then any status-component child by outer chain.
pub(super) fn resolve_saved_status_component(world: &World, pawn_id: ObjectId) -> Option<ObjectId> {
    if let Some(r) = world
        .objects()
        .get_obj_ref(pawn_id, world.names(), "MyCharacterStatusComponent")
        && let Some(id) = resolve_obj_ref_to_id(world, &r)
        && world.objects().is_active(id)
    {
        return Some(id);
    }
    for child in world.objects().children_of(pawn_id) {
        if !world.objects().is_active(child) {
            continue;
        }
        let is_status = world.objects().kind_of(child) == Some(ObjectKind::DinoStatus)
            || world
                .objects()
                .class_of(child)
                .is_some_and(|c| crate::cdo_compiler::is_status_component_class_name(&world.names().resolve(c)));
        if is_status {
            return Some(child);
        }
    }
    None
}

/// Stock default pawn `BodyColors[0..3]` when the save omits them.
pub(super) fn default_body_colors() -> [[f32; 4]; 3] {
    [
        [0.65, 0.55, 0.48, 1.0],
        [0.325, 0.182, 0.128, 1.0],
        [0.0, 1.0, 0.0, 1.0],
    ]
}

/// Reads saved pawn `BodyColors[0..3]` (16-byte `LinearColor` per slot), defaulting
/// each missing/non-finite slot to the stock colors.
pub(super) fn read_body_colors(world: &World, pawn_id: ObjectId) -> [[f32; 4]; 3] {
    let mut colors = default_body_colors();
    for (i, slot) in colors.iter_mut().enumerate() {
        let Some(p) = world
            .objects()
            .find_property(pawn_id, world.names(), "BodyColors", i as i32)
        else {
            continue;
        };
        let b = world.objects().property_bytes(&p);
        if b.len() < 16 {
            continue;
        }
        let parsed = [
            f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            f32::from_le_bytes([b[4], b[5], b[6], b[7]]),
            f32::from_le_bytes([b[8], b[9], b[10], b[11]]),
            f32::from_le_bytes([b[12], b[13], b[14], b[15]]),
        ];
        if parsed.iter().all(|v| v.is_finite()) {
            *slot = parsed;
        }
    }
    colors
}

/// Reads `SpawnDayNumber`/`SpawnDayTime` from a `.arkprofile` (`MyData` direct or
/// nested persistent-stats struct), returning `(None, None)` when absent.
pub(super) fn profile_spawn_day(profile: &ArkProfile) -> (Option<i32>, Option<f32>) {
    fn scan(props: &StrProps, day: &mut Option<i32>, time: &mut Option<f32>) {
        if day.is_none() {
            *day = props.find("SpawnDayNumber").and_then(StrProperty::as_i32);
        }
        if time.is_none() {
            *time = props.find("SpawnDayTime").and_then(StrProperty::as_f32);
        }
        if (day.is_none() || time.is_none())
            && let Some(inner) = props
                .find("MyPersistentCharacterStats")
                .and_then(|p| p.as_struct_props().ok())
        {
            scan(&inner, day, time);
        }
    }
    let mut day = None;
    let mut time = None;
    if let Some(root) = profile.container.root() {
        scan(&root.properties, &mut day, &mut time);
        if (day.is_none() || time.is_none())
            && let Some(my_data) = root
                .properties
                .find("MyData")
                .and_then(|p| p.as_struct_props().ok())
        {
            scan(&my_data, &mut day, &mut time);
        }
    }
    (day, time)
}

/// True when a saved object reference (`Index` export slot or dotted object `Path`) resolves
/// to `target` in `world`.
pub(super) fn obj_ref_matches(world: &World, r: &SavedObjRef, target: ObjectId) -> bool {
    match r {
        SavedObjRef::Index(idx) => *idx >= 0 && world.objects().resolve_save_index(*idx)
            .map_or_else(|| target.index == *idx as u32, |resolved| resolved == target),
        SavedObjRef::Path(path) => world
            .objects()
            .full_name(target, world.names())
            .is_some_and(|full| full == *path || path.ends_with(&full) || full.ends_with(path.as_str())),
    }
}

pub(super) fn set_world_i32_prop(world: &mut World, id: ObjectId, prop_name: &str, value: i32) {
    let name = world.names_mut().intern(prop_name);
    let ty = world.names_mut().intern("IntProperty");
    let _ = world.objects_mut().set_property(
        id,
        TaggedProp {
            name,
            ty,
            size: 4,
            index: 0,
            tag: TaggedTag::None,
            value: value.to_le_bytes().to_vec(),
        },
    );
}

pub(super) fn set_world_u64_prop(world: &mut World, id: ObjectId, prop_name: &str, value: u64) {
    let name = world.names_mut().intern(prop_name);
    let ty = world.names_mut().intern("UInt64Property");
    let _ = world.objects_mut().set_property(
        id,
        TaggedProp {
            name,
            ty,
            size: 8,
            index: 0,
            tag: TaggedTag::None,
            value: value.to_le_bytes().to_vec(),
        },
    );
}

#[cfg(test)]
pub(super) fn set_world_i64_prop(world: &mut World, id: ObjectId, prop_name: &str, value: i64) {
    let name = world.names_mut().intern(prop_name);
    let ty = world.names_mut().intern("Int64Property");
    let _ = world.objects_mut().set_property(
        id,
        TaggedProp {
            name,
            ty,
            size: 8,
            index: 0,
            tag: TaggedTag::None,
            value: value.to_le_bytes().to_vec(),
        },
    );
}

pub(super) fn set_world_f32_prop(world: &mut World, id: ObjectId, prop_name: &str, value: f32) {
    let name = world.names_mut().intern(prop_name);
    let ty = world.names_mut().intern("FloatProperty");
    let _ = world.objects_mut().set_property(
        id,
        TaggedProp {
            name,
            ty,
            size: 4,
            index: 0,
            tag: TaggedTag::None,
            value: value.to_le_bytes().to_vec(),
        },
    );
}

pub(super) fn set_world_bool_prop(world: &mut World, id: ObjectId, prop_name: &str, value: bool) {
    let name = world.names_mut().intern(prop_name);
    let ty = world.names_mut().intern("BoolProperty");
    let _ = world.objects_mut().set_property(
        id,
        TaggedProp {
            name,
            ty,
            size: 0,
            index: 0,
            tag: TaggedTag::Bool(u8::from(value)),
            value: Vec::new(),
        },
    );
}

