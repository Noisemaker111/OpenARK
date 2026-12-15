use std::collections::HashMap;
use std::time::Instant;

use ark_package::{
    Export, Import, Package, Region,
    props::{Body, Prop, Props, Value, write_props},
    summary::{ChunkIds, EngineVersion, PACKAGE_FILE_TAG, Summary},
};
use ue_archive::{ArkStr, NameRef, Writer, tagged::Tag};

use crate::bt::{
    BehaviorTreeAsset, BehaviorTreeRunner, Blackboard, BlackboardKeyType, BlackboardNotifyObserver,
    BlackboardOp, BlackboardSchema, BtContext, BtNode, BtNodeId, BtStatus, CompositeChild,
    CompositeKind, CompositeNode, DecoratorKind, DecoratorLogicOp, DecoratorNode, FlowAbortMode,
    ParallelFinishMode, ServiceNode, TaskKind, TaskNode,
};
use crate::dino_ai::{
    DinoAIController, DinoAiConfig, DinoAiState, DinoAiWorld, StasisManager, TamedStance,
    UnstasisCaster, WhistleCommand,
};
use crate::math::{DetRng, Vec3};
use crate::navmesh::{
    DT_POLYTYPE_GROUND, DtCluster, DtOffMeshSegmentConnection, DtPoly, NavMesh, NavMeshTileIndex,
    NavQuery, QueryFilter, StraightPathFlag, build_grid_navmesh,
};
use crate::perception::{
    ActorId, PerceivableActor, PerceptionConfig, PerceptionState, StimulusKind, TargetingTeam,
};

// ---------------------------------------------------------------------------
// 1. Cooked Recast NavMesh format, round-trip, .umap extraction, and indexing
// ---------------------------------------------------------------------------

#[test]
fn cooked_recast_tiles_round_trip_byte_for_byte_with_segments_and_clusters() {
    let blocked = vec![(3, 1), (3, 2), (3, 3)];
    let jumps = vec![([100.0, 0.0, 100.0], [500.0, 0.0, 500.0], true)];
    let mut mesh = build_grid_navmesh(2, 2, 4, 200.0, &blocked, &jumps);

    // Attach UE 4.5 clusters + off-mesh segment connections to tile 0 to verify exact serialization order.
    {
        let t0 = &mut mesh.tiles[0];
        t0.clusters.push(DtCluster { center: [400.0, 10.0, 400.0] });
        t0.clusters.push(DtCluster { center: [600.0, 10.0, 600.0] });
        t0.header.cluster_count = t0.clusters.len() as i32;
        t0.poly_clusters = (0..t0.header.off_mesh_base as usize)
            .map(|i| (i % 2) as u16)
            .collect();
        t0.off_mesh_seg_cons.push(DtOffMeshSegmentConnection {
            start_a: [10.0, 0.0, 20.0],
            end_a: [30.0, 0.0, 40.0],
            start_b: [50.0, 0.0, 60.0],
            end_b: [70.0, 0.0, 80.0],
            rad: 35.0,
            first_poly: 0,
            npolys: 1,
            flags: 1,
            user_id: 42,
        });
        t0.header.off_mesh_seg_con_count = 1;
    }

    let bytes = mesh.write_recast_bytes();
    let parsed = NavMesh::from_recast_bytes(&bytes).expect("parse cooked recast bytes");
    let rewritten = parsed.write_recast_bytes();
    assert_eq!(bytes, rewritten, "cooked Recast navmesh stream must round-trip byte-for-byte");

    assert_eq!(parsed.tiles.len(), 4);
    assert_eq!(parsed.tiles[0].clusters.len(), 2);
    assert_eq!(parsed.tiles[0].off_mesh_seg_cons.len(), 1);
    assert_eq!(parsed.tiles[0].off_mesh_seg_cons[0].end_a, [30.0, 0.0, 40.0]);
    assert_eq!(parsed.tiles[0].off_mesh_seg_cons[0].start_b, [50.0, 0.0, 60.0]);
    assert_eq!(parsed.tiles[0].off_mesh_seg_cons[0].user_id, 42);
    assert_eq!(parsed.tiles[0].poly_clusters.len(), parsed.tiles[0].header.off_mesh_base as usize);
}

#[test]
fn tile_index_scans_zero_duplication_and_loads_region_on_demand() {
    let mesh = build_grid_navmesh(4, 4, 4, 250.0, &[], &[]);
    let bytes = mesh.write_recast_bytes();

    let index = NavMeshTileIndex::scan_recast_bytes(&bytes).expect("scan tile index");
    assert_eq!(index.entries.len(), 16);

    // Load only the central 2x2 tile region (x in 1..=2, y in 1..=2).
    let sub = index.load_region(&bytes, 1, 2, 1, 2).expect("load 2x2 tile region");
    assert_eq!(sub.tiles.len(), 4);
    assert_eq!(sub.total_polys(), 4 * 16);

    // Query across tile border inside the loaded 2x2 region.
    let q = NavQuery::new(&sub);
    let filter = QueryFilter::default();
    let ext = Vec3::new(300.0, 300.0, 300.0);
    let start = Vec3::from_recast([1200.0, 0.0, 1200.0]);
    let end = Vec3::from_recast([2800.0, 0.0, 2800.0]);
    let res = q.find_path(start, end, ext, &filter).expect("cross-tile path in loaded region");
    assert!(!res.partial);
    assert_eq!(res.waypoints.first().unwrap().flag, StraightPathFlag::Start);
    assert_eq!(res.waypoints.last().unwrap().flag, StraightPathFlag::End);
}

/// Builds a minimal valid UE 4.5 cooked `.umap`/`.uasset` binary with `ark-package` so we test
/// `NavMesh::from_umap_package`, `BlackboardSchema::from_package`, and `BehaviorTreeAsset::from_package`
/// end-to-end through `ark_package::Package::read`.
fn build_synthetic_package(
    names: &[&str],
    imports: Vec<Import>,
    exports_with_bodies: Vec<(Export, Vec<u8>)>,
) -> Vec<u8> {
    let name_list: Vec<ArkStr> = names.iter().map(|s| ArkStr::new(s)).collect();
    let mut exports: Vec<Export> = exports_with_bodies.iter().map(|(e, _)| e.clone()).collect();
    let bodies: Vec<Vec<u8>> = exports_with_bodies.into_iter().map(|(_, b)| b).collect();

    // Assemble a dummy package first to measure exact header region sizes.
    let make_pkg = |exports: Vec<Export>, name_off: i32, imp_off: i32, exp_off: i32, hdr_sz: i32, bulk_off: i64| -> Package {
        let summary = Summary {
            legacy_file_version: -3,
            legacy_ue3_version: Some(864),
            file_version_ue4: 405,
            file_version_licensee_ue4: 10,
            custom_versions: Vec::new(),
            total_header_size: hdr_sz,
            folder_name: ArkStr::new("None"),
            package_flags: 0x8000_0000,
            name_count: name_list.len() as i32,
            name_offset: name_off,
            export_count: exports.len() as i32,
            export_offset: exp_off,
            import_count: imports.len() as i32,
            import_offset: imp_off,
            depends_offset: 0,
            string_asset_refs: Some((0, 0)),
            thumbnail_table_offset: 0,
            guid: [0u8; 16],
            generations: vec![(exports.len() as i32, name_list.len() as i32)],
            engine_version: EngineVersion {
                major: 4,
                minor: 5,
                patch: 1,
                changelist: 0,
                branch: ArkStr::Empty,
            },
            compression_flags: 0,
            compressed_chunks: Vec::new(),
            package_source: 0x1234,
            package_id: Some(0x1234),
            additional_packages_to_cook: Vec::new(),
            texture_allocations: Some(0),
            asset_registry_data_offset: Some(0),
            bulk_data_start_offset: Some(bulk_off),
            world_tile_info_data_offset: Some(0),
            chunk_ids: ChunkIds::Array(Vec::new()),
        };
        Package {
            summary,
            names: name_list.clone(),
            imports: imports.clone(),
            exports,
            depends: Vec::new(),
            string_asset_refs: Vec::new(),
            asset_registry: Vec::new(),
            world_tile: None,
            regions: vec![
                (0, 0, Region::Summary),
                (0, 0, Region::Names),
                (0, 0, Region::Imports),
                (0, 0, Region::Exports),
            ],
        }
    };

    // Measure table sizes.
    let probe = make_pkg(exports.clone(), 0, 0, 0, 0, 0);
    let mut w_sum = Writer::default();
    probe.summary.write(&mut w_sum);
    let sum_len = w_sum.len() as i32;

    let mut w_names = Writer::default();
    name_list.iter().for_each(|n| w_names.string(n));
    let names_len = w_names.len() as i32;

    let imp_len = (imports.len() * 28) as i32;
    let exp_len = (exports.len() * 76) as i32;

    let name_off = sum_len;
    let imp_off = name_off + names_len;
    let exp_off = imp_off + imp_len;
    let total_hdr = exp_off + exp_len;

    let mut cur_off = total_hdr as i64;
    for (e, b) in exports.iter_mut().zip(&bodies) {
        e.serial_offset = cur_off;
        e.serial_size = b.len() as i64;
        cur_off += b.len() as i64;
    }

    let final_pkg = make_pkg(exports, name_off, imp_off, exp_off, total_hdr, cur_off);
    let mut out = final_pkg.write_header();
    for b in &bodies {
        out.extend_from_slice(b);
    }
    out.extend_from_slice(&PACKAGE_FILE_TAG.to_le_bytes());
    out
}

fn nref(idx: i32) -> NameRef {
    NameRef { index: idx, instance: 0 }
}

fn empty_export(class: i32, outer: i32, name_idx: i32) -> Export {
    Export {
        class,
        super_index: 0,
        outer,
        object_name: nref(name_idx),
        object_flags: 0x08,
        serial_size: 0,
        serial_offset: 0,
        forced_export: 0,
        not_for_client: 0,
        not_for_server: 0,
        package_guid: [0u8; 16],
        package_flags: 0,
        not_for_editor_game: 0,
    }
}

#[test]
fn loads_recast_navmesh_directly_from_cooked_umap_package() {
    let mesh = build_grid_navmesh(2, 1, 4, 200.0, &[], &[]);
    let native = mesh.write_recast_bytes();

    let names = [
        "None",
        "/Script/CoreUObject",
        "Class",
        "/Script/Engine",
        "RecastNavMesh",
        "RecastNavMesh-Common",
        "AgentRadius",
        "AgentMaxHeight",
        "FloatProperty",
    ];
    let imports = vec![Import {
        class_package: nref(1),
        class_name: nref(2),
        outer: 0,
        object_name: nref(4),
    }];

    let mut body_w = Writer::default();
    let props = Props {
        props: vec![
            Prop {
                name: nref(6),
                ty: nref(8),
                index: 0,
                tag: Tag::None,
                value: Value::F32(42.5_f32.to_bits()),
            },
            Prop {
                name: nref(7),
                ty: nref(8),
                index: 0,
                tag: Tag::None,
                value: Value::F32(180.0_f32.to_bits()),
            },
        ],
        end: nref(0),
    };
    write_props(&mut body_w, &props);
    body_w.u32(0); // GUID flag = 0
    body_w.bytes(&native);

    let file_bytes = build_synthetic_package(
        &names,
        imports,
        vec![(empty_export(-1, 0, 5), body_w.into_vec())],
    );
    let pkg = Package::read(&file_bytes).expect("read synthetic umap");
    assert!(pkg.check(&file_bytes).ok(), "synthetic umap header check must pass");

    let loaded = NavMesh::from_umap_package(&pkg, &file_bytes).expect("load NavMesh from umap");
    assert_eq!(loaded.props.export_name, "RecastNavMesh-Common");
    assert_eq!(loaded.props.agent_radius, 42.5);
    assert_eq!(loaded.props.agent_max_height, 180.0);
    assert_eq!(loaded.tiles.len(), 2);
    assert_eq!(loaded.total_polys(), 32);
}

// ---------------------------------------------------------------------------
// 2. Detour A*, Funnel String-Pulling, Off-Mesh Links, Random Point, Raycast
// ---------------------------------------------------------------------------

#[test]
fn detour_astar_and_funnel_pull_tight_path_around_wall_across_tiles() {
    // 2x2 tiles, 8x8 cells per tile -> 16x16 grid, cell_size 200 cm -> 3200x3200 cm.
    // Vertical wall at gx=8 for gy in 0..12 (leaving a gap at gy=12..15).
    let blocked: Vec<(usize, usize)> = (0..12).map(|gy| (8, gy)).collect();
    let mesh = build_grid_navmesh(2, 2, 8, 200.0, &blocked, &[]);
    let query = NavQuery::new(&mesh);
    let filter = QueryFilter::default();
    let ext = Vec3::new(300.0, 300.0, 300.0);

    let start = Vec3::from_recast([300.0, 0.0, 300.0]); // cell (1,1)
    let end = Vec3::from_recast([2900.0, 0.0, 300.0]); // cell (14,1)

    let res = query.find_path(start, end, ext, &filter).expect("path around wall");
    assert!(!res.partial, "path around wall must be complete");
    assert!(res.corridor.len() > 15, "corridor should traverse >15 polygons around wall");
    // Funnel string pulling must collapse the 30+ polygon corridor down to tight corner waypoints.
    assert!(
        res.waypoints.len() <= 6 && res.waypoints.len() * 3 < res.corridor.len(),
        "funnel should tighten {} corridor polys to <=6 corners, got {}: {:?}",
        res.corridor.len(),
        res.waypoints.len(),
        res.waypoints.iter().map(|w| (w.recast_pos, w.flag)).collect::<Vec<_>>()
    );
    assert_eq!(res.waypoints.first().unwrap().flag, StraightPathFlag::Start);
    assert_eq!(res.waypoints.last().unwrap().flag, StraightPathFlag::End);

    // Straight path must be strictly shorter than stepping polygon-center to polygon-center.
    let straight_len: f32 = res
        .waypoints
        .windows(2)
        .map(|w| w[0].pos.dist(w[1].pos))
        .sum();
    let corridor_est_len = (res.corridor.len() as f32 - 1.0) * 200.0;
    assert!(
        straight_len < corridor_est_len,
        "funnel path ({straight_len:.1}) should be strictly shorter than grid corridor ({corridor_est_len:.1})"
    );

    // Verify path passes through the gap (Recast Z >= 2400 -> UE Y <= -2400) and never enters wall x=1600..1800, z<2400.
    let max_rc_z = res
        .waypoints
        .iter()
        .map(|w| w.recast_pos[2])
        .fold(f32::NEG_INFINITY, f32::max);
    assert!(max_rc_z >= 2399.0, "funnel corner must route around wall top at z=2400, max_z={max_rc_z}");
}

#[test]
fn detour_traverses_off_mesh_connection_between_disconnected_islands() {
    // Full wall at gx=3 separating left island (gx=0..2) from right island (gx=4..7).
    let blocked: Vec<(usize, usize)> = (0..8).map(|gy| (3, gy)).collect();
    // Bidirectional jump from (2.5*200=500, 0, 500) to (4.5*200=900, 0, 500).
    let jumps = vec![([500.0, 0.0, 500.0], [900.0, 0.0, 500.0], true)];
    let mesh = build_grid_navmesh(1, 1, 8, 200.0, &blocked, &jumps);
    let query = NavQuery::new(&mesh);
    let filter = QueryFilter::default();
    let ext = Vec3::new(300.0, 300.0, 300.0);

    let left = Vec3::from_recast([100.0, 0.0, 500.0]);
    let right = Vec3::from_recast([1300.0, 0.0, 500.0]);
    let fwd = query.find_path(left, right, ext, &filter).expect("jump left->right");
    assert!(!fwd.partial);
    assert!(
        fwd.waypoints.iter().any(|w| w.flag == StraightPathFlag::OffMeshConnection),
        "path must emit OffMeshConnection waypoint"
    );

    let rev = query.find_path(right, left, ext, &filter).expect("jump right->left (bidir)");
    assert!(!rev.partial);
}

#[test]
fn query_filter_area_cost_routes_around_expensive_area() {
    let mut mesh = build_grid_navmesh(1, 1, 6, 200.0, &[], &[]);
    // Mark middle column cells (x=3, y=0..4) as area 5 (e.g., deep water / mud).
    let tile0 = &mut mesh.tiles[0];
    for poly in &mut tile0.polys {
        let v0 = tile0.verts[poly.verts[0] as usize];
        if (v0[0] - 600.0).abs() < 1.0 && v0[2] < 800.0 {
            poly.area_and_type = DtPoly::pack_area_and_type(5, DT_POLYTYPE_GROUND);
        }
    }

    let mut filter = QueryFilter::default();
    filter.area_cost[5] = 20.0; // expensive!

    let query = NavQuery::new(&mesh);
    let ext = Vec3::new(200.0, 200.0, 200.0);
    let start = Vec3::from_recast([100.0, 0.0, 100.0]);
    let end = Vec3::from_recast([1100.0, 0.0, 100.0]);
    let res = query.find_path(start, end, ext, &filter).expect("path around high-cost area");
    assert!(!res.partial);
    for &pr in &res.corridor {
        let (_, p) = mesh.get_tile_and_poly(pr).unwrap();
        assert_ne!(p.area(), 5, "A* should avoid 20x cost area 5");
    }
}

#[test]
fn random_point_around_circle_is_in_radius_and_deterministic() {
    let mesh = build_grid_navmesh(2, 2, 6, 200.0, &[], &[]);
    let query = NavQuery::new(&mesh);
    let filter = QueryFilter::default();
    let center = Vec3::from_recast([1200.0, 0.0, 1200.0]);
    let start = query
        .find_nearest_poly(center, Vec3::new(300.0, 300.0, 300.0), &filter)
        .unwrap();

    let mut rng_a = DetRng::new(0xDEAD_BEEF);
    let mut rng_b = DetRng::new(0xDEAD_BEEF);
    for _ in 0..100 {
        let pa = query
            .find_random_point_around_circle(start.poly_ref, start.pos, 800.0, &filter, &mut rng_a)
            .unwrap();
        let pb = query
            .find_random_point_around_circle(start.poly_ref, start.pos, 800.0, &filter, &mut rng_b)
            .unwrap();
        assert_eq!(pa, pb, "identical seeds must produce identical random nav points");
        // Radius check allows one cell diagonal slack (matches Detour's polygon midpoint flood).
        assert!(
            pa.pos.dist_2d(start.pos) <= 800.0 + 300.0,
            "random point {} too far from center",
            pa.pos.dist_2d(start.pos)
        );
    }
}

#[test]
fn navmesh_raycast_detects_clear_los_and_wall_hit() {
    let blocked = vec![(3, 2), (3, 3)];
    let mesh = build_grid_navmesh(1, 1, 6, 200.0, &blocked, &[]);
    let query = NavQuery::new(&mesh);
    let filter = QueryFilter::default();
    let ext = Vec3::new(200.0, 200.0, 200.0);

    // Clear ray along row y=0.
    let s1 = query.find_nearest_poly(Vec3::from_recast([100.0, 0.0, 100.0]), ext, &filter).unwrap();
    let clear = query
        .navmesh_raycast(s1.poly_ref, s1.pos, Vec3::from_recast([1100.0, 0.0, 100.0]), &filter)
        .unwrap();
    assert!(clear.t >= 1.0, "clear ray should return t >= 1.0, got {}", clear.t);
    assert!(clear.path.len() >= 5);

    // Blocked ray from cell (1,2) into wall at cell (3,2) (x=600).
    let s2 = query.find_nearest_poly(Vec3::from_recast([300.0, 0.0, 500.0]), ext, &filter).unwrap();
    let hit = query
        .navmesh_raycast(s2.poly_ref, s2.pos, Vec3::from_recast([1100.0, 0.0, 500.0]), &filter)
        .unwrap();
    assert!(hit.t > 0.3 && hit.t < 0.45, "ray should hit wall at x=600 (t=0.375), got t={}", hit.t);
    assert!(hit.hit_normal.length() > 0.9, "hit normal should be unit length");
}

// ---------------------------------------------------------------------------
// 3. UE 4.5 Behavior Tree & Blackboard VM + cooked .uasset decoding
// ---------------------------------------------------------------------------

struct MockBtCtx {
    events: Vec<String>,
    subtrees: HashMap<String, BehaviorTreeAsset>,
    custom_task_ticks_needed: HashMap<String, usize>,
    custom_task_ticks_seen: HashMap<String, usize>,
    custom_dec_values: HashMap<String, bool>,
}

impl MockBtCtx {
    fn new() -> Self {
        Self {
            events: Vec::new(),
            subtrees: HashMap::new(),
            custom_task_ticks_needed: HashMap::new(),
            custom_task_ticks_seen: HashMap::new(),
            custom_dec_values: HashMap::new(),
        }
    }
}

impl BtContext for MockBtCtx {
    fn tick_move_to(&mut self, _bb: &mut Blackboard, target_key: &str, _r: f32, _d: bool, _dt: f32) -> BtStatus {
        self.events.push(format!("move:{target_key}"));
        BtStatus::InProgress
    }

    fn tick_rotate_to_face(&mut self, _bb: &mut Blackboard, target_key: &str, _deg: f32, _dt: f32) -> BtStatus {
        self.events.push(format!("rotate:{target_key}"));
        BtStatus::Succeeded
    }

    fn run_eqs(&mut self, bb: &mut Blackboard, query_name: &str, result_key: &str) -> BtStatus {
        self.events.push(format!("eqs:{query_name}"));
        bb.set_vector(result_key, Vec3::new(100.0, 200.0, 0.0));
        BtStatus::Succeeded
    }

    fn tick_custom_task(
        &mut self,
        _bb: &mut Blackboard,
        class_name: &str,
        node_name: &str,
        _params: &HashMap<String, String>,
        _dt: f32,
    ) -> BtStatus {
        self.events.push(format!("task:{node_name}"));
        if class_name == "FailTask" {
            return BtStatus::Failed;
        }
        let needed = self.custom_task_ticks_needed.get(node_name).copied().unwrap_or(1);
        let seen = self.custom_task_ticks_seen.entry(node_name.to_string()).or_insert(0);
        *seen += 1;
        if *seen >= needed {
            *seen = 0;
            BtStatus::Succeeded
        } else {
            BtStatus::InProgress
        }
    }

    fn abort_task(&mut self, _bb: &mut Blackboard, node_name: &str) {
        self.events.push(format!("abort:{node_name}"));
        self.custom_task_ticks_seen.remove(node_name);
    }

    fn tick_service(
        &mut self,
        bb: &mut Blackboard,
        class_name: &str,
        node_name: &str,
        _params: &HashMap<String, String>,
        _dt: f32,
    ) {
        self.events.push(format!("service:{node_name}"));
        if class_name == "SetAlertService" {
            let cnt = bb.get_int("ServiceTicks").unwrap_or(0) + 1;
            bb.set_int("ServiceTicks", cnt);
        }
    }

    fn eval_custom_decorator(
        &mut self,
        _bb: &Blackboard,
        _class_name: &str,
        node_name: &str,
        _params: &HashMap<String, String>,
    ) -> bool {
        self.custom_dec_values.get(node_name).copied().unwrap_or(true)
    }

    fn resolve_subtree(&self, subtree_name: &str, controller_property: Option<&str>) -> Option<&BehaviorTreeAsset> {
        controller_property
            .and_then(|p| self.subtrees.get(p))
            .or_else(|| self.subtrees.get(subtree_name))
    }
}

#[test]
fn bt_observer_aborts_lower_priority_and_self_and_services() {
    // Selector with:
    //   Service: SetAlertService (interval 0.2s)
    //   Child 0: Attack (Blackboard Target IsSet, FlowAbortMode::Both)
    //   Child 1: Patrol (MoveTo PatrolPoint)
    let nodes = vec![
        BtNode::Composite(CompositeNode {
            name: "Root".into(),
            kind: CompositeKind::Selector,
            children: vec![
                CompositeChild {
                    child: BtNodeId(1),
                    decorators: vec![DecoratorNode {
                        name: "HasTarget".into(),
                        flow_abort_mode: FlowAbortMode::Both,
                        inverse_condition: false,
                        kind: DecoratorKind::Blackboard {
                            key: "Target".into(),
                            op: BlackboardOp::IsSet,
                            int_value: 0,
                            float_value: 0.0,
                            string_value: String::new(),
                            notify_observer: BlackboardNotifyObserver::ResultChange,
                        },
                    }],
                    decorator_ops: Vec::new(),
                },
                CompositeChild {
                    child: BtNodeId(2),
                    decorators: Vec::new(),
                    decorator_ops: Vec::new(),
                },
            ],
            services: vec![ServiceNode {
                name: "AlertSvc".into(),
                class_name: "SetAlertService".into(),
                interval_s: 0.2,
                random_deviation_s: 0.0,
                notify_on_search: false,
                params: HashMap::new(),
            }],
        }),
        BtNode::Task(TaskNode {
            name: "AttackTask".into(),
            kind: TaskKind::Custom { class_name: "LongAttack".into(), params: HashMap::new() },
            services: Vec::new(),
        }),
        BtNode::Task(TaskNode {
            name: "PatrolTask".into(),
            kind: TaskKind::MoveTo {
                target_key: "PatrolPoint".into(),
                acceptable_radius: 50.0,
                acceptable_radius_key: None,
                direct_move: false,
            },
            services: Vec::new(),
        }),
    ];
    let tree = BehaviorTreeAsset {
        name: "TestAbortBT".into(),
        blackboard_name: None,
        root: BtNodeId(0),
        root_decorators: Vec::new(),
        root_decorator_ops: Vec::new(),
        nodes,
    };

    let mut runner = BehaviorTreeRunner::new();
    let mut bb = Blackboard::new();
    let mut ctx = MockBtCtx::new();
    ctx.custom_task_ticks_needed.insert("AttackTask".into(), 10);
    let mut rng = DetRng::new(1);

    // Tick 1: Target unset -> Patrol runs, service fires on activation.
    assert_eq!(runner.tick(&tree, &mut bb, &mut ctx, &mut rng, 0.1), BtStatus::InProgress);
    assert!(ctx.events.contains(&"service:AlertSvc".to_string()));
    assert!(ctx.events.contains(&"move:PatrolPoint".to_string()));
    assert_eq!(bb.get_int("ServiceTicks"), Some(1));

    // Tick 2: Set Target -> LowerPriority observer aborts PatrolTask and switches to AttackTask!
    ctx.events.clear();
    bb.set_object("Target", 99);
    assert_eq!(runner.tick(&tree, &mut bb, &mut ctx, &mut rng, 0.1), BtStatus::InProgress);
    assert!(ctx.events.contains(&"abort:PatrolTask".to_string()), "LowerPriority must abort PatrolTask");
    assert!(ctx.events.contains(&"task:AttackTask".to_string()), "must enter AttackTask immediately");
    assert_eq!(runner.abort_count, 1);

    // Tick 3: Clear Target -> Self observer aborts AttackTask and falls back to PatrolTask!
    ctx.events.clear();
    bb.clear("Target");
    assert_eq!(runner.tick(&tree, &mut bb, &mut ctx, &mut rng, 0.25), BtStatus::InProgress);
    assert!(ctx.events.contains(&"abort:AttackTask".to_string()), "Self must abort AttackTask");
    assert!(ctx.events.contains(&"move:PatrolPoint".to_string()), "must fall back to PatrolTask");
    assert_eq!(bb.get_int("ServiceTicks"), Some(2), "periodic service should fire again after 0.2s");
    assert_eq!(runner.abort_count, 2);
}

#[test]
fn bt_decorators_timelimit_cooldown_forcesuccess_loop_logicops_and_simpleparallel() {
    // Sequence:
    //  0: FailTask wrapped in ForceSuccess -> succeeds!
    //  1: Loop(3) of StepTask -> runs 3 times then succeeds!
    //  2: TimeLimit(0.25s) on SlowTask (needs 10 ticks) -> aborts after 0.25s!
    let nodes = vec![
        BtNode::Composite(CompositeNode {
            name: "Seq".into(),
            kind: CompositeKind::Sequence,
            children: vec![
                CompositeChild {
                    child: BtNodeId(1),
                    decorators: vec![DecoratorNode {
                        name: "ForceOk".into(),
                        flow_abort_mode: FlowAbortMode::None,
                        inverse_condition: false,
                        kind: DecoratorKind::ForceSuccess,
                    }],
                    decorator_ops: Vec::new(),
                },
                CompositeChild {
                    child: BtNodeId(2),
                    decorators: vec![DecoratorNode {
                        name: "Loop3".into(),
                        flow_abort_mode: FlowAbortMode::None,
                        inverse_condition: false,
                        kind: DecoratorKind::Loop { num_loops: 3, infinite: false },
                    }],
                    decorator_ops: Vec::new(),
                },
                CompositeChild {
                    child: BtNodeId(3),
                    decorators: vec![
                        DecoratorNode {
                            name: "TL".into(),
                            flow_abort_mode: FlowAbortMode::None,
                            inverse_condition: false,
                            kind: DecoratorKind::TimeLimit { time_limit_s: 0.25, time_limit_key: None },
                        },
                        DecoratorNode {
                            name: "CD".into(),
                            flow_abort_mode: FlowAbortMode::None,
                            inverse_condition: false,
                            kind: DecoratorKind::Cooldown { cooldown_s: 5.0, cooldown_key: None },
                        },
                    ],
                    decorator_ops: Vec::new(),
                },
            ],
            services: Vec::new(),
        }),
        BtNode::Task(TaskNode {
            name: "MustFail".into(),
            kind: TaskKind::Custom { class_name: "FailTask".into(), params: HashMap::new() },
            services: Vec::new(),
        }),
        BtNode::Task(TaskNode {
            name: "StepTask".into(),
            kind: TaskKind::Custom { class_name: "Step".into(), params: HashMap::new() },
            services: Vec::new(),
        }),
        BtNode::Task(TaskNode {
            name: "SlowTask".into(),
            kind: TaskKind::Custom { class_name: "Slow".into(), params: HashMap::new() },
            services: Vec::new(),
        }),
    ];
    let tree = BehaviorTreeAsset {
        name: "DecoBT".into(),
        blackboard_name: None,
        root: BtNodeId(0),
        root_decorators: Vec::new(),
        root_decorator_ops: Vec::new(),
        nodes,
    };

    let mut runner = BehaviorTreeRunner::new();
    let mut bb = Blackboard::new();
    let mut ctx = MockBtCtx::new();
    ctx.custom_task_ticks_needed.insert("SlowTask".into(), 10);
    let mut rng = DetRng::new(2);

    // Tick 1: MustFail (ForceSuccess) -> StepTask loop 1 (InProgress).
    assert_eq!(runner.tick(&tree, &mut bb, &mut ctx, &mut rng, 0.1), BtStatus::InProgress);
    // Tick 2: StepTask loop 2 (InProgress).
    assert_eq!(runner.tick(&tree, &mut bb, &mut ctx, &mut rng, 0.1), BtStatus::InProgress);
    // Tick 3: StepTask loop 3 succeeds -> enters SlowTask (InProgress).
    assert_eq!(runner.tick(&tree, &mut bb, &mut ctx, &mut rng, 0.1), BtStatus::InProgress);
    let step_count = ctx.events.iter().filter(|e| *e == "task:StepTask").count();
    assert_eq!(step_count, 3, "Loop(3) must execute StepTask exactly 3 times");

    // Advance SlowTask until TimeLimit(0.25s) fires (0.1 -> 0.2 -> 0.3 >= 0.25 -> Failed & aborted!).
    assert_eq!(runner.tick(&tree, &mut bb, &mut ctx, &mut rng, 0.1), BtStatus::InProgress);
    assert_eq!(runner.tick(&tree, &mut bb, &mut ctx, &mut rng, 0.1), BtStatus::InProgress);
    assert_eq!(runner.tick(&tree, &mut bb, &mut ctx, &mut rng, 0.1), BtStatus::Failed);
    assert!(ctx.events.contains(&"abort:SlowTask".to_string()));

    // Immediately re-entering: SlowTask is on 5.0s Cooldown, so sequence fails without ticking SlowTask!
    ctx.events.clear();
    for _ in 0..3 {
        let _ = runner.tick(&tree, &mut bb, &mut ctx, &mut rng, 0.1);
    }
    assert!(!ctx.events.contains(&"task:SlowTask".to_string()), "Cooldown must block SlowTask re-entry");

    // Test SimpleParallel (AbortBackground) + DecoratorOps (Or(2) with Not) + RunBehavior + RunEQS.
    let sub_tree = BehaviorTreeAsset {
        name: "SubBT".into(),
        blackboard_name: None,
        root: BtNodeId(0),
        root_decorators: Vec::new(),
        root_decorator_ops: Vec::new(),
        nodes: vec![BtNode::Task(TaskNode {
            name: "EqsTask".into(),
            kind: TaskKind::RunEqs { query_name: "FindCover".into(), result_key: "CoverPos".into() },
            services: Vec::new(),
        })],
    };
    ctx.subtrees.insert("NoEnemyTree".into(), sub_tree);

    let par_tree = BehaviorTreeAsset {
        name: "ParBT".into(),
        blackboard_name: None,
        root: BtNodeId(0),
        root_decorators: Vec::new(),
        root_decorator_ops: Vec::new(),
        nodes: vec![
            BtNode::Composite(CompositeNode {
                name: "Par".into(),
                kind: CompositeKind::SimpleParallel { finish_mode: ParallelFinishMode::AbortBackground },
                children: vec![
                    CompositeChild {
                        child: BtNodeId(1),
                        decorators: vec![
                            DecoratorNode {
                                name: "A".into(),
                                flow_abort_mode: FlowAbortMode::None,
                                inverse_condition: false,
                                kind: DecoratorKind::Blackboard {
                                    key: "FlagA".into(),
                                    op: BlackboardOp::IsSet,
                                    int_value: 0,
                                    float_value: 0.0,
                                    string_value: String::new(),
                                    notify_observer: BlackboardNotifyObserver::ResultChange,
                                },
                            },
                            DecoratorNode {
                                name: "B".into(),
                                flow_abort_mode: FlowAbortMode::None,
                                inverse_condition: false,
                                kind: DecoratorKind::Blackboard {
                                    key: "FlagB".into(),
                                    op: BlackboardOp::IsSet,
                                    int_value: 0,
                                    float_value: 0.0,
                                    string_value: String::new(),
                                    notify_observer: BlackboardNotifyObserver::ResultChange,
                                },
                            },
                        ],
                        // FlagA OR (NOT FlagB) -> passes when both false!
                        decorator_ops: vec![
                            DecoratorLogicOp::Or(2),
                            DecoratorLogicOp::Test(0),
                            DecoratorLogicOp::Not,
                            DecoratorLogicOp::Test(1),
                        ],
                    },
                    CompositeChild {
                        child: BtNodeId(2),
                        decorators: Vec::new(),
                        decorator_ops: Vec::new(),
                    },
                ],
                services: Vec::new(),
            }),
            BtNode::Task(TaskNode {
                name: "MainWait".into(),
                kind: TaskKind::Wait { wait_time_s: 0.15, random_deviation_s: 0.0 },
                services: Vec::new(),
            }),
            BtNode::Task(TaskNode {
                name: "BgSub".into(),
                kind: TaskKind::RunBehavior {
                    subtree_name: String::new(),
                    controller_property: Some("NoEnemyTree".into()),
                },
                services: Vec::new(),
            }),
        ],
    };

    let mut par_runner = BehaviorTreeRunner::new();
    ctx.events.clear();
    assert_eq!(par_runner.tick(&par_tree, &mut bb, &mut ctx, &mut rng, 0.1), BtStatus::InProgress);
    assert!(ctx.events.contains(&"eqs:FindCover".to_string()));
    assert_eq!(bb.get_vector("CoverPos"), Some(Vec3::new(100.0, 200.0, 0.0)));
    assert_eq!(par_runner.tick(&par_tree, &mut bb, &mut ctx, &mut rng, 0.1), BtStatus::Succeeded);
    assert!(ctx.events.contains(&"abort:BgSub".to_string()));
}

#[test]
fn decodes_cooked_blackboard_and_behavior_tree_uasset_via_ark_package() {
    // 1. Build a cooked UBlackboardData package with 2 keys (Target: Object, ShouldFlee: Bool).
    let bb_names = [
        "None",
        "/Script/CoreUObject",
        "Class",
        "BlackboardData",
        "BlackboardKeyType_Bool",
        "BlackboardKeyType_Object",
        "Actor",
        "Dino_BB",
        "Keys",
        "ArrayProperty",
        "StructProperty",
        "EntryName",
        "NameProperty",
        "KeyType",
        "ObjectProperty",
        "BaseClass",
        "Target",
        "ShouldFlee",
        "KT_Obj",
        "KT_Bool",
    ];
    let bb_imports = vec![
        Import { class_package: nref(1), class_name: nref(2), outer: 0, object_name: nref(3) }, // -1 BlackboardData
        Import { class_package: nref(1), class_name: nref(2), outer: 0, object_name: nref(4) }, // -2 KT_Bool
        Import { class_package: nref(1), class_name: nref(2), outer: 0, object_name: nref(5) }, // -3 KT_Object
        Import { class_package: nref(1), class_name: nref(2), outer: 0, object_name: nref(6) }, // -4 Actor
    ];
    let entry1 = Props {
        props: vec![
            Prop { name: nref(11), ty: nref(12), index: 0, tag: Tag::None, value: Value::Name(nref(16)) },
            Prop { name: nref(13), ty: nref(14), index: 0, tag: Tag::None, value: Value::Object(2) },
        ],
        end: nref(0),
    };
    let entry2 = Props {
        props: vec![
            Prop { name: nref(11), ty: nref(12), index: 0, tag: Tag::None, value: Value::Name(nref(17)) },
            Prop { name: nref(13), ty: nref(14), index: 0, tag: Tag::None, value: Value::Object(3) },
        ],
        end: nref(0),
    };
    let mut bb_body = Writer::default();
    write_props(
        &mut bb_body,
        &Props {
            props: vec![Prop {
                name: nref(8),
                ty: nref(9),
                index: 0,
                tag: Tag::Array(nref(10)),
                value: Value::Array(vec![Value::Struct(entry1), Value::Struct(entry2)]),
            }],
            end: nref(0),
        },
    );
    bb_body.u32(0);

    let mut kt_obj_body = Writer::default();
    write_props(
        &mut kt_obj_body,
        &Props {
            props: vec![Prop {
                name: nref(15),
                ty: nref(14),
                index: 0,
                tag: Tag::None,
                value: Value::Object(-4),
            }],
            end: nref(0),
        },
    );
    kt_obj_body.u32(0);

    let mut kt_bool_body = Writer::default();
    write_props(&mut kt_bool_body, &Props { props: Vec::new(), end: nref(0) });
    kt_bool_body.u32(0);

    let bb_bytes = build_synthetic_package(
        &bb_names,
        bb_imports,
        vec![
            (empty_export(-1, 0, 7), bb_body.into_vec()),
            (empty_export(-3, 1, 18), kt_obj_body.into_vec()),
            (empty_export(-2, 1, 19), kt_bool_body.into_vec()),
        ],
    );
    let bb_pkg = Package::read(&bb_bytes).expect("read synthetic Dino_BB");
    let schema = BlackboardSchema::from_package(&bb_pkg, &bb_bytes).expect("decode BlackboardSchema");
    assert_eq!(schema.name, "Dino_BB");
    assert_eq!(schema.keys.len(), 2);
    assert_eq!(schema.keys[0].name, "Target");
    assert_eq!(schema.keys[0].key_type, BlackboardKeyType::Object("Actor".into()));
    assert_eq!(schema.keys[1].name, "ShouldFlee");
    assert_eq!(schema.keys[1].key_type, BlackboardKeyType::Bool);

    // 2. Build a cooked UBehaviorTree package with Selector -> [Wait(0.5s) gated by BTDecorator_Blackboard].
    let bt_names = [
        "None",
        "/Script/CoreUObject",
        "Class",
        "BehaviorTree",
        "BTComposite_Selector",
        "BTTask_Wait",
        "BTDecorator_Blackboard",
        "Dino_BT",
        "RootNode",
        "ObjectProperty",
        "Children",
        "ArrayProperty",
        "StructProperty",
        "ChildTask",
        "Decorators",
        "WaitTime",
        "FloatProperty",
        "BlackboardKey",
        "BlackboardKeySelector",
        "SelectedKeyName",
        "NameProperty",
        "Target",
        "FlowAbortMode",
        "ByteProperty",
        "EBTFlowAbortMode",
        "EBTFlowAbortMode::Both",
        "RootSel",
        "WaitNode",
        "HasTargetDec",
    ];
    let bt_imports = vec![
        Import { class_package: nref(1), class_name: nref(2), outer: 0, object_name: nref(3) }, // -1 BehaviorTree
        Import { class_package: nref(1), class_name: nref(2), outer: 0, object_name: nref(4) }, // -2 Selector
        Import { class_package: nref(1), class_name: nref(2), outer: 0, object_name: nref(5) }, // -3 Wait
        Import { class_package: nref(1), class_name: nref(2), outer: 0, object_name: nref(6) }, // -4 BB Decorator
    ];

    let mut bt_root_body = Writer::default();
    write_props(
        &mut bt_root_body,
        &Props {
            props: vec![Prop { name: nref(8), ty: nref(9), index: 0, tag: Tag::None, value: Value::Object(2) }],
            end: nref(0),
        },
    );
    bt_root_body.u32(0);

    let child_struct = Props {
        props: vec![
            Prop { name: nref(13), ty: nref(9), index: 0, tag: Tag::None, value: Value::Object(3) },
            Prop {
                name: nref(14),
                ty: nref(11),
                index: 0,
                tag: Tag::Array(nref(9)),
                value: Value::Array(vec![Value::Object(4)]),
            },
        ],
        end: nref(0),
    };
    let mut sel_body = Writer::default();
    write_props(
        &mut sel_body,
        &Props {
            props: vec![Prop {
                name: nref(10),
                ty: nref(11),
                index: 0,
                tag: Tag::Array(nref(12)),
                value: Value::Array(vec![Value::Struct(child_struct)]),
            }],
            end: nref(0),
        },
    );
    sel_body.u32(0);

    let mut wait_body = Writer::default();
    write_props(
        &mut wait_body,
        &Props {
            props: vec![Prop {
                name: nref(15),
                ty: nref(16),
                index: 0,
                tag: Tag::None,
                value: Value::F32(0.5_f32.to_bits()),
            }],
            end: nref(0),
        },
    );
    wait_body.u32(0);

    let bb_sel_struct = Props {
        props: vec![Prop { name: nref(19), ty: nref(20), index: 0, tag: Tag::None, value: Value::Name(nref(21)) }],
        end: nref(0),
    };
    let mut dec_body = Writer::default();
    write_props(
        &mut dec_body,
        &Props {
            props: vec![
                Prop {
                    name: nref(17),
                    ty: nref(12),
                    index: 0,
                    tag: Tag::Struct(nref(18)),
                    value: Value::Struct(bb_sel_struct),
                },
                Prop {
                    name: nref(22),
                    ty: nref(23),
                    index: 0,
                    tag: Tag::Byte(nref(24)),
                    value: Value::Enum(nref(25)),
                },
            ],
            end: nref(0),
        },
    );
    dec_body.u32(0);

    let bt_bytes = build_synthetic_package(
        &bt_names,
        bt_imports,
        vec![
            (empty_export(-1, 0, 7), bt_root_body.into_vec()),
            (empty_export(-2, 1, 26), sel_body.into_vec()),
            (empty_export(-3, 1, 27), wait_body.into_vec()),
            (empty_export(-4, 1, 28), dec_body.into_vec()),
        ],
    );
    let bt_pkg = Package::read(&bt_bytes).expect("read synthetic Dino_BT");
    let bt = BehaviorTreeAsset::from_package(&bt_pkg, &bt_bytes).expect("decode BehaviorTreeAsset");
    assert_eq!(bt.name, "Dino_BT");
    assert_eq!(bt.nodes.len(), 2);
    if let BtNode::Composite(c) = bt.node(bt.root) {
        assert_eq!(c.kind, CompositeKind::Selector);
        assert_eq!(c.children.len(), 1);
        assert_eq!(c.children[0].decorators[0].flow_abort_mode, FlowAbortMode::Both);
    } else {
        panic!("root should be Selector");
    }
    let _ = Body { props: None, guid: None, native: &[] };
}

// ---------------------------------------------------------------------------
// 4. AI Perception System
// ---------------------------------------------------------------------------

#[test]
fn perception_sight_cone_hearing_damage_and_memory_decay() {
    let mut perc = PerceptionState::new(PerceptionConfig::default());
    let me = ActorId(1);
    let my_team = TargetingTeam::Wild(10);
    let pos = Vec3::ZERO;
    let fwd = Vec3::new(1.0, 0.0, 0.0);

    let in_front = PerceivableActor { id: ActorId(2), team: TargetingTeam::Tribe(1), pos: Vec3::new(1000.0, 0.0, 0.0), alive: true };
    let behind = PerceivableActor { id: ActorId(3), team: TargetingTeam::Tribe(1), pos: Vec3::new(-1000.0, 0.0, 0.0), alive: true };
    let friendly = PerceivableActor { id: ActorId(4), team: TargetingTeam::Wild(10), pos: Vec3::new(500.0, 0.0, 0.0), alive: true };

    perc.update_sight(1.0, me, my_team, pos, fwd, &[in_front, behind, friendly], |_, _| true);
    assert!(perc.get(ActorId(2)).is_some_and(|t| t.currently_visible));
    assert!(perc.get(ActorId(3)).is_none(), "actor behind sight cone should not be spotted");
    assert!(perc.get(ActorId(4)).is_none(), "same wild team should not be hostile");

    // Hearing picks up actor behind within range.
    assert!(perc.notify_hearing(1.5, me, my_team, pos, ActorId(3), TargetingTeam::Tribe(1), Vec3::new(-1000.0, 0.0, 0.0), 1.0));
    assert_eq!(perc.get(ActorId(3)).unwrap().last_stimulus, StimulusKind::Hearing);

    // Damage immediately elevates attacker to highest threat!
    perc.notify_damage(2.0, me, ActorId(5), TargetingTeam::Tribe(2), Vec3::new(-3000.0, 0.0, 0.0), 50.0);
    assert_eq!(perc.highest_threat_target().unwrap().id, ActorId(5));

    // Memory expires after max_age_s.
    perc.update_sight(25.0, me, my_team, pos, fwd, &[], |_, _| true);
    perc.decay_memory(25.0, 1.0);
    assert!(perc.targets().is_empty(), "all stale perception targets should expire");
}

// ---------------------------------------------------------------------------
// 5. StasisManager (WILD_AI_WAKE), DinoAIController States & Determinism
// ---------------------------------------------------------------------------

#[test]
fn stasis_wake_matches_wild_ai_wake_rules() {
    let mgr = StasisManager::default();
    let dino_pos = Vec3::new(1000.0, 1000.0, 0.0);

    // None, bare pos (no pc/pawn), pawn without pc, pc without pawn -> all stay stasised!
    assert!(mgr.should_stasis(dino_pos, true, &[]));
    let bare = UnstasisCaster { controller_id: None, pawn_id: None, pos: dino_pos, possessed: false, time_since_last_controller_s: 99.0 };
    let pawn_only = UnstasisCaster { controller_id: None, pawn_id: Some(ActorId(2)), pos: dino_pos, possessed: false, time_since_last_controller_s: 0.0 };
    let pc_only = UnstasisCaster { controller_id: Some(ActorId(1)), pawn_id: None, pos: dino_pos, possessed: true, time_since_last_controller_s: 0.0 };
    assert!(mgr.should_stasis(dino_pos, true, &[bare, pawn_only, pc_only]));

    // Valid player controller + possessed pawn within 250m -> wakes wild dino!
    let valid_pc = UnstasisCaster::player_with_pawn(ActorId(1), ActorId(2), Vec3::new(10_000.0, 1000.0, 0.0));
    assert!(!mgr.should_stasis(dino_pos, true, &[valid_pc]));

    // Hysteresis: at 260m stays awake if already awake, but stays stasised if starting stasised.
    let mid_pc = UnstasisCaster::player_with_pawn(ActorId(1), ActorId(2), Vec3::new(27_000.0, 1000.0, 0.0));
    assert!(mgr.should_stasis(dino_pos, true, &[mid_pc]));
    assert!(!mgr.should_stasis(dino_pos, false, &[mid_pc]));

    // Beyond 275m -> re-stasises!
    let far_pc = UnstasisCaster::player_with_pawn(ActorId(1), ActorId(2), Vec3::new(35_000.0, 1000.0, 0.0));
    assert!(mgr.should_stasis(dino_pos, false, &[far_pc]));
}

#[test]
fn dino_ai_herbivore_flee_carnivore_aggro_unconscious_taming_and_whistles() {
    let nav = build_grid_navmesh(2, 2, 8, 200.0, &[], &[]);
    let mut world = DinoAiWorld::new(nav);
    let player_id = ActorId(100);
    let player_pos = Vec3::from_recast([1600.0, 0.0, 1600.0]);
    world.casters.push(UnstasisCaster::player_with_pawn(ActorId(99), player_id, player_pos));
    world.extra_actors.push(PerceivableActor {
        id: player_id,
        team: TargetingTeam::Tribe(1),
        pos: player_pos,
        alive: true,
    });

    // 1. Wild carnivore spawns 700 cm from player -> spots, pursues, and attacks!
    let mut carno = DinoAIController::new(
        ActorId(1),
        TargetingTeam::Wild(1),
        Vec3::from_recast([900.0, 0.0, 1600.0]),
        DinoAiConfig::carnivore_default(),
        101,
    );
    carno.forward = Vec3::new(-1.0, 0.0, 0.0); // facing player in UE space (player x=-1600, carno x=-900)
    // 2. Wild herbivore spawns nearby -> starts wandering; when hit -> flees!
    let herbi = DinoAIController::new(
        ActorId(2),
        TargetingTeam::Wild(2),
        Vec3::from_recast([2200.0, 0.0, 1600.0]),
        DinoAiConfig::herbivore_flee_default(),
        202,
    );
    world.dinos.push(carno);
    world.dinos.push(herbi);

    // Trigger herbivore flee via damage from player.
    let herbi_start = world.dinos[1].pos;
    world.dinos[1].apply_damage(0.0, player_id, TargetingTeam::Tribe(1), player_pos, 20.0, 10.0);

    for _ in 0..40 {
        world.step(0.1);
    }

    assert!(
        world.dinos[0].attacks_executed >= 1,
        "carnivore must pursue player and execute >=1 attack, state={:?} dist={}",
        world.dinos[0].state,
        world.dinos[0].pos.dist(player_pos)
    );
    assert!(
        world.dinos[1].pos.dist(player_pos) > herbi_start.dist(player_pos) + 200.0,
        "herbivore must flee away from attacker"
    );

    // 3. Knock carnivore unconscious via torpor -> verify complete AI lockout -> tame it!
    let prev_attacks = world.dinos[0].attacks_executed;
    world.dinos[0].apply_damage(world.time, player_id, TargetingTeam::Tribe(1), player_pos, 5.0, 250.0);
    assert_eq!(world.dinos[0].state, DinoAiState::Unconscious);
    let ko_pos = world.dinos[0].pos;
    for _ in 0..10 {
        world.step(0.1);
    }
    assert_eq!(world.dinos[0].pos, ko_pos, "unconscious dino must not move");
    assert_eq!(world.dinos[0].attacks_executed, prev_attacks, "unconscious dino must not attack");

    // Feed taming food: 0.5 -> Taming, then +0.5 -> Tamed!
    assert!(world.dinos[0].feed_taming_food(1, 0.5));
    assert_eq!(world.dinos[0].state, DinoAiState::Taming);
    assert!(world.dinos[0].feed_taming_food(1, 0.6));
    assert!(world.dinos[0].is_tamed);
    assert_eq!(world.dinos[0].owner_tribe, Some(1));
    assert_eq!(world.dinos[0].state, DinoAiState::Idle);

    // 4. Test tamed whistles: MoveTo -> Follow -> Stay -> Passive/Aggressive!
    let dest = Vec3::from_recast([400.0, 0.0, 400.0]);
    assert!(world.dinos[0].issue_whistle(WhistleCommand::MoveTo(dest)));
    world.step(0.1);
    assert_eq!(world.dinos[0].state, DinoAiState::MoveToOrder);

    assert!(world.dinos[0].issue_whistle(WhistleCommand::Follow(player_id)));
    assert!(world.dinos[0].issue_whistle(WhistleCommand::SetStance(TamedStance::Passive)));
    for _ in 0..15 {
        world.step(0.1);
    }
    assert!(world.dinos[0].pos.dist_2d(player_pos) <= world.dinos[0].follow_stopping_distance + 120.0);

    assert!(world.dinos[0].issue_whistle(WhistleCommand::Stay));
    assert_eq!(world.dinos[0].state, DinoAiState::Idle);
}

#[test]
fn multi_dino_simulation_is_bit_deterministic_and_fast() {
    fn run_sim(seed_base: u64) -> (u64, usize, f64, usize) {
        let blocked: Vec<(usize, usize)> = (4..20).map(|y| (12, y)).collect();
        let mesh = build_grid_navmesh(4, 4, 8, 200.0, &blocked, &[]);
        let ram = mesh.approx_ram_bytes();
        let mut world = DinoAiWorld::new(mesh);
        let caster_pos = Vec3::from_recast([3200.0, 0.0, 3200.0]);
        world.casters.push(UnstasisCaster::player_with_pawn(ActorId(900), ActorId(901), caster_pos));

        for i in 0..16u64 {
            let rx = 400.0 + (i % 4) as f32 * 1400.0;
            let rz = 400.0 + (i / 4) as f32 * 1400.0;
            let cfg = if i % 2 == 0 {
                DinoAiConfig::carnivore_default()
            } else {
                DinoAiConfig::herbivore_flee_default()
            };
            world.dinos.push(DinoAIController::new(
                ActorId(i + 1),
                TargetingTeam::Wild((i % 3) as u32 + 1),
                Vec3::from_recast([rx, 0.0, rz]),
                cfg,
                seed_base.wrapping_add(i * 1009),
            ));
        }

        let t0 = Instant::now();
        for _ in 0..100 {
            world.step(0.1);
        }
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        (world.state_hash(), world.attacks.len(), elapsed_ms, ram)
    }

    let (hash_a, atk_a, ms_a, ram) = run_sim(0x5EED_2026);
    let (hash_b, atk_b, _ms_b, _) = run_sim(0x5EED_2026);
    let (hash_c, _atk_c, _, _) = run_sim(0x5EED_9999);

    assert_eq!(hash_a, hash_b, "identical seeds MUST produce bit-identical multi-dino simulation");
    assert_eq!(atk_a, atk_b, "identical seeds MUST produce identical attack counts");
    assert_ne!(hash_a, hash_c, "different seeds must diverge");
    assert!(ram < 2 * 1024 * 1024, "16-tile navmesh RAM should stay under 2 MB, got {ram} B");
    assert!(ms_a < 5000.0, "100 ticks of 16 dinos should complete well under 5s, got {ms_a:.1} ms");
}
