    use super::*;

    #[test]
    fn physx_abi_struct_sizes_and_offsets_match_linux_binary() {
        assert_eq!(std::mem::size_of::<PxTransform>(), 28);
        assert_eq!(std::mem::size_of::<PxFilterData>(), 16);
        assert_eq!(std::mem::size_of::<PxQueryFilterData>(), 20);
        assert_eq!(std::mem::size_of::<PxOverlapHit>(), 24);
        assert_eq!(std::mem::size_of::<PxSweepHit>(), 56);
        assert_eq!(std::mem::size_of::<PxRaycastHit>(), 64);
        assert_eq!(std::mem::offset_of!(PxRaycastCallback, has_block), 0x48);
        assert_eq!(std::mem::offset_of!(PxRaycastCallback, touches), 0x50);
        assert_eq!(std::mem::offset_of!(PxRaycastCallback, max_nb_touches), 0x58);
        assert_eq!(std::mem::offset_of!(PxRaycastCallback, nb_touches), 0x5c);
        assert_eq!(std::mem::offset_of!(PxOverlapCallback, has_block), 0x20);
        assert_eq!(std::mem::offset_of!(PxOverlapCallback, touches), 0x28);
        assert_eq!(std::mem::offset_of!(PxOverlapCallback, max_nb_touches), 0x30);
        assert_eq!(std::mem::offset_of!(PxOverlapCallback, nb_touches), 0x34);
        assert_eq!(std::mem::offset_of!(PxSweepCallback, has_block), 0x40);
        assert_eq!(std::mem::offset_of!(PxSweepCallback, touches), 0x48);
        assert_eq!(std::mem::offset_of!(PxSweepCallback, max_nb_touches), 0x50);
        assert_eq!(std::mem::offset_of!(PxSweepCallback, nb_touches), 0x54);
        assert_eq!(std::mem::offset_of!(PxConvexMeshGeom, convex_mesh), 0x20);
        assert_eq!(std::mem::offset_of!(PxConvexMeshGeom, mesh_flags), 0x28);
        assert_eq!(std::mem::offset_of!(PxTriangleMeshGeom, mesh_flags), 0x20);
        assert_eq!(std::mem::offset_of!(PxTriangleMeshGeom, triangle_mesh), 0x28);
    }

    #[test]
    fn query_only_classification_matches_init_instance_body() {
        // Large QueryAndPhysics rock (scale 2.0 * bounds 200 = 400 >= 250) stays solid.
        assert!(!is_query_only_instance(3, false, 200.0, [2.0, 1.0, 1.0]));
        // Small rock/bush (scale 1.0 * bounds 180 = 180 < 250) forced QueryOnly even if comp is QueryAndPhysics!
        assert!(is_query_only_instance(3, false, 180.0, [1.0, 1.0, 1.0]));
        // Falling tree always QueryOnly regardless of size.
        assert!(is_query_only_instance(3, true, 1000.0, [5.0, 5.0, 5.0]));
        // Component natively QueryOnly (1) is always QueryOnly.
        assert!(is_query_only_instance(1, false, 1000.0, [5.0, 5.0, 5.0]));
        // NoCollision (0) with large bounds stays non-QueryOnly (0).
        assert!(!is_query_only_instance(0, false, 500.0, [1.0, 1.0, 1.0]));
        // NoCollision (0) with small bounds (<250) gets upgraded to QueryOnly by SetCollisionEnabled(1)!
        assert!(is_query_only_instance(0, false, 100.0, [1.0, 1.0, 1.0]));
    }

    #[test]
    fn scale_proto_shape_handles_all_geoms_and_negative_scales() {
        let tf_pos = Transform3 {
            rot: [0.0, 0.0, 0.0, 1.0],
            trans: [100.0, 200.0, 300.0],
            scale: [2.0, 3.0, 4.0],
        };
        let bx = ProtoShape {
            geom: ProtoGeom::Box {
                half_extents: [10.0, 20.0, 30.0],
            },
            local_pose: PxTransform {
                q: [0.0, 0.0, 0.0, 1.0],
                p: [1.0, 2.0, 3.0],
            },
            filter_data: PxFilterData::default(),
            shape_flags: PX_SHAPE_FLAG_SCENE_QUERY,
            proto_shape_ptr: 0,
            local_aabb: ([-10.0; 3], [10.0; 3]),
        };
        let (sg, wp) = scale_proto_shape(&bx, &tf_pos, None).unwrap();
        let g = unsafe { sg.bx };
        assert_eq!(g.geom_type, 3);
        assert_eq!(g.half_extents, [20.0, 60.0, 120.0]);
        assert_eq!(wp.p, [102.0, 206.0, 312.0]);

        // Capsule non-uniform scaling matches AddShapesToRigidActor (rad_scale = max(|sx|,|sy|)).
        let cap = ProtoShape {
            geom: ProtoGeom::Capsule {
                radius: 10.0,
                half_height: 20.0,
                is_player_ragdoll: false,
            },
            local_pose: PxTransform::IDENTITY,
            filter_data: PxFilterData::default(),
            shape_flags: PX_SHAPE_FLAG_SCENE_QUERY,
            proto_shape_ptr: 0,
            local_aabb: ([-10.0; 3], [10.0; 3]),
        };
        let (sgc, _) = scale_proto_shape(&cap, &tf_pos, None).unwrap();
        let gc = unsafe { sgc.capsule };
        assert_eq!(gc.radius, 30.0); // 10 * max(2, 3) = 30
        assert_eq!(gc.half_height, 90.0); // (20 + 10) * 4 - 30 = 90

        // Negative determinant TriMesh switches to neg_mesh_override and applies mirror quat.
        let tf_neg = Transform3 {
            rot: [0.0, 0.0, 0.0, 1.0],
            trans: [0.0; 3],
            scale: [1.0, -2.0, 3.0],
        };
        let tri = ProtoShape {
            geom: ProtoGeom::TriMesh {
                mesh: 0x20000,
                mesh_flags: 2,
            },
            local_pose: PxTransform::IDENTITY,
            filter_data: PxFilterData::default(),
            shape_flags: PX_SHAPE_FLAG_SCENE_QUERY,
            proto_shape_ptr: 0,
            local_aabb: ([-10.0; 3], [10.0; 3]),
        };
        let (sgt, wpt) = scale_proto_shape(&tri, &tf_neg, Some(0x30000)).unwrap();
        let gt = unsafe { sgt.trimesh };
        assert_eq!(gt.triangle_mesh, 0x30000);
        assert_eq!(gt.scale, [1.0, 2.0, 3.0]);
        assert_eq!(gt.mesh_flags, 2);
        // sy <= 0, sz > 0 -> 180 deg around Z: (0, 0, 1, ~0).
        assert!((wpt.q[2] - 1.0).abs() < 1e-5);

        // Convex with non-zero local_pose.p, non-identity local_pose.q, and base_scale matches
        // `UBodySetup::AddShapesToRigidActor` (`0x2c55225..0x2c5646c`):
        // - geom.scale = base_scale * |world_scale|
        // - local_pose.p = proto.local_pose.p * signed_min_abs(world_scale)
        let q90z = [
            0.0,
            0.0,
            std::f32::consts::FRAC_1_SQRT_2,
            std::f32::consts::FRAC_1_SQRT_2,
        ];
        let cvx = ProtoShape {
            geom: ProtoGeom::Convex {
                mesh: 0x40000,
                mesh_flags: 0,
                base_scale: [1.5, 2.0, 0.5],
            },
            local_pose: PxTransform {
                q: q90z,
                p: [10.0, -4.0, 2.0],
            },
            filter_data: PxFilterData::default(),
            shape_flags: PX_SHAPE_FLAG_SCENE_QUERY,
            proto_shape_ptr: 0,
            local_aabb: ([-10.0; 3], [10.0; 3]),
        };
        let (sgv, wpv) = scale_proto_shape(&cvx, &tf_pos, None).unwrap();
        let gv = unsafe { sgv.convex };
        assert_eq!(gv.geom_type, 4);
        assert_eq!(gv.convex_mesh, 0x40000);
        assert_eq!(gv.scale, [3.0, 6.0, 2.0]);
        // min_abs([2, 3, 4]) = 2.0 -> p = [100 + 20, 200 - 8, 300 + 4]
        assert_eq!(wpv.p, [120.0, 192.0, 304.0]);
        assert!((wpv.q[2] - q90z[2]).abs() < 1e-5 && (wpv.q[3] - q90z[3]).abs() < 1e-5);

        // Negative-determinant Convex uses neg_mesh_override, negates uniform_scale, and composes mq * local_pose.q.
        let (sgvn, wpvn) = scale_proto_shape(&cvx, &tf_neg, Some(0x50000)).unwrap();
        let gvn = unsafe { sgvn.convex };
        assert_eq!(gvn.convex_mesh, 0x50000);
        assert_eq!(gvn.scale, [1.5, 4.0, 1.5]);
        // min_signed([1, -2, 3]) < 0, min_abs = 1.0 -> uniform_scale = -1.0 -> p = [-10, 4, -2]
        assert_eq!(wpvn.p, [-10.0, 4.0, -2.0]);
        let expected_q = quat_normalize(quat_mul(mirror_quat_for_scale(-2.0, 3.0), q90z));
        for k in 0..4 {
            assert!((wpvn.q[k] - expected_q[k]).abs() < 1e-5);
        }
    }

    #[test]
    fn ray_and_swept_aabb_and_dda_2d_exact() {
        let hit = ray_aabb_intersect(
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            100.0,
            [20.0, -5.0, -5.0],
            [40.0, 5.0, 5.0],
        );
        assert_eq!(hit, Some(20.0));
        let miss = ray_aabb_intersect(
            [0.0, 10.0, 0.0],
            [1.0, 0.0, 0.0],
            100.0,
            [20.0, -5.0, -5.0],
            [40.0, 5.0, 5.0],
        );
        assert_eq!(miss, None);

        // Swept box of half-extent 5 from x=0 to x=100 hits box at x=[20, 40] at t=15.
        let sw = swept_aabb_intersect(
            [-5.0, -5.0, -5.0],
            [5.0, 5.0, 5.0],
            [1.0, 0.0, 0.0],
            100.0,
            [20.0, -5.0, -5.0],
            [40.0, 5.0, 5.0],
        );
        assert_eq!(sw, Some(15.0));

        // 2D DDA across 3 grid cells along diagonal visits monotonically increasing t_enter.
        let mut cells = Vec::new();
        let d = std::f32::consts::FRAC_1_SQRT_2;
        dda_2d_ray([100.0, 100.0, 0.0], [d, d, 0.0], 30_000.0, |cx, cy, t| {
            cells.push((cx, cy, t));
            true
        });
        assert!(cells.contains(&(0, 0, 0.0)));
        assert!(cells.iter().any(|&(cx, cy, _)| cx == 2 && cy == 2));
        for w in cells.windows(2) {
            assert!(w[1].2 >= w[0].2 - 1e-4);
        }
    }

    #[test]
    fn compact_bvh_matches_bruteforce_for_ray_overlap_and_sweep() {
        let mut items = Vec::new();
        for i in 0..200i32 {
            let x = (i % 20) as f32 * 50.0;
            let y = (i / 20) as f32 * 50.0;
            items.push((i, [x, y, 0.0], [x + 20.0, y + 20.0, 20.0]));
        }
        let bvh = CompactBvh::build(&items);
        assert!(!bvh.nodes.is_empty());

        // Overlap check
        let qmin = [140.0, 90.0, -5.0];
        let qmax = [260.0, 160.0, 25.0];
        let mut bvh_hits: Vec<i32> = Vec::new();
        bvh.traverse_aabb(qmin, qmax, |idx| {
            bvh_hits.push(idx);
            true
        });
        bvh_hits.sort();
        for &(i, bmin, bmax) in &items {
            if aabb_overlaps(bmin, bmax, qmin, qmax) {
                assert!(bvh_hits.contains(&i), "BVH overlap missed {i}");
            }
        }

        // Ray check
        let orig = [-50.0, 10.0, 10.0];
        let dir = [1.0, 0.0, 0.0];
        let mut max_t = 2000.0;
        let mut ray_hits = Vec::new();
        bvh.traverse_ray(orig, dir, &mut max_t, |idx, _mt| {
            ray_hits.push(idx);
            true
        });
        for &(i, bmin, bmax) in &items {
            if ray_aabb_intersect(orig, dir, 2000.0, bmin, bmax).is_some() {
                assert!(ray_hits.contains(&i), "BVH ray missed {i}");
            }
        }

        // Sweep check
        let mut smax_t = 2000.0;
        let mut sw_hits = Vec::new();
        bvh.traverse_sweep([-55.0, 5.0, 5.0], [-45.0, 15.0, 15.0], dir, &mut smax_t, |idx, _mt| {
            sw_hits.push(idx);
            true
        });
        for &(i, bmin, bmax) in &items {
            if swept_aabb_intersect([-55.0, 5.0, 5.0], [-45.0, 15.0, 15.0], dir, 2000.0, bmin, bmax).is_some() {
                assert!(sw_hits.contains(&i), "BVH sweep missed {i}");
            }
        }
    }

    #[test]
    fn cluster_tree_ray_and_sweep_prune_correctly() {
        let nodes = vec![
            FClusterNode {
                bound_min: [0.0, 0.0, 0.0],
                first_child: 1,
                bound_max: [1000.0, 1000.0, 100.0],
                last_child: 2,
                first_instance: 0,
                last_instance: 9,
            },
            FClusterNode {
                bound_min: [0.0, 0.0, 0.0],
                first_child: -1,
                bound_max: [200.0, 200.0, 100.0],
                last_child: -1,
                first_instance: 0,
                last_instance: 4,
            },
            FClusterNode {
                bound_min: [600.0, 0.0, 0.0],
                first_child: -1,
                bound_max: [800.0, 200.0, 100.0],
                last_child: -1,
                first_instance: 5,
                last_instance: 9,
            },
        ];
        let mut max_t = 1000.0;
        let mut order = Vec::new();
        traverse_cluster_tree_ray(
            &nodes,
            [-50.0, 50.0, 50.0],
            [1.0, 0.0, 0.0],
            0.0,
            &mut max_t,
            |f, l, mt| {
                order.push((f, l));
                // Simulate a blocking hit at distance 150 inside first leaf -> prunes second leaf (at x=600)!
                *mt = 150.0;
                true
            },
        );
        assert_eq!(order, vec![(0, 4)]);
    }

    #[test]
    fn filter_data_and_touch_pruning_match_physx() {
        let zero = PxFilterData {
            word0: 0,
            word1: 0,
            word2: 0,
            word3: 0,
        };
        let shape = PxFilterData {
            word0: 123,
            word1: 0x04,
            word2: 0x08,
            word3: 0x01,
        };
        assert!(px_filter_data_match(zero, shape));
        assert!(px_filter_data_match(
            PxFilterData {
                word0: 0,
                word1: 0x04,
                word2: 0,
                word3: 0
            },
            shape
        ));
        assert!(!px_filter_data_match(
            PxFilterData {
                word0: 0,
                word1: 0x10,
                word2: 0,
                word3: 0
            },
            shape
        ));

        let mut touches = [
            PxRaycastHit {
                distance: 100.0,
                ..Default::default()
            },
            PxRaycastHit {
                distance: 500.0,
                ..Default::default()
            },
            PxRaycastHit {
                distance: 200.0,
                ..Default::default()
            },
            PxRaycastHit {
                distance: 900.0,
                ..Default::default()
            },
        ];
        let mut nb = 4u32;
        prune_touches_beyond_block(&mut touches, &mut nb, 250.0, |h| h.distance);
        assert_eq!(nb, 2);
        let mut kept: Vec<f32> = touches[..2].iter().map(|h| h.distance).collect();
        kept.sort_by(|a, b| a.total_cmp(b));
        assert_eq!(kept, vec![100.0, 200.0]);
    }

    #[test]
    fn mixed_bitmap_visibility_and_hotswap_shared_state_invariants() {
        let entry = IsmPhysxEntry {
            ism: 0x100000,
            px_scene: 0x200000,
            phys_scene: 0x300000,
            body_setup: 0x400000,
            body_setup_flags_79: 0x60,
            num_instances: 130,
            all_query_only: false,
            query_only_bits: vec![0b1010_0101u64, 0x0000_0001u64, 0b10u64],
            world_min: [0.0; 3],
            world_max: [100.0; 3],
            grid_bounds: (0, 0, 0, 0),
            proto_body: 0,
            proto_actor: 0,
            proto_shapes: Vec::new(),
            neg_proto_body: 0,
            neg_mesh_ptrs: Vec::new(),
            mesh_local_min: [0.0; 3],
            mesh_local_max: [0.0; 3],
            cluster_pad: 2.0,
            accel: AccelMode::SmallList(Vec::new()),
        };
        assert!(entry.is_query_only(0));
        assert!(!entry.is_query_only(1));
        assert!(entry.is_query_only(2));
        assert!(entry.is_query_only(64));
        assert!(!entry.is_query_only(65));
        assert!(!entry.is_query_only(128));
        assert!(entry.is_query_only(129));
        assert!(!entry.is_query_only(130));
        assert!(!entry.is_query_only(-1));

        // Verify hot-swap shared state singleton initializes and round-trips cleanly.
        let s1 = shared_state() as *const SharedIsmPhysxState as usize;
        let s2 = shared_state() as *const SharedIsmPhysxState as usize;
        assert_eq!(s1, s2);
        assert_eq!(unsafe { (*(s1 as *const SharedIsmPhysxState)).magic }, STATE_MAGIC);
    }

    #[test]
    fn zero_shape_body_setup_scale_gate_matches_init_body() {
        // Positive scale requires bit 0x20; negative determinant requires bit 0x40 (`0x2c53ffe..0x2c54015`).
        assert!(!is_valid_body_scale([1.0, 1.0, 1.0], 0x00));
        assert!(!is_valid_body_scale([1.0, 1.0, 1.0], 0x40));
        assert!(is_valid_body_scale([1.0, 1.0, 1.0], 0x20));
        assert!(!is_valid_body_scale([-1.0, 1.0, 1.0], 0x20));
        assert!(is_valid_body_scale([-1.0, 1.0, 1.0], 0x40));
        assert!(!is_valid_body_scale([0.0, 0.0, 0.0], 0x60));
        assert!(!is_valid_body_scale([f32::NAN, 1.0, 1.0], 0x60));
    }
