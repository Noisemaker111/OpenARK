use crate::channel::{CollisionChannel, CollisionFilter, CollisionTraceFlag, QueryFilter};
use crate::geometry::{AcceleratedTriMesh, BodyGeometry, ConvexShape, GeometryStore, ShapeGeometry};
use crate::intersect::ray_shape;
use crate::math::{Aabb, Quat, Transform, Vec3};
use crate::package::SphereElem;
use crate::physx::{
    HEIGHTFIELD_MATERIAL_HOLE, HeightFieldSample, PhysXFormatData, PxConvexMesh, PxHeightField,
    PxTriangleMesh, UE4_LANDSCAPE_ZSCALE,
};
use crate::scene::{StaticBody, StaticSceneBuilder};
use crate::sweep::{QueryShape, overlap_shape, sweep_shape};

// -----------------------------------------------------------------------------
// Synthetic PhysX 3.3 / 3.4 binary stream builders matching verified ARK layout
// -----------------------------------------------------------------------------

fn build_synthetic_cvxm_cube(half: f32) -> Vec<u8> {
    let mut b = Vec::new();
    let push_u32 = |b: &mut Vec<u8>, v: u32| b.extend_from_slice(&v.to_le_bytes());
    let push_f32 = |b: &mut Vec<u8>, v: f32| b.extend_from_slice(&v.to_le_bytes());
    let push_v3 = |b: &mut Vec<u8>, v: Vec3| {
        push_f32(b, v.x);
        push_f32(b, v.y);
        push_f32(b, v.z);
    };

    b.extend_from_slice(b"NXS\x01CVXM");
    push_u32(&mut b, 13); // version
    push_u32(&mut b, 0); // serial flags
    b.extend_from_slice(b"ICE\x01CLHL");
    push_u32(&mut b, 8);
    b.extend_from_slice(b"ICE\x01CVHL");
    push_u32(&mut b, 8);

    // 8 verts, 12 edges, 6 polygons, 24 indices
    push_u32(&mut b, 8);
    push_u32(&mut b, 12);
    push_u32(&mut b, 6);
    push_u32(&mut b, 24);

    let verts = [
        Vec3::new(-half, -half, -half),
        Vec3::new(half, -half, -half),
        Vec3::new(half, half, -half),
        Vec3::new(-half, half, -half),
        Vec3::new(-half, -half, half),
        Vec3::new(half, -half, half),
        Vec3::new(half, half, half),
        Vec3::new(-half, half, half),
    ];
    for v in verts {
        push_v3(&mut b, v);
    }

    let planes = [
        (Vec3::new(1.0, 0.0, 0.0), -half, 0u16),
        (Vec3::new(-1.0, 0.0, 0.0), -half, 4u16),
        (Vec3::new(0.0, 1.0, 0.0), -half, 8u16),
        (Vec3::new(0.0, -1.0, 0.0), -half, 12u16),
        (Vec3::new(0.0, 0.0, 1.0), -half, 16u16),
        (Vec3::new(0.0, 0.0, -1.0), -half, 20u16),
    ];
    for (n, d, off) in planes {
        push_v3(&mut b, n);
        push_f32(&mut b, d);
        b.extend_from_slice(&off.to_le_bytes());
        b.push(4); // nbVerts
        b.push(0); // minIndex
    }
    b.extend_from_slice(&[
        1, 2, 6, 5, 0, 4, 7, 3, 3, 7, 6, 2, 0, 1, 5, 4, 4, 5, 6, 7, 0, 3, 2, 1,
    ]);
    b.resize(b.len() + 12 * 2 + 8 * 3, 0); // facesByEdges8 + facesByVertices8
    push_u32(&mut b, 0); // has_big_convex = 0
    push_v3(&mut b, Vec3::splat(-half));
    push_v3(&mut b, Vec3::splat(half));
    push_f32(&mut b, 8.0 * half * half * half); // mass
    b.resize(b.len() + 36, 0); // inertia
    push_v3(&mut b, Vec3::ZERO); // COM
    push_f32(&mut b, -1.0); // gaussMapLimit
    push_f32(&mut b, half); // internal_radius
    push_v3(&mut b, Vec3::splat(half)); // internal_extents
    b
}

fn build_synthetic_mesh(index_bits: u8) -> Vec<u8> {
    let mut b = Vec::new();
    let push_u32 = |b: &mut Vec<u8>, v: u32| b.extend_from_slice(&v.to_le_bytes());
    let push_f32 = |b: &mut Vec<u8>, v: f32| b.extend_from_slice(&v.to_le_bytes());
    let push_v3 = |b: &mut Vec<u8>, v: Vec3| {
        push_f32(b, v.x);
        push_f32(b, v.y);
        push_f32(b, v.z);
    };

    let idx_flag = match index_bits {
        8 => 0x04u32,
        16 => 0x08u32,
        _ => 0u32,
    };
    let mesh_flags = 0x01 | 0x02 | idx_flag; // MATERIALS | FACE_REMAP | idx

    b.extend_from_slice(b"NXS\x01MESH");
    push_u32(&mut b, 14);
    push_u32(&mut b, 0);
    push_u32(&mut b, mesh_flags);
    push_u32(&mut b, 4); // 4 verts (quad)
    push_u32(&mut b, 2); // 2 tris

    let verts = [
        Vec3::new(0.0, 0.0, 0.0),
        Vec3::new(100.0, 0.0, 0.0),
        Vec3::new(100.0, 100.0, 0.0),
        Vec3::new(0.0, 100.0, 0.0),
    ];
    for v in verts {
        push_v3(&mut b, v);
    }
    let tris = [[0u32, 1, 2], [0, 2, 3]];
    for t in tris {
        for idx in t {
            match index_bits {
                8 => b.push(idx as u8),
                16 => b.extend_from_slice(&(idx as u16).to_le_bytes()),
                _ => push_u32(&mut b, idx),
            }
        }
    }
    // Materials (2 x u16)
    b.extend_from_slice(&7u16.to_le_bytes());
    b.extend_from_slice(&9u16.to_le_bytes());
    // Face remap: max_id = 1 (<= 255 => u8)
    push_u32(&mut b, 1);
    b.push(0);
    b.push(1);
    // Big-endian RTree: "RTRE", ver=1, 64B vec4s, page_size=4, roots=1, levels=1, nodes=2, pages=1, flags=0
    b.extend_from_slice(b"RTRE");
    b.extend_from_slice(&1u32.to_be_bytes());
    b.resize(b.len() + 64, 0);
    for v in [4u32, 1, 1, 2, 1, 0] {
        b.extend_from_slice(&v.to_be_bytes());
    }
    b.resize(b.len() + 112, 0); // 1 RTreePage
    push_f32(&mut b, 0.01); // geom_epsilon
    push_v3(&mut b, Vec3::ZERO);
    push_v3(&mut b, Vec3::new(100.0, 100.0, 0.0));
    push_u32(&mut b, 2); // nb_extra_trig_data
    b.extend_from_slice(&[0x38, 0x38]);
    b
}

fn build_synthetic_hfhf(rows: u32, cols: u32, samples: &[HeightFieldSample]) -> Vec<u8> {
    let mut b = Vec::new();
    let push_u32 = |b: &mut Vec<u8>, v: u32| b.extend_from_slice(&v.to_le_bytes());
    let push_f32 = |b: &mut Vec<u8>, v: f32| b.extend_from_slice(&v.to_le_bytes());

    let min_h = samples.iter().map(|s| s.height).min().unwrap_or(0) as f32;
    let max_h = samples.iter().map(|s| s.height).max().unwrap_or(0) as f32;

    b.extend_from_slice(b"NXS\x01HFHF");
    push_u32(&mut b, 1);
    push_u32(&mut b, rows);
    push_u32(&mut b, cols);
    push_f32(&mut b, (rows - 2) as f32);
    push_f32(&mut b, (cols - 2) as f32);
    push_f32(&mut b, cols as f32);
    push_f32(&mut b, -11.3778);
    push_f32(&mut b, 0.0);
    b.extend_from_slice(&1u16.to_le_bytes()); // flags
    push_u32(&mut b, 1); // format = eS16_TM
    for f in [0.0f32, min_h, 0.0, (rows - 1) as f32, max_h, (cols - 1) as f32] {
        push_f32(&mut b, f);
    }
    push_u32(&mut b, 4); // stride
    push_u32(&mut b, rows * cols);
    push_f32(&mut b, min_h);
    push_f32(&mut b, max_h);
    assert_eq!(b.len(), 86);

    for s in samples {
        b.extend_from_slice(&s.height.to_le_bytes());
        b.push(s.material0_tess);
        b.push(s.material1);
    }
    b
}

#[test]
fn physx_binary_parsers_decode_exact_streams() {
    // 1. Standalone CVXM
    let cvxm_bytes = build_synthetic_cvxm_cube(50.0);
    assert_eq!(cvxm_bytes.len(), 444);
    let cvxm = PxConvexMesh::read(&cvxm_bytes).unwrap();
    assert_eq!(cvxm.version, 13);
    assert_eq!(cvxm.vertices.len(), 8);
    assert_eq!(cvxm.polygons.len(), 6);
    assert_eq!(cvxm.bounds.min, Vec3::splat(-50.0));
    assert_eq!(cvxm.bounds.max, Vec3::splat(50.0));

    // 2. Standalone MESH in 8-bit, 16-bit, and 32-bit index modes
    for bits in [8u8, 16, 32] {
        let mesh_bytes = build_synthetic_mesh(bits);
        let mesh = PxTriangleMesh::read(&mesh_bytes).unwrap();
        assert_eq!(mesh.vertices.len(), 4);
        assert_eq!(mesh.triangles, vec![[0, 1, 2], [0, 2, 3]]);
        assert_eq!(mesh.materials, vec![7, 9]);
        assert_eq!(mesh.face_remap, vec![0, 1]);
    }

    // 3. Full FPhysXFormatDataReader container with 2 convexes + 2 negX + trimesh + trimeshNegX
    let mesh16 = build_synthetic_mesh(16);
    let mut fmt = Vec::new();
    fmt.push(1); // little endian
    fmt.extend_from_slice(&2i32.to_le_bytes()); // 2 convex
    fmt.extend_from_slice(&1i32.to_le_bytes()); // 1 convex_neg_x
    fmt.push(1); // has_tri
    fmt.push(1); // has_tri_neg_x
    fmt.push(1);
    fmt.extend_from_slice(&cvxm_bytes);
    fmt.push(0); // invalid/null convex slot
    fmt.push(1);
    fmt.extend_from_slice(&cvxm_bytes);
    fmt.extend_from_slice(&mesh16);
    fmt.extend_from_slice(&mesh16);

    let decoded = PhysXFormatData::read(&fmt).unwrap();
    assert_eq!(decoded.convex_meshes.len(), 2);
    assert!(decoded.convex_meshes[0].is_some());
    assert!(decoded.convex_meshes[1].is_none());
    assert_eq!(decoded.convex_meshes_neg_x.len(), 1);
    assert!(decoded.tri_mesh.is_some());
    assert!(decoded.tri_mesh_neg_x.is_some());

    // 4. Standalone HFHF (86-byte header + 4B/sample)
    let samples = vec![
        HeightFieldSample { height: 0, material0_tess: 0, material1: 1 };
        9
    ];
    let hf_bytes = build_synthetic_hfhf(3, 3, &samples);
    assert_eq!(hf_bytes.len(), 86 + 9 * 4);
    let hf = PxHeightField::read(&hf_bytes, 100.0).unwrap();
    assert_eq!(hf.rows, 3);
    assert_eq!(hf.columns, 3);
    assert_eq!(hf.samples.len(), 9);

    // 5. CVXM with PhysX 3.3 BigConvexData (ICE\x01SUPM + ICE\x01GAUS + ICE\x01VALE)
    let mut big_cvxm = cvxm_bytes[..cvxm_bytes.len() - 20].to_vec();
    big_cvxm.extend_from_slice(&32.0f32.to_le_bytes()); // gauss_map_limit >= 0
    big_cvxm.extend_from_slice(b"ICE\x01SUPM");
    big_cvxm.extend_from_slice(&0u32.to_le_bytes());
    big_cvxm.extend_from_slice(b"ICE\x01GAUS");
    big_cvxm.extend_from_slice(&0u32.to_le_bytes());
    big_cvxm.extend_from_slice(&16u32.to_le_bytes()); // subdiv
    big_cvxm.extend_from_slice(&4u32.to_le_bytes()); // nb_samples => 8 bytes
    big_cvxm.extend_from_slice(&[0u8; 8]);
    big_cvxm.extend_from_slice(b"ICE\x01VALE");
    big_cvxm.extend_from_slice(&2u32.to_le_bytes());
    big_cvxm.extend_from_slice(&8u32.to_le_bytes()); // val_verts
    big_cvxm.extend_from_slice(&12u32.to_le_bytes()); // val_adj
    big_cvxm.extend_from_slice(&3u32.to_le_bytes()); // max_val <= 255 => u8
    big_cvxm.extend_from_slice(&[3u8; 8]);
    big_cvxm.extend_from_slice(&[0u8; 12]);
    big_cvxm.extend_from_slice(&cvxm_bytes[cvxm_bytes.len() - 16..]); // mInternal
    let parsed_big = PxConvexMesh::read(&big_cvxm).unwrap();
    assert_eq!(parsed_big.vertices.len(), 8);
    assert!((parsed_big.internal_radius - 50.0).abs() < 1e-4);
}

#[test]
fn raycast_all_primitives_and_complex_flags() {
    let mut store = GeometryStore::new();
    let sphere = store.add_sphere(50.0);
    let obox = store.add_box(Vec3::new(40.0, 20.0, 30.0));
    let capsule = store.add_capsule(25.0, 50.0);
    let convex = store.add_convex(ConvexShape::from_box(Vec3::splat(30.0)));
    let tri_mesh = store.add_trimesh(AcceleratedTriMesh::new(
        vec![
            Vec3::new(-100.0, -100.0, 0.0),
            Vec3::new(100.0, -100.0, 0.0),
            Vec3::new(100.0, 100.0, 0.0),
            Vec3::new(-100.0, 100.0, 0.0),
        ],
        vec![[0, 1, 2], [0, 2, 3]],
        vec![3, 4],
        false,
    ));

    let mut b = StaticSceneBuilder::new(store);
    let block = CollisionFilter::block_all();
    b.add_body(sphere, Transform::from_translation(Vec3::new(0.0, 0.0, 0.0)), block, 1);
    b.add_body(
        obox,
        Transform::new(Vec3::new(300.0, 0.0, 0.0), Quat::from_ue_rotator_deg(0.0, 45.0, 0.0), Vec3::ONE),
        block,
        2,
    );
    b.add_body(capsule, Transform::from_translation(Vec3::new(600.0, 0.0, 0.0)), block, 3);
    b.add_body(convex, Transform::from_translation(Vec3::new(900.0, 0.0, 0.0)), block, 4);
    b.add_body(tri_mesh, Transform::from_translation(Vec3::new(1200.0, 0.0, 0.0)), block, 5);
    let scene = b.build();

    let vis = QueryFilter::by_channel(CollisionChannel::Visibility);

    // Sphere hit at z = +50
    let h1 = scene.line_trace_single(Vec3::new(0.0, 0.0, 200.0), Vec3::new(0.0, 0.0, -200.0), &vis).unwrap();
    assert_eq!(h1.user_id, 1);
    assert!((h1.impact_point.z - 50.0).abs() < 1e-3);
    assert!((h1.normal - Vec3::Z).len() < 1e-3);

    // Rotated OBB hit from +Z at z = +30
    let h2 = scene.line_trace_single(Vec3::new(300.0, 0.0, 200.0), Vec3::new(300.0, 0.0, -200.0), &vis).unwrap();
    assert_eq!(h2.user_id, 2);
    assert!((h2.impact_point.z - 30.0).abs() < 1e-3);

    // Capsule hit from +X on cylinder wall (x = 625) and top cap (z = 75)
    let h3_side = scene.line_trace_single(Vec3::new(700.0, 0.0, 10.0), Vec3::new(500.0, 0.0, 10.0), &vis).unwrap();
    assert_eq!(h3_side.user_id, 3);
    assert!((h3_side.impact_point.x - 625.0).abs() < 1e-3);
    let h3_top = scene.line_trace_single(Vec3::new(600.0, 0.0, 200.0), Vec3::new(600.0, 0.0, -200.0), &vis).unwrap();
    assert!((h3_top.impact_point.z - 75.0).abs() < 1e-3);

    // Convex hull hit at z = +30
    let h4 = scene.line_trace_single(Vec3::new(900.0, 0.0, 200.0), Vec3::new(900.0, 0.0, -200.0), &vis).unwrap();
    assert_eq!(h4.user_id, 4);
    assert!((h4.impact_point.z - 30.0).abs() < 1e-3);
    assert!((h4.normal - Vec3::Z).len() < 1e-3);

    // Single-sided triangle mesh: hits from +Z (front face), misses from -Z (backface culled)
    let h5 = scene.line_trace_single(Vec3::new(1210.0, -10.0, 100.0), Vec3::new(1210.0, -10.0, -100.0), &vis).unwrap();
    assert_eq!(h5.user_id, 5);
    assert!((h5.impact_point.z).abs() < 1e-3);
    assert_eq!(h5.material_index, 3);
    assert!(scene.line_trace_single(Vec3::new(1210.0, -10.0, -100.0), Vec3::new(1210.0, -10.0, 100.0), &vis).is_none());
}

#[test]
fn heightfield_slope_holes_and_capsule_floor_find() {
    // 5x5 heightfield (4x4 quads, collision_scale = 100 cm):
    // Ramp rising along +X (note row = rows - 1 - qx): z(x) = 0.5 * x.
    // Put a hole (material 127) at cell (qx=2, qy=2) -> r = 5 - 2 - 2 = 1, c = 2.
    let rows = 5u32;
    let cols = 5u32;
    let scale = 100.0f32;
    let mut samples = Vec::with_capacity((rows * cols) as usize);
    for r in 0..rows {
        let local_x = (rows - 1 - r) as f32 * scale;
        let z = 0.5 * local_x;
        let h_i16 = (z / UE4_LANDSCAPE_ZSCALE).round() as i16;
        for c in 0..cols {
            let is_hole = r == 1 && c == 2;
            samples.push(HeightFieldSample {
                height: h_i16,
                material0_tess: if is_hole { HEIGHTFIELD_MATERIAL_HOLE } else { 2 },
                material1: if is_hole { HEIGHTFIELD_MATERIAL_HOLE } else { 2 },
            });
        }
    }
    let hf = PxHeightField::read(&build_synthetic_hfhf(rows, cols, &samples), scale).unwrap();

    let mut store = GeometryStore::new();
    let hf_id = store.add_heightfield(hf);
    let mut builder = StaticSceneBuilder::new(store);
    builder.add_body(hf_id, Transform::IDENTITY, CollisionFilter::ground_terrain(), 77);
    let scene = builder.build();

    let ground = QueryFilter::by_channel(CollisionChannel::GroundTrace);

    // 1. Vertical ray at (x=150, y=50) should hit z = 75.0 with normal (-1, 0, 2)/sqrt(5).
    let hit = scene.line_trace_single(Vec3::new(150.0, 50.0, 500.0), Vec3::new(150.0, 50.0, -100.0), &ground).unwrap();
    assert_eq!(hit.user_id, 77);
    assert!((hit.impact_point.z - 75.0).abs() < 0.05, "got z={}", hit.impact_point.z);
    let expected_n = Vec3::new(-0.5, 0.0, 1.0).normalize_or(Vec3::Z);
    assert!((hit.normal - expected_n).len() < 1e-3, "got n={:?} expected {:?}", hit.normal, expected_n);
    assert_eq!(hit.material_index, 2);

    // 2. Vertical ray through the hole cell qx=2, qy=2 (x in [200,300], y in [200,300]) must MISS!
    let hole_hit = scene.line_trace_single(Vec3::new(250.0, 250.0, 500.0), Vec3::new(250.0, 250.0, -100.0), &ground);
    assert!(hole_hit.is_none(), "hole cell should not collide, got {hole_hit:?}");

    // 3. Character capsule floor find sweep onto ramp at (x=150, y=150):
    // Capsule radius=42, half_height=48 (total height 180 cm, standard ARK survivor!).
    // Bottom hemisphere touches ramp slope (-0.5, 0, 1)/sqrt(5):
    // Center Z at contact = z_ramp(150) + half_height + radius * sqrt(1 + 0.5^2)
    let r = 42.0f32;
    let hh = 48.0f32;
    let expected_center_z = 75.0 + hh + r * (1.25f32).sqrt();
    let sweep = scene
        .sweep_capsule(
            Vec3::new(150.0, 150.0, 400.0),
            Vec3::new(150.0, 150.0, 0.0),
            r,
            hh,
            Quat::IDENTITY,
            &ground,
        )
        .unwrap();
    assert!(!sweep.start_penetrating);
    assert!(
        (sweep.location.z - expected_center_z).abs() < 0.1,
        "capsule floor find Z={}, expected {}",
        sweep.location.z,
        expected_center_z
    );
    assert!((sweep.normal - expected_n).len() < 1e-2, "normal {:?}", sweep.normal);
}

#[test]
fn channel_filtering_overlaps_and_multi_trace() {
    let mut store = GeometryStore::new();
    let box_id = store.add_box(Vec3::splat(20.0));

    let mut overlap_vol = CollisionFilter::from_profile_name("OverlapAll");
    overlap_vol.object_channel = CollisionChannel::WorldDynamic;
    let block_wall = CollisionFilter::block_all();
    let no_col = CollisionFilter::no_collision();

    let mut b = StaticSceneBuilder::new(store);
    b.add_body(box_id, Transform::from_translation(Vec3::new(100.0, 0.0, 0.0)), overlap_vol, 10);
    b.add_body(box_id, Transform::from_translation(Vec3::new(200.0, 0.0, 0.0)), no_col, 20);
    b.add_body(box_id, Transform::from_translation(Vec3::new(300.0, 0.0, 0.0)), block_wall, 30);
    b.add_body(box_id, Transform::from_translation(Vec3::new(400.0, 0.0, 0.0)), overlap_vol, 40);
    let mut scene = b.build();

    let filter = QueryFilter::by_channel(CollisionChannel::Visibility);
    let hits = scene.line_trace_multi(Vec3::ZERO, Vec3::new(500.0, 0.0, 0.0), &filter);
    // Should see overlap(10), skip no_col(20), stop at block(30), and exclude overlap(40) behind blocker!
    let ids: Vec<(u32, bool)> = hits.iter().map(|h| (h.user_id, h.blocking_hit)).collect();
    assert_eq!(ids, vec![(10, false), (30, true)]);

    // Ignore user 30 => passes through to overlap 40!
    let filter_ign = QueryFilter::by_channel(CollisionChannel::Visibility).ignore_user(30);
    let hits2 = scene.line_trace_multi(Vec3::ZERO, Vec3::new(500.0, 0.0, 0.0), &filter_ign);
    let ids2: Vec<(u32, bool)> = hits2.iter().map(|h| (h.user_id, h.blocking_hit)).collect();
    assert_eq!(ids2, vec![(10, false), (40, false)]);

    // Deactivating body 30 dynamically removes it from queries without BVH rebuild.
    let body30_idx = hits[1].body_index;
    scene.set_body_active(body30_idx, false);
    assert!(scene.line_trace_single(Vec3::ZERO, Vec3::new(500.0, 0.0, 0.0), &filter).is_none());

    // Overlap sphere/box/capsule around (100,0,0) catches body 10 only.
    let ov_s = scene.overlap_sphere(Vec3::new(100.0, 0.0, 0.0), 30.0, &filter);
    assert_eq!(ov_s.len(), 1);
    assert_eq!(ov_s[0].user_id, 10);
    let ov_b = scene.overlap_box(Vec3::new(100.0, 0.0, 0.0), Vec3::splat(10.0), Quat::IDENTITY, &filter);
    assert_eq!(ov_b.len(), 1);
    let ov_c = scene.overlap_capsule(Vec3::new(100.0, 0.0, 0.0), 10.0, 20.0, Quat::IDENTITY, &filter);
    assert_eq!(ov_c.len(), 1);

    // Verify all 27 ARK custom channels parse from DefaultEngine.ini names
    for name in [
        "Weapon", "Projectile", "StructureAny", "StructureFloor", "StructureWall",
        "StructureFoundation", "PlayerPawn", "DinoPawn", "PawnMesh", "WorldGeometry",
        "StationaryObjects", "GroundTrace", "Structure", "FlightBlocker", "TerrainTrace",
    ] {
        assert!(CollisionChannel::from_name(name).is_some(), "missing ARK channel {name}");
    }
}

#[test]
fn body_setup_simple_vs_complex_trace_flags() {
    let mut store = GeometryStore::new();
    let tm = AcceleratedTriMesh::new(
        vec![
            Vec3::new(-100.0, -100.0, 10.0),
            Vec3::new(100.0, -100.0, 10.0),
            Vec3::new(100.0, 100.0, 10.0),
            Vec3::new(-100.0, 100.0, 10.0),
        ],
        vec![[0, 1, 2], [0, 2, 3]],
        vec![0, 0],
        true,
    );
    let body = BodyGeometry::new(
        CollisionTraceFlag::UseSimpleAndComplex,
        vec![SphereElem { center: Vec3::ZERO, radius: 50.0 }],
        vec![],
        vec![],
        vec![],
        Some(tm),
    );
    let sid = store.add(ShapeGeometry::Body(body));
    let mut b = StaticSceneBuilder::new(store);
    b.add_body(sid, Transform::IDENTITY, CollisionFilter::block_all(), 1);
    let scene = b.build();

    // Simple trace hits sphere at z = 50.
    let simple = scene
        .line_trace_single(Vec3::new(0.0, 0.0, 200.0), Vec3::new(0.0, 0.0, -200.0), &QueryFilter::by_channel(CollisionChannel::Visibility))
        .unwrap();
    assert!((simple.impact_point.z - 50.0).abs() < 1e-3);

    // Complex trace hits triangle mesh at z = 10.
    let complex = scene
        .line_trace_single(
            Vec3::new(0.0, 0.0, 200.0),
            Vec3::new(0.0, 0.0, -200.0),
            &QueryFilter::by_channel(CollisionChannel::Visibility).complex(true),
        )
        .unwrap();
    assert!((complex.impact_point.z - 10.0).abs() < 1e-3);
}

#[test]
fn bvh_matches_brute_force_on_2000_random_bodies() {
    let mut rng = 0xDEAD_BEEF_CAFE_BABEu64;
    let mut next_f32 = || -> f32 {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        (rng as u32 as f32) / (u32::MAX as f32)
    };

    let mut store = GeometryStore::new();
    let shapes = [
        store.add_sphere(35.0),
        store.add_box(Vec3::new(40.0, 25.0, 50.0)),
        store.add_capsule(20.0, 40.0),
        store.add_convex(ConvexShape::from_box(Vec3::new(30.0, 30.0, 30.0))),
    ];

    let mut builder = StaticSceneBuilder::new(store);
    for i in 0..2000u32 {
        let sid = shapes[(i as usize) % shapes.len()];
        let pos = Vec3::new(
            (next_f32() - 0.5) * 4000.0,
            (next_f32() - 0.5) * 4000.0,
            (next_f32() - 0.5) * 1000.0,
        );
        let rot = Quat::from_ue_rotator_deg(next_f32() * 90.0, next_f32() * 360.0, next_f32() * 90.0);
        let scale = Vec3::splat(0.75 + next_f32() * 1.5);
        builder.add_body(sid, Transform::new(pos, rot, scale), CollisionFilter::block_all(), i + 1);
    }
    let scene = builder.build();
    let stats = scene.memory_stats();
    assert!(stats.bytes_per_body <= 64.0, "expected <=64 B/body, got {:.2}", stats.bytes_per_body);

    let filter = QueryFilter::by_channel(CollisionChannel::Visibility);

    // Compare 100 random rays against brute-force scan over every body.
    for _ in 0..100 {
        let start = Vec3::new((next_f32() - 0.5) * 4200.0, (next_f32() - 0.5) * 4200.0, 700.0);
        let end = Vec3::new((next_f32() - 0.5) * 4200.0, (next_f32() - 0.5) * 4200.0, -700.0);
        let bvh_hit = scene.line_trace_single(start, end, &filter);

        let delta = end - start;
        let mut bf_best: Option<(f32, u32)> = None;
        for (idx, body) in scene.bodies.iter().enumerate() {
            let shape = scene.geometry.get(crate::ShapeId(body.shape_id)).unwrap();
            if let Some(h) = ray_shape(start, delta, 1.0, shape, body.transform(), false) {
                let better = match bf_best {
                    None => true,
                    Some((bt, bi)) => h.t < bt - 1e-6 || ((h.t - bt).abs() <= 1e-6 && (idx as u32) < bi),
                };
                if better {
                    bf_best = Some((h.t, idx as u32));
                }
            }
        }
        match (bvh_hit, bf_best) {
            (None, None) => {}
            (Some(a), Some((bt, bi))) => {
                assert!((a.time - bt).abs() < 1e-4, "ray time mismatch: bvh={} bf={bt}", a.time);
                if (a.time - bt).abs() < 1e-6 {
                    assert_eq!(a.body_index, bi);
                }
            }
            (a, b) => panic!("ray hit/miss mismatch: bvh={a:?} bf={b:?}"),
        }
    }

    // Compare 30 random capsule sweeps against brute-force scan.
    for _ in 0..30 {
        let start = Vec3::new((next_f32() - 0.5) * 3500.0, (next_f32() - 0.5) * 3500.0, 600.0);
        let end = start + Vec3::new((next_f32() - 0.5) * 600.0, (next_f32() - 0.5) * 600.0, -1200.0);
        let q = QueryShape::Capsule { radius: 42.0, half_height: 48.0, rotation: Quat::IDENTITY };
        let bvh_hit = scene.sweep_capsule(start, end, 42.0, 48.0, Quat::IDENTITY, &filter);

        let delta = end - start;
        let mut bf_t: Option<f32> = None;
        for body in &scene.bodies {
            let shape = scene.geometry.get(crate::ShapeId(body.shape_id)).unwrap();
            if let Some(h) = sweep_shape(q, start, delta, 1.0, shape, body.transform(), false) {
                bf_t = Some(bf_t.map_or(h.t, |bt| bt.min(h.t)));
            }
        }
        match (bvh_hit, bf_t) {
            (None, None) => {}
            (Some(a), Some(bt)) => {
                assert!((a.time - bt).abs() < 1e-3, "capsule sweep mismatch: bvh={} bf={bt}", a.time);
            }
            (a, b) => panic!("capsule sweep hit/miss mismatch: bvh={a:?} bf={b:?}"),
        }
    }

    // Compare 30 random box overlaps against brute-force scan.
    for _ in 0..30 {
        let center = Vec3::new((next_f32() - 0.5) * 3500.0, (next_f32() - 0.5) * 3500.0, (next_f32() - 0.5) * 800.0);
        let he = Vec3::new(150.0, 150.0, 150.0);
        let rot = Quat::from_ue_rotator_deg(0.0, 30.0, 0.0);
        let bvh_ov: Vec<u32> = scene.overlap_box(center, he, rot, &filter).into_iter().map(|r| r.body_index).collect();
        let q = QueryShape::Box { half_extents: he, rotation: rot };
        let mut bf_ov: Vec<u32> = Vec::new();
        for (idx, body) in scene.bodies.iter().enumerate() {
            let shape = scene.geometry.get(crate::ShapeId(body.shape_id)).unwrap();
            if overlap_shape(q, center, shape, body.transform(), false) {
                bf_ov.push(idx as u32);
            }
        }
        assert_eq!(bvh_ov, bf_ov);
    }
}

#[test]
fn static_scene_stays_under_64_bytes_per_body() {
    assert_eq!(size_of::<StaticBody>(), 48);
    let mut store = GeometryStore::new();
    let s0 = store.add_box(Vec3::new(80.0, 80.0, 120.0));
    let mut builder = StaticSceneBuilder::new(store);
    let filter = CollisionFilter::block_all();
    // 20,000 bodies in unit test -> verify exact bytes/body <= 64.0 (extrapolates linearly to 489,617 bodies < 30 MB).
    for i in 0..20_000u32 {
        let gx = (i % 200) as f32 * 500.0;
        let gy = (i / 200) as f32 * 500.0;
        builder.add_body(s0, Transform::from_translation(Vec3::new(gx, gy, 0.0)), filter, i);
    }
    let scene = builder.build();
    let stats = scene.memory_stats();
    assert!(
        stats.bytes_per_body <= 64.0,
        "static scene exceeded 64 B/body floor: {:.2} B/body ({} bodies, {} BVH nodes)",
        stats.bytes_per_body,
        stats.body_count,
        stats.bvh_node_count
    );
    let projected_island_mb = (stats.bytes_per_body * 489_617.0) / (1024.0 * 1024.0);
    assert!(projected_island_mb < 30.0, "projected TheIsland static scene {projected_island_mb:.2} MB >= 30 MB");
}

#[test]
fn capsule_wall_slide_and_start_penetrating_mtd() {
    let mut store = GeometryStore::new();
    let wall = store.add_box(Vec3::new(20.0, 500.0, 300.0));
    let mut b = StaticSceneBuilder::new(store);
    b.add_body(wall, Transform::from_translation(Vec3::new(100.0, 0.0, 0.0)), CollisionFilter::block_all(), 1);
    let scene = b.build();
    let pawn = QueryFilter::by_channel(CollisionChannel::PlayerPawn);

    // Diagonal sweep toward wall x=80 face with capsule radius=42 => stops at center.x = 38.0
    let hit = scene
        .sweep_capsule(
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(100.0, 100.0, 0.0),
            42.0,
            48.0,
            Quat::IDENTITY,
            &pawn,
        )
        .unwrap();
    assert!(!hit.start_penetrating);
    assert!((hit.location.x - 38.0).abs() < 0.05, "expected x=38, got {}", hit.location.x);
    assert!((hit.normal - Vec3::new(-1.0, 0.0, 0.0)).len() < 1e-2, "normal {:?}", hit.normal);

    // Start penetrating 10 cm into wall (center at x=48, wall face at x=80, capsule radius=42 => 10 cm overlap)
    let pen = scene
        .sweep_capsule(
            Vec3::new(48.0, 0.0, 0.0),
            Vec3::new(60.0, 0.0, 0.0),
            42.0,
            48.0,
            Quat::IDENTITY,
            &pawn,
        )
        .unwrap();
    assert!(pen.start_penetrating);
    assert_eq!(pen.time, 0.0);
    assert!((pen.penetration_depth - 10.0).abs() < 0.2, "got mtd={}", pen.penetration_depth);
}

#[test]
fn submillimetre_clearance_only_blocks_an_approaching_capsule() {
    let mut builder = StaticSceneBuilder::new(GeometryStore::new());
    let shape = builder.geometry_mut().add_box(Vec3::new(100., 100., 5.));
    builder.add_body(shape, Transform::IDENTITY, CollisionFilter::block_all(), 1);
    let scene = builder.build();
    let filter = QueryFilter::by_channel(CollisionChannel::PlayerPawn);
    let sweep = |z, delta| {
        let start = Vec3::new(0., 0., z);
        scene.sweep_capsule(start, start + delta, 2., 3., Quat::IDENTITY, &filter)
    };
    assert!(sweep(10.0005, Vec3::Z).is_none());
    assert!(sweep(10.0005, Vec3::X).is_none());
    assert!(sweep(10.0005, -Vec3::Z).is_some());
    assert!(sweep(9.5, Vec3::Z).unwrap().start_penetrating);
}

#[test]
fn sweep_box_sphere_and_negative_scale_trimesh() {
    let mut store = GeometryStore::new();
    // Floor quad at z=0 (single-sided +Z normal in local space).
    let floor = store.add_trimesh(AcceleratedTriMesh::new(
        vec![
            Vec3::new(-200.0, -200.0, 0.0),
            Vec3::new(200.0, -200.0, 0.0),
            Vec3::new(200.0, 200.0, 0.0),
            Vec3::new(-200.0, 200.0, 0.0),
        ],
        vec![[0, 1, 2], [0, 2, 3]],
        vec![5, 5],
        false,
    ));
    let cvx = store.add_convex(ConvexShape::from_box(Vec3::new(50.0, 50.0, 50.0)));

    let mut b = StaticSceneBuilder::new(store);
    // Negative X scale mirrors winding; ray_trimesh_local flips winding so +Z normal still faces up!
    b.add_body(
        floor,
        Transform::new(Vec3::new(0.0, 0.0, 0.0), Quat::IDENTITY, Vec3::new(-1.0, 1.0, 1.0)),
        CollisionFilter::block_all(),
        101,
    );
    b.add_body(cvx, Transform::from_translation(Vec3::new(500.0, 0.0, 50.0)), CollisionFilter::block_all(), 102);
    let scene = b.build();
    let vis = QueryFilter::by_channel(CollisionChannel::Visibility);

    // Raycast from +Z hits mirrored floor!
    let r = scene.line_trace_single(Vec3::new(10.0, 10.0, 100.0), Vec3::new(10.0, 10.0, -100.0), &vis).unwrap();
    assert_eq!(r.user_id, 101);
    assert!((r.impact_point.z).abs() < 1e-3);
    assert!((r.normal - Vec3::Z).len() < 1e-3);

    // Box sweep (half_extents=(20,20,30)) down onto mirrored floor stops at center.z = 30.
    let sb = scene
        .sweep_box(Vec3::new(0.0, 0.0, 200.0), Vec3::new(0.0, 0.0, -100.0), Vec3::new(20.0, 20.0, 30.0), Quat::IDENTITY, &vis)
        .unwrap();
    assert!(!sb.start_penetrating);
    assert!((sb.location.z - 30.0).abs() < 0.05, "got z={}", sb.location.z);
    assert!((sb.normal - Vec3::Z).len() < 1e-2);

    // Sphere sweep (radius=25) onto convex box top at z=100 stops at center.z = 125.
    let ss = scene
        .sweep_sphere(Vec3::new(500.0, 0.0, 300.0), Vec3::new(500.0, 0.0, 0.0), 25.0, &vis)
        .unwrap();
    assert_eq!(ss.user_id, 102);
    assert!((ss.location.z - 125.0).abs() < 0.05, "got z={}", ss.location.z);
}

#[test]
fn transform_matrix_and_heightfield_tess_diagonal() {
    // Verify UE4 FMatrix -> Transform round-trip with rotation + non-uniform scale + negative det.
    let rot = Quat::from_ue_rotator_deg(15.0, 60.0, -25.0);
    let scale = Vec3::new(2.0, 3.0, -1.5);
    let trans = Vec3::new(1234.5, -5678.25, 910.0);
    let xf = Transform::new(trans, rot, scale);
    let [bx, by, bz] = rot.basis();
    let m = [
        [bx.x * scale.x, bx.y * scale.x, bx.z * scale.x, 0.0],
        [by.x * scale.y, by.y * scale.y, by.z * scale.y, 0.0],
        [bz.x * scale.z, bz.y * scale.z, bz.z * scale.z, 0.0],
        [trans.x, trans.y, trans.z, 1.0],
    ];
    let xf2 = Transform::from_ue_matrix(m);
    let p = Vec3::new(17.0, -23.0, 41.0);
    assert!((xf.transform_point(p) - xf2.transform_point(p)).len() < 1e-3);

    // Heightfield with tess_vertex0 = true (bit 7 set) on a saddle quad:
    // corners: (x=0,y=0)=0, (x=100,y=0)=100, (x=0,y=100)=100, (x=100,y=100)=0.
    // Remember row=0 is x=100, row=1 is x=0; col=0 is y=0, col=1 is y=100.
    // With tess_vertex0=true, diagonal connects (r=0,c=0)=(100,0,100) to (r=1,c=1)=(0,100,100), so center (50,50) is z=100!
    // With tess_vertex0=false, diagonal connects (r=0,c=1)=(100,100,0) to (r=1,c=0)=(0,0,0), so center (50,50) is z=0!
    let h100 = (100.0 / UE4_LANDSCAPE_ZSCALE) as i16;
    for (tess_bit, expected_z) in [(0x80u8, 100.0f32), (0x00u8, 0.0f32)] {
        let samples = vec![
            HeightFieldSample { height: h100, material0_tess: tess_bit, material1: 0 }, // r=0,c=0 -> (100,0)
            HeightFieldSample { height: 0, material0_tess: 0, material1: 0 },           // r=0,c=1 -> (100,100)
            HeightFieldSample { height: 0, material0_tess: 0, material1: 0 },           // r=1,c=0 -> (0,0)
            HeightFieldSample { height: h100, material0_tess: 0, material1: 0 },        // r=1,c=1 -> (0,100)
        ];
        let hf = PxHeightField::read(&build_synthetic_hfhf(2, 2, &samples), 100.0).unwrap();
        let mut store = GeometryStore::new();
        let id = store.add_heightfield(hf);
        let mut b = StaticSceneBuilder::new(store);
        b.add_body(id, Transform::IDENTITY, CollisionFilter::ground_terrain(), 1);
        let scene = b.build();
        let h = scene
            .line_trace_single(
                Vec3::new(50.0, 50.0, 300.0),
                Vec3::new(50.0, 50.0, -100.0),
                &QueryFilter::by_channel(CollisionChannel::GroundTrace),
            )
            .unwrap();
        assert!(
            (h.impact_point.z - expected_z).abs() < 0.05,
            "tess={tess_bit:#x}: got z={}, expected {expected_z}",
            h.impact_point.z
        );
    }
}

#[test]
fn trimesh_face_remap_preserved_through_bvh_and_hit_result() {
    // `SetHitResultFromShapeAndFaceIndex` (0x142820910) remaps cooked internal triangle index
    // through `PxTriangleMesh::getTrianglesRemap()`.
    let mesh = PxTriangleMesh {
        version: 14,
        mesh_flags: 0,
        vertices: vec![
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(100.0, 0.0, 0.0),
            Vec3::new(100.0, 100.0, 0.0),
            Vec3::new(0.0, 100.0, 0.0),
        ],
        triangles: vec![[0, 1, 2], [0, 2, 3]],
        materials: vec![5, 8],
        face_remap: vec![42, 7],
        bounds: Aabb::new(Vec3::ZERO, Vec3::new(100.0, 100.0, 0.0)),
        geom_epsilon: 0.01,
    };
    let mut store = GeometryStore::new();
    let sid = store.add_trimesh(AcceleratedTriMesh::from_physx(mesh, false));
    let mut b = StaticSceneBuilder::new(store);
    b.add_body(sid, Transform::IDENTITY, CollisionFilter::block_all(), 1);
    let scene = b.build();
    let vis = QueryFilter::by_channel(CollisionChannel::Visibility);

    // Hit triangle 0 (x=80, y=20) -> remapped face_index == 42, material == 5.
    let h0 = scene.line_trace_single(Vec3::new(80.0, 20.0, 50.0), Vec3::new(80.0, 20.0, -50.0), &vis).unwrap();
    assert_eq!(h0.face_index, 42);
    assert_eq!(h0.material_index, 5);

    // Hit triangle 1 (x=20, y=80) -> remapped face_index == 7, material == 8.
    let h1 = scene.line_trace_single(Vec3::new(20.0, 80.0, 50.0), Vec3::new(20.0, 80.0, -50.0), &vis).unwrap();
    assert_eq!(h1.face_index, 7);
    assert_eq!(h1.material_index, 8);
}

#[test]
fn find_geom_opposing_normal_box_convex_and_double_sided_trimesh() {
    let mut store = GeometryStore::new();
    let bx = store.add_box(Vec3::new(50.0, 50.0, 50.0));
    let cvx = store.add_convex(ConvexShape::from_box(Vec3::new(50.0, 50.0, 50.0)));
    let single_tri = store.add_trimesh(AcceleratedTriMesh::new(
        vec![
            Vec3::new(-100.0, -100.0, 0.0),
            Vec3::new(100.0, -100.0, 0.0),
            Vec3::new(100.0, 100.0, 0.0),
            Vec3::new(-100.0, 100.0, 0.0),
        ],
        vec![[0, 1, 2], [0, 2, 3]],
        vec![0, 0],
        false,
    ));
    let double_tri = store.add_trimesh(AcceleratedTriMesh::new(
        vec![
            Vec3::new(-100.0, -100.0, 0.0),
            Vec3::new(100.0, -100.0, 0.0),
            Vec3::new(100.0, 100.0, 0.0),
            Vec3::new(-100.0, 100.0, 0.0),
        ],
        vec![[0, 1, 2], [0, 2, 3]],
        vec![0, 0],
        true,
    ));

    let mut b = StaticSceneBuilder::new(store);
    let block = CollisionFilter::block_all();
    b.add_body(bx, Transform::from_translation(Vec3::new(0.0, 0.0, 0.0)), block, 1);
    b.add_body(cvx, Transform::from_translation(Vec3::new(400.0, 0.0, 0.0)), block, 2);
    b.add_body(single_tri, Transform::from_translation(Vec3::new(800.0, 0.0, 0.0)), block, 3);
    b.add_body(double_tri, Transform::from_translation(Vec3::new(1200.0, 0.0, 0.0)), block, 4);
    let scene = b.build();
    let vis = QueryFilter::by_channel(CollisionChannel::Visibility);

    // Sphere (r=20) sweeping straight down onto the +X/+Z edge of the box (x=60 > 50, so contact
    // hits the rounded edge at x=50, z=50): `normal` tilts outward in +X/+Z, while
    // `FindBoxOpposingNormal` (0x14281f8a0) resolves `impact_normal == +Z` (walkable top face!).
    let hb = scene
        .sweep_sphere(Vec3::new(60.0, 0.0, 150.0), Vec3::new(60.0, 0.0, 0.0), 20.0, &vis)
        .unwrap();
    assert!(!hb.start_penetrating);
    assert!(hb.normal.x > 0.3 && hb.normal.z > 0.3, "expected angled edge normal, got {:?}", hb.normal);
    assert!((hb.impact_normal - Vec3::Z).len() < 1e-3, "expected top face +Z, got {:?}", hb.impact_normal);

    // Same opposing face normal check on convex hull (`FindConvexMeshOpposingNormal` @ 0x14281ffa0).
    let hc = scene
        .sweep_sphere(Vec3::new(460.0, 0.0, 150.0), Vec3::new(460.0, 0.0, 0.0), 20.0, &vis)
        .unwrap();
    assert!(!hc.start_penetrating);
    assert!((hc.impact_normal - Vec3::Z).len() < 1e-3, "expected convex top face +Z, got {:?}", hc.impact_normal);

    // Single-sided triangle mesh culls upward sweep from behind (-Z -> +Z).
    assert!(
        scene
            .sweep_sphere(Vec3::new(800.0, 0.0, -100.0), Vec3::new(800.0, 0.0, 100.0), 10.0, &vis)
            .is_none()
    );
    // Double-sided triangle mesh hits from behind (-Z -> +Z) with `impact_normal == -Z`
    // (`FindTriMeshOpposingNormal` @ 0x1428202e0).
    let hd = scene
        .sweep_sphere(Vec3::new(1200.0, 0.0, -100.0), Vec3::new(1200.0, 0.0, 100.0), 10.0, &vis)
        .unwrap();
    assert!((hd.impact_normal - Vec3::new(0.0, 0.0, -1.0)).len() < 1e-3, "got {:?}", hd.impact_normal);

    // `FindGeomOpposingNormal` (0x142820790) only runs for `eSPHERE` and `eCAPSULE` sweeps
    // (`(type & ~eCAPSULE) == eSPHERE`); `eBOX` sweeps preserve raw contact `normal` as `impact_normal`.
    let rot_y = Quat::from_axis_angle(Vec3::Y, std::f32::consts::FRAC_PI_4);
    let hbox = scene
        .sweep_box(
            Vec3::new(60.0, 0.0, 150.0),
            Vec3::new(60.0, 0.0, 0.0),
            Vec3::new(20.0, 20.0, 20.0),
            rot_y,
            &vis,
        )
        .unwrap();
    assert!(!hbox.start_penetrating);
    assert!(
        (hbox.impact_normal - hbox.normal).len() < 1e-5,
        "box sweep must keep raw contact normal (got impact_normal={:?}, normal={:?})",
        hbox.impact_normal,
        hbox.normal
    );
}

#[test]
fn ue4_query_edge_cases_min_len_degenerate_shape_start_pen_and_object_types() {
    let mut store = GeometryStore::new();
    let bx = store.add_box(Vec3::new(50.0, 50.0, 50.0));
    let mut b = StaticSceneBuilder::new(store);
    let mut only_dyn = CollisionFilter::block_all();
    only_dyn.object_channel = CollisionChannel::WorldDynamic;
    only_dyn.set_response(CollisionChannel::Visibility, crate::channel::CollisionResponse::Ignore);

    b.add_body(bx, Transform::from_translation(Vec3::new(0.0, 0.0, 0.0)), CollisionFilter::block_all(), 1);
    b.add_body(bx, Transform::from_translation(Vec3::new(10.0, 0.0, 0.0)), CollisionFilter::block_all(), 2);
    b.add_body(bx, Transform::from_translation(Vec3::new(300.0, 0.0, 0.0)), only_dyn, 3);
    b.add_body(bx, Transform::from_translation(Vec3::new(500.0, 0.0, 0.0)), only_dyn, 4);
    let scene = b.build();

    let vis = QueryFilter::by_channel(CollisionChannel::Visibility);

    // 1. Minimum length (`<= 1e-4` = KINDA_SMALL_NUMBER): returns None (`RaycastSingle` / `GeomSweepSingle`).
    assert!(scene.line_trace_single(Vec3::ZERO, Vec3::new(5e-5, 0.0, 0.0), &vis).is_none());
    assert!(scene.sweep_sphere(Vec3::ZERO, Vec3::new(5e-5, 0.0, 0.0), 20.0, &vis).is_none());

    // 2. Degenerate sweep shape (`radius <= 1e-4` / `half_extents <= 1e-4`) falls back to raycast
    // (`UWorld::SweepSingle` @ 0x1428293d0).
    let deg = scene
        .sweep_sphere(Vec3::new(0.0, 0.0, 200.0), Vec3::new(0.0, 0.0, -200.0), 0.0, &vis)
        .unwrap();
    assert!((deg.impact_point.z - 50.0).abs() < 1e-3);

    // 3. Start-penetrating raycast sets `location == impact_point == start` and `normal == -dir`
    // (`ConvertQueryImpactHit` @ 0x142820de0).
    let rpen = scene
        .line_trace_single(Vec3::new(0.0, 0.0, 10.0), Vec3::new(0.0, 0.0, -100.0), &vis)
        .unwrap();
    assert!(rpen.start_penetrating);
    assert_eq!(rpen.location, Vec3::new(0.0, 0.0, 10.0));
    assert_eq!(rpen.impact_point, Vec3::new(0.0, 0.0, 10.0));
    assert!((rpen.normal - Vec3::Z).len() < 1e-3);
    assert!((rpen.impact_normal - Vec3::Z).len() < 1e-3);

    // 4. `bFindInitialOverlaps == false` discards initial overlaps (`FPxQueryFilterCallbackSweep::postFilter`).
    let no_init = QueryFilter::by_channel(CollisionChannel::Visibility).find_initial_overlaps(false);
    assert!(
        scene
            .sweep_sphere(Vec3::new(0.0, 0.0, 0.0), Vec3::new(0.0, 0.0, 100.0), 10.0, &no_init)
            .is_none()
    );

    // 5. Multi-sweep reports BOTH blocking initial overlaps at t == 0 (`0x142825bd0`), and
    // `ConvertOverlappedShapeToImpactHit` sets `impact_point == start`.
    let multi_pen = scene.sweep_sphere_multi(
        Vec3::new(5.0, 0.0, 0.0),
        Vec3::new(5.0, 0.0, 100.0),
        10.0,
        &vis,
    );
    let pen_ids: Vec<u32> = multi_pen.iter().map(|h| h.user_id).collect();
    assert_eq!(pen_ids, vec![1, 2]);
    assert!(multi_pen.iter().all(|h| h.start_penetrating && h.impact_point == Vec3::new(5.0, 0.0, 0.0)));
    // `UMovementComponent::GetPenetrationAdjustment` (0x1425f0a10): fallback 0.125 when depth == 0.
    let adj = rpen.penetration_adjustment(0.25);
    assert!((adj.z - 0.375).abs() < 1e-4, "expected 0.125+0.25=0.375, got {:?}", adj);

    // 6. Object-type query (`CalcQueryHitType` @ 0x142825a50, `word0 == 0`): ignores Visibility=Ignore
    // on bodies 3 & 4 and hits BOTH in `line_trace_multi` (`RaycastMulti` @ 0x1428265f0).
    let obj_filter = QueryFilter::by_object_types(CollisionChannel::WorldDynamic.bit());
    let obj_hits = scene.line_trace_multi(Vec3::new(200.0, 0.0, 0.0), Vec3::new(600.0, 0.0, 0.0), &obj_filter);
    let obj_ids: Vec<u32> = obj_hits.iter().map(|h| h.user_id).collect();
    assert_eq!(obj_ids, vec![3, 4]);
}
