//! `arkai`: CLI for inspecting and benchmarking cooked ASE Recast navmesh exports, Behavior Trees,
//! and Blackboards directly from `.umap` / `.uasset` packages (or running synthetic benchmarks).

use std::env;
use std::fs;
use std::time::Instant;

use ark_ai::bt::{BehaviorTreeAsset, BlackboardSchema};
use ark_ai::math::{DetRng, Vec3};
use ark_ai::navmesh::{NavMesh, NavMeshTileIndex, NavQuery, QueryFilter, build_grid_navmesh};
use ark_package::Package;

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let res = match args.first().map(String::as_str) {
        Some("bench") => run_synthetic_bench(),
        Some("inspect-bt") if args.len() >= 2 => inspect_bt(&args[1]),
        Some("inspect-bb") if args.len() >= 2 => inspect_bb(&args[1]),
        Some("inspect-nav") if args.len() >= 2 => inspect_nav(&args[1], args.get(2).and_then(|s| s.parse().ok()).unwrap_or(64)),
        _ => {
            eprintln!("usage: arkai bench | inspect-bt <BT.uasset> | inspect-bb <BB.uasset> | inspect-nav <map.umap> [max_tiles]");
            std::process::exit(2);
        }
    };
    if let Err(e) = res {
        eprintln!("arkai error: {e}");
        std::process::exit(1);
    }
}

fn inspect_bt(path: &str) -> Result<(), String> {
    let bytes = fs::read(path).map_err(|e| format!("read {path}: {e}"))?;
    let pkg = Package::read(&bytes)?;
    let bt = BehaviorTreeAsset::from_package(&pkg, &bytes)?;
    println!(
        "BT {} (BB: {:?}): {} nodes, root={:?}, root_decorators={}",
        bt.name,
        bt.blackboard_name,
        bt.nodes.len(),
        bt.root,
        bt.root_decorators.len()
    );
    Ok(())
}

fn inspect_bb(path: &str) -> Result<(), String> {
    let bytes = fs::read(path).map_err(|e| format!("read {path}: {e}"))?;
    let pkg = Package::read(&bytes)?;
    let bb = BlackboardSchema::from_package(&pkg, &bytes)?;
    println!("BB {} (parent={:?}): {} keys", bb.name, bb.parent_name, bb.keys.len());
    for k in &bb.keys {
        println!("  {} : {:?}", k.name, k.key_type);
    }
    Ok(())
}

fn inspect_nav(path: &str, max_tiles: usize) -> Result<(), String> {
    let t0 = Instant::now();
    let bytes = fs::read(path).map_err(|e| format!("read {path}: {e}"))?;
    let pkg = Package::read(&bytes)?;
    let exp = pkg
        .exports
        .iter()
        .find(|e| pkg.class_of(e).eq_ignore_ascii_case("RecastNavMesh"))
        .ok_or("no RecastNavMesh export in package")?;
    let data = pkg.export_data(&bytes, exp)?;
    let body = pkg.read_body(data, exp.class, exp.object_flags)?;
    let index = NavMeshTileIndex::scan_recast_bytes(body.native)?;
    let scan_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let t1 = Instant::now();
    let mut mesh = NavMesh::new(index.navmesh_version, index.params);
    let mut roundtrip_ok = 0usize;
    for i in 0..index.entries.len().min(max_tiles) {
        let e = index.entries[i];
        let tile = index.load_tile(body.native, i)?;
        let mut w = ue_archive::Writer::default();
        tile.write_body(&mut w);
        if w.as_slice() == &body.native[e.body_offset..e.body_offset + e.body_len] {
            roundtrip_ok += 1;
        }
        mesh.add_tile(tile);
    }
    let load_ms = t1.elapsed().as_secs_f64() * 1000.0;

    let query = NavQuery::new(&mesh);
    let filter = QueryFilter::default();
    let mut rng = DetRng::new(0xA4C_2026);
    let mut paths_ok = 0usize;
    let mut total_wps = 0usize;
    let t2 = Instant::now();
    for tile in mesh.tiles.iter().take(64) {
        if tile.verts.len() < 4 || tile.polys.is_empty() {
            continue;
        }
        let s = Vec3::from_recast(tile.verts[0]);
        let ext = Vec3::new(500.0, 500.0, 500.0);
        if let Some(sp) = query.find_nearest_poly(s, ext, &filter) {
            for _ in 0..10 {
                if let Some(rp) = query.find_random_point_around_circle(sp.poly_ref, sp.pos, 4000.0, &filter, &mut rng)
                    && let Some(res) = query.find_path(sp.pos, rp.pos, ext, &filter)
                {
                    paths_ok += 1;
                    total_wps += res.waypoints.len();
                }
            }
        }
    }
    let path_us = if paths_ok > 0 {
        t2.elapsed().as_secs_f64() * 1_000_000.0 / paths_ok as f64
    } else {
        0.0
    };
    println!(
        "NavMesh {}: indexed {} tiles in {:.1} ms; loaded {} tiles ({}/{} byte-identical roundtrip, {} polys, {:.2} MB RAM) in {:.1} ms; {} paths avg {:.1} us (avg {:.1} wps)",
        pkg.name(exp.object_name),
        index.entries.len(),
        scan_ms,
        mesh.tiles.len(),
        roundtrip_ok,
        mesh.tiles.len(),
        mesh.total_polys(),
        mesh.approx_ram_bytes() as f64 / (1024.0 * 1024.0),
        load_ms,
        paths_ok,
        path_us,
        if paths_ok > 0 { total_wps as f64 / paths_ok as f64 } else { 0.0 }
    );
    Ok(())
}

fn run_synthetic_bench() -> Result<(), String> {
    let t0 = Instant::now();
    let blocked: Vec<(usize, usize)> = (4..28).map(|y| (16, y)).collect();
    let mesh = build_grid_navmesh(4, 4, 8, 200.0, &blocked, &[]);
    let raw = mesh.write_recast_bytes();
    let t1 = Instant::now();
    let parsed = NavMesh::from_recast_bytes(&raw)?;
    let parse_ms = t1.elapsed().as_secs_f64() * 1000.0;

    let query = NavQuery::new(&parsed);
    let filter = QueryFilter::default();
    let ext = Vec3::new(300.0, 300.0, 300.0);
    let start = Vec3::from_recast([300.0, 0.0, 300.0]);
    let end = Vec3::from_recast([6100.0, 0.0, 6100.0]);

    let iters = 1000;
    let t2 = Instant::now();
    let mut total_wps = 0usize;
    for _ in 0..iters {
        let res = query.find_path(start, end, ext, &filter).ok_or("path failed")?;
        total_wps += res.waypoints.len();
    }
    let avg_us = t2.elapsed().as_secs_f64() * 1_000_000.0 / iters as f64;
    println!(
        "Synthetic 16-tile ({} polys) navmesh: build {:.1} ms, cooked parse {:.2} ms, RAM {:.1} KB, {} paths avg {:.1} us (avg {:.1} waypoints)",
        parsed.total_polys(),
        t0.elapsed().as_secs_f64() * 1000.0,
        parse_ms,
        parsed.approx_ram_bytes() as f64 / 1024.0,
        iters,
        avg_us,
        total_wps as f64 / iters as f64
    );
    Ok(())
}
