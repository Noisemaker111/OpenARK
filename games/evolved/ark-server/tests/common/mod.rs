#![allow(dead_code)]

use ark_world::store::ObjectId;
use ark_world::World;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use ue_archive::tagged::{Property, Tag};

static TMP_COUNTER: AtomicU64 = AtomicU64::new(1);

pub fn temp_dir(prefix: &str, tag: &str) -> PathBuf {
    let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("{prefix}-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

pub fn set_prop(
    world: &mut World,
    id: ObjectId,
    name: &str,
    type_name: &str,
    index: i32,
    tag: Tag,
    value: Vec<u8>,
) {
    let prop_name = world.names_mut().intern(name);
    let ty = world.names_mut().intern(type_name);
    let size = i32::try_from(value.len()).expect("property value fits i32");
    let ok = world.objects_mut().set_property(
        id,
        Property {
            name: prop_name,
            ty,
            size,
            index,
            tag,
            value,
        },
    );
    assert!(ok, "set_property failed for {name}");
}

pub fn set_i32(world: &mut World, id: ObjectId, name: &str, value: i32) {
    set_prop(world, id, name, "IntProperty", 0, Tag::None, value.to_le_bytes().to_vec());
}

pub fn set_u32(world: &mut World, id: ObjectId, name: &str, value: u32) {
    set_prop(world, id, name, "UInt32Property", 0, Tag::None, value.to_le_bytes().to_vec());
}

pub fn set_u64(world: &mut World, id: ObjectId, name: &str, value: u64) {
    set_prop(world, id, name, "UInt64Property", 0, Tag::None, value.to_le_bytes().to_vec());
}

pub fn set_f32(world: &mut World, id: ObjectId, name: &str, value: f32) {
    set_prop(world, id, name, "FloatProperty", 0, Tag::None, value.to_le_bytes().to_vec());
}

pub fn set_byte(world: &mut World, id: ObjectId, name: &str, value: u8) {
    set_prop(world, id, name, "ByteProperty", 0, Tag::None, vec![value]);
}

pub fn set_bool(world: &mut World, id: ObjectId, name: &str, value: bool) {
    set_prop(world, id, name, "BoolProperty", 0, Tag::Bool(u8::from(value)), Vec::new());
}

pub fn set_str(world: &mut World, id: ObjectId, name: &str, value: &str) {
    let mut wr = ue_archive::Writer::default();
    wr.string(&ue_archive::ArkStr::new(value));
    set_prop(world, id, name, "StrProperty", 0, Tag::None, wr.into_vec());
}
