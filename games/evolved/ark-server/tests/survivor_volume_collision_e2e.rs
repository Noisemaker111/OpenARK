//! Regression: volume brush solids must not block a survivor.
//!
//! Root cause (proven on the pinned cache, sha256
//! 1e7643715ab34e842ab0a7b08dd12336c8355591db11b62faed124d3e5178c0d): every
//! `BodySetup` extracted from a level package was placed at identity with the
//! setup's `DefaultInstance` filter (BlockAll fallback). The brush-solid boxes
//! enclosing the recorded survivor at (65086.9, 250136.8, -14023.1) belong to
//! *volume* actors (BiomeZoneVolume `BodySetup_802`, PostProcessVolume
//! `BodySetup_236`, PhysicsVolume `BodySetup_89` in `cave_2.umap`): in stock
//! UE4 their BrushComponent is a QueryOnly overlap volume, so pawn sweeps
//! pass through. Extraction now applies the owning component's explicit
//! BodyInstance when present, else the AVolume overlap rule for volume brush
//! components (BlockingVolume excluded), so a rebuilt physnav no longer
//! reports the survivor start-penetrating on every step.
//!
//! Private-optional (real game content required):
//! ```text
//! OPENARK_SURVIVOR_CONTENT_DIR=<SeekFreeContent/Maps/TheIslandSubMaps> \
//! OPENARK_SURVIVOR_PHYSICS_CACHE=<rebuilt physnav .bin> \
//!   cargo test --test survivor_volume_collision_e2e -- --ignored --nocapture
//! ```

use std::path::PathBuf;

use ark_physics::channel::{CollisionChannel, CollisionEnabled, CollisionResponse, QueryFilter};
use ark_physics::geometry::GeometryStore;
use ark_physics::math::{Quat, Transform, Vec3};
use ark_physics::scene::StaticSceneBuilder;
use ark_physics::{CollisionFilter, extract_package_collision};

fn content_dir() -> PathBuf {
    PathBuf::from(std::env::var_os("OPENARK_SURVIVOR_CONTENT_DIR").expect("set OPENARK_SURVIVOR_CONTENT_DIR"))
}

/// Survivor capsule from the pinned recordings: radius 45, half-height 86
/// (segment half-height 41 in ark-physics terms).
const CENTER: Vec3 = Vec3::new(65086.9, 250136.8, -14023.1);
const RADIUS: f32 = 45.0;
const SEG_HALF: f32 = 41.0;

/// Hermetic semantics behind the fix: an OverlapAll (volume) box enclosing the
/// capsule never blocks a pawn sweep, while the same box as BlockAll does.
#[test]
fn overlap_volume_box_never_blocks_but_blocking_box_does() {
    let filter = QueryFilter::by_channel(CollisionChannel::PlayerPawn);
    for (profile, expect_block) in [("OverlapAll", false), ("BlockAll", true)] {
        let mut store = GeometryStore::new();
        let shape = store.add_box(Vec3::splat(500.0));
        let mut builder = StaticSceneBuilder::new(store);
        assert!(builder.add_body(
            shape,
            Transform::from_translation(CENTER),
            CollisionFilter::from_profile_name(profile),
            7,
        ));
        let scene = builder.build();
        let hit = scene.sweep_capsule(
            CENTER,
            CENTER + Vec3::new(20.0, 0.0, 0.0),
            RADIUS,
            SEG_HALF,
            Quat::IDENTITY,
            &filter,
        );
        assert_eq!(hit.is_some(), expect_block, "{profile} box enclosing the capsule");
        if expect_block {
            assert!(hit.unwrap().start_penetrating);
        }
        let blocked_overlap = scene
            .overlap_capsule(CENTER, RADIUS, SEG_HALF, Quat::IDENTITY, &filter)
            .iter()
            .any(|o| o.blocking);
        assert_eq!(blocked_overlap, expect_block, "{profile} overlap blocking flag");
    }
}

#[test]
#[ignore = "private content: set OPENARK_SURVIVOR_CONTENT_DIR and run with --ignored"]
fn volume_brushes_do_not_block_survivor() {
    let dir = content_dir();
    let path = dir.join("cave_2.umap");
    let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    let col = extract_package_collision(&bytes).expect("extract cave_2 collision");

    // The three volume setups whose brush solids enclose the survivor.
    let wanted = ["BodySetup_802", "BodySetup_236", "BodySetup_89"];
    let mut found = 0usize;
    let mut builder = StaticSceneBuilder::new(GeometryStore::new());
    let mut uid = 1u32;
    for bs in col.body_setups {
        if !wanted.contains(&bs.export_name.as_str()) {
            continue;
        }
        found += 1;
        assert_eq!(
            bs.default_filter.enabled,
            CollisionEnabled::QueryOnly,
            "{} must extract as a QueryOnly overlap volume",
            bs.export_name
        );
        assert_eq!(
            bs.default_filter.response_to(CollisionChannel::PlayerPawn),
            CollisionResponse::Overlap,
            "{} must not block PlayerPawn",
            bs.export_name
        );
        let shape_id = builder.geometry_mut().add_body_setup(bs.clone());
        // Boot placement for level BodySetups is identity (brush verts are world-space).
        assert!(
            builder.add_body(shape_id, Transform::IDENTITY, bs.default_filter, uid),
            "add {}",
            bs.export_name
        );
        uid += 1;
    }
    assert_eq!(found, wanted.len(), "all three cave_2 volume setups must be present");

    // A true blocking wall east of the survivor proves sweeps still block.
    let wall = builder.geometry_mut().add_box(Vec3::splat(50.0));
    assert!(builder.add_body(
        wall,
        Transform::from_translation(CENTER + Vec3::new(250.0, 0.0, 0.0)),
        CollisionFilter::block_all(),
        9000,
    ));
    let scene = builder.build();
    let filter = QueryFilter::by_channel(CollisionChannel::PlayerPawn);

    let overlaps = scene.overlap_capsule(CENTER, RADIUS, SEG_HALF, Quat::IDENTITY, &filter);
    assert!(
        overlaps.iter().all(|o| !o.blocking),
        "survivor must not overlap any blocking body, got {overlaps:?}"
    );

    for (label, delta) in [
        ("east", Vec3::new(20.0, 0.0, 0.0)),
        ("west", Vec3::new(-20.0, 0.0, 0.0)),
        ("north", Vec3::new(0.0, 20.0, 0.0)),
        ("south", Vec3::new(0.0, -20.0, 0.0)),
        ("down", Vec3::new(0.0, 0.0, -20.0)),
    ] {
        let hit = scene.sweep_capsule(CENTER, CENTER + delta, RADIUS, SEG_HALF, Quat::IDENTITY, &filter);
        assert!(hit.is_none(), "short {label} step must be clear of the volume solids, got {hit:?}");
    }

    let hit = scene
        .sweep_capsule(CENTER, CENTER + Vec3::new(500.0, 0.0, 0.0), RADIUS, SEG_HALF, Quat::IDENTITY, &filter)
        .expect("true wall must block the long east sweep");
    assert!(hit.blocking_hit && !hit.start_penetrating && hit.user_id == 9000, "wall hit expected, got {hit:?}");
}

#[test]
#[ignore = "private content: set OPENARK_SURVIVOR_CONTENT_DIR and run with --ignored"]
fn explicit_component_profile_still_governs() {
    let dir = content_dir();
    let path = dir.join("persistentgameplaysublevel_biomes.umap");
    let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    let col = extract_package_collision(&bytes).expect("extract biomes collision");

    // RedwoodsBaseDestroyVolume / SnowBaseDestroyVolume_1 carry an explicit
    // component BodyInstance (QueryOnly, PlayerPawn ignored): extraction must
    // parse it instead of applying the volume-overlap or BlockAll defaults.
    for name in ["BodySetup_400", "BodySetup_687"] {
        let bs = col
            .body_setups
            .iter()
            .find(|b| b.export_name == name)
            .unwrap_or_else(|| panic!("{name} must be present in biomes sublevel"));
        assert_eq!(bs.default_filter.enabled, CollisionEnabled::QueryOnly, "{name} explicit profile");
        assert_eq!(
            bs.default_filter.response_to(CollisionChannel::PlayerPawn),
            CollisionResponse::Ignore,
            "{name} explicit profile must ignore PlayerPawn, got {:?}",
            bs.default_filter
        );
    }
}

#[test]
#[ignore = "private cache: set OPENARK_SURVIVOR_PHYSICS_CACHE and run with --ignored"]
fn heightfield_surface_sits_under_recorded_survivor() {
    let path = PathBuf::from(std::env::var_os("OPENARK_SURVIVOR_PHYSICS_CACHE").expect("set OPENARK_SURVIVOR_PHYSICS_CACHE"));
    let world = ark_server::physics_bridge::load_replay_physics(&path).expect("load pinned cache");
    let scene = &world.scene;
    let pawn = QueryFilter::by_channel(CollisionChannel::PlayerPawn);
    let shore = Vec3::new(67512.41, 252818.98, -14576.108);
    let sweep = |delta| scene.sweep_capsule(shore,shore+delta,RADIUS,SEG_HALF,Quat::IDENTITY,&pawn);
    let contact = sweep(Vec3::new(7.,12.,-4.)).expect("the swimmer reaches the sloping lake bed");
    assert!(!contact.start_penetrating);
    assert!(sweep(Vec3::new(0.,0.,10.)).is_none(), "the swimmer can leave the lake bed");
    assert!(scene.sweep_capsule(
        CENTER, CENTER + Vec3::new(20.0, 0.0, 0.0), RADIUS, SEG_HALF, Quat::IDENTITY, &pawn,
    ).is_none(), "spawn must be clear for the first step");
    let floor = scene.sweep_capsule(
        CENTER, CENTER - Vec3::new(0.0, 0.0, 20.0), RADIUS, SEG_HALF, Quat::IDENTITY, &pawn,
    ).expect("pawn must still collide with ground");
    assert!(!floor.start_penetrating);
    let filter = QueryFilter::by_channel(CollisionChannel::GroundTrace);
    let hit = scene
        .line_trace_single(CENTER + Vec3::new(0.0, 0.0, 100.0), CENTER - Vec3::new(0.0, 0.0, 500.0), &filter)
        .expect("heightfield ground must be traced under the survivor");
    assert!(!hit.start_penetrating, "ground trace must not start penetrating: {hit:?}");
    let feet_z = CENTER.z - 86.0;
    assert!(
        hit.location.z < feet_z && feet_z - hit.location.z < 10.0,
        "feet ({feet_z}) must rest just above the heightfield surface ({})",
        hit.location.z
    );
}
