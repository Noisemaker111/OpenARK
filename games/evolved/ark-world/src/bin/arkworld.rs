//! `arkworld`: native Rust UE 4.5 / ASE world runtime CLI & benchmark (Stage 88.3).
//!
//! Commands:
//!   arkworld load <file.ark> [--ticks N] [--hz 30|120] [--verify-roundtrip]
//!   arkworld roundtrip <file.ark>
//!   arkworld package <file.uasset|.umap | dir> [--limit N]
//!   arkworld bench [--objects N] [--timers N] [--ticks N] [--hz 30|120]

use ark_world::{
    FLOOR_THEISLAND_OBJECTS_MB, HIGH_DT, ObjectKind, PackageRegistry, STOCK_DT,
    STOCK_THEISLAND_OBJECTS_MB, TickConfig, TickGroup, World, process_memory,
};
use std::collections::HashMap;
use std::path::Path;
use std::time::Instant;

fn mib(bytes: usize) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

fn cmd_roundtrip(path: &str) -> Result<(), String> {
    let raw = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    let t0 = Instant::now();
    let (world, stats) = World::load_save_bytes(&raw)?;
    let load_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let t1 = Instant::now();
    let out = world.export_save_bytes();
    let export_ms = t1.elapsed().as_secs_f64() * 1000.0;

    let first_diff = raw.iter().zip(&out).position(|(a, b)| a != b);
    if out.len() == raw.len() && first_diff.is_none() {
        let mem = world.memory_breakdown();
        let rss_str = process_memory()
            .map(|p| format!("{:.1} MiB", p.rss_mib()))
            .unwrap_or_else(|| "n/a".into());
        println!(
            "{path}: BYTE-IDENTICAL round-trip ({} B, {} objects, {} links, {} spatial actors)",
            out.len(),
            stats.objects_loaded,
            stats.hierarchy_links,
            stats.spatial_actors
        );
        println!(
            "  timing: load {load_ms:.1} ms, export {export_ms:.1} ms | world state {:.2} MiB (total w/ envelope {:.2} MiB), process RSS {rss_str}",
            mem.world_state_mib(),
            mem.total_mib()
        );
        Ok(())
    } else {
        Err(format!(
            "{path}: round-trip differs ({} B -> {} B, first diff at byte {})",
            raw.len(),
            out.len(),
            first_diff.unwrap_or(raw.len().min(out.len()))
        ))
    }
}

fn cmd_load(path: &str, ticks: usize, hz: u32, verify_roundtrip: bool) -> Result<(), String> {
    let rss_before = process_memory();
    let raw = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    let t_load = Instant::now();
    let (mut world, stats) = World::load_save_bytes(&raw)?;
    let load_ms = t_load.elapsed().as_secs_f64() * 1000.0;
    let rss_after = process_memory();

    let mem = world.memory_breakdown();
    println!(
        "Loaded {path} ({:.2} MiB file) in {load_ms:.1} ms",
        mib(raw.len())
    );
    println!(
        "  objects: {} | names: {} | parent links: {} | spatial actors: {} (cells: {}) | game_time: {:.2} s",
        stats.objects_loaded,
        stats.names_loaded,
        stats.hierarchy_links,
        stats.spatial_actors,
        world.objects().spatial_grid().cell_count(),
        world.clock().world_time_seconds()
    );
    println!(
        "  kinds: dino={} char={} struct={} actor={} comp={} inv={} item={} status={} obj={}",
        world.objects().kind_count(ObjectKind::Dino),
        world.objects().kind_count(ObjectKind::Character),
        world.objects().kind_count(ObjectKind::Structure),
        world.objects().kind_count(ObjectKind::Actor),
        world.objects().kind_count(ObjectKind::Component),
        world.objects().kind_count(ObjectKind::Inventory),
        world.objects().kind_count(ObjectKind::Item),
        world.objects().kind_count(ObjectKind::DinoStatus),
        world.objects().kind_count(ObjectKind::Object),
    );
    println!(
        "  memory (structural): world_state={:.2} MiB (slots={:.2}, props_meta={:.2}, props_val={:.2}, extra={:.2}, names={:.2}, indices={:.2}, spatial={:.2}) + envelope={:.2} MiB = {:.2} MiB total",
        mem.world_state_mib(),
        mib(mem.store.slots_bytes),
        mib(mem.store.props_meta_bytes),
        mib(mem.store.props_values_bytes),
        mib(mem.store.extra_bytes),
        mib(mem.names_bytes + mem.store.name_chains_bytes),
        mib(mem.store.indices_bytes),
        mib(mem.store.spatial_grid_bytes),
        mib(mem.envelope_bytes),
        mem.total_mib(),
    );
    if let Some(after) = rss_after {
        let delta_str = rss_before
            .map(|b| format!(" (delta +{:.2} MiB)", (after.rss_bytes.saturating_sub(b.rss_bytes)) as f64 / (1024.0 * 1024.0)))
            .unwrap_or_default();
        let priv_str = after
            .private_bytes
            .map(|p| format!(", private {:.2} MiB", p as f64 / (1024.0 * 1024.0)))
            .unwrap_or_default();
        println!(
            "  memory (OS RSS): {:.2} MiB{delta_str}{priv_str}  [vs stock TheIsland {STOCK_THEISLAND_OBJECTS_MB:.0} MB UObjects / {FLOOR_THEISLAND_OBJECTS_MB:.0} MB floor: {:.1}x smaller than stock]",
            after.rss_mib(),
            STOCK_THEISLAND_OBJECTS_MB / mem.total_mib().max(0.1)
        );
    }

    // Print top 8 classes.
    let mut counts: HashMap<String, usize> = HashMap::new();
    for id in world.objects().iter_ids() {
        if let Some(c) = world.objects().class_of(id) {
            *counts.entry(world.names().resolve(c)).or_default() += 1;
        }
    }
    let mut top: Vec<_> = counts.into_iter().collect();
    top.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    println!("  top classes:");
    for (cls, n) in top.iter().take(8) {
        println!("    {n:>6}  {cls}");
    }

    if verify_roundtrip {
        let t_rt = Instant::now();
        let out = world.export_save_bytes();
        let rt_ms = t_rt.elapsed().as_secs_f64() * 1000.0;
        let first_diff = raw.iter().zip(&out).position(|(a, b)| a != b);
        if out.len() != raw.len() || first_diff.is_some() {
            return Err(format!(
                "unticked round-trip FAILED ({} B -> {} B, first diff at byte {})",
                raw.len(),
                out.len(),
                first_diff.unwrap_or(raw.len().min(out.len()))
            ));
        }
        println!("  unticked round-trip: BYTE-IDENTICAL ({} B, export {rt_ms:.1} ms)", out.len());
    }

    if ticks > 0 {
        let dt = if hz == 120 { HIGH_DT } else { STOCK_DT };
        // Register tick functions for all spatial actors (matching active world tick load).
        let spatial_ids: Vec<_> = world
            .objects()
            .iter_ids()
            .filter(|&id| world.objects().location_of(id).is_some())
            .collect();
        for (i, &id) in spatial_ids.iter().enumerate() {
            let group = match i % 3 {
                0 => TickGroup::PrePhysics,
                1 => TickGroup::DuringPhysics,
                _ => TickGroup::PostPhysics,
            };
            world.register_tick(TickConfig::new(id, group));
        }
        let t_tick = Instant::now();
        let mut total_ticks_ran = 0usize;
        for _ in 0..ticks {
            let r = world.tick(dt);
            total_ticks_ran += r.total_ticks_executed();
        }
        let tick_ms = t_tick.elapsed().as_secs_f64() * 1000.0;
        println!(
            "  ticked {ticks} frames at {hz} Hz ({} registered actors): {tick_ms:.2} ms total ({:.3} ms/frame, {total_ticks_ran} actor ticks), game_time={:.3} s",
            spatial_ids.len(),
            tick_ms / ticks as f64,
            world.clock().world_time_seconds()
        );
    }
    Ok(())
}

fn cmd_package(target: &str, limit: Option<usize>) -> Result<(), String> {
    let path = Path::new(target);
    let mut reg = PackageRegistry::new();
    let t0 = Instant::now();
    let summary = if path.is_dir() {
        reg.load_directory(path, limit)
    } else {
        reg.load_package_file(path)?
    };
    let ms = t0.elapsed().as_secs_f64() * 1000.0;
    println!(
        "{target}: loaded {} packages ({} failed) in {ms:.1} ms | exports={} cdos={} classes={} level_actors={} | mem={:.2} MiB",
        summary.packages_loaded,
        summary.packages_failed,
        summary.exports_scanned,
        summary.cdos_loaded,
        summary.classes_loaded,
        summary.level_actors_loaded,
        mib(reg.heap_bytes()),
    );
    Ok(())
}

fn cmd_bench(objects: usize, timers: usize, ticks: usize, hz: u32) -> Result<(), String> {
    let dt = if hz == 120 { HIGH_DT } else { STOCK_DT };
    let t0 = Instant::now();
    let mut world = World::new();
    let mut ids = Vec::with_capacity(objects);
    for i in 0..objects {
        let x = ((i % 256) as f32 - 128.0) * 512.0;
        let y = ((i / 256) as f32 - 128.0) * 512.0;
        let id = world.spawn_actor("Dodo_Character_BP_C", [x, y, 0.0, 0.0, 0.0, 0.0]);
        let group = TickGroup::ALL[i % TickGroup::COUNT];
        world.register_tick(TickConfig::new(id, group));
        ids.push(id);
    }
    for i in 0..timers {
        let owner = ids.get(i % ids.len().max(1)).copied();
        let rate = [0.05f32, 0.1, 0.25, 0.5, 1.0][i % 5];
        world.set_timer(owner, rate, true, Some(rate * 0.5), i as u64);
    }
    let build_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let t1 = Instant::now();
    let mut total_ticks = 0usize;
    let mut total_timers = 0usize;
    for _ in 0..ticks {
        let rep = world.tick(dt);
        total_ticks += rep.total_ticks_executed();
        total_timers += rep.timers_fired;
    }
    let sim_ms = t1.elapsed().as_secs_f64() * 1000.0;

    let t2 = Instant::now();
    let nearby = world.objects().query_radius([0.0, 0.0, 0.0], 10_000.0);
    let spatial_us = t2.elapsed().as_secs_f64() * 1_000_000.0;

    let mem = world.memory_breakdown();
    println!(
        "bench: {objects} actors, {timers} timers built in {build_ms:.1} ms | {ticks} ticks @ {hz} Hz in {sim_ms:.2} ms ({:.3} ms/tick)",
        sim_ms / ticks.max(1) as f64
    );
    println!(
        "  executed: {total_ticks} actor ticks, {total_timers} timer fires | spatial query (r=10k): {} hits in {spatial_us:.1} us",
        nearby.len()
    );
    println!(
        "  memory: world_state={:.2} MiB (store={:.2}, sched={:.2}, timers={:.2})",
        mem.world_state_mib(),
        mib(mem.store.total()),
        mib(mem.scheduler_bytes),
        mib(mem.timers_bytes),
    );
    Ok(())
}

fn cmd_inspect(path: &str, near: Option<[f32; 3]>) -> Result<(), String> {
    let raw = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    let (world, stats) = World::load_save_bytes(&raw)?;
    println!(
        "inspect {path}: objs={} game_time={:.1}s",
        stats.objects_loaded,
        world.clock().world_time_seconds()
    );
    let dist_of = |loc: [f32; 6]| -> f32 {
        match near {
            Some(n) => {
                let dx = loc[0] - n[0];
                let dy = loc[1] - n[1];
                let dz = loc[2] - n[2];
                (dx * dx + dy * dy + dz * dz).sqrt()
            }
            None => 0.0,
        }
    };
    let mut tamed: Vec<(f32, u32, String, String, [f32; 3], i32)> = Vec::new();
    let mut wild_near: Vec<(f32, u32, String, [f32; 3])> = Vec::new();
    let mut quality_items: Vec<(u32, String, u8, f32, [u16; 8])> = Vec::new();
    let mut inv_items: HashMap<ark_world::ObjectId, Vec<String>> = HashMap::new();
    for id in world.objects().iter_ids() {
        if let Some(ark_world::store::SavedObjRef::Index(idx)) =
            world.objects().get_obj_ref(id, world.names(), "OwnerInventory")
            && let Some(owner) = world.objects().resolve_save_index(idx)
            && world.objects().get_bool(id, world.names(), "bIsEngram") != Some(true)
        {
            let icls = world
                .objects()
                .class_of(id)
                .map(|c| world.names().resolve(c))
                .unwrap_or_default();
            let qty = world.objects().get_u32(id, world.names(), "ItemQuantity").unwrap_or(1);
            inv_items.entry(owner).or_default().push(format!("{icls}x{qty}"));
            let qidx = world
                .objects()
                .find_property(id, world.names(), "ItemQualityIndex", 0)
                .map(|p| {
                    let b = world.objects().property_bytes(&p);
                    if b.len() == 1 { b[0] } else if b.len() == 4 { u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as u8 } else { 0 }
                })
                .unwrap_or(0);
            let rating = world.objects().get_f32(id, world.names(), "ItemRating").unwrap_or(0.0);
            let mut stats = [0u16; 8];
            let mut any_stat = false;
            for (si, slot) in stats.iter_mut().enumerate() {
                if let Some(p) = world.objects().find_property(id, world.names(), "ItemStatValues", si as i32) {
                    let b = world.objects().property_bytes(&p);
                    let n = match b.len() {
                        2 => u16::from_le_bytes([b[0], b[1]]),
                        4 => u32::from_le_bytes([b[0], b[1], b[2], b[3]]).min(u16::MAX as u32) as u16,
                        1 => u16::from(b[0]),
                        _ => 0,
                    };
                    if n > 0 { any_stat = true; }
                    *slot = n;
                }
            }
            if qidx > 0 || rating > 0.0 || any_stat {
                quality_items.push((id.index, icls, qidx, rating, stats));
            }
        }
    }
    let mut containers: Vec<(f32, u32, String, [f32; 3], Vec<String>)> = Vec::new();
    for id in world.objects().iter_ids() {
        let cls = world
            .objects()
            .class_of(id)
            .map(|c| world.names().resolve(c))
            .unwrap_or_default();
        let team = world.objects().get_i32(id, world.names(), "TargetingTeam").unwrap_or(0);
        if world.objects().kind_of(id) == Some(ObjectKind::Dino) {
            let loc = world.objects().location_of(id).unwrap_or([0.0; 6]);
            let d = dist_of(loc);
            if team >= 50_000 {
                let tname = world.objects().get_str(id, world.names(), "TamedName").unwrap_or_default();
                tamed.push((d, id.index, cls, tname, [loc[0], loc[1], loc[2]], team));
            } else if d <= 24_000.0 {
                wild_near.push((d, id.index, cls, [loc[0], loc[1], loc[2]]));
            }
        } else if world.objects().kind_of(id) == Some(ObjectKind::Structure)
            && let Some(ark_world::store::SavedObjRef::Index(inv_idx)) =
                world.objects().get_obj_ref(id, world.names(), "MyInventoryComponent")
            && let Some(inv_oid) = world.objects().resolve_save_index(inv_idx)
        {
            if let Some(items) = inv_items.get(&inv_oid)
                && !items.is_empty()
            {
                let loc = world.objects().location_of(id).unwrap_or([0.0; 6]);
                containers.push((dist_of(loc), id.index, cls, [loc[0], loc[1], loc[2]], items.clone()));
            }
        }
    }
    tamed.sort_by(|a, b| a.0.total_cmp(&b.0));
    println!("=== TAMED DINOS ({}) ===", tamed.len());
    for (d, idx, cls, name, loc, team) in &tamed {
        println!(
            "  oid={idx} dist={d:.0}cm team={team} cls={cls} name={name:?} pos=[{:.0},{:.0},{:.0}]",
            loc[0], loc[1], loc[2]
        );
    }
    wild_near.sort_by(|a, b| a.0.total_cmp(&b.0));
    println!("=== WILD DINOS WITHIN 240m ({}, top 20) ===", wild_near.len());
    for (d, idx, cls, loc) in wild_near.iter().take(20) {
        println!(
            "  oid={idx} dist={d:.0}cm cls={cls} pos=[{:.0},{:.0},{:.0}]",
            loc[0], loc[1], loc[2]
        );
    }
    println!("=== QUALITY/STAT ITEMS ({}, top 15) ===", quality_items.len());
    for (idx, cls, q, r, st) in quality_items.iter().take(15) {
        println!("  oid={idx} q={q} rating={r:.2} stats={st:?} cls={cls}");
    }
    containers.sort_by(|a, b| a.0.total_cmp(&b.0));
    println!("=== POPULATED CONTAINERS ({}, top 15 nearest) ===", containers.len());
    for (d, idx, cls, loc, items) in containers.iter().take(15) {
        let preview = items.iter().take(4).cloned().collect::<Vec<_>>().join(", ");
        println!(
            "  oid={idx} dist={d:.0}cm items={} cls={cls} pos=[{:.0},{:.0},{:.0}] sample=[{preview}]",
            items.len(), loc[0], loc[1], loc[2]
        );
    }
    Ok(())
}

fn cmd_dump(path: &str, filter: &str) -> Result<(), String> {
    let bytes = std::fs::read(path).map_err(|e| format!("read {path}: {e}"))?;
    let (world, _) = World::load_save_bytes(&bytes).map_err(|e| format!("load: {e}"))?;
    let f_low = filter.to_ascii_lowercase();
    let oid_filter: Option<u32> = filter.strip_prefix("oid=").and_then(|s| s.parse().ok());
    let owner_filter: Option<u32> = filter.strip_prefix("owner=").and_then(|s| s.parse().ok());
    let prop_filter: Option<String> = filter.strip_prefix("prop=").map(|s| s.to_ascii_lowercase());
    let mut shown = 0usize;
    for id in world.objects().iter_ids() {
        let cls = world.objects().class_of(id).map(|c| world.names().resolve(c)).unwrap_or_default();
        let owner_idx = match world.objects().get_obj_ref(id, world.names(), "OwnerInventory") {
            Some(ark_world::store::SavedObjRef::Index(i)) => world.objects().resolve_save_index(i).map(|o| o.index),
            _ => None,
        };
        let matched = if let Some(want) = oid_filter {
            id.index == want
        } else if let Some(want) = owner_filter {
            owner_idx == Some(want)
        } else if let Some(ref want_prop) = prop_filter {
            world.objects().properties_of(id).unwrap_or(&[]).iter().any(|p| {
                world.names().resolve(p.name).to_ascii_lowercase().contains(want_prop)
            })
        } else {
            cls.to_ascii_lowercase().contains(&f_low)
        };
        if !matched {
            continue;
        }
        let loc = world.objects().location_of(id).unwrap_or([0.0; 6]);
        let full = world.objects().full_name(id, world.names()).unwrap_or_default();
        let chain: Vec<String> = world.objects().names_of(id).unwrap_or(&[]).iter().map(|n| world.names().resolve(*n)).collect();
        let extra = world.objects().extra_of(id).unwrap_or(&[]);
        println!("oid={} cls={} full={} chain={:?} extra={}B owner_inv={:?} loc=[{:.0},{:.0},{:.0}]", id.index, cls, full, chain, extra.len(), owner_idx, loc[0], loc[1], loc[2]);
        if extra.len() > 8 && shown < 2 {
            let preview: String = extra.iter().take(200).map(|&b| if (0x20..0x7f).contains(&b) { b as char } else { '.' }).collect();
            println!("  extra_ascii: {preview}");
            let hex: String = extra.iter().take(80).map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(" ");
            println!("  extra_hex:   {hex}");
        }
        for p in world.objects().properties_of(id).unwrap_or(&[]) {
            let pname = world.names().resolve(p.name);
            let b = world.objects().property_bytes(p);
            let val = match b.len() {
                1 => format!("u8={}", b[0]),
                2 => format!("u16={}", u16::from_le_bytes([b[0], b[1]])),
                4 => format!(
                    "i32={} u32={} f32={:.4}",
                    i32::from_le_bytes([b[0], b[1], b[2], b[3]]),
                    u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
                    f32::from_le_bytes([b[0], b[1], b[2], b[3]])
                ),
                8 => format!("u64={}", u64::from_le_bytes(b.try_into().unwrap_or([0; 8]))),
                _ => format!("bytes[{}]", b.len()),
            };
            println!("  {pname}[{}] tag={:?} {val}", p.index, p.tag);
        }
        shown += 1;
        if shown >= 50 {
            break;
        }
    }
    println!("total shown: {shown}");
    Ok(())
}

fn parse_flag_usize(args: &[String], flag: &str, default: usize) -> Result<usize, String> {
    if let Some(pos) = args.iter().position(|a| a == flag) {
        let val = args.get(pos + 1).ok_or_else(|| format!("missing value for {flag}"))?;
        val.parse::<usize>().map_err(|_| format!("invalid integer for {flag}: {val}"))
    } else {
        Ok(default)
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let res = match args.first().map(String::as_str) {
        Some("inspect") if args.len() >= 2 => {
            let near = args
                .iter()
                .position(|a| a == "--near")
                .and_then(|i| args.get(i + 1))
                .and_then(|s| {
                    let parts: Vec<f32> = s.split(',').filter_map(|p| p.trim().parse().ok()).collect();
                    (parts.len() == 3).then(|| [parts[0], parts[1], parts[2]])
                });
            cmd_inspect(&args[1], near)
        }
        Some("dump") if args.len() >= 3 => cmd_dump(&args[1], &args[2]),
        Some("roundtrip") if args.len() >= 2 => cmd_roundtrip(&args[1]),
        Some("load") if args.len() >= 2 => {
            let ticks = parse_flag_usize(&args[2..], "--ticks", 0);
            let hz = parse_flag_usize(&args[2..], "--hz", 30);
            let verify = args[2..].iter().any(|a| a == "--verify-roundtrip");
            match (ticks, hz) {
                (Ok(t), Ok(h)) => cmd_load(&args[1], t, h as u32, verify),
                (Err(e), _) | (_, Err(e)) => Err(e),
            }
        }
        Some("package") if args.len() >= 2 => {
            let limit = if args[2..].iter().any(|a| a == "--limit") {
                parse_flag_usize(&args[2..], "--limit", 100).map(Some)
            } else {
                Ok(None)
            };
            limit.and_then(|l| cmd_package(&args[1], l))
        }
        Some("bench") => {
            let objects = parse_flag_usize(&args[1..], "--objects", 10_000);
            let timers = parse_flag_usize(&args[1..], "--timers", 5_000);
            let ticks = parse_flag_usize(&args[1..], "--ticks", 60);
            let hz = parse_flag_usize(&args[1..], "--hz", 30);
            match (objects, timers, ticks, hz) {
                (Ok(o), Ok(tm), Ok(tk), Ok(h)) => cmd_bench(o, tm, tk, h as u32),
                (Err(e), _, _, _) | (_, Err(e), _, _) | (_, _, Err(e), _) | (_, _, _, Err(e)) => Err(e),
            }
        }
        _ => Err("usage: arkworld load <file.ark> [--ticks N] [--hz 30|120] [--verify-roundtrip] | roundtrip <file.ark> | package <file|dir> [--limit N] | bench [--objects N] [--timers N] [--ticks N] [--hz 30|120]".into()),
    };
    if let Err(e) = res {
        eprintln!("{e}");
        std::process::exit(1);
    }
}
