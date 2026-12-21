#![allow(dead_code)]

use ark_world::World;
use ark_world::store::ObjectId;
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

pub fn set_prop(world: &mut World, id: ObjectId, name: &str, type_name: &str, index: i32, tag: Tag, value: Vec<u8>) {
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
    set_prop(
        world,
        id,
        name,
        "IntProperty",
        0,
        Tag::None,
        value.to_le_bytes().to_vec(),
    );
}

pub fn set_u32(world: &mut World, id: ObjectId, name: &str, value: u32) {
    set_prop(
        world,
        id,
        name,
        "UInt32Property",
        0,
        Tag::None,
        value.to_le_bytes().to_vec(),
    );
}

pub fn set_u64(world: &mut World, id: ObjectId, name: &str, value: u64) {
    set_prop(
        world,
        id,
        name,
        "UInt64Property",
        0,
        Tag::None,
        value.to_le_bytes().to_vec(),
    );
}

pub fn set_f32(world: &mut World, id: ObjectId, name: &str, value: f32) {
    set_prop(
        world,
        id,
        name,
        "FloatProperty",
        0,
        Tag::None,
        value.to_le_bytes().to_vec(),
    );
}

pub fn set_byte(world: &mut World, id: ObjectId, name: &str, value: u8) {
    set_prop(world, id, name, "ByteProperty", 0, Tag::None, vec![value]);
}

pub fn set_bool(world: &mut World, id: ObjectId, name: &str, value: bool) {
    set_prop(
        world,
        id,
        name,
        "BoolProperty",
        0,
        Tag::Bool(u8::from(value)),
        Vec::new(),
    );
}

pub fn set_str(world: &mut World, id: ObjectId, name: &str, value: &str) {
    let mut wr = ue_archive::Writer::default();
    wr.string(&ue_archive::ArkStr::new(value));
    set_prop(world, id, name, "StrProperty", 0, Tag::None, wr.into_vec());
}

/// Values the cooked survivor chain serializes, copied from `PlayerPawnTest`,
/// `PlayerPawnTest_Child`, `PlayerPawnTest_Male` and `PlayerPawnTest_Female`
/// (`openark pkg show`). `survivor_fixture_matches_cooked_packages` in
/// `world_cdo_ground_truth.rs` checks them against the packages when content is present.
pub fn survivor_content_fixture() -> Vec<(&'static str, ark_server::cdo_compiler::CompiledPackageFacts)> {
    use ark_server::cdo_compiler::CompiledPackageFacts;
    use ark_server::world_cdo::{PawnMovementOverrides, WorldPackageFacts};
    let package = |parent: &str, pawn_movement: PawnMovementOverrides| CompiledPackageFacts {
        parent_stem: Some(parent.to_string()),
        world: WorldPackageFacts {
            pawn_movement,
            ..WorldPackageFacts::default()
        },
        ..CompiledPackageFacts::default()
    };
    let base = PawnMovementOverrides {
        capsule_radius: Some(45.0),
        capsule_half_height: Some(86.0),
        running_speed_modifier: Some(1.81),
        max_step_height: Some(70.0),
        jump_z_velocity: Some(500.0),
        jump_off_jump_z_factor: Some(0.6),
        walkable_floor_z: Some(0.7771459),
        max_walk_speed: Some(492.8),
        max_walk_speed_crouched: Some(200.0),
        max_walk_speed_prone: Some(75.0),
        max_custom_movement_speed: Some(440.0),
        max_fly_speed: Some(375.0),
        prone_half_height: Some(15.0),
        reduce_backwards_movement: Some(true),
        backwards_max_speed_multiplier: Some(0.65),
        water_submerged_depth_threshold: Some(0.8),
        max_drag_movement_speed: Some(400.0),
        ..PawnMovementOverrides::default()
    };
    let male = PawnMovementOverrides {
        walkable_floor_z: Some(0.64278764),
        ..PawnMovementOverrides::default()
    };
    let female = PawnMovementOverrides {
        walkable_floor_z: Some(0.64278764),
        jump_off_jump_z_factor: Some(0.78),
        ..PawnMovementOverrides::default()
    };
    vec![
        ("playerpawntest", package("shootercharacter", base)),
        (
            "playerpawntest_child",
            package("playerpawntest", PawnMovementOverrides::default()),
        ),
        ("playerpawntest_male", package("playerpawntest_child", male)),
        ("playerpawntest_female", package("playerpawntest_child", female)),
    ]
}

/// Registers [`survivor_content_fixture`] on a registry booted without cooked content.
pub fn install_survivor_content_fixture(cdos: &mut ark_server::cdo_compiler::CdoRegistry) {
    for (stem, facts) in survivor_content_fixture() {
        cdos.insert_package_fixture(stem, facts);
    }
}
