//! `arkphys`: inspect cooked collision in real ARK `.uasset`/`.umap` files and benchmark compact
//! static BVH RAM + query latency on TheIsland collision extracts.
//!
//! Usage:
//!   arkphys inspect <file.uasset|file.umap>
//!   arkphys scan <dir> [--limit N]
//!   arkphys bench <content-or-map-dir> [--target-bodies N] [--queries N]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use ark_physics::{
    CollisionChannel, CollisionFilter, GeometryStore, Quat, QueryFilter, ShapeId,
    StaticSceneBuilder, Transform, Vec3, extract_package_collision,
};

fn walk_packages(p: &Path, out: &mut Vec<PathBuf>) {
    if p.is_dir() {
        let Ok(rd) = std::fs::read_dir(p) else { return };
        let mut kids: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
        kids.sort();
        for k in kids {
            walk_packages(&k, out);
        }
    } else if p.extension().is_some_and(|e| e == "uasset" || e == "umap") {
        out.push(p.to_path_buf());
    }
}

fn cmd_inspect(path: &str) -> Result<(), String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    let col = extract_package_collision(&bytes)?;
    println!(
        "{path}: {} BodySetups, {} Heightfields, {} StaticMeshComponents, {} InstancedMeshGroups ({} warnings)",
        col.body_setups.len(),
        col.heightfields.len(),
        col.static_meshes.len(),
        col.instanced_meshes.len(),
        col.warnings.len(),
    );
    for bs in &col.body_setups {
        let (nc, nt) = bs.cooked_physx.as_ref().map_or((0, 0), |p| {
            (
                p.convex_meshes.iter().flatten().count(),
                p.tri_mesh.as_ref().map_or(0, |m| m.triangles.len()),
            )
        });
        println!(
            "  BodySetup {} (owner {}): trace={:?}, simple=(spheres={}, boxes={}, capsules={}, convex_meta={}), cooked=(convex={}, tri_mesh_tris={})",
            bs.export_name,
            bs.owner_name,
            bs.trace_flag,
            bs.agg_geom.spheres.len(),
            bs.agg_geom.boxes.len(),
            bs.agg_geom.capsules.len(),
            bs.agg_geom.convex_meta.len(),
            nc,
            nt,
        );
    }
    for hf in col.heightfields.iter().take(5) {
        let lb = hf.heightfield.local_bounds();
        println!(
            "  Heightfield {}: {}x{} quads={} scale={} trans=({:.1},{:.1},{:.1}) local_z=[{:.2},{:.2}]",
            hf.export_name,
            hf.heightfield.rows,
            hf.heightfield.columns,
            hf.collision_size_quads,
            hf.collision_scale,
            hf.transform.translation.x,
            hf.transform.translation.y,
            hf.transform.translation.z,
            lb.min.z,
            lb.max.z,
        );
    }
    if col.heightfields.len() > 5 {
        println!("  ... +{} more heightfields", col.heightfields.len() - 5);
    }
    for g in col.instanced_meshes.iter().take(5) {
        println!(
            "  InstancedMesh {}: mesh={} instances={}",
            g.export_name,
            g.mesh_path,
            g.instances.len(),
        );
    }
    for w in col.warnings.iter().take(10) {
        println!("  WARN: {w}");
    }
    Ok(())
}

fn cmd_scan(dir: &str, limit: usize) -> Result<(), String> {
    let mut files = Vec::new();
    walk_packages(Path::new(dir), &mut files);
    if limit > 0 && files.len() > limit {
        files.truncate(limit);
    }
    let t0 = Instant::now();
    let (mut setups, mut convexes, mut trimeshes, mut tris_total, mut hfs, mut smcs, mut ism_groups, mut ism_insts, mut warnings) =
        (0usize, 0usize, 0usize, 0usize, 0usize, 0usize, 0usize, 0usize, 0usize);

    for f in &files {
        let Ok(bytes) = std::fs::read(f) else { continue };
        let Ok(col) = extract_package_collision(&bytes) else { continue };
        setups += col.body_setups.len();
        for bs in &col.body_setups {
            if let Some(p) = &bs.cooked_physx {
                convexes += p.convex_meshes.iter().flatten().count();
                if let Some(tm) = &p.tri_mesh {
                    trimeshes += 1;
                    tris_total += tm.triangles.len();
                }
            }
        }
        hfs += col.heightfields.len();
        smcs += col.static_meshes.len();
        ism_groups += col.instanced_meshes.len();
        ism_insts += col.instanced_meshes.iter().map(|g| g.instances.len()).sum::<usize>();
        warnings += col.warnings.len();
    }
    println!(
        "Scanned {} packages in {:.2}s: BodySetups={} (cooked convex={}, trimesh={} / {} tris), Heightfields={}, StaticMeshComponents={}, InstancedGroups={} ({} instances), warnings={}",
        files.len(),
        t0.elapsed().as_secs_f64(),
        setups,
        convexes,
        trimeshes,
        tris_total,
        hfs,
        smcs,
        ism_groups,
        ism_insts,
        warnings,
    );
    Ok(())
}

fn cmd_bench(dir: &str, target_bodies: usize, queries: usize) -> Result<(), String> {
    let mut files = Vec::new();
    walk_packages(Path::new(dir), &mut files);
    let t_load = Instant::now();

    let mut store = GeometryStore::new();
    let mut mesh_shapes: HashMap<String, ShapeId> = HashMap::new();
    let mut placements: Vec<(ShapeId, Transform, CollisionFilter, u32)> = Vec::new();
    let mut next_uid = 1u32;

    let mut hf_count = 0usize;
    let mut bs_count = 0usize;
    let mut warnings = 0usize;
    let mut pending_smcs: Vec<(String, Transform, CollisionFilter)> = Vec::new();

    for f in &files {
        let Ok(bytes) = std::fs::read(f) else { continue };
        let Ok(col) = extract_package_collision(&bytes) else { continue };
        warnings += col.warnings.len();
        for bs in col.body_setups {
            let key = bs.owner_name.to_ascii_lowercase();
            let id = store.add_body_setup(bs);
            if !key.is_empty() {
                mesh_shapes.entry(key).or_insert(id);
            }
            bs_count += 1;
        }
        for hf in col.heightfields {
            let xf = hf.transform;
            let filter = hf.filter;
            let id = store.add_heightfield(hf.heightfield);
            placements.push((id, xf, filter, next_uid));
            next_uid += 1;
            hf_count += 1;
        }
        for sm in col.static_meshes {
            let name = sm.mesh_path.rsplit('.').next().unwrap_or(&sm.mesh_path).to_ascii_lowercase();
            pending_smcs.push((name, sm.transform, sm.filter));
        }
        for g in col.instanced_meshes {
            let name = g.mesh_path.rsplit('.').next().unwrap_or(&g.mesh_path).to_ascii_lowercase();
            for inst in g.instances {
                pending_smcs.push((name.clone(), inst.compose(g.component_transform), g.filter));
            }
        }
    }

    // Fallback proxy shape for map placements whose external .uasset wasn't in `dir`.
    let fallback_box = store.add_box(Vec3::new(100.0, 100.0, 100.0));
    let mut resolved_meshes = 0usize;
    for (name, xf, filter) in pending_smcs {
        let shape = if let Some(&id) = mesh_shapes.get(&name) {
            resolved_meshes += 1;
            id
        } else {
            fallback_box
        };
        placements.push((shape, xf, filter, next_uid));
        next_uid += 1;
    }

    // If caller asked to scale to TheIsland's exact 489,617 static bodies for full-map RAM/latency bench:
    let mut rng = 0x5EED_CAFE_1234_5678u64;
    let mut next_f32 = || -> f32 {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        (rng as u32 as f32) / (u32::MAX as f32)
    };
    let all_shapes: Vec<ShapeId> = (0..store.len() as u32).map(ShapeId).collect();
    if target_bodies > placements.len() && !all_shapes.is_empty() {
        let needed = target_bodies - placements.len();
        let spread = 350_000.0f32;
        for _ in 0..needed {
            let sid = all_shapes[(next_f32() * all_shapes.len() as f32) as usize % all_shapes.len()];
            let x = (next_f32() - 0.5) * 2.0 * spread;
            let y = (next_f32() - 0.5) * 2.0 * spread;
            let z = (next_f32() - 0.5) * 40_000.0;
            let yaw = next_f32() * 360.0;
            let xf = Transform::new(Vec3::new(x, y, z), Quat::from_ue_rotator_deg(0.0, yaw, 0.0), Vec3::ONE);
            placements.push((sid, xf, CollisionFilter::block_all(), next_uid));
            next_uid += 1;
        }
    }

    let load_s = t_load.elapsed().as_secs_f64();
    let t_build = Instant::now();
    let mut builder = StaticSceneBuilder::new(store);
    for (sid, xf, filter, uid) in placements {
        builder.add_body(sid, xf, filter, uid);
    }
    let scene = builder.build();
    let build_ms = t_build.elapsed().as_secs_f64() * 1000.0;
    let stats = scene.memory_stats();
    let rb = scene.root_bounds();

    println!(
        "Loaded {} files in {:.2}s (BodySetups={}, Heightfields={}, resolved_meshes={}, warnings={})",
        files.len(), load_s, bs_count, hf_count, resolved_meshes, warnings
    );
    println!(
        "Scene built in {:.1} ms: {} bodies, {} BVH nodes, static_scene={:.2} MB ({:.2} B/body vs stock 787 MB), shared_geom={:.2} MB",
        build_ms,
        stats.body_count,
        stats.bvh_node_count,
        stats.static_scene_bytes as f64 / (1024.0 * 1024.0),
        stats.bytes_per_body,
        stats.shared_geometry_bytes as f64 / (1024.0 * 1024.0),
    );
    println!(
        "World bounds: ({:.0},{:.0},{:.0}) .. ({:.0},{:.0},{:.0})",
        rb.min.x, rb.min.y, rb.min.z, rb.max.x, rb.max.y, rb.max.z
    );

    if stats.body_count == 0 {
        return Ok(());
    }

    let filter = QueryFilter::by_channel(CollisionChannel::Visibility);
    let size = rb.size().max(Vec3::splat(1000.0));

    // Deterministic query suite (runs twice to verify identical hits!).
    let mut ray_starts = Vec::with_capacity(queries);
    let mut ray_ends = Vec::with_capacity(queries);
    for _ in 0..queries {
        let x = rb.min.x + next_f32() * size.x;
        let y = rb.min.y + next_f32() * size.y;
        ray_starts.push(Vec3::new(x, y, rb.max.z + 500.0));
        ray_ends.push(Vec3::new(x, y, rb.min.z - 500.0));
    }

    let t_ray = Instant::now();
    let mut ray_hits = 0usize;
    let mut ray_checksum = 0u64;
    for i in 0..queries {
        if let Some(h) = scene.line_trace_single(ray_starts[i], ray_ends[i], &filter) {
            ray_hits += 1;
            ray_checksum = ray_checksum.wrapping_add(h.distance.to_bits() as u64 ^ ((h.body_index as u64) << 32));
        }
    }
    let ray_ns = t_ray.elapsed().as_nanos() as f64 / queries.max(1) as f64;

    // Second pass determinism proof:
    let mut ray_checksum2 = 0u64;
    for i in 0..queries {
        if let Some(h) = scene.line_trace_single(ray_starts[i], ray_ends[i], &filter) {
            ray_checksum2 = ray_checksum2.wrapping_add(h.distance.to_bits() as u64 ^ ((h.body_index as u64) << 32));
        }
    }
    assert_eq!(ray_checksum, ray_checksum2, "raycast nondeterminism detected!");

    let sweep_n = (queries / 4).max(1);
    let t_cap = Instant::now();
    let mut cap_hits = 0usize;
    for i in 0..sweep_n {
        if scene
            .sweep_capsule(ray_starts[i], ray_ends[i], 42.0, 48.0, Quat::IDENTITY, &filter)
            .is_some()
        {
            cap_hits += 1;
        }
    }
    let cap_ns = t_cap.elapsed().as_nanos() as f64 / sweep_n as f64;

    let ov_n = (queries / 2).max(1);
    let t_ov = Instant::now();
    let mut ov_total = 0usize;
    for i in 0..ov_n {
        let mid = ray_starts[i].lerp(ray_ends[i], 0.5);
        ov_total += scene.overlap_sphere(mid, 500.0, &filter).len();
    }
    let ov_ns = t_ov.elapsed().as_nanos() as f64 / ov_n as f64;

    println!(
        "Bench: line_trace_single {:.0} ns/op ({}/{} hits, det={:#x}), sweep_capsule {:.0} ns/op ({}/{} hits), overlap_sphere {:.0} ns/op ({} hits)",
        ray_ns, ray_hits, queries, ray_checksum, cap_ns, cap_hits, sweep_n, ov_ns, ov_total
    );
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flag_usize = |name: &str, def: usize| -> usize {
        args.windows(2)
            .find(|w| w[0] == name)
            .and_then(|w| w[1].parse().ok())
            .unwrap_or(def)
    };
    let res = match args.first().map(String::as_str) {
        Some("inspect") if args.len() >= 2 => cmd_inspect(&args[1]),
        Some("scan") if args.len() >= 2 => cmd_scan(&args[1], flag_usize("--limit", 0)),
        Some("bench") if args.len() >= 2 => cmd_bench(
            &args[1],
            flag_usize("--target-bodies", 0),
            flag_usize("--queries", 20_000),
        ),
        _ => Err(
            "usage: arkphys inspect <file> | scan <dir> [--limit N] | bench <dir> [--target-bodies N] [--queries N]"
                .into(),
        ),
    };
    if let Err(e) = res {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}
