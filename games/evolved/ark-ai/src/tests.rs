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
    BlockadeBumpInfo, DEFAULT_FOLLOW_STOPPING_DISTANCE_CM, DEFAULT_RESTASIS_RADIUS_CM,
    DEFAULT_UNSTASIS_RADIUS_CM, DinoAIController, DinoAiConfig, DinoAiState, DinoAiWorld,
    DinoHabitat, DinoTemperament, FOLLOW_DISTANCE_MULTIPLIERS, FOLLOW_DISTANCE_OFFSETS_CM,
    FollowDistancePreset, MovementTether, StasisManager, TAMED_TARGETING_RANGE_MULTIPLIERS,
    TamedStance, TamedTargetingRangePreset, TargetCandidateInfo, UnstasisCaster, WhistleCommand,
};
use crate::math::{DetRng, Vec3};
use crate::navmesh::{
    DT_POLYTYPE_GROUND, DtCluster, DtOffMeshSegmentConnection, DtPoly, NavMesh, NavMeshTileIndex,
    NavQuery, QueryFilter, StraightPathFlag, build_grid_navmesh,
};
use crate::perception::{
    ActorId, PerceivableActor, PerceptionConfig, PerceptionState, StimulusKind, TargetingTeam,
    hearing_stimulus_delay_s,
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
fn default_wake_box_refreshes_corners_but_custom_ranges_still_check_distance() {
    let mgr = StasisManager::default();
    let player = UnstasisCaster::player_with_pawn(ActorId(1), ActorId(2), Vec3::ZERO);
    for asleep in [true, false] {
        for mult in [0., 1.] {
            let corner = Vec3::new(-24_000., 24_000., -24_000.);
            assert!(!mgr.should_stasis_with_multiplier(corner, asleep, mult, &[player]));
            assert!(mgr.should_stasis_with_multiplier(Vec3::new(0., 0., -26_000.), asleep, mult, &[player]));
        }
        let outside = Vec3::new(10_000., 10_000., 0.);
        assert!(mgr.should_stasis_with_multiplier(outside, asleep, 0.5, &[player]));
    }
}

#[test]
fn stasis_wake_matches_wild_ai_wake_rules() {
    let mgr = StasisManager::default();
    assert_eq!(mgr.unstasis_radius_cm, 24_000.0);
    assert!((mgr.restasis_radius_cm - (5.76e8_f32 * 1.1).sqrt()).abs() < 1e-2);
    let dino_pos = Vec3::new(1000.0, 1000.0, 0.0);

    // None, bare pos (no pc/pawn), pawn without pc, pc without pawn -> all stay stasised!
    assert!(mgr.should_stasis(dino_pos, true, &[]));
    let bare = UnstasisCaster { controller_id: None, pawn_id: None, pos: dino_pos, possessed: false, time_since_last_controller_s: 99.0 };
    let pawn_only = UnstasisCaster { controller_id: None, pawn_id: Some(ActorId(2)), pos: dino_pos, possessed: false, time_since_last_controller_s: 0.0 };
    let pc_only = UnstasisCaster { controller_id: Some(ActorId(1)), pawn_id: None, pos: dino_pos, possessed: true, time_since_last_controller_s: 0.0 };
    assert!(mgr.should_stasis(dino_pos, true, &[bare, pawn_only, pc_only]));

    // Valid player controller + possessed pawn within 240m -> wakes wild dino!
    let valid_pc = UnstasisCaster::player_with_pawn(ActorId(1), ActorId(2), Vec3::new(10_000.0, 1000.0, 0.0));
    assert!(!mgr.should_stasis(dino_pos, true, &[valid_pc]));

    // Hysteresis (`FUnstasisRangeCheck::DoTask` `0x142761930`):
    // at 245m (between 240m and 251.714m) stays awake if already awake, stays stasised if starting stasised.
    let mid_pc = UnstasisCaster::player_with_pawn(ActorId(1), ActorId(2), Vec3::new(25_500.0, 1000.0, 0.0));
    assert!(mgr.should_stasis(dino_pos, true, &[mid_pc]));
    assert!(!mgr.should_stasis(dino_pos, false, &[mid_pc]));

    // Beyond 251.714m (e.g. 260m) -> re-stasises!
    let far_260m = UnstasisCaster::player_with_pawn(ActorId(1), ActorId(2), Vec3::new(27_000.0, 1000.0, 0.0));
    assert!(mgr.should_stasis(dino_pos, false, &[far_260m]));

    // Per-actor range multiplier (`AActor::GetNetStasisAndRangeMultiplier` `0x142476df0`):
    // 1.5x extends wake radius to 360m, while 0.0 defaults to 1.0x.
    assert!(!mgr.should_stasis_with_multiplier(dino_pos, true, 1.5, &[far_260m]));
    assert!(mgr.should_stasis_with_multiplier(dino_pos, true, 0.0, &[far_260m]));

    // Dedicated server 15.0s vs client 1.0s grace period (`AShooterCharacter::IsValidUnStasisCaster` `0x140b2cc80`).
    let unpossessed_10s = UnstasisCaster {
        controller_id: Some(ActorId(1)),
        pawn_id: Some(ActorId(2)),
        pos: dino_pos,
        possessed: false,
        time_since_last_controller_s: 10.0,
    };
    assert!(!unpossessed_10s.is_valid_unstasis_caster_for_server(false));
    assert!(unpossessed_10s.is_valid_unstasis_caster_for_server(true));
    assert!(mgr.should_stasis(dino_pos, true, &[unpossessed_10s]));
    assert!(!StasisManager::dedicated_server().should_stasis(dino_pos, true, &[unpossessed_10s]));

    // `APrimalDinoAIController::Unstasis` (`0x1405a5df0`): waking from stasis aborts active path & resets BT.
    let nav = build_grid_navmesh(1, 1, 6, 200.0, &[], &[]);
    let mut dino = DinoAIController::new(
        ActorId(7),
        TargetingTeam::Wild(1),
        Vec3::from_recast([400.0, 0.0, 400.0]),
        DinoAiConfig::carnivore_default(),
        42,
    );
    let mut attacks = Vec::new();
    let near_caster = UnstasisCaster::player_with_pawn(ActorId(1), ActorId(2), dino.pos);
    dino.tick(1.0, 0.1, &nav, &mgr, &[near_caster], &[], &mut attacks);
    dino.active_path = vec![Vec3::new(100.0, 100.0, 0.0)];
    dino.tick(2.0, 0.1, &nav, &mgr, &[], &[], &mut attacks);
    assert!(dino.stasised);
    assert_eq!(dino.state, DinoAiState::Stasised);
    dino.tick(3.0, 0.1, &nav, &mgr, &[near_caster], &[], &mut attacks);
    assert!(!dino.stasised);
    assert_ne!(dino.state, DinoAiState::Stasised);
    assert_eq!(DEFAULT_UNSTASIS_RADIUS_CM, 24_000.0);
    assert!((DEFAULT_RESTASIS_RADIUS_CM - 25_171.412).abs() < 1e-2);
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

// ---------------------------------------------------------------------------
// 6. Stage 88.24 Decompiled C++ 1:1 Parity Regression Tests
// ---------------------------------------------------------------------------

#[test]
fn aggro_entries_grace_decay_reset_set_target_and_targeting_desire_formula() {
    let mut dino = DinoAIController::new(
        ActorId(1),
        TargetingTeam::Wild(1),
        Vec3::ZERO,
        DinoAiConfig::carnivore_default(),
        7,
    );
    let enemy = ActorId(10);
    let cand = TargetCandidateInfo::from_perceivable(PerceivableActor {
        id: enemy,
        team: TargetingTeam::Tribe(50_001),
        pos: Vec3::new(1000.0, 0.0, 0.0),
        alive: true,
    });

    // Exact `GetTargetingDesire` (`0x1405aabd0`) baseline: base / (0.005 * dist^0.6).
    let expected_base = 1.0 / (0.005 * 1000.0_f32.powf(0.6));
    let d0 = dino.get_targeting_desire(1.0, &cand, &[]);
    assert!((d0 - expected_base).abs() < 1e-3, "got {d0}, expected {expected_base}");

    // Beyond `NaturalTargetingRange` (3000 cm) applies `-0.2 * 2.8` penalty.
    let far_cand = TargetCandidateInfo::from_perceivable(PerceivableActor {
        id: enemy,
        team: TargetingTeam::Tribe(50_001),
        pos: Vec3::new(3500.0, 0.0, 0.0),
        alive: true,
    });
    let far_base = 1.0 / (0.005 * 3500.0_f32.powf(0.6));
    let expected_far = far_base + far_base * (-0.2) * 2.8;
    let d_far = dino.get_targeting_desire(1.0, &far_cand, &[]);
    assert!((d_far - expected_far).abs() < 1e-3, "got {d_far}, expected {expected_far}");

    // `NotifyTakeDamage`: (damage / max_health) * 3.0 = (40 / 400) * 3.0 = 0.30.
    let added = dino.apply_damage(1.0, enemy, TargetingTeam::Tribe(50_001), cand.actor.pos, 40.0, 0.0);
    assert!((added - 0.30).abs() < 1e-5);
    assert!((dino.get_aggro_desirability(enemy) - 0.30).abs() < 1e-5);

    // Desire with aggro = 0.30: base + base * 0.30 * 2.8.
    let d_aggro = dino.get_targeting_desire(1.0, &cand, &[]);
    let expected_aggro = expected_base + expected_base * 0.30 * 2.8;
    assert!((d_aggro - expected_aggro).abs() < 1e-2);

    // `SetTarget` adds +0.17 on acquire and -0.15 on remove.
    dino.set_target(2.0, Some(enemy));
    assert!((dino.get_aggro_desirability(enemy) - 0.47).abs() < 1e-5);
    dino.set_target(2.5, None);
    assert!((dino.get_aggro_desirability(enemy) - 0.32).abs() < 1e-5);

    // `AddToAggro`: positive amount against negative entry resets directly to amount!
    let other = ActorId(11);
    dino.add_to_aggro(2.0, other, -0.6, false);
    assert!((dino.get_aggro_desirability(other) - (-0.6)).abs() < 1e-5);
    dino.add_to_aggro(3.0, other, 0.25, false);
    assert!((dino.get_aggro_desirability(other) - 0.25).abs() < 1e-5);

    // `UpdateAggro`: no decay inside 9.0 s grace period, then decays by 0.1 * 0.25 per 0.25 s tick.
    dino.update_aggro(10.0);
    assert!((dino.get_aggro_desirability(other) - 0.25).abs() < 1e-5);
    dino.last_aggro_update_time = 12.25;
    dino.update_aggro(13.25); // 4 ticks -> 0.1 * 1.0 = 0.10 decay
    assert!((dino.get_aggro_desirability(other) - 0.15).abs() < 1e-4);
    dino.update_aggro(16.0); // decays past 0 -> removed!
    assert_eq!(dino.get_aggro_desirability(other), 0.0);
    assert!(dino.aggro_entries.iter().all(|e| e.attacker != other));

    // Defensive herbivore flips negative base desire positive only when aggro_factor > 0.
    let mut trike_cfg = DinoAiConfig::carnivore_default();
    trike_cfg.temperament = DinoTemperament::HerbivoreDefensive;
    let mut trike = DinoAIController::new(ActorId(2), TargetingTeam::Wild(3), Vec3::ZERO, trike_cfg, 8);
    assert_eq!(trike.get_targeting_desire(1.0, &cand, &[]), 0.0);
    trike.add_to_aggro(1.0, enemy, 0.4, false);
    assert!(trike.get_targeting_desire(1.0, &cand, &[]) > 0.0);
}

#[test]
fn pack_neighbor_aggro_falloff_mate_boost_and_no_recursion() {
    let nav = build_grid_navmesh(2, 2, 8, 200.0, &[], &[]);
    let mut world = DinoAiWorld::new(nav);
    let attacker = ActorId(99);
    let attacker_pos = Vec3::new(-500.0, 0.0, 0.0);

    // Victim: male species 1 at origin.
    let victim = DinoAIController::new(
        ActorId(1),
        TargetingTeam::Wild(1),
        Vec3::ZERO,
        DinoAiConfig::carnivore_default(),
        1,
    );
    // Same-sex neighbor at 1750 cm (half of 3500 cm range -> 0.5 dist falloff).
    let same_sex = DinoAIController::new(
        ActorId(2),
        TargetingTeam::Wild(1),
        Vec3::new(1750.0, 0.0, 0.0),
        DinoAiConfig::carnivore_default(),
        2,
    );
    // Opposite-sex neighbor at 1750 cm -> 1.45x mate boost!
    let mut mate = DinoAIController::new(
        ActorId(3),
        TargetingTeam::Wild(1),
        Vec3::new(0.0, 1750.0, 0.0),
        DinoAiConfig::carnivore_default(),
        3,
    );
    mate.is_female = true;
    // Out-of-range neighbor at 4000 cm (> 3500 cm).
    let far = DinoAIController::new(
        ActorId(4),
        TargetingTeam::Wild(1),
        Vec3::new(4000.0, 0.0, 0.0),
        DinoAiConfig::carnivore_default(),
        4,
    );
    // Different species neighbor at 500 cm -> ignored.
    let mut other_sp_cfg = DinoAiConfig::carnivore_default();
    other_sp_cfg.species_tag = 9;
    let other_species = DinoAIController::new(
        ActorId(5),
        TargetingTeam::Wild(1),
        Vec3::new(500.0, 0.0, 0.0),
        other_sp_cfg,
        5,
    );

    world.dinos.extend([victim, same_sex, mate, far, other_species]);

    // 40 dmg / 400 hp * 3.0 = 0.30 base aggro.
    let notified = world.apply_damage_with_pack_notify(
        5.0,
        ActorId(1),
        attacker,
        TargetingTeam::Tribe(50_001),
        attacker_pos,
        40.0,
        0.0,
    );
    assert_eq!(notified, 2, "only in-range same-species neighbors should be notified");

    let expected_same = 0.30 * 0.5 * 0.5; // base * notify_mult(0.5) * dist_falloff(0.5) = 0.075
    let expected_mate = expected_same * 1.45; // mate boost 1.45x
    assert!((world.dinos[1].get_aggro_desirability(attacker) - expected_same).abs() < 1e-4);
    assert!((world.dinos[2].get_aggro_desirability(attacker) - expected_mate).abs() < 1e-4);
    assert_eq!(world.dinos[3].get_aggro_desirability(attacker), 0.0, "out-of-range neighbor ignored");
    assert_eq!(world.dinos[4].get_aggro_desirability(attacker), 0.0, "other species ignored");
    // No recursion back onto victim (victim stays at exact 0.30).
    assert!((world.dinos[0].get_aggro_desirability(attacker) - 0.30).abs() < 1e-5);
}

#[test]
fn targeting_water_land_flyer_z_depth_ally_and_pve_rules() {
    let mut wild_land = DinoAIController::new(
        ActorId(1),
        TargetingTeam::Wild(1),
        Vec3::ZERO,
        DinoAiConfig::carnivore_default(),
        10,
    );
    let make_cand = |id: u64, team: TargetingTeam, pos: Vec3| {
        TargetCandidateInfo::from_perceivable(PerceivableActor { id: ActorId(id), team, pos, alive: true })
    };

    // Wild walking Z bounds: +2000 cm above, -1250 cm below.
    let high_ok = make_cand(2, TargetingTeam::Tribe(50_001), Vec3::new(300.0, 0.0, 1900.0));
    let high_rej = make_cand(3, TargetingTeam::Tribe(50_001), Vec3::new(300.0, 0.0, 2100.0));
    let low_rej = make_cand(4, TargetingTeam::Tribe(50_001), Vec3::new(300.0, 0.0, -1300.0));
    assert!(wild_land.get_targeting_desire(1.0, &high_ok, &[]) > 0.0);
    assert_eq!(wild_land.get_targeting_desire(1.0, &high_rej, &[]), 0.0);
    assert_eq!(wild_land.get_targeting_desire(1.0, &low_rej, &[]), 0.0);

    // Land dino vs flyer: |dz| - 88 * 2.35 (206.8) > 200 -> rejects at dz = 450, accepts at dz = 350.
    let mut flyer_ok = make_cand(5, TargetingTeam::Tribe(50_001), Vec3::new(300.0, 0.0, 350.0));
    flyer_ok.is_flying = true;
    let mut flyer_high = make_cand(6, TargetingTeam::Tribe(50_001), Vec3::new(300.0, 0.0, 450.0));
    flyer_high.is_flying = true;
    assert!(wild_land.get_targeting_desire(1.0, &flyer_ok, &[]) > 0.0);
    assert_eq!(wild_land.get_targeting_desire(1.0, &flyer_high, &[]), 0.0);

    // Land dino vs deep water: wild max = 3.0 * 88 = 264 cm; tamed non-forced wild = 0.25 * 264 = 66 cm.
    let mut shallow = make_cand(7, TargetingTeam::Wild(2), Vec3::new(300.0, 0.0, 0.0));
    shallow.water_depth_cm = 100.0;
    let mut deep = make_cand(8, TargetingTeam::Wild(2), Vec3::new(300.0, 0.0, 0.0));
    deep.water_depth_cm = 300.0;
    assert!(wild_land.get_targeting_desire(1.0, &shallow, &[]) > 0.0);
    assert_eq!(wild_land.get_targeting_desire(1.0, &deep, &[]), 0.0);

    // Unconscious / wild-ignored targets rejected.
    let mut ko = make_cand(9, TargetingTeam::Tribe(50_001), Vec3::new(300.0, 0.0, 0.0));
    ko.is_conscious = false;
    assert_eq!(wild_land.get_targeting_desire(1.0, &ko, &[]), 0.0);
    let mut ignored = make_cand(10, TargetingTeam::Tribe(50_001), Vec3::new(300.0, 0.0, 0.0));
    ignored.ignored_by_wild_dinos = true;
    assert_eq!(wild_land.get_targeting_desire(1.0, &ignored, &[]), 0.0);

    // Tamed land dino: 0.25x water cap against non-forced wild, allied tribes & PvE non-war blocked.
    wild_land.is_tamed = true;
    wild_land.owner_tribe = Some(50_001);
    wild_land.team = TargetingTeam::Tribe(50_001);
    wild_land.stance = TamedStance::Aggressive;
    assert_eq!(wild_land.get_targeting_desire(1.0, &shallow, &[]), 0.0, "100 cm > 66 cm tamed wild water cap");
    let ally = make_cand(11, TargetingTeam::Tribe(50_002), Vec3::new(300.0, 0.0, 0.0));
    assert_eq!(wild_land.get_targeting_desire(1.0, &ally, &[(50_001, 50_002)]), 0.0);
    let mut pve = make_cand(12, TargetingTeam::Tribe(50_003), Vec3::new(300.0, 0.0, 0.0));
    pve.is_pve_non_war_tribe = true;
    assert_eq!(wild_land.get_targeting_desire(1.0, &pve, &[]), 0.0);

    // Strict aquatic dino (`die_if_left_water`) + deep-sea `natural_max_depth_z`: rejects & triggers forced flee.
    let mut mosa_cfg = DinoAiConfig::carnivore_default();
    mosa_cfg.habitat = DinoHabitat::Aquatic;
    mosa_cfg.die_if_left_water = true;
    mosa_cfg.natural_max_depth_z = Some(-2000.0);
    let mut mosa = DinoAIController::new(ActorId(20), TargetingTeam::Wild(4), Vec3::new(0.0, 0.0, -3000.0), mosa_cfg, 20);
    let mut surface_prey = make_cand(21, TargetingTeam::Tribe(50_001), Vec3::new(400.0, 0.0, -1000.0));
    surface_prey.is_submerged = false;
    surface_prey.unsubmerged_duration_s = 2.0; // > 1.5 s
    mosa.add_to_aggro(1.0, ActorId(21), 1.0, false);
    assert_eq!(mosa.find_target(2.0, &[surface_prey], &[]), None);
    assert!(mosa.flee_until_time > 2.0, "aquatic/deep-sea wild dino must trigger forced flee when aggroed prey escapes");
}

#[test]
fn should_force_flee_covers_all_stock_triggers_and_early_stop() {
    let mut cfg = DinoAiConfig::carnivore_default();
    cfg.num_allies_to_attack = 3;
    let mut dino = DinoAIController::new(ActorId(1), TargetingTeam::Wild(1), Vec3::ZERO, cfg, 33);

    // 1. Strict `>` torpor check (`0.75` exact does NOT flee, `0.76` DOES flee).
    dino.torpor = dino.config.max_torpor * 0.75;
    assert!(!dino.should_force_flee(1.0, false, false, 3), "torpor == 0.75 must NOT flee (strict >)");
    dino.torpor = dino.config.max_torpor * 0.76;
    assert!(dino.should_force_flee(1.0, false, false, 3), "torpor > 0.75 must flee");
    dino.torpor = 0.0;

    // 2. Wild pack courage (`NumAlliesToAttack = 3`): flees with 2 allies, fights with 3.
    assert!(dino.should_force_flee(2.0, true, false, 2));
    assert!(!dino.should_force_flee(2.0, true, false, 3));

    // 3. Wild attack-interval timeout (> 70.0 s without executing an attack).
    dino.last_executed_attack_time = 10.0;
    dino.last_flee_loc_check_time = 79.0;
    assert!(!dino.should_force_flee(80.0, true, false, 3));
    assert!(dino.should_force_flee(80.5, true, false, 3));
    dino.last_executed_attack_time = 81.0;

    // 4. Wild stuck-in-combat check (>= 5.0 s with < 6.0 cm 2D displacement while out of range).
    dino.last_flee_loc_check_time = 80.0;
    dino.last_flee_loc_check = Some(dino.pos);
    dino.pos = Vec3::new(2.0, 0.0, 0.0); // moved only 2 cm in 5.5 s
    assert!(dino.should_force_flee(85.5, true, false, 3));

    // 5. Active forced-flee window: stays fleeing at < 4.6 s even in attack range, early-stops at >= 4.6 s in range!
    assert!(dino.should_force_flee(89.0, true, true, 3), "elapsed 3.5s < 4.6s stays fleeing");
    assert!(dino.should_force_flee(90.5, true, false, 3), "elapsed 5.0s out-of-range stays fleeing");
    assert!(!dino.should_force_flee(90.6, true, true, 3), "elapsed >= 4.6s AND in-range early-stops flee");

    // 6. Tamed dinos are immune to wild-only torpor/timeout checks AND immune to health flee with ForcedAttackTarget!
    dino.is_tamed = true;
    dino.owner_tribe = Some(50_001);
    dino.team = TargetingTeam::Tribe(50_001);
    dino.stance = TamedStance::Aggressive;
    dino.torpor = dino.config.max_torpor * 0.9;
    dino.config.force_flee_health_pct = 0.5;
    dino.health = dino.config.max_health * 0.2;
    dino.last_damage_time = 91.0;
    dino.forced_target = Some(ActorId(99));
    assert!(!dino.should_force_flee(92.0, true, false, 0), "tamed dino with ForcedAttackTarget must not health/torpor flee");

    // Without ForcedAttackTarget, low HP recent damage does trigger flee; PassiveFlee always flees from hostile.
    dino.forced_target = None;
    assert!(dino.should_force_flee(92.0, true, false, 0));
    dino.health = dino.config.max_health;
    dino.stance = TamedStance::PassiveFlee;
    assert!(dino.should_force_flee(92.0, true, false, 0));
}

#[test]
fn tether_leash_blockade_sidestep_and_floor_penetration_stuck_recovery() {
    // 2x2 grid with a wall on the +Y (right) side of the dino to verify blocked-side flip!
    let blocked: Vec<(usize, usize)> = vec![(2, 1), (3, 1)];
    let nav = build_grid_navmesh(1, 1, 8, 200.0, &blocked, &[]);
    let mut dino = DinoAIController::new(
        ActorId(1),
        TargetingTeam::Wild(1),
        Vec3::from_recast([500.0, 0.0, 500.0]),
        DinoAiConfig::carnivore_default(),
        44,
    );
    dino.forward = Vec3::new(1.0, 0.0, 0.0);

    // Movement tether: target inside tether gets full desire; target outside tether (+100 cm margin) gets 0.5x!
    dino.tether = Some(MovementTether { center: dino.pos, radius_cm: 500.0 });
    let in_tether = TargetCandidateInfo::from_perceivable(PerceivableActor {
        id: ActorId(2),
        team: TargetingTeam::Tribe(50_001),
        pos: dino.pos.add(Vec3::new(550.0, 0.0, 0.0)), // within 500 + 100 margin
        alive: true,
    });
    let out_tether = TargetCandidateInfo::from_perceivable(PerceivableActor {
        id: ActorId(3),
        team: TargetingTeam::Tribe(50_001),
        pos: dino.pos.add(Vec3::new(700.0, 0.0, 0.0)), // outside 600 margin -> 0.5x
        alive: true,
    });
    let d_in = dino.get_targeting_desire(1.0, &in_tether, &[]);
    let d_out = dino.get_targeting_desire(1.0, &out_tether, &[]);
    let raw_ratio = (550.0_f32.powf(0.6)) / (700.0_f32.powf(0.6));
    assert!(((d_out / d_in) - 0.5 * raw_ratio).abs() < 1e-3, "out-of-tether must apply 0.5x penalty");

    // `NotifyBump` ignores fast blockers (>= 50 cm/s) and current target, sidesteps stationary blocker.
    let fast_bump = BlockadeBumpInfo {
        blocker_id: ActorId(50),
        blocker_pos: dino.pos.add(Vec3::new(100.0, 10.0, 0.0)),
        blocker_vel: Vec3::new(60.0, 0.0, 0.0),
        blocker_width_cm: 120.0,
        blocker_is_character: false,
    };
    assert!(dino.notify_bump(1.0, fast_bump, &nav).is_none());

    let static_bump = BlockadeBumpInfo {
        blocker_id: ActorId(51),
        blocker_pos: dino.pos.add(Vec3::new(100.0, 10.0, 0.0)),
        blocker_vel: Vec3::ZERO,
        blocker_width_cm: 120.0,
        blocker_is_character: false,
    };
    let sidestep = dino.notify_bump(1.0, static_bump, &nav).expect("static blockade must produce sidestep");
    assert!(dino.blackboard.get_bool("MoveAroundBlockade"));
    assert_eq!(dino.blackboard.get_vector("NavigationTargetPoint"), Some(sidestep));
    // 0.5 s check cooldown suppresses immediate re-check.
    assert!(dino.notify_bump(1.2, static_bump, &nav).is_none());

    // `BadFloorPenetrationCount > 10` triggers wild stuck recovery & snaps onto navmesh.
    dino.active_path = vec![Vec3::new(10.0, 20.0, 0.0)];
    for _ in 0..10 {
        assert!(!dino.report_floor_penetration(true, &nav));
    }
    assert!(dino.report_floor_penetration(true, &nav), "11th bad floor penetration must trigger wild recovery");
    assert_eq!(dino.stuck_recoveries, 1);
    assert_eq!(dino.bad_floor_penetration_count, 0);
    assert!(dino.active_path.is_empty());
}

#[test]
fn tamed_stances_whistles_presets_and_can_order_match_stock() {
    assert_eq!(DEFAULT_FOLLOW_STOPPING_DISTANCE_CM, 250.0);
    assert_eq!(FOLLOW_DISTANCE_MULTIPLIERS, [1.0, 2.0, 3.5, 0.6, 0.25]);
    assert_eq!(FOLLOW_DISTANCE_OFFSETS_CM, [0.0, 350.0, 900.0, -25.0, -100.0]);
    assert_eq!(TAMED_TARGETING_RANGE_MULTIPLIERS, [1.0, 0.67, 0.25, 1.67]);
    assert_eq!(TamedStance::Passive.aggression_level(), 0);
    assert!(!TamedStance::Passive.is_passive_flee());
    assert_eq!(TamedStance::PassiveFlee.aggression_level(), 0);
    assert!(TamedStance::PassiveFlee.is_passive_flee());
    assert_eq!(TamedStance::Neutral.aggression_level(), 1);
    assert_eq!(TamedStance::Aggressive.aggression_level(), 2);
    assert_eq!(TamedStance::AttackYourTarget.aggression_level(), 3);

    let mut dino = DinoAIController::new(
        ActorId(1),
        TargetingTeam::Tribe(50_001),
        Vec3::ZERO,
        DinoAiConfig::carnivore_default(),
        55,
    );
    dino.is_tamed = true;
    dino.owner_tribe = Some(50_001);

    // `CanOrder` gates: wrong tribe, rider, ignore_all_whistles (overridden by force_order).
    assert!(!dino.can_order(Some(50_002), false));
    dino.has_rider = true;
    assert!(!dino.can_order(Some(50_001), false));
    assert!(dino.can_order(Some(50_001), true));
    dino.has_rider = false;
    dino.ignore_all_whistles = true;
    assert!(!dino.can_order(Some(50_001), false));
    dino.ignore_all_whistles = false;

    // `CycleFollowDistance` progression: Medium(0)->High(1)->Highest(2)->Low(3)->Lowest(4)->Medium(0).
    assert_eq!(dino.follow_distance_preset, FollowDistancePreset::Medium);
    assert_eq!(dino.cycle_follow_distance(), FollowDistancePreset::High);
    assert!((dino.follow_stopping_distance - (250.0 * 2.0 + 350.0)).abs() < 1e-3);
    assert_eq!(dino.cycle_follow_distance(), FollowDistancePreset::Highest);
    assert!((dino.follow_stopping_distance - (250.0 * 3.5 + 900.0)).abs() < 1e-3);
    assert_eq!(dino.cycle_follow_distance(), FollowDistancePreset::Low);
    assert_eq!(dino.cycle_follow_distance(), FollowDistancePreset::Lowest);
    assert_eq!(dino.cycle_follow_distance(), FollowDistancePreset::Medium);

    // `TamedTargetingRangePreset`: Highest = 3000 * 1.67 = 5010 cm.
    assert!(dino.issue_whistle_at(1.0, WhistleCommand::SetTargetingRangePreset(TamedTargetingRangePreset::Highest)));
    assert!((dino.effective_targeting_range_cm() - 3000.0 * 1.67).abs() < 1e-2);

    // `SetStance(Aggressive)` keeps aggro; `SetStance(Neutral)` clears aggro.
    dino.add_to_aggro(1.0, ActorId(77), 0.9, false);
    assert!(dino.issue_whistle_at(1.0, WhistleCommand::SetStance(TamedStance::Aggressive)));
    assert!((dino.get_aggro_desirability(ActorId(77)) - 0.9).abs() < 1e-5);
    assert!(dino.issue_whistle_at(1.5, WhistleCommand::SetStance(TamedStance::Neutral)));
    assert_eq!(dino.get_aggro_desirability(ActorId(77)), 0.0);

    // `AttackTarget` switches stance to AttackYourTarget and tracks enemy tribe for 5.0 s.
    assert!(dino.order_attack_target(2.0, ActorId(88), Some(TargetingTeam::Tribe(50_009))));
    assert_eq!(dino.stance, TamedStance::AttackYourTarget);
    assert_eq!(dino.forced_attack_enemy_team, Some(TargetingTeam::Tribe(50_009)));
    assert!((dino.forced_attack_enemy_team_until - 7.0).abs() < 1e-6);

    // `MoveTo` clears follow/target/aggro and suppresses `FindTarget` for 8.0 s!
    dino.add_to_aggro(3.0, ActorId(88), 1.5, false);
    assert!(dino.issue_whistle_at(10.0, WhistleCommand::MoveTo(Vec3::new(500.0, 0.0, 0.0))));
    assert!(dino.aggro_entries.is_empty());
    assert!(dino.follow_target.is_none());
    let cand = TargetCandidateInfo::from_perceivable(PerceivableActor {
        id: ActorId(88),
        team: TargetingTeam::Tribe(50_009),
        pos: Vec3::new(200.0, 0.0, 0.0),
        alive: true,
    });
    dino.stance = TamedStance::Aggressive;
    assert_eq!(dino.find_target(17.5, &[cand], &[]), None, "MoveTo must suppress FindTarget for 8.0 s");
    assert_eq!(dino.find_target(18.1, &[cand], &[]), Some(ActorId(88)), "FindTarget resumes after 8.0 s");
}

#[test]
fn perception_sight_hysteresis_3d_cone_hearing_squared_loudness_and_delay() {
    let mut cfg = PerceptionConfig::default();
    cfg.sight.sight_radius = 1000.0;
    cfg.sight.lose_sight_radius = 1500.0;
    cfg.sight.peripheral_vision_half_angle_deg = 60.0;
    cfg.hearing.hearing_range = 1000.0;
    let mut perc = PerceptionState::new(cfg);
    let me = ActorId(1);
    let my_team = TargetingTeam::Wild(1);
    let pos = Vec3::ZERO;
    let fwd = Vec3::new(1.0, 0.0, 0.0);

    // 1. Sight hysteresis via `FAISightQuery::bLastResult`: works even when dt = 2.0 s (> old 0.5 s hack)!
    let near = PerceivableActor { id: ActorId(2), team: TargetingTeam::Tribe(50_001), pos: Vec3::new(800.0, 0.0, 0.0), alive: true };
    let mid = PerceivableActor { id: ActorId(2), team: TargetingTeam::Tribe(50_001), pos: Vec3::new(1300.0, 0.0, 0.0), alive: true };
    perc.update_sight(1.0, me, my_team, pos, fwd, &[near], |_, _| true);
    assert!(perc.get(ActorId(2)).unwrap().currently_visible);
    perc.update_sight(3.0, me, my_team, pos, fwd, &[mid], |_, _| true);
    assert!(perc.get(ActorId(2)).unwrap().currently_visible, "already-visible target stays seen up to lose_sight_radius");

    // 2. 3D sight cone rejects target pitched 75 deg above forward (outside 60 deg half-angle).
    let high_pitch = PerceivableActor {
        id: ActorId(3),
        team: TargetingTeam::Tribe(50_001),
        pos: Vec3::new(200.0, 0.0, 750.0), // angle ~75 deg > 60 deg
        alive: true,
    };
    perc.update_sight(4.0, me, my_team, pos, fwd, &[high_pitch], |_, _| true);
    assert!(perc.get(ActorId(3)).is_none(), "3D sight cone must reject targets above vertical FOV");

    // 3. `UAISense_Hearing::Update`: dist_sq <= loudness * hearing_range^2 (loudness=2 -> sqrt(2)*1000 = 1414 cm).
    assert!(perc.notify_hearing(5.0, me, my_team, pos, ActorId(4), TargetingTeam::Tribe(50_001), Vec3::new(1300.0, 0.0, 0.0), 2.0));
    assert!(!perc.notify_hearing(5.0, me, my_team, pos, ActorId(5), TargetingTeam::Tribe(50_001), Vec3::new(1500.0, 0.0, 0.0), 2.0));

    // 4. Acoustic propagation delay (`dist_sq * 1.1111111e-6`) + `AgeStimuli`.
    let dist_sq = 900.0_f32 * 900.0; // 810_000 -> delay = 0.9 s
    assert!((hearing_stimulus_delay_s(dist_sq) - 0.9).abs() < 1e-4);
    let deliver_at = perc
        .queue_hearing(10.0, me, my_team, pos, ActorId(6), TargetingTeam::Tribe(50_001), Vec3::new(900.0, 0.0, 0.0), 1.0)
        .expect("in hearing range");
    assert!((deliver_at - 10.9).abs() < 1e-4);
    assert_eq!(perc.flush_delayed_stimuli(10.5), 0);
    assert!(perc.get(ActorId(6)).is_none());
    assert_eq!(perc.flush_delayed_stimuli(11.0), 1);
    assert!(perc.get(ActorId(6)).is_some());

    // 5. Explicit `age_stimuli(dt)` advances age and expires after `max_age_s`.
    perc.age_stimuli(4.0);
    assert!((perc.stimulus_age(ActorId(6)).unwrap() - 4.0).abs() < 1e-4);
    perc.age_stimuli(5.0); // 9.0 > 8.0 hearing max_age_s
    assert!(perc.get(ActorId(6)).is_none());
    assert_eq!(TargetingTeam::TAMED_TEAM_THRESHOLD, 50_000);
}

#[test]
fn navmesh_vertical_filter_fixed_area_cost_impassable_area_and_bt_parity() {
    // 1. NavQuery::find_nearest_poly enforces `|center[1] - closest[1]| < half_extents[1]` (`0x14213b650`).
    let mut mesh = build_grid_navmesh(1, 1, 6, 200.0, &[], &[]);
    let query = NavQuery::new(&mesh);
    let mut filter = QueryFilter::default();
    let high_pt = Vec3::from_recast([300.0, 400.0, 300.0]);
    assert!(
        query.find_nearest_poly(high_pt, Vec3::new(300.0, 300.0, 200.0), &filter).is_none(),
        "vertical delta 400 >= half_extent 200 must be rejected"
    );
    assert!(query.find_nearest_poly(high_pt, Vec3::new(300.0, 300.0, 500.0), &filter).is_some());

    // 2. `area_cost == f32::MAX` blocks polygons completely; `area_fixed_cost` adds entering cost.
    let tile0 = &mut mesh.tiles[0];
    for poly in &mut tile0.polys {
        let v0 = tile0.verts[poly.verts[0] as usize];
        if (v0[0] - 600.0).abs() < 1.0 && v0[2] < 800.0 {
            poly.area_and_type = DtPoly::pack_area_and_type(7, DT_POLYTYPE_GROUND);
        }
    }
    filter.area_cost[7] = f32::MAX;
    let q2 = NavQuery::new(&mesh);
    let res = q2
        .find_path(
            Vec3::from_recast([100.0, 0.0, 100.0]),
            Vec3::from_recast([1100.0, 0.0, 100.0]),
            Vec3::new(200.0, 200.0, 200.0),
            &filter,
        )
        .expect("path must route around f32::MAX area 7");
    assert!(res.corridor.iter().all(|&pr| mesh.get_tile_and_poly(pr).unwrap().1.area() != 7));

    filter.area_cost[7] = 1.0;
    filter.area_fixed_cost[7] = 5000.0;
    let res_fixed = q2
        .find_path(
            Vec3::from_recast([100.0, 0.0, 100.0]),
            Vec3::from_recast([1100.0, 0.0, 100.0]),
            Vec3::new(200.0, 200.0, 200.0),
            &filter,
        )
        .expect("path must route around high area_fixed_cost");
    assert!(res_fixed.corridor.iter().all(|&pr| mesh.get_tile_and_poly(pr).unwrap().1.area() != 7));

    // 3. `UBTDecorator_Cooldown` `LowerPriority` expiry preemption + `pause_logic` + `TimeLimit` latch.
    let nodes = vec![
        BtNode::Composite(CompositeNode {
            name: "Root".into(),
            kind: CompositeKind::Selector,
            children: vec![
                CompositeChild {
                    child: BtNodeId(1),
                    decorators: vec![DecoratorNode {
                        name: "ShortCD".into(),
                        flow_abort_mode: FlowAbortMode::LowerPriority,
                        inverse_condition: false,
                        kind: DecoratorKind::Cooldown {
                            cooldown_s: 0.0,
                            cooldown_key: Some("CdKey".into()),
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
            services: Vec::new(),
        }),
        BtNode::Task(TaskNode {
            name: "BurstTask".into(),
            kind: TaskKind::Custom { class_name: "Burst".into(), params: HashMap::new() },
            services: Vec::new(),
        }),
        BtNode::Task(TaskNode {
            name: "FallbackTask".into(),
            kind: TaskKind::Custom { class_name: "Fallback".into(), params: HashMap::new() },
            services: Vec::new(),
        }),
    ];
    let tree = BehaviorTreeAsset {
        name: "CooldownPreemptBT".into(),
        blackboard_name: None,
        root: BtNodeId(0),
        root_decorators: Vec::new(),
        root_decorator_ops: Vec::new(),
        nodes,
    };
    let mut runner = BehaviorTreeRunner::new();
    let mut bb = Blackboard::new();
    bb.set_float("CdKey", 0.25);
    let mut ctx = MockBtCtx::new();
    ctx.custom_task_ticks_needed.insert("FallbackTask".into(), 100);
    let mut rng = DetRng::new(9);

    // Tick 1: BurstTask runs and succeeds -> arms 0.25 s cooldown on deactivation.
    assert_eq!(runner.tick(&tree, &mut bb, &mut ctx, &mut rng, 0.1), BtStatus::Succeeded);
    // Tick 2: Cooldown active -> falls through to FallbackTask (InProgress).
    assert_eq!(runner.tick(&tree, &mut bb, &mut ctx, &mut rng, 0.1), BtStatus::InProgress);
    assert!(ctx.events.contains(&"task:FallbackTask".to_string()));
    // Pause logic freezes BT execution cleanly.
    runner.pause_logic();
    ctx.events.clear();
    assert_eq!(runner.tick(&tree, &mut bb, &mut ctx, &mut rng, 0.5), BtStatus::InProgress);
    assert!(ctx.events.is_empty(), "paused BT must not execute nodes");
    runner.resume_logic();
    // Tick after cooldown expiry (> 0.25 s) -> LowerPriority Cooldown preempts FallbackTask!
    assert_eq!(runner.tick(&tree, &mut bb, &mut ctx, &mut rng, 0.2), BtStatus::Succeeded);
    assert!(ctx.events.contains(&"abort:FallbackTask".to_string()), "expired LowerPriority Cooldown must abort FallbackTask");
    assert!(ctx.events.contains(&"task:BurstTask".to_string()));
}

// ---------------------------------------------------------------------------
// 7. Stage 149-B habitat/temperament regressions: passive & water clamping
// ---------------------------------------------------------------------------

fn habitat_candidate(id: u64, pos: Vec3) -> TargetCandidateInfo {
    TargetCandidateInfo::from_perceivable(PerceivableActor {
        id: ActorId(id),
        team: TargetingTeam::Tribe(50_001),
        pos,
        alive: true,
    })
}

#[test]
fn stage149b_species_classifier_habitat_and_temperament_defaults() {
    let surface_z = 0.0;

    // Aquatic passive families: Passive temperament, strictly-water habitat.
    for class in [
        "Coel_Character_BP_Ocean_C",
        "Salmon_Character_BP_C",
        "Trilobite_Character_BP_C",
        "Ammonite_Character_BP_C",
        "Ichthyosaurus_Character_BP_C",
        "Dolphin_Character_BP_C",
        "Basilosaurus_Character_BP_C",
        "Manta_Character_BP_C",
        "Dunkleosteus_Character_BP_C",
    ] {
        let cfg = DinoAiConfig::for_species_class(class, surface_z);
        assert_eq!(cfg.temperament, DinoTemperament::Passive, "{class}");
        assert!(
            matches!(cfg.habitat, DinoHabitat::Water { surface_z: sz, .. } if sz == surface_z),
            "{class}: {:?}",
            cfg.habitat
        );
        assert!(cfg.habitat.water_max_z().is_some_and(|mz| mz < surface_z), "{class}");
    }

    // Aquatic carnivore families: Carnivore temperament, strictly-water habitat.
    for class in [
        "Piranha_Character_BP_C",
        "Megalodon_Character_BP_C",
        "Mosasaurus_Character_BP_C",
        "Plesiosaur_Character_BP_C",
        "Cnidaria_Character_BP_C",
        "Angler_Character_BP_C",
        "Tusoteuthis_Character_BP_C",
        "Electrophorus_Character_BP_C",
        "Eurypterid_Character_BP_C",
    ] {
        let cfg = DinoAiConfig::for_species_class(class, surface_z);
        assert_eq!(cfg.temperament, DinoTemperament::Carnivore, "{class}");
        assert!(matches!(cfg.habitat, DinoHabitat::Water { .. }), "{class}: {:?}", cfg.habitat);
    }

    // Non-hostile flyers are bounded flyers that never aggro on sight.
    for class in [
        "Pteranodon_Character_BP_C",
        "Argentavis_Character_BP_C",
        "Quetzalcoatlus_Character_BP_C",
        "Tapejara_Character_BP_C",
        "Pelagornis_Character_BP_C",
        "SnowOwl_Character_BP_C",
    ] {
        let cfg = DinoAiConfig::for_species_class(class, surface_z);
        assert_eq!(cfg.temperament, DinoTemperament::Passive, "{class}");
        assert!(matches!(cfg.habitat, DinoHabitat::Flyer { .. }), "{class}: {:?}", cfg.habitat);
    }
    // Hostile flyers aggro on sight within their altitude band.
    for class in ["Dimorphodon_Character_BP_C", "Griffin_Character_BP_C", "Wyvern_Character_BP_C"] {
        let cfg = DinoAiConfig::for_species_class(class, surface_z);
        assert_eq!(cfg.temperament, DinoTemperament::Carnivore, "{class}");
        assert!(matches!(cfg.habitat, DinoHabitat::Flyer { .. }), "{class}: {:?}", cfg.habitat);
    }

    // Land families, including substring-collision order proofs.
    let land_cases: &[(&str, DinoTemperament)] = &[
        ("Dodo_Character_BP_C", DinoTemperament::Flee),
        ("Lystro_Character_BP_C", DinoTemperament::Flee),
        ("Parasaur_Character_BP_C", DinoTemperament::Flee),
        ("Phiomia_Character_BP_C", DinoTemperament::Flee),
        ("Moschops_Character_BP_C", DinoTemperament::Flee),
        ("DungBeetle_Character_BP_C", DinoTemperament::Flee),
        ("Trike_Character_BP_C", DinoTemperament::Neutral),
        ("Stego_Character_BP_C", DinoTemperament::Neutral),
        ("Bronto_Character_BP_C", DinoTemperament::Neutral),
        ("Ankylo_Character_BP_C", DinoTemperament::Neutral),
        ("Carbonemys_Character_BP_C", DinoTemperament::Neutral),
        ("Mammoth_Character_BP_C", DinoTemperament::Neutral), // not a `Moth` flyer!
        ("Paraceratherium_Character_BP_C", DinoTemperament::Neutral), // not `Para` flee!
        ("Pachyrhino_Character_BP_C", DinoTemperament::Flee), // not `Rhino` neutral!
        ("Raptor_Character_BP_C", DinoTemperament::Carnivore),
        ("Rex_Character_BP_C", DinoTemperament::Carnivore),
        ("Sabertooth_Character_BP_C", DinoTemperament::Carnivore),
        ("Spino_Character_BP_C", DinoTemperament::Carnivore),
        ("Thyla_Character_BP_C", DinoTemperament::Carnivore),
        ("Titanoboa_Character_BP_C", DinoTemperament::Carnivore),
    ];
    for (class, expected) in land_cases {
        let cfg = DinoAiConfig::for_species_class(class, surface_z);
        assert_eq!(cfg.temperament, *expected, "{class}");
        assert_eq!(cfg.habitat, DinoHabitat::Land, "{class}");
    }

    // Critical default: unknown/modded species are Neutral land, NEVER Carnivore.
    let unknown = DinoAiConfig::for_species_class("SomeModdedCreature_Character_BP_C", surface_z);
    assert_eq!(unknown.temperament, DinoTemperament::Neutral);
    assert_eq!(unknown.habitat, DinoHabitat::Land);

    // Named presets from the Stage 149-B spec.
    assert_eq!(DinoAiConfig::passive_land_default().temperament, DinoTemperament::Passive);
    assert!(DinoAiConfig::passive_land_default().flee_on_damage);
    assert_eq!(DinoAiConfig::neutral_land_default().temperament, DinoTemperament::Neutral);
    assert!(matches!(
        DinoAiConfig::carnivore_water_default(123.0).habitat,
        DinoHabitat::Water { surface_z: 123.0, .. }
    ));
    assert_eq!(DinoAiConfig::flyer_passive_default().temperament, DinoTemperament::Passive);
    assert!(matches!(DinoAiConfig::flyer_passive_default().habitat, DinoHabitat::Flyer { .. }));
    assert_eq!(
        DinoAiConfig::flyer_carnivore_default().temperament,
        DinoTemperament::Carnivore
    );

    // Habitat clamp primitives.
    let water = DinoHabitat::Water { surface_z: 0.0, min_depth_cm: 50.0 };
    assert_eq!(water.clamp_position(Vec3::new(1.0, 2.0, 150.0)).z, -50.0);
    assert_eq!(water.clamp_position(Vec3::new(1.0, 2.0, -300.0)), Vec3::new(1.0, 2.0, -300.0));
    assert_eq!(water.water_max_z(), Some(-50.0));
    let flyer = DinoHabitat::Flyer { min_alt_cm: 200.0, max_alt_cm: 3000.0 };
    assert_eq!(flyer.clamp_position(Vec3::ZERO).z, 200.0);
    assert_eq!(flyer.clamp_position(Vec3::new(0.0, 0.0, 99_999.0)).z, 3000.0);
    assert_eq!(DinoHabitat::Land.clamp_position(Vec3::new(1.0, 2.0, 3.0)), Vec3::new(1.0, 2.0, 3.0));

    // Spawn-time clamping: a coel spawned above the surface is pushed underwater, a flyer
    // spawned on the ground is lifted into its altitude band.
    let coel = DinoAIController::new(
        ActorId(41),
        TargetingTeam::Wild(1),
        Vec3::new(0.0, 0.0, 500.0),
        DinoAiConfig::for_species_class("Coel_Character_BP_Ocean_C", surface_z),
        41,
    );
    assert!(coel.pos.z <= -50.0, "coel spawn z={} must be below the water ceiling", coel.pos.z);
    let flyer_dino = DinoAIController::new(
        ActorId(42),
        TargetingTeam::Wild(1),
        Vec3::ZERO,
        DinoAiConfig::flyer_carnivore_default(),
        42,
    );
    assert!(
        matches!(flyer_dino.config.habitat, DinoHabitat::Flyer { min_alt_cm, max_alt_cm }
            if flyer_dino.pos.z >= min_alt_cm && flyer_dino.pos.z <= max_alt_cm),
        "flyer spawn z={} outside band {:?}",
        flyer_dino.pos.z,
        flyer_dino.config.habitat
    );
}

#[test]
fn stage149b_coelacanth_never_aggros_on_beach_and_never_breaches_surface() {
    let surface_z = 0.0;
    let mut cfg = DinoAiConfig::for_species_class("Coel_Character_BP_Ocean_C", surface_z);
    // Bound wander so any horizontal approach toward the beach player is measurable.
    cfg.wander_radius_cm = 100.0;
    let max_z = cfg.habitat.water_max_z().expect("coel must be strict-water");
    assert!(max_z < surface_z);

    let nav = build_grid_navmesh(2, 2, 8, 200.0, &[], &[]);
    let mut world = DinoAiWorld::new(nav);
    let player_id = ActorId(100);
    let mut coel_pos = Vec3::from_recast([900.0, 0.0, 1600.0]);
    coel_pos.z = -300.0;
    // Player stands 300 cm away (horizontally) on the beach, above the surface.
    let mut player_pos = coel_pos;
    player_pos.x += 300.0;
    player_pos.z = surface_z + 150.0;
    world.casters.push(UnstasisCaster::player_with_pawn(ActorId(99), player_id, player_pos));
    world.extra_actors.push(PerceivableActor {
        id: player_id,
        team: TargetingTeam::Tribe(1),
        pos: player_pos,
        alive: true,
    });

    let mut coel = DinoAIController::new(ActorId(1), TargetingTeam::Wild(1), coel_pos, cfg, 777);
    // Face the player (pitched up toward the beach) so perception genuinely sees them.
    coel.forward = Vec3::new(0.555, 0.0, 0.832);

    // Direct proof first: face-to-face with a player on the beach, desire and FindTarget
    // both stay empty because the coelacanth is Passive (and the player is out of the water).
    let beach_cand = habitat_candidate(100, player_pos);
    assert_eq!(coel.get_targeting_desire(1.0, &beach_cand, &[]), 0.0);
    assert_eq!(coel.find_target(1.0, &[beach_cand], &[]), None);

    world.dinos.push(coel);
    let start_dist_2d = player_pos.dist_2d(coel_pos);
    for _ in 0..300 {
        world.step(0.1);
        let d = &world.dinos[0];
        assert!(
            d.pos.z <= max_z + 1e-4,
            "coel breached the water ceiling: z={} max_z={max_z}",
            d.pos.z
        );
        assert_eq!(d.current_target, None, "passive coelacanth must never acquire a target");
        assert_eq!(d.attacks_executed, 0, "passive coelacanth must never attack");
        assert!(
            !matches!(d.state, DinoAiState::AggroPursue | DinoAiState::Attack),
            "coelacanth entered a combat state: {:?}",
            d.state
        );
        assert!(
            d.pos.dist_2d(player_pos) >= start_dist_2d - 180.0,
            "coelacanth closed on the beach player: dist2d={} start={start_dist_2d}",
            d.pos.dist_2d(player_pos)
        );
    }
    assert!(world.attacks.is_empty(), "a passive fish must never attack the beach player");
}

#[test]
fn stage149b_piranha_chases_underwater_then_breaks_off_at_the_beach() {
    let surface_z = 0.0;
    let cfg = DinoAiConfig::for_species_class("Piranha_Character_BP_C", surface_z);
    let max_z = cfg.habitat.water_max_z().expect("piranha must be strict-water");

    let nav = build_grid_navmesh(2, 2, 8, 200.0, &[], &[]);
    let mut world = DinoAiWorld::new(nav);
    let player_id = ActorId(100);
    let mut piranha_pos = Vec3::from_recast([900.0, 0.0, 1600.0]);
    piranha_pos.z = -200.0;
    // Player starts in the water, 300 cm ahead of the piranha, at the same depth.
    let mut player_pos = piranha_pos;
    player_pos.x += 300.0;
    world.casters.push(UnstasisCaster::player_with_pawn(ActorId(99), player_id, player_pos));
    world.extra_actors.push(PerceivableActor {
        id: player_id,
        team: TargetingTeam::Tribe(1),
        pos: player_pos,
        alive: true,
    });

    let mut piranha =
        DinoAIController::new(ActorId(1), TargetingTeam::Wild(1), piranha_pos, cfg, 888);
    piranha.forward = Vec3::new(1.0, 0.0, 0.0);

    // Direct proof: underwater prey is a valid target; the same player on the beach is not.
    let water_cand = habitat_candidate(100, player_pos);
    let beach_cand = habitat_candidate(100, Vec3::new(player_pos.x, player_pos.y, surface_z + 150.0));
    assert!(piranha.get_targeting_desire(1.0, &water_cand, &[]) > 0.0);
    assert_eq!(piranha.get_targeting_desire(1.0, &beach_cand, &[]), 0.0);

    world.dinos.push(piranha);
    let mut saw_target = false;
    for _ in 0..3 {
        world.step(0.1);
        let d = &world.dinos[0];
        assert!(d.pos.z <= max_z + 1e-4, "piranha breached the surface while hunting: z={}", d.pos.z);
        saw_target |= d.current_target == Some(player_id);
    }
    assert!(saw_target, "water carnivore must chase a submerged player");

    // Player climbs onto the beach: aggro must drop and stay underwater, forever.
    world.extra_actors[0].pos.z = surface_z + 150.0;
    let attacks_at_beach = world.dinos[0].attacks_executed;
    for _ in 0..60 {
        world.step(0.1);
        let d = &world.dinos[0];
        assert!(
            d.pos.z <= max_z + 1e-4,
            "piranha beached itself chasing onto land: z={} max_z={max_z}",
            d.pos.z
        );
        assert_eq!(d.current_target, None, "piranha must drop aggro when prey leaves the water");
        assert_eq!(
            d.attacks_executed, attacks_at_beach,
            "piranha attacked a player who is out of the water"
        );
    }
}

#[test]
fn stage149b_temperament_gates_dodo_trike_raptor_and_unknown_species() {
    let surface_z = 0.0;
    let player_pos = Vec3::new(300.0, 0.0, 0.0);
    let cand = habitat_candidate(100, player_pos);
    let mk = |class: &str, id: u64, seed: u64| {
        DinoAIController::new(
            ActorId(id),
            TargetingTeam::Wild(1),
            Vec3::ZERO,
            DinoAiConfig::for_species_class(class, surface_z),
            seed,
        )
    };

    // Dodo (Flee): never aggros on sight; when hit it flees and STILL never targets the attacker.
    let mut dodo = mk("Dodo_Character_BP_C", 1, 11);
    assert_eq!(dodo.config.temperament, DinoTemperament::Flee);
    assert_eq!(dodo.get_targeting_desire(1.0, &cand, &[]), 0.0);
    assert_eq!(dodo.find_target(1.0, &[cand], &[]), None);
    dodo.apply_damage(1.0, ActorId(100), TargetingTeam::Tribe(50_001), player_pos, 10.0, 0.0);
    assert!(dodo.flee_until_time > 1.0, "a hit dodo must flee");
    assert_eq!(dodo.get_targeting_desire(2.0, &cand, &[]), 0.0);
    assert_eq!(dodo.find_target(2.0, &[cand], &[]), None);

    // Trike (Neutral): ignores the player on sight, aggros only after taking damage.
    let mut trike = mk("Trike_Character_BP_C", 2, 12);
    assert_eq!(trike.config.temperament, DinoTemperament::Neutral);
    assert_eq!(trike.get_targeting_desire(1.0, &cand, &[]), 0.0);
    assert_eq!(trike.find_target(1.0, &[cand], &[]), None);
    trike.apply_damage(1.0, ActorId(100), TargetingTeam::Tribe(50_001), player_pos, 20.0, 0.0);
    assert!(trike.get_targeting_desire(2.0, &cand, &[]) > 0.0, "a hit trike must retaliate");
    assert_eq!(trike.find_target(2.0, &[cand], &[]), Some(ActorId(100)));

    // Raptor (Carnivore): aggros on sight.
    let mut raptor = mk("Raptor_Character_BP_C", 3, 13);
    assert_eq!(raptor.config.temperament, DinoTemperament::Carnivore);
    assert!(raptor.get_targeting_desire(1.0, &cand, &[]) > 0.0);
    assert_eq!(raptor.find_target(1.0, &[cand], &[]), Some(ActorId(100)));

    // Unknown modded species: Neutral default — ignores on sight, retaliates only when hit.
    let mut unknown = mk("MysteryModded_Character_BP_C", 4, 14);
    assert_eq!(unknown.config.temperament, DinoTemperament::Neutral);
    assert_eq!(unknown.get_targeting_desire(1.0, &cand, &[]), 0.0);
    assert_eq!(unknown.find_target(1.0, &[cand], &[]), None);
    unknown.apply_damage(1.0, ActorId(100), TargetingTeam::Tribe(50_001), player_pos, 20.0, 0.0);
    assert!(unknown.get_targeting_desire(2.0, &cand, &[]) > 0.0);

    // Passive water creature hit by a player: flees (swims away) but NEVER targets back,
    // even against a fully submerged attacker.
    let mut coel = mk("Coel_Character_BP_Ocean_C", 5, 15);
    coel.pos = Vec3::new(0.0, 0.0, -300.0);
    let swimmer = habitat_candidate(100, Vec3::new(300.0, 0.0, -200.0));
    assert_eq!(coel.get_targeting_desire(1.0, &swimmer, &[]), 0.0);
    coel.apply_damage(1.0, ActorId(100), TargetingTeam::Tribe(50_001), swimmer.actor.pos, 10.0, 0.0);
    assert!(coel.flee_until_time > 1.0, "a hit passive fish with flee_on_damage must flee");
    assert_eq!(coel.get_targeting_desire(2.0, &swimmer, &[]), 0.0);
    assert_eq!(coel.find_target(2.0, &[swimmer], &[]), None);
}

#[test]
fn desired_forward_records_bt_intent_and_stays_none_when_idle() {
    // `LastMovementDesiredRotation` intent is recorded only where the BT
    // assigns a facing goal (navmesh move direction, attack facing) —
    // never invented from the default/current forward while idle.
    let nav = build_grid_navmesh(2, 2, 8, 200.0, &[], &[]);
    let mgr = StasisManager::dedicated_server();
    let mut dino = DinoAIController::new(
        ActorId(7),
        TargetingTeam::Wild(1),
        Vec3::from_recast([400.0, 0.0, 400.0]),
        DinoAiConfig::carnivore_default(),
        42,
    );
    assert_eq!(
        dino.desired_forward, None,
        "fresh controller must not invent intent from default forward"
    );
    dino.is_tamed = true;
    dino.allow_wandering = false;
    let caster = UnstasisCaster::player_with_pawn(ActorId(1), ActorId(2), dino.pos);
    let mut attacks = Vec::new();

    // Idle ticks (no orders, no targets): no intent may appear.
    for i in 0..3 {
        dino.tick(1.0 + i as f64 * 0.1, 0.1, &nav, &mgr, &[caster], &[], &mut attacks);
    }
    assert_eq!(
        dino.desired_forward, None,
        "idle BT must not fabricate desired rotation"
    );

    // MoveTo whistle due north (+Y): the BT move assigns the intent.
    let dest = Vec3::new(dino.pos.x, dino.pos.y + 2000.0, dino.pos.z);
    assert!(dino.issue_whistle_at(2.0, crate::dino_ai::WhistleCommand::MoveTo(dest)));
    dino.tick(2.0, 0.1, &nav, &mgr, &[caster], &[], &mut attacks);
    let desired = dino.desired_forward.expect("BT move must record desired intent");
    assert!(
        desired.y > 0.9 && desired.x.abs() < 0.1,
        "move intent must face the destination, got {desired:?}"
    );

    // Attack order with the target due south: intent turns to the target.
    let target_id = ActorId(100);
    let target_pos = Vec3::new(dino.pos.x, dino.pos.y - 200.0, dino.pos.z);
    assert!(dino.order_attack_target(3.0, target_id, Some(TargetingTeam::Tribe(1))));
    let target = PerceivableActor {
        id: target_id,
        team: TargetingTeam::Tribe(1),
        pos: target_pos,
        alive: true,
    };
    for i in 0..5 {
        dino.tick(
            3.0 + i as f64 * 0.1,
            0.1,
            &nav,
            &mgr,
            &[caster],
            &[target],
            &mut attacks,
        );
    }
    let desired = dino.desired_forward.expect("attack/chase must record desired intent");
    assert!(
        desired.y < -0.9 && desired.x.abs() < 0.1,
        "attack intent must face the target, got {desired:?}"
    );
}
