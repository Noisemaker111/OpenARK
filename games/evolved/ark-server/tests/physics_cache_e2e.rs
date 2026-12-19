//! E2E proof for the lossless versioned binary physnav disk cache:
//! synthetic `StaticScene` (heightfield + convex + trimesh + box/capsule/sphere + Body) +
//! `NavMesh` + foliage round-trip is byte/query identical, fingerprint invalidation and
//! corrupt/truncated files fall back gracefully (no panic), and atomic save overwrites
//! an existing cache file cleanly (Windows rename semantics).

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use ark_ai::math::Vec3 as AiVec3;
use ark_ai::navmesh::{NavQuery, QueryFilter as NavFilter, build_grid_navmesh};
use ark_mods_runtime::vfs::{VfsLayer, VfsSource, VirtualFs};
use ark_physics::channel::{CollisionChannel, CollisionFilter, CollisionTraceFlag, QueryFilter};
use ark_physics::geometry::{AcceleratedTriMesh, BodyGeometry, ConvexShape, GeometryStore, ShapeGeometry};
use ark_physics::math::{Quat, Transform, Vec3};
use ark_physics::package::SphereElem;
use ark_physics::physx::PxHeightField;
use ark_server::foliage_visibility::UmapFoliageActorBinding;
use ark_server::physics_bridge::{
    CachedPhysNav, PhysicsWorld, decode_physnav_cache, encode_physnav_cache, load_physnav_cache,
    load_replay_physics, physnav_cache_filename, physnav_cache_fingerprint, save_physnav_cache,
};

fn sample_world() -> (
    PhysicsWorld,
    Vec<(String, [f32; 3])>,
    Vec<UmapFoliageActorBinding>,
    HashMap<String, usize>,
    Vec<[f32; 3]>,
) {
    let mut store = GeometryStore::new();
    let ground = CollisionFilter::ground_terrain();
    let hf = PxHeightField::from_heights(3, 3, 100.0, vec![0, 128, 256, 0, 128, 256, 0, 128, 256]);
    let hf_id = store.add_heightfield(hf);
    let box_id = store.add_box(Vec3::splat(20.0));
    let cap_id = store.add_capsule(15.0, 40.0);
    let sphere_id = store.add_sphere(25.0);
    let convex_id = store.add_convex(ConvexShape::from_box(Vec3::splat(20.0)));
    let quad = |z: f32| {
        AcceleratedTriMesh::new(
            vec![
                Vec3::new(-100.0, -100.0, z),
                Vec3::new(100.0, -100.0, z),
                Vec3::new(100.0, 100.0, z),
                Vec3::new(-100.0, 100.0, z),
            ],
            vec![[0, 1, 2], [0, 2, 3]],
            vec![3, 4],
            true,
        )
    };
    let tri_id = store.add_trimesh(quad(10.0));
    let body = BodyGeometry::new(
        CollisionTraceFlag::UseSimpleAndComplex,
        vec![SphereElem {
            center: Vec3::ZERO,
            radius: 50.0,
        }],
        vec![],
        vec![],
        vec![ConvexShape::from_box(Vec3::splat(10.0))],
        Some(quad(0.0)),
    );
    let body_id = store.add(ShapeGeometry::Body(body));

    let mut builder = ark_physics::scene::StaticSceneBuilder::new(store);
    assert!(builder.add_body(hf_id, Transform::IDENTITY, ground, 101));
    assert!(builder.add_body(
        box_id,
        Transform::from_translation(Vec3::new(500.0, 0.0, 100.0)),
        ground,
        102
    ));
    assert!(builder.add_body(
        cap_id,
        Transform::from_translation(Vec3::new(700.0, 0.0, 100.0)),
        ground,
        103
    ));
    assert!(builder.add_body(
        sphere_id,
        Transform::from_translation(Vec3::new(800.0, 0.0, 100.0)),
        ground,
        104
    ));
    assert!(builder.add_body(
        convex_id,
        Transform::from_translation(Vec3::new(950.0, 0.0, 100.0)),
        ground,
        105
    ));
    assert!(builder.add_body(
        tri_id,
        Transform::from_translation(Vec3::new(0.0, 500.0, 0.0)),
        ground,
        106
    ));
    assert!(builder.add_body(
        body_id,
        Transform::from_translation(Vec3::new(0.0, -500.0, 100.0)),
        ground,
        107
    ));
    let scene = builder.build();

    let navmesh = build_grid_navmesh(
        2,
        2,
        4,
        100.0,
        &[(3, 3)],
        &[([50.0, 10.0, 50.0], [350.0, 10.0, 350.0], true)],
    );
    let tiles_loaded = navmesh.tiles.len();
    let world =
        PhysicsWorld::from_built(scene, navmesh, 3, 1, 1, 1, 1, tiles_loaded).with_navmesh_indexed(tiles_loaded + 5);

    let foliage_instances = vec![
        ("Rock_01".to_string(), [10.0, 20.0, 30.0]),
        ("Palm_02".to_string(), [-40.5, 0.25, 900.0]),
    ];
    let mut type_to_component = HashMap::new();
    type_to_component.insert("ztree_type".to_string(), BTreeSet::from(["Comp_Z".to_string(), "Comp_Y".to_string()]));
    type_to_component.insert("arock_type".to_string(), BTreeSet::from(["Comp_A".to_string()]));
    let bindings = vec![UmapFoliageActorBinding {
        package_vpath: "/Game/Maps/TestSubMaps/A1_Near".to_string(),
        sublevel_name: "A1_Near".to_string(),
        package_guid: [9u8; 16],
        actor_name: "InstancedFoliageActor_0".to_string(),
        type_to_component,
        centroid: Some([1.0, 2.0, 3.5]),
    }];
    let mut level_counts = HashMap::new();
    level_counts.insert("z_class".to_string(), 7usize);
    level_counts.insert("a_class".to_string(), 3usize);
    let player_starts = vec![[100.0, 200.0, 300.0], [-1.0, -2.0, -3.0]];
    (world, foliage_instances, bindings, level_counts, player_starts)
}

fn assert_worlds_query_identical(a: &PhysicsWorld, b: &PhysicsWorld) {
    assert_eq!(a.scene.body_count(), b.scene.body_count());
    assert_eq!(a.scene.geometry.len(), b.scene.geometry.len());
    assert_eq!(a.scene.memory_stats(), b.scene.memory_stats());
    assert_eq!(a.fallback_floor_z, b.fallback_floor_z);
    assert_eq!(a.submaps_scanned, b.submaps_scanned);
    assert_eq!(a.heightfields_loaded, b.heightfields_loaded);
    assert_eq!(a.body_setups_loaded, b.body_setups_loaded);
    assert_eq!(a.static_meshes_loaded, b.static_meshes_loaded);
    assert_eq!(a.instanced_meshes_loaded, b.instanced_meshes_loaded);
    assert_eq!(a.navmesh_tiles_loaded, b.navmesh_tiles_loaded);
    assert_eq!(a.navmesh_tiles_indexed, b.navmesh_tiles_indexed);

    let ground = QueryFilter::by_channel(CollisionChannel::GroundTrace);
    let complex = QueryFilter::by_channel(CollisionChannel::GroundTrace).complex(true);
    let rays = [
        (
            Vec3::new(500.0, 0.0, 500.0),
            Vec3::new(500.0, 0.0, -500.0),
            &ground,
            "box",
        ),
        (
            Vec3::new(950.0, 0.0, 500.0),
            Vec3::new(950.0, 0.0, -500.0),
            &ground,
            "convex",
        ),
        (
            Vec3::new(50.0, 50.0, 500.0),
            Vec3::new(50.0, 50.0, -500.0),
            &ground,
            "heightfield",
        ),
        (
            Vec3::new(0.0, -500.0, 500.0),
            Vec3::new(0.0, -500.0, -500.0),
            &ground,
            "body-sphere",
        ),
        (
            Vec3::new(0.0, -500.0, 500.0),
            Vec3::new(0.0, -500.0, -500.0),
            &complex,
            "body-complex",
        ),
        (
            Vec3::new(0.0, 500.0, 500.0),
            Vec3::new(0.0, 500.0, -500.0),
            &ground,
            "trimesh",
        ),
    ];
    for (s, e, f, label) in rays {
        let ha = a.scene.line_trace_single(s, e, f);
        let hb = b.scene.line_trace_single(s, e, f);
        assert!(ha.is_some(), "ray {label} must hit the original scene");
        assert_eq!(ha, hb, "raycast mismatch for {label}");
        let sa = a.scene.sweep_capsule(s, e, 42.0, 48.0, Quat::IDENTITY, f);
        let sb = b.scene.sweep_capsule(s, e, 42.0, 48.0, Quat::IDENTITY, f);
        assert_eq!(sa, sb, "capsule sweep mismatch for {label}");
        let oa = a
            .scene
            .overlap_capsule(Vec3::new(s.x, s.y, 100.0), 42.0, 48.0, Quat::IDENTITY, f);
        let ob = b
            .scene
            .overlap_capsule(Vec3::new(s.x, s.y, 100.0), 42.0, 48.0, Quat::IDENTITY, f);
        assert_eq!(oa, ob, "capsule overlap mismatch for {label}");
    }

    let filter = NavFilter::default();
    let half = AiVec3::new(250.0, 250.0, 200.0);
    for p in [
        AiVec3::from_recast([50.0, 0.0, 50.0]),
        AiVec3::from_recast([350.0, 0.0, 350.0]),
    ] {
        assert_eq!(
            NavQuery::new(&a.navmesh).find_nearest_poly(p, half, &filter),
            NavQuery::new(&b.navmesh).find_nearest_poly(p, half, &filter),
            "navmesh nearest-poly mismatch at {p:?}"
        );
    }
    let pa = NavQuery::new(&a.navmesh).find_path(
        AiVec3::from_recast([50.0, 0.0, 50.0]),
        AiVec3::from_recast([350.0, 0.0, 350.0]),
        half,
        &filter,
    );
    let pb = NavQuery::new(&b.navmesh).find_path(
        AiVec3::from_recast([50.0, 0.0, 50.0]),
        AiVec3::from_recast([350.0, 0.0, 350.0]),
        half,
        &filter,
    );
    assert!(
        pa.as_ref().is_some_and(|p| !p.corridor.is_empty()),
        "path must exist on original"
    );
    assert_eq!(pa, pb, "navmesh pathfinding mismatch");
}

fn assert_bindings_equal(a: &[UmapFoliageActorBinding], b: &[UmapFoliageActorBinding]) {
    assert_eq!(a.len(), b.len());
    for (x, y) in a.iter().zip(b) {
        assert_eq!(x.package_vpath, y.package_vpath);
        assert_eq!(x.sublevel_name, y.sublevel_name);
        assert_eq!(x.package_guid, y.package_guid);
        assert_eq!(x.actor_name, y.actor_name);
        assert_eq!(x.type_to_component, y.type_to_component);
        assert_eq!(x.centroid, y.centroid);
    }
}

fn temp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!(
        "openark-physnav-cache-test-{tag}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("create temp cache dir");
    dir
}

#[test]
fn physnav_cache_round_trip_is_query_identical() {
    let (world, foliage, bindings, levels, starts) = sample_world();
    let t0 = Instant::now();
    let bytes = encode_physnav_cache(&world, &foliage, &bindings, &levels, &starts).expect("encode");
    let hit: CachedPhysNav = decode_physnav_cache(&bytes).expect("decode");
    let elapsed_ms = t0.elapsed().as_secs_f64() * 1_000.0;
    eprintln!(
        "physnav synthetic round-trip: encode+decode {:.3} ms, {} bytes",
        elapsed_ms,
        bytes.len()
    );
    assert!(elapsed_ms < 5_000.0, "round-trip too slow: {elapsed_ms:.3} ms");
    assert_eq!(
        encode_physnav_cache(
            &hit.world,
            &hit.foliage_instances,
            &hit.umap_foliage_bindings,
            &hit.level_struct_counts,
            &hit.player_starts
        )
        .unwrap(),
        bytes,
        "re-encode of decoded cache must be byte-identical (deterministic)"
    );
    assert_worlds_query_identical(&world, &hit.world);
    assert_eq!(hit.foliage_instances, foliage);
    assert_bindings_equal(&bindings, &hit.umap_foliage_bindings);
    assert_eq!(hit.level_struct_counts, levels);
    assert_eq!(hit.player_starts, starts);
}

#[test]
fn physnav_cache_atomic_save_reload_and_windows_overwrite() {
    let dir = temp_dir("atomic");
    let path = dir.join("physnav-v1-testmap-0123456789abcdef.bin");
    let (world, foliage, bindings, levels, starts) = sample_world();
    save_physnav_cache(&path, &world, &foliage, &bindings, &levels, &starts).expect("first save");
    let mut foliage2 = foliage.clone();
    foliage2.push(("Extra_Rock".to_string(), [1.0, 1.0, 1.0]));
    // Second save over the existing file must succeed on Windows (rename-replace).
    save_physnav_cache(&path, &world, &foliage2, &bindings, &levels, &starts).expect("overwrite save");
    save_physnav_cache(&path, &world, &foliage2, &bindings, &levels, &starts).expect("third save");
    let hit = load_physnav_cache(&path).expect("reload after overwrite");
    assert_worlds_query_identical(&hit.world, &load_replay_physics(&path).unwrap());
    assert_eq!(hit.foliage_instances, foliage2);
    assert_worlds_query_identical(&world, &hit.world);
    let leftovers: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .ends_with(&format!(".tmp.{}", std::process::id()))
        })
        .collect();
    assert!(leftovers.is_empty(), "atomic temp files leaked: {leftovers:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn physnav_cache_corruption_and_version_mismatch_fall_back_without_panic() {
    let dir = temp_dir("corrupt");
    let path = dir.join("physnav-v1-testmap-fedcba9876543210.bin");
    let (world, foliage, bindings, levels, starts) = sample_world();
    save_physnav_cache(&path, &world, &foliage, &bindings, &levels, &starts).expect("save");
    let good = std::fs::read(&path).unwrap();
    assert!(decode_physnav_cache(&good).is_ok());

    let mut flipped = good.clone();
    flipped[good.len() / 2] ^= 0xFF;
    assert!(
        decode_physnav_cache(&flipped).is_err(),
        "bit-flipped cache must be rejected"
    );
    assert!(
        decode_physnav_cache(&good[..good.len() / 3]).is_err(),
        "truncated cache must be rejected"
    );
    assert!(decode_physnav_cache(&[]).is_err());

    // Version mismatch: magic is 24 bytes ("OPENARK_PHYSNAV_CACHE_V1"), version u32 follows.
    let mut bad_version = good.clone();
    bad_version[24] = 99;
    assert!(
        decode_physnav_cache(&bad_version).is_err(),
        "version mismatch must be rejected"
    );

    // Writing corrupt bytes to the cache path, then load -> Err (caller rebuilds + re-saves).
    std::fs::write(&path, &flipped).unwrap();
    assert!(load_physnav_cache(&path).is_err());
    assert!(load_replay_physics(&path).is_err());
    save_physnav_cache(&path, &world, &foliage, &bindings, &levels, &starts).expect("rebuild save over corrupt file");
    let hit = load_physnav_cache(&path).expect("reload after rebuild");
    assert_worlds_query_identical(&world, &hit.world);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn physnav_fingerprint_changes_with_inputs() {
    let mut vfs = VirtualFs::new();
    vfs.insert(
        "/Game/Maps/TestMap/TestMap.umap",
        VfsLayer::BaseContent,
        VfsSource::Memory(vec![1, 2, 3, 4].into()),
        4,
    );
    let paths = vec!["/Game/Maps/TestMap/TestMap.umap".to_string()];
    let base = physnav_cache_fingerprint(&vfs, "TestMap", None, 1024, &paths);
    assert_eq!(
        base,
        physnav_cache_fingerprint(&vfs, "testmap", None, 1024, &paths),
        "map case must not matter"
    );
    assert_ne!(
        base,
        physnav_cache_fingerprint(&vfs, "OtherMap", None, 1024, &paths),
        "map name must matter"
    );
    assert_ne!(
        base,
        physnav_cache_fingerprint(&vfs, "TestMap", Some(7), 1024, &paths),
        "max_submaps must matter"
    );
    assert_ne!(
        base,
        physnav_cache_fingerprint(&vfs, "TestMap", None, 2048, &paths),
        "max_nav_tiles must matter"
    );
    assert_ne!(
        physnav_cache_filename("TestMap", base),
        physnav_cache_filename("TestMap", base ^ 1),
        "filename must embed the hash"
    );
    assert_eq!(
        physnav_cache_filename("TestMap", base),
        format!("physnav-v1-testmap-{base:016x}.bin")
    );

    let mut vfs2 = VirtualFs::new();
    vfs2.insert(
        "/Game/Maps/TestMap/TestMap.umap",
        VfsLayer::BaseContent,
        VfsSource::Memory(vec![1, 2, 3, 5].into()),
        4,
    );
    assert_ne!(
        base,
        physnav_cache_fingerprint(&vfs2, "TestMap", None, 1024, &paths),
        "memory umap content change must change the fingerprint"
    );
}
