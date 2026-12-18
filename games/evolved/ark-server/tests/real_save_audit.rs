//! Stage 88.50: real-save auditor for `hydrate_live_dispatchers_from_world` ->
//! 60 ticks (`tick_live_subsystems`) -> `flush_live_mutations_to_world` ->
//! stock-compatible export -> re-parse, over real cluster `.ark` saves.
//!
//! Default `cargo test` runs only the fast synthetic multi-base audit
//! (hermetic, well under a second). The real audit is env-gated:
//!
//! ```text
//! OPENARK_AUDIT_SAVES_DIR=<dir-with-.ark-files> \
//! OPENARK_AUDIT_OUT_DIR=<optional exported-save dir> \
//! OPENARK_AUDIT_REPORT=<optional text report path> \
//! OPENARK_AUDIT_ONLY=<optional comma-separated filename substrings> \
//!   cargo test --test real_save_audit audit_real_cluster_saves -- --ignored --nocapture
//! ```
//!
//! The auditor is read-only on its input saves: it never writes back into
//! `OPENARK_AUDIT_SAVES_DIR`. Exported saves go only to `OPENARK_AUDIT_OUT_DIR`
//! (the caller owns cleaning that directory up, e.g. `/tmp/stage8850-audit/`).
//!
//! Per map it reports: object counts before / after flush / after re-parse,
//! hydration counts (structures, powered turrets, turrets, beds, tamed/wild
//! dinos, tribes, containers, profiles), the flush report, and anomaly
//! counters with capped samples: objects lost/gained (flush vs export stages,
//! with the stock-compatible export's `ShooterPlayerController` exclusion
//! counted separately), NaN/Inf locations, newly-at-origin objects, missing
//! or non-`[0,0,0,0]` `extra`, changed `LinkedPlayerDataID`s, broken
//! `MyInventoryComponent`/`OwnerInventory` refs and outer refs, objects whose
//! tagged properties changed during flush/re-parse, and structure/dino/item
//! classes that hydration's classifiers match but no dispatcher hydrated.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

use ark_gameplay::structures::TribeRegistry;
use ark_mods_runtime::profiles::{ArkProfile, ArkTribe};
use ark_server::live_world_sync::{FlushReport, LiveHydrationReport, flush_live_mutations_to_world, hydrate_live_dispatchers_from_world};
use ark_server::net_bridge::LiveDispatchers;
use ark_world::World;
use ark_world::store::{ObjectId, SavedObjRef};

const SAMPLE_CAP: usize = 12;
const TICKS: usize = 60;
const TICK_DT: f32 = 1.0 / 30.0;

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

fn fnv1a_update(mut h: u64, bytes: &[u8]) -> u64 {
    const PRIME: u64 = 0x100_0000_01b3;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(PRIME);
    }
    h
}

fn push_sample(samples: &mut Vec<String>, msg: String) {
    if samples.len() < SAMPLE_CAP {
        samples.push(msg);
    }
}

/// Identity key surviving flush + export/re-parse: non-zero GUID (when
/// present), the lower-cased full object path, and an occurrence ordinal
/// within the snapshot's iteration order. Real stock saves carry many
/// duplicate GUIDs and duplicate full paths (subobjects sharing a chain), so
/// neither alone is a key; the ordinal keeps distinct objects distinct and
/// aligns across snapshots because flush/export preserve slot order (new
/// spawns append, destroys remove).
fn identity_base(world: &World, id: ObjectId) -> String {
    let guid_part = match world.objects().guid_of(id) {
        Some(g) if g.iter().any(|&b| b != 0) => g.iter().map(|b| format!("{b:02x}")).collect::<String>(),
        _ => String::new(),
    };
    let full = world.objects().full_name(id, world.names()).unwrap_or_default().to_ascii_lowercase();
    format!("{guid_part}|{full}")
}

fn linked_player_data_id(world: &World, id: ObjectId) -> Option<u64> {
    let p = world.objects().find_property(id, world.names(), "LinkedPlayerDataID", 0)?;
    let b = world.objects().property_bytes(&p);
    match b.len() {
        8 => Some(u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])),
        4 => Some(u64::from(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))),
        _ => None,
    }
}

/// Byte replica of the private runtime export
/// (`ark-server/src/runtime.rs::export_stock_compatible_save_bytes`): exclude
/// transient `ShooterPlayerController` actors, ensure a trailing
/// `extra=[0,0,0,0]` on every object, then write `.ark` v9 bytes.
fn export_stock_compatible_save_bytes(world: &World) -> Vec<u8> {
    let mut save = ark_world::SaveLoader::export_save(world);
    save.objects.retain(|o| {
        let idx = o.class.index;
        if idx > 0
            && let Some(n) = save.names.get((idx - 1) as usize)
        {
            !n.is_ascii("ShooterPlayerController")
        } else {
            true
        }
    });
    for o in &mut save.objects {
        if o.extra.is_empty() {
            o.extra = vec![0, 0, 0, 0];
        }
    }
    ark_save::write(&save)
}

// ---------------------------------------------------------------------------
// Snapshot + per-snapshot invariant counters
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct ObjSnap {
    class: String,
    full: String,
    loc: Option<[f32; 6]>,
    extra_empty: bool,
    linked: Option<u64>,
    /// Decoded values for the dino properties flush rewrites, so a changed
    /// sample can name exact before -> after values (not just hashes).
    probe: BTreeMap<String, String>,
    /// `prop#index -> fnv1a(type || value bytes)`, plus length folded in.
    props: BTreeMap<String, u64>,
}

#[derive(Clone, Debug, Default)]
struct SnapshotStats {
    active: usize,
    distinct_classes: usize,
    unknown_class_objects: usize,
    nan_inf_locations: usize,
    at_origin: usize,
    at_origin_by_class: BTreeMap<String, usize>,
    no_location: usize,
    extra_empty: usize,
    extra_not_4zero: usize,
    broken_inv_refs: usize,
    broken_outer_refs: usize,
    duplicate_keys: usize,
    linked_present: usize,
    nan_inf_samples: Vec<String>,
    broken_inv_samples: Vec<String>,
    broken_outer_samples: Vec<String>,
    unknown_class_samples: Vec<String>,
    duplicate_key_samples: Vec<String>,
}

struct Snapshot {
    by_key: HashMap<String, ObjSnap>,
    stats: SnapshotStats,
}

fn obj_ref_resolves(world: &World, r: &SavedObjRef, full_set: &HashSet<String>, last_set: &HashSet<String>) -> bool {
    match r {
        // -1 is the stock null object reference; absence is not breakage.
        SavedObjRef::Index(-1) => true,
        SavedObjRef::Index(idx) => *idx >= 0 && world.objects().resolve_save_index(*idx).is_some_and(|t| world.objects().is_active(t)),
        SavedObjRef::Path(p) => {
            let p = p.trim();
            if p.is_empty() || p == "None" {
                return true;
            }
            let lower = p.to_ascii_lowercase();
            if full_set.contains(&lower) {
                return true;
            }
            let last = lower.rsplit('.').next().unwrap_or(&lower);
            if last_set.contains(last) {
                return true;
            }
            full_set.iter().any(|f| f.ends_with(&lower))
        }
    }
}

fn snapshot(world: &World) -> Snapshot {
    let names = world.names();
    let store = world.objects();
    let mut stats = SnapshotStats::default();
    let ids: Vec<ObjectId> = store.iter_ids().filter(|&id| store.is_active(id)).collect();
    stats.active = ids.len();

    // Full-path sets for resolving Path-form inventory refs.
    let mut full_set: HashSet<String> = HashSet::with_capacity(ids.len());
    let mut last_set: HashSet<String> = HashSet::with_capacity(ids.len());
    for &id in &ids {
        if let Some(full) = store.full_name(id, names) {
            let lower = full.to_ascii_lowercase();
            if let Some(last) = lower.rsplit('.').next() {
                last_set.insert(last.to_string());
            }
            full_set.insert(lower);
        }
    }

    let mut by_key: HashMap<String, ObjSnap> = HashMap::with_capacity(ids.len());
    let mut occurrence: HashMap<String, usize> = HashMap::new();
    let mut class_counts: HashMap<String, usize> = HashMap::new();
    for &id in &ids {
        let class = store.class_of(id).map_or_else(String::new, |c| names.resolve(c));
        *class_counts.entry(class.clone()).or_default() += 1;
        let full = store.full_name(id, names).unwrap_or_default();
        let loc = store.location_of(id);
        let extra = store.extra_of(id).unwrap_or(&[]);
        let base_key = identity_base(world, id);
        let ord = occurrence.entry(base_key.clone()).and_modify(|n| *n += 1).or_insert(0);
        let key = format!("{base_key}#{ord}");
        if *ord > 0 {
            stats.duplicate_keys += 1;
            push_sample(&mut stats.duplicate_key_samples, format!("{class} {full} idx={} ord={ord}", id.index));
        }

        if class.is_empty() || class == "None" || class.starts_with('?') {
            stats.unknown_class_objects += 1;
            push_sample(&mut stats.unknown_class_samples, format!("{class} {full}"));
        }
        match loc {
            None => stats.no_location += 1,
            Some(l) => {
                if l[..3].iter().any(|v| !v.is_finite()) {
                    stats.nan_inf_locations += 1;
                    push_sample(&mut stats.nan_inf_samples, format!("{class} {full} loc={:?}", &l[..3]));
                }
                if l[0] == 0.0 && l[1] == 0.0 && l[2] == 0.0 {
                    stats.at_origin += 1;
                    *stats.at_origin_by_class.entry(class.clone()).or_default() += 1;
                }
            }
        }
        if extra.is_empty() {
            stats.extra_empty += 1;
        }
        let extra_is_4zero = extra == [0, 0, 0, 0];
        if !extra_is_4zero {
            stats.extra_not_4zero += 1;
        }
        let linked = linked_player_data_id(world, id);
        if linked.is_some() {
            stats.linked_present += 1;
        }

        // Broken outer link: outer recorded but not an active object.
        if let Some(outer) = store.outer_of(id)
            && !store.is_active(outer)
        {
            stats.broken_outer_refs += 1;
            push_sample(&mut stats.broken_outer_samples, format!("{class} {full} -> outer idx={}", outer.index));
        }
        // Broken pawn/item -> inventory object references.
        for prop in ["MyInventoryComponent", "OwnerInventory"] {
            if let Some(r) = store.get_obj_ref(id, names, prop)
                && !obj_ref_resolves(world, &r, &full_set, &last_set)
            {
                stats.broken_inv_refs += 1;
                push_sample(&mut stats.broken_inv_samples, format!("{class} {full} {prop}={r:?}"));
            }
        }

        let mut props: BTreeMap<String, u64> = BTreeMap::new();
        if let Some(list) = store.properties_of(id) {
            for p in list {
                let pname = names.resolve(p.name);
                let pkey = if p.index == 0 { pname } else { format!("{}#{}", names.resolve(p.name), p.index) };
                let ty = names.resolve(p.ty);
                let mut h = fnv1a_update(0xcbf2_9ce4_8422_2325, ty.as_bytes());
                h = fnv1a_update(h, store.property_bytes(p));
                h ^= (store.property_bytes(p).len() as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
                props.insert(pkey, h);
            }
        }

        let mut probe: BTreeMap<String, String> = BTreeMap::new();
        if let Some(v) = store.get_i32(id, names, "TargetingTeam") {
            probe.insert("TargetingTeam".into(), v.to_string());
        }
        if let Some(v) = store.get_f32(id, names, "BabyAge") {
            probe.insert("BabyAge".into(), format!("{v}"));
        }
        if let Some(v) = store.get_f32(id, names, "TamedTimeStamp") {
            probe.insert("TamedTimeStamp".into(), format!("{v}"));
        }

        by_key.insert(key, ObjSnap {
            class,
            full,
            loc,
            extra_empty: extra.is_empty(),
            linked,
            probe,
            props,
        });
    }
    stats.distinct_classes = class_counts.len();
    Snapshot { by_key, stats }
}

// ---------------------------------------------------------------------------
// Cross-snapshot diffs
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
struct Diff {
    lost: usize,
    gained: usize,
    lost_samples: Vec<String>,
    gained_samples: Vec<String>,
    lost_by_class: BTreeMap<String, usize>,
    gained_by_class: BTreeMap<String, usize>,
    nan_inf_new: usize,
    newly_at_origin: usize,
    newly_at_origin_samples: Vec<String>,
    linked_changed: usize,
    linked_changed_samples: Vec<String>,
    extra_became_empty: usize,
    props_changed_objects: usize,
    props_changed_samples: Vec<String>,
}

fn diff_snapshots(before: &Snapshot, after: &Snapshot) -> Diff {
    let mut d = Diff::default();
    for (key, old) in &before.by_key {
        match after.by_key.get(key) {
            None => {
                d.lost += 1;
                *d.lost_by_class.entry(old.class.clone()).or_default() += 1;
                push_sample(&mut d.lost_samples, format!("{} {}", old.class, old.full));
            }
            Some(new) => {
                let new_loc = new.loc.unwrap_or([0.0; 6]);
                if new_loc[..3].iter().any(|v| !v.is_finite()) && !old.loc.unwrap_or([0.0; 6])[..3].iter().any(|v| !v.is_finite()) {
                    d.nan_inf_new += 1;
                }
                let old_xyz = old.loc.map_or([f32::NAN; 3], |l| [l[0], l[1], l[2]]);
                if new.loc.is_some_and(|l| l[0] == 0.0 && l[1] == 0.0 && l[2] == 0.0) && old.loc.is_some_and(|l| !(l[0] == 0.0 && l[1] == 0.0 && l[2] == 0.0)) {
                    d.newly_at_origin += 1;
                    push_sample(&mut d.newly_at_origin_samples, format!("{} {} was {:?} now origin", new.class, new.full, old_xyz));
                }
                if old.linked != new.linked && (old.linked.is_some() || new.linked.is_some()) {
                    d.linked_changed += 1;
                    push_sample(&mut d.linked_changed_samples, format!("{} {} {:?} -> {:?}", new.class, new.full, old.linked, new.linked));
                }
                if new.extra_empty && !old.extra_empty {
                    d.extra_became_empty += 1;
                }
                if old.props != new.props {
                    d.props_changed_objects += 1;
                    if d.props_changed_samples.len() < SAMPLE_CAP {
                        let mut notes: Vec<String> = Vec::new();
                        for (k, hv) in &old.props {
                            match new.props.get(k) {
                                None => notes.push(format!("-{k}")),
                                Some(nv) if nv != hv => notes.push(format!("~{k}")),
                                _ => {}
                            }
                            if notes.len() >= 6 {
                                break;
                            }
                        }
                        if notes.len() < 6 {
                            for k in new.props.keys() {
                                if !old.props.contains_key(k) {
                                    notes.push(format!("+{k}"));
                                    if notes.len() >= 6 {
                                        break;
                                    }
                                }
                            }
                        }
                        let probe_note = ["TargetingTeam", "BabyAge", "TamedTimeStamp"]
                            .iter()
                            .filter_map(|k| match (old.probe.get(*k), new.probe.get(*k)) {
                                (a, b) if a != b => Some(format!("{k}:{}->{}", a.map_or("<absent>".into(), Clone::clone), b.map_or("<absent>".into(), Clone::clone))),
                                _ => None,
                            })
                            .collect::<Vec<_>>()
                            .join(" ");
                        d.props_changed_samples.push(format!("{} {} [{}] {}", new.class, new.full, notes.join(","), probe_note));
                    }
                }
            }
        }
    }
    for (key, new) in &after.by_key {
        if !before.by_key.contains_key(key) {
            d.gained += 1;
            *d.gained_by_class.entry(new.class.clone()).or_default() += 1;
            push_sample(&mut d.gained_samples, format!("{} {}", new.class, new.full));
        }
    }
    d
}

fn top_by_class(map: &BTreeMap<String, usize>, n: usize) -> String {
    let mut v: Vec<(&String, &usize)> = map.iter().collect();
    v.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
    v.iter().take(n).map(|(c, k)| format!("{c}x{k}")).collect::<Vec<_>>().join(", ")
}

// ---------------------------------------------------------------------------
// Hydration coverage: classifier-matching classes no dispatcher hydrated
// ---------------------------------------------------------------------------

fn is_structure_class(lower: &str) -> bool {
    lower.contains("structure")
        || lower.contains("generator")
        || lower.contains("outlet")
        || lower.contains("electriccable")
        || lower.contains("waterpipe")
        || lower.contains("turret")
        || lower.contains("bed")
        || lower.contains("door")
        || lower.contains("storagebox")
        || lower.contains("wall")
        || lower.contains("floor")
        || lower.contains("foundation")
        || lower.contains("ceiling")
        || lower.contains("pillar")
        || lower.contains("vault")
        || lower.contains("campfire")
        || lower.contains("forge")
        || lower.contains("fabricator")
        || lower.contains("smithy")
        || lower.contains("refrigerator")
        || lower.contains("preservingbin")
        || lower.contains("trough")
        || lower.contains("teleporter")
        || lower.contains("transmitter")
        || lower.contains("supplycrate")
}

fn is_dino_class(lower: &str) -> bool {
    lower.contains("dino_character") || lower.contains("_character_bp") || (lower.contains("_character_") && !lower.contains("buff") && !lower.contains("weap") && !lower.contains("proj"))
}

#[derive(Clone, Debug, Default)]
struct HydrationCoverage {
    skipped_structures: BTreeMap<String, usize>,
    skipped_dinos: BTreeMap<String, usize>,
    skipped_items_engram: usize,
    skipped_items_other: BTreeMap<String, usize>,
    /// Non-engram items whose `outer` is not a boot-hydrated container
    /// inventory, so hydration's loose-item pass cannot place them into any
    /// live container (key: `<item class> outer=<outer class|none>`).
    loose_items_no_container: BTreeMap<String, usize>,
    loose_items_total_nonengram: usize,
}

fn hydration_coverage(world: &World, live: &LiveDispatchers) -> HydrationCoverage {
    let mut hydrated: HashSet<ObjectId> = HashSet::new();
    hydrated.extend(live.structure_world_ids.values().copied());
    hydrated.extend(live.dino_world_ids.values().copied());
    hydrated.extend(live.container_inventories.keys().copied());
    hydrated.extend(live.item_world_ids.values().copied());
    let mut cov = HydrationCoverage::default();
    let store = world.objects();
    let names = world.names();
    // Loose-item placement probe (independent of the hydrated set above:
    // hydration registers every loose item id even when no container takes it).
    for id in store.iter_ids() {
        if !store.is_active(id) {
            continue;
        }
        let Some(cls) = store.class_of(id) else { continue };
        let class = names.resolve(cls);
        if !class.to_ascii_lowercase().contains("primalitem") || store.get_bool(id, names, "bIsEngram") == Some(true) {
            continue;
        }
        cov.loose_items_total_nonengram += 1;
        let outer_ok = store.outer_of(id).is_some_and(|o| live.container_inventories.contains_key(&o));
        if !outer_ok {
            let outer_class = store
                .outer_of(id)
                .and_then(|o| store.class_of(o))
                .map_or_else(|| "none".to_string(), |c| names.resolve(c));
            *cov.loose_items_no_container.entry(format!("{class} outer={outer_class}")).or_default() += 1;
        }
    }
    for id in store.iter_ids() {
        if !store.is_active(id) || hydrated.contains(&id) {
            continue;
        }
        let Some(cls) = store.class_of(id) else { continue };
        let class = names.resolve(cls);
        let lower = class.to_ascii_lowercase();
        if is_structure_class(&lower) {
            *cov.skipped_structures.entry(class).or_default() += 1;
        } else if is_dino_class(&lower) {
            *cov.skipped_dinos.entry(class).or_default() += 1;
        } else if lower.contains("primalitem") {
            if store.get_bool(id, names, "bIsEngram") == Some(true) {
                cov.skipped_items_engram += 1;
            } else {
                *cov.skipped_items_other.entry(class).or_default() += 1;
            }
        }
    }
    cov
}

// ---------------------------------------------------------------------------
// One-map audit
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct MapAudit {
    file_name: String,
    load_error: Option<String>,
    bytes_in: usize,
    bytes_out: usize,
    load_stats_objects: usize,
    before: SnapshotStats,
    after_flush_stats: SnapshotStats,
    reparse_ok: bool,
    reparse_error: Option<String>,
    reparse_stats: Option<SnapshotStats>,
    hydration: LiveHydrationReport,
    profiles_loaded: usize,
    tribe_files_loaded: usize,
    flush: FlushReport,
    flush_diff: Diff,
    export_diff: Diff,
    excluded_controllers: usize,
    coverage: HydrationCoverage,
    elapsed_s: f64,
}

fn audit_world_bytes(
    file_name: &str,
    bytes: &[u8],
    profiles: &HashMap<String, ArkProfile>,
    tribe_files: &HashMap<i32, ArkTribe>,
    out_path: Option<&Path>,
) -> MapAudit {
    let started = Instant::now();
    let mut base = MapAudit {
        file_name: file_name.to_string(),
        load_error: None,
        bytes_in: bytes.len(),
        bytes_out: 0,
        load_stats_objects: 0,
        before: SnapshotStats::default(),
        after_flush_stats: SnapshotStats::default(),
        reparse_ok: false,
        reparse_error: None,
        reparse_stats: None,
        hydration: LiveHydrationReport::default(),
        profiles_loaded: profiles.len(),
        tribe_files_loaded: tribe_files.len(),
        flush: FlushReport::default(),
        flush_diff: Diff::default(),
        export_diff: Diff::default(),
        excluded_controllers: 0,
        coverage: HydrationCoverage::default(),
        elapsed_s: 0.0,
    };
    let (mut world, stats) = match World::load_save_bytes(bytes) {
        Ok(v) => v,
        Err(e) => {
            base.load_error = Some(e);
            base.elapsed_s = started.elapsed().as_secs_f64();
            return base;
        }
    };
    base.load_stats_objects = stats.objects_loaded;

    let before_snap = snapshot(&world);
    base.before = before_snap.stats.clone();

    // STOCK controllers are excluded by the stock-compatible export; count
    // them now so their absence after re-parse is not reported as loss.
    base.excluded_controllers = before_snap
        .by_key
        .values()
        .filter(|o| o.class == "ShooterPlayerController")
        .count();

    let mut live = LiveDispatchers::new();
    base.hydration = hydrate_live_dispatchers_from_world(&world, profiles, tribe_files, &TribeRegistry::new(), &mut live);
    base.coverage = hydration_coverage(&world, &live);

    let start_now = world.clock().world_time_seconds();
    for i in 0..TICKS {
        let _ = live.tick_live_subsystems(TICK_DT, start_now + f64::from(TICK_DT) * (i as f64 + 1.0));
    }
    base.flush = flush_live_mutations_to_world(&mut world, &mut live);

    let after_snap = snapshot(&world);
    base.after_flush_stats = after_snap.stats.clone();
    base.flush_diff = diff_snapshots(&before_snap, &after_snap);
    drop(before_snap);

    let exported = export_stock_compatible_save_bytes(&world);
    base.bytes_out = exported.len();
    if let Some(p) = out_path {
        if let Some(parent) = p.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Err(e) = std::fs::write(p, &exported) {
            eprintln!("audit: could not write exported save {}: {e}", p.display());
        }
    }
    match World::load_save_bytes(&exported) {
        Ok((reparsed, _)) => {
            let re_snap = snapshot(&reparsed);
            base.reparse_ok = true;
            base.reparse_stats = Some(re_snap.stats.clone());
            base.export_diff = diff_snapshots(&after_snap, &re_snap);
        }
        Err(e) => {
            base.reparse_error = Some(e);
        }
    }
    base.elapsed_s = started.elapsed().as_secs_f64();
    base
}

fn render_map(a: &MapAudit) -> String {
    let mut s = String::new();
    s.push_str(&format!(
        "\n=== {} ===\nbytes_in={} bytes_out={} load_objects={} elapsed={:.2}s reparse={}\n",
        a.file_name,
        a.bytes_in,
        a.bytes_out,
        a.load_stats_objects,
        a.elapsed_s,
        if a.reparse_ok { "Ok".to_string() } else { format!("Err({})", a.reparse_error.clone().unwrap_or_else(|| a.load_error.clone().unwrap_or_default())) }
    ));
    if let Some(e) = &a.load_error {
        s.push_str(&format!("LOAD_ERROR {e}\n"));
        return s;
    }
    let h = &a.hydration;
    s.push_str(&format!(
        "hydration structures={} powered_turrets={} turrets={} beds={} dinos={} tamed_dinos={} wild_dinos={} combatants={} tribes={} container_inventories={} container_items={} profiles={} tribe_files={}\n",
        h.structures,
        h.powered_turrets,
        h.turrets,
        h.beds,
        h.dinos,
        h.tamed_dinos,
        h.dinos.saturating_sub(h.tamed_dinos),
        h.combatants,
        h.tribes,
        h.container_inventories,
        h.container_items,
        a.profiles_loaded,
        a.tribe_files_loaded,
    ));
    let f = &a.flush;
    s.push_str(&format!(
        "flush structures_updated={} structures_spawned={} structures_destroyed={} turrets_updated={} dinos_updated={} dinos_spawned={} dinos_destroyed={} items_updated={} items_spawned={} items_destroyed={} death_bags_spawned={} player_status_updated={} total={}\n",
        f.structures_updated,
        f.structures_spawned,
        f.structures_destroyed,
        f.turrets_updated,
        f.dinos_updated,
        f.dinos_spawned,
        f.dinos_destroyed,
        f.items_updated,
        f.items_spawned,
        f.items_destroyed,
        f.death_bags_spawned,
        f.player_status_updated,
        f.total(),
    ));
    let b = &a.before;
    s.push_str(&format!(
        "before active={} distinct_classes={} unknown_class_objects={} nan_inf={} at_origin={} no_location={} extra_empty={} extra_not_4zero={} broken_inv_refs={} broken_outer={} duplicate_keys={} linked_present={}\n",
        b.active, b.distinct_classes, b.unknown_class_objects, b.nan_inf_locations, b.at_origin, b.no_location, b.extra_empty, b.extra_not_4zero, b.broken_inv_refs, b.broken_outer_refs, b.duplicate_keys, b.linked_present,
    ));
    let af = &a.after_flush_stats;
    s.push_str(&format!(
        "after_flush active={} nan_inf={} at_origin={} extra_empty={} broken_inv_refs={} broken_outer={} duplicate_keys={}\n",
        af.active, af.nan_inf_locations, af.at_origin, af.extra_empty, af.broken_inv_refs, af.broken_outer_refs, af.duplicate_keys,
    ));
    if let Some(r) = &a.reparse_stats {
        s.push_str(&format!(
            "after_reparse active={} nan_inf={} at_origin={} extra_empty={} extra_not_4zero={} broken_inv_refs={} broken_outer={} duplicate_keys={} linked_present={}\n",
            r.active, r.nan_inf_locations, r.at_origin, r.extra_empty, r.extra_not_4zero, r.broken_inv_refs, r.broken_outer_refs, r.duplicate_keys, r.linked_present,
        ));
    }
    s.push_str(&format!(
        "counts before={} after_flush={} after_reparse={} delta_flush={:+} delta_total={:+} excluded_controllers={}\n",
        b.active,
        af.active,
        a.reparse_stats.as_ref().map_or(0, |r| r.active),
        (af.active as i64) - (b.active as i64),
        (a.reparse_stats.as_ref().map_or(af.active, |r| r.active) as i64) - (b.active as i64),
        a.excluded_controllers,
    ));
    render_diff(&mut s, "flush_diff", &a.flush_diff);
    render_diff(&mut s, "export_diff", &a.export_diff);
    let cov = &a.coverage;
    s.push_str(&format!(
        "hydration_skipped structures_top=[{}] dinos_top=[{}] items_engram={} items_other_top=[{}]\n",
        top_by_class(&cov.skipped_structures, 10),
        top_by_class(&cov.skipped_dinos, 10),
        cov.skipped_items_engram,
        top_by_class(&cov.skipped_items_other, 10),
    ));
    s.push_str(&format!(
        "loose_items nonengram_total={} no_container={} top=[{}]\nbefore.at_origin_by_class_top=[{}]\n",
        cov.loose_items_total_nonengram,
        cov.loose_items_no_container.values().sum::<usize>(),
        top_by_class(&cov.loose_items_no_container, 10),
        top_by_class(&b.at_origin_by_class, 8),
    ));
    for (label, samples) in [
        ("before.nan_inf_samples", &b.nan_inf_samples),
        ("before.broken_inv_samples", &b.broken_inv_samples),
        ("before.broken_outer_samples", &b.broken_outer_samples),
        ("before.unknown_class_samples", &b.unknown_class_samples),
        ("before.duplicate_key_samples", &b.duplicate_key_samples),
    ] {
        for smp in samples {
            s.push_str(&format!("  {label}: {smp}\n"));
        }
    }
    s
}

fn render_diff(s: &mut String, label: &str, d: &Diff) {
    s.push_str(&format!(
        "{label} lost={} gained={} nan_inf_new={} newly_at_origin={} linked_changed={} extra_became_empty={} props_changed_objects={}\n",
        d.lost, d.gained, d.nan_inf_new, d.newly_at_origin, d.linked_changed, d.extra_became_empty, d.props_changed_objects
    ));
    if d.lost > 0 {
        s.push_str(&format!("  {label}.lost_by_class_top=[{}]\n", top_by_class(&d.lost_by_class, 10)));
    }
    if d.gained > 0 {
        s.push_str(&format!("  {label}.gained_by_class_top=[{}]\n", top_by_class(&d.gained_by_class, 10)));
    }
    for (what, samples) in [
        ("lost", &d.lost_samples),
        ("gained", &d.gained_samples),
        ("newly_at_origin", &d.newly_at_origin_samples),
        ("linked_changed", &d.linked_changed_samples),
        ("props_changed", &d.props_changed_samples),
    ] {
        for smp in samples {
            s.push_str(&format!("  {label}.{what}: {smp}\n"));
        }
    }
}

// ---------------------------------------------------------------------------
// Synthetic multi-base fixture (default, hermetic)
// ---------------------------------------------------------------------------

fn set_i32(w: &mut World, id: ObjectId, name: &str, v: i32) {
    let n = w.names_mut().intern(name);
    let ty = w.names_mut().intern("IntProperty");
    w.objects_mut().set_property(id, ue_archive::tagged::Property { name: n, ty, size: 4, index: 0, tag: ue_archive::tagged::Tag::None, value: v.to_le_bytes().to_vec() });
}
fn set_u32(w: &mut World, id: ObjectId, name: &str, v: u32) {
    let n = w.names_mut().intern(name);
    let ty = w.names_mut().intern("UInt32Property");
    w.objects_mut().set_property(id, ue_archive::tagged::Property { name: n, ty, size: 4, index: 0, tag: ue_archive::tagged::Tag::None, value: v.to_le_bytes().to_vec() });
}
fn set_u64(w: &mut World, id: ObjectId, name: &str, v: u64) {
    let n = w.names_mut().intern(name);
    let ty = w.names_mut().intern("UInt64Property");
    w.objects_mut().set_property(id, ue_archive::tagged::Property { name: n, ty, size: 8, index: 0, tag: ue_archive::tagged::Tag::None, value: v.to_le_bytes().to_vec() });
}
fn set_f32(w: &mut World, id: ObjectId, name: &str, v: f32) {
    let n = w.names_mut().intern(name);
    let ty = w.names_mut().intern("FloatProperty");
    w.objects_mut().set_property(id, ue_archive::tagged::Property { name: n, ty, size: 4, index: 0, tag: ue_archive::tagged::Tag::None, value: v.to_le_bytes().to_vec() });
}
fn set_str(w: &mut World, id: ObjectId, name: &str, v: &str) {
    let n = w.names_mut().intern(name);
    let ty = w.names_mut().intern("StrProperty");
    let mut wr = ue_archive::Writer::default();
    wr.string(&ue_archive::ArkStr::new(v));
    let bytes = wr.into_vec();
    let size = i32::try_from(bytes.len()).unwrap_or(0);
    w.objects_mut().set_property(id, ue_archive::tagged::Property { name: n, ty, size, index: 0, tag: ue_archive::tagged::Tag::None, value: bytes });
}
fn set_obj_ref(w: &mut World, id: ObjectId, name: &str, target: ObjectId) {
    let n = w.names_mut().intern(name);
    let ty = w.names_mut().intern("ObjectProperty");
    w.objects_mut().set_property(id, ue_archive::tagged::Property { name: n, ty, size: 4, index: 0, tag: ue_archive::tagged::Tag::None, value: (target.index as i32).to_le_bytes().to_vec() });
}

const SYN_STEAM_ID: u64 = 76561198000088500;
const SYN_PLAYER_DATA_ID: u64 = 885001;
const SYN_TRIBE: i32 = 8850;

fn build_synthetic_world_bytes() -> Vec<u8> {
    let mut w = World::new();
    let loc = |x: f32| [x, 123.0, 100.0, 0.0, 0.0, 0.0];
    // Base A: powered turret + bed + storage.
    let foundation = w.spawn_actor("Floor_Wood_C", loc(0.0));
    let generator = w.spawn_actor("Generator_C", loc(0.0));
    let _outlet = w.spawn_actor("ElectricOutlet_C", loc(1000.0));
    let turret = w.spawn_actor("TurretAuto_C", loc(2000.0));
    let bed = w.spawn_actor("SimpleBed_C", loc(400.0));
    let storage = w.spawn_actor("StorageBox_Small_C", loc(500.0));
    // Base B: separate location/tribe-less outpost.
    let b_floor = w.spawn_actor("Floor_Stone_C", loc(50_000.0));
    let campfire = w.spawn_actor("Campfire_C", loc(51_000.0));
    let b_storage = w.spawn_actor("StorageBox_Large_C", loc(52_000.0));
    for id in [foundation, generator, turret, bed, storage] {
        set_i32(&mut w, id, "TargetingTeam", SYN_TRIBE);
        set_f32(&mut w, id, "Health", 9000.0);
        set_f32(&mut w, id, "MaxHealth", 10_000.0);
        set_u32(&mut w, id, "OriginalPlacerPlayerID", 885001);
        set_str(&mut w, id, "OwnerName", "AuditSurvivor");
    }
    for id in [b_floor, campfire] {
        set_i32(&mut w, id, "TargetingTeam", 0);
        set_f32(&mut w, id, "Health", 500.0);
        set_f32(&mut w, id, "MaxHealth", 500.0);
    }
    set_i32(&mut w, b_storage, "TargetingTeam", 0);
    set_f32(&mut w, b_storage, "Health", 600.0);
    set_f32(&mut w, b_storage, "MaxHealth", 600.0);
    set_i32(&mut w, turret, "TurretAmmoCount", 42);

    // Tamed + wild dinos on base A, wild dino on base B.
    let tamed = w.spawn_actor("Para_Character_BP_C", loc(600.0));
    set_i32(&mut w, tamed, "TargetingTeam", SYN_TRIBE);
    set_str(&mut w, tamed, "TamedName", "AuditPerry");
    set_f32(&mut w, tamed, "TamedTimeStamp", 10.0);
    set_f32(&mut w, tamed, "BabyAge", 1.0);
    set_u32(&mut w, tamed, "TamerPlayerID", 885001);
    let wild_a = w.spawn_actor("Dodo_Character_BP_C", loc(700.0));
    set_f32(&mut w, wild_a, "BabyAge", 1.0);
    let wild_b = w.spawn_actor("Trike_Character_BP_C", loc(53_000.0));
    set_f32(&mut w, wild_b, "BabyAge", 1.0);

    // Survivor pawn + inventory component + items chained by outer and refs.
    let pawn = w.spawn_actor("PlayerPawnTest_Male_C", loc(100.0));
    set_u64(&mut w, pawn, "LinkedPlayerDataID", SYN_PLAYER_DATA_ID);
    set_str(&mut w, pawn, "OpenArkSteamId", &SYN_STEAM_ID.to_string());
    let inv = w.spawn_component(pawn, "PrimalInventoryBP_Player_C", "PrimalInventoryBP_Player_C_1").expect("inventory component");
    set_obj_ref(&mut w, pawn, "MyInventoryComponent", inv);

    let stone = w.spawn_actor("PrimalItemResource_Stone_C", loc(100.0));
    w.objects_mut().set_outer(stone, inv);
    set_u32(&mut w, stone, "ItemQuantity", 50);
    set_obj_ref(&mut w, stone, "OwnerInventory", inv);

    let storage_inv = w.spawn_component(storage, "PrimalInventoryBP_Container_C", "ContainerInv_A").expect("container inventory");
    let berry = w.spawn_actor("PrimalItemResource_Berry_C", loc(500.0));
    w.objects_mut().set_outer(berry, storage_inv);
    set_u32(&mut w, berry, "ItemQuantity", 7);
    set_obj_ref(&mut w, berry, "OwnerInventory", storage_inv);

    let _ = (turret, bed);
    w.export_save_bytes()
}

#[test]
fn synthetic_multi_base_audit_is_clean() {
    let wall = Instant::now();
    let bytes = build_synthetic_world_bytes();
    let profiles: HashMap<String, ArkProfile> = [(SYN_STEAM_ID.to_string(), ArkProfile::new_minimal(&SYN_STEAM_ID.to_string(), SYN_PLAYER_DATA_ID, "AuditSurvivor", "AuditSurvivor", Some(SYN_TRIBE), "TheIsland"))]
        .into_iter()
        .collect();
    let tribe_files: HashMap<i32, ArkTribe> = [(SYN_TRIBE, ArkTribe::new_minimal(SYN_TRIBE, "AuditTribe", SYN_PLAYER_DATA_ID as u32, "AuditSurvivor", "TheIsland"))]
        .into_iter()
        .collect();

    let a = audit_world_bytes("SyntheticMultiBase.ark", &bytes, &profiles, &tribe_files, None);
    eprintln!("{}", render_map(&a));

    assert!(a.load_error.is_none(), "synthetic load: {:?}", a.load_error);
    assert!(a.reparse_ok, "synthetic re-parse must succeed: {:?}", a.reparse_error);
    assert!(a.hydration.structures >= 9, "both bases' structures hydrated: {:?}", a.hydration);
    assert_eq!(a.hydration.powered_turrets, 1, "generator->outlet BFS powers the turret");
    assert!(a.hydration.dinos >= 3 && a.hydration.tamed_dinos >= 1, "tamed + wild dinos hydrated: {:?}", a.hydration);
    assert_eq!(a.flush_diff.lost, 0, "flush must lose no objects: {}", render_map(&a));
    assert_eq!(a.flush_diff.gained, 0, "idle flush must gain no objects: {}", render_map(&a));
    assert_eq!(a.export_diff.lost, 0, "export/re-parse must lose no objects (no controllers in fixture): {}", render_map(&a));
    assert_eq!(a.export_diff.gained, 0);
    assert_eq!(a.flush_diff.linked_changed, 0, "LinkedPlayerDataID preserved");
    assert_eq!(a.export_diff.linked_changed, 0);
    assert_eq!(a.flush_diff.newly_at_origin, 0);
    assert_eq!(a.flush_diff.nan_inf_new, 0);
    assert_eq!(a.before.nan_inf_locations, 0);
    assert_eq!(a.after_flush_stats.broken_inv_refs, 0, "MyInventoryComponent/OwnerInventory chains intact after flush");
    assert_eq!(a.before.broken_inv_refs, 0, "fixture inventory refs resolve before audit");
    assert_eq!(a.after_flush_stats.broken_outer_refs, 0);
    assert_eq!(a.flush_diff.props_changed_objects, 0, "idle hydrate+tick+flush must not rewrite saved properties: {}", render_map(&a));
    assert_eq!(a.export_diff.props_changed_objects, 0, "export/re-parse must be property-stable");
    let re = a.reparse_stats.expect("reparse stats");
    assert_eq!(re.extra_empty, 0, "stock-compatible export fills empty extra with [0,0,0,0]");
    assert_eq!(re.broken_inv_refs, 0, "inventory refs still resolve after re-parse");

    let elapsed = wall.elapsed().as_secs_f64();
    assert!(elapsed < 5.0, "synthetic audit must stay fast-failing in CI (took {elapsed:.3}s)");
}

// ---------------------------------------------------------------------------
// Env-gated real cluster audit
// ---------------------------------------------------------------------------

fn load_profiles_and_tribes(dir: &Path) -> (HashMap<String, ArkProfile>, HashMap<i32, ArkTribe>) {
    let mut profiles: HashMap<String, ArkProfile> = HashMap::new();
    let mut tribes: HashMap<i32, ArkTribe> = HashMap::new();
    let Ok(entries) = std::fs::read_dir(dir) else { return (profiles, tribes) };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else { continue };
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or_default().to_string();
        match ext.to_ascii_lowercase().as_str() {
            "arkprofile" => match std::fs::read(&path).ok().and_then(|b| ArkProfile::read(&b).ok()) {
                Some(p) => {
                    profiles.insert(stem, p);
                }
                None => eprintln!("audit: profile {} failed to parse (skipped)", path.display()),
            },
            "arktribe" => match std::fs::read(&path).ok().and_then(|b| ArkTribe::read(&b).ok()) {
                Some(t) => {
                    let tid = t.tribe_id().unwrap_or_else(|| stem.parse::<i32>().unwrap_or(0));
                    if tid != 0 {
                        tribes.insert(tid, t);
                    }
                }
                None => eprintln!("audit: tribe {} failed to parse (skipped)", path.display()),
            },
            _ => {}
        }
    }
    (profiles, tribes)
}

#[test]
#[ignore = "real-save audit: set OPENARK_AUDIT_SAVES_DIR=<dir> and run with --ignored"]
fn audit_real_cluster_saves() {
    let Some(dir_s) = std::env::var_os("OPENARK_AUDIT_SAVES_DIR") else {
        eprintln!("audit_real_cluster_saves: OPENARK_AUDIT_SAVES_DIR unset; skipping (synthetic audit covers the offline path)");
        return;
    };
    let dir = PathBuf::from(dir_s);
    let out_dir = std::env::var_os("OPENARK_AUDIT_OUT_DIR").map(PathBuf::from);
    let only: Vec<String> = std::env::var("OPENARK_AUDIT_ONLY").unwrap_or_default().split(',').map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()).collect();

    let mut saves: Vec<PathBuf> = Vec::new();
    for entry in std::fs::read_dir(&dir).expect("OPENARK_AUDIT_SAVES_DIR must be readable").flatten() {
        let p = entry.path();
        let is_ark = p.extension().is_some_and(|e| e.eq_ignore_ascii_case("ark"));
        if !is_ark {
            continue;
        }
        // Skip timestamped sibling backups: audit exactly the canonical
        // <Map>.ark per map (e.g. TheIsland_09.12.2026_20.25.36.ark).
        let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
        if stem.contains('_') && stem.rsplit('_').next().is_some_and(|tail| tail.chars().next().is_some_and(|c| c.is_ascii_digit()) && tail.contains('.')) {
            continue;
        }
        let name = p.file_name().and_then(|s| s.to_str()).unwrap_or_default().to_ascii_lowercase();
        if !only.is_empty() && !only.iter().any(|o| name.contains(o)) {
            continue;
        }
        saves.push(p);
    }
    saves.sort();
    assert!(!saves.is_empty(), "no auditable .ark saves under {} (only={only:?})", dir.display());

    let (profiles, tribe_files) = load_profiles_and_tribes(&dir);
    let mut report = format!("# Stage 88.50 real-save audit\nsaves_dir={}\nprofiles_loaded={} tribe_files_loaded={}\n", dir.display(), profiles.len(), tribe_files.len());
    let mut results: Vec<MapAudit> = Vec::new();
    for save in &saves {
        let file_name = save.file_name().and_then(|s| s.to_str()).unwrap_or("?").to_string();
        let bytes = std::fs::read(save).expect("read save (read-only input)");
        let out_path = out_dir.as_ref().map(|d| d.join(&file_name));
        let a = audit_world_bytes(&file_name, &bytes, &profiles, &tribe_files, out_path.as_deref());
        let rendered = render_map(&a);
        eprint!("{rendered}");
        report.push_str(&rendered);
        results.push(a);
    }

    // Cluster summary line for log scraping.
    let (mut agg_lost_flush, mut agg_lost_export, mut agg_linked, mut agg_origin, mut agg_nan_new, mut agg_props_changed) = (0usize, 0usize, 0usize, 0usize, 0usize, 0usize);
    for a in &results {
        agg_lost_flush += a.flush_diff.lost;
        agg_lost_export += a.export_diff.lost;
        agg_linked += a.flush_diff.linked_changed + a.export_diff.linked_changed;
        agg_origin += a.flush_diff.newly_at_origin + a.export_diff.newly_at_origin;
        agg_nan_new += a.flush_diff.nan_inf_new + a.export_diff.nan_inf_new;
        agg_props_changed += a.flush_diff.props_changed_objects + a.export_diff.props_changed_objects;
    }
    let summary = format!(
        "\nAUDIT_SUMMARY maps={} load_errors={} reparse_failures={} total_lost_flush={} total_lost_export={} total_linked_changed={} total_newly_at_origin={} total_nan_inf_new={} total_props_changed_objects={} excluded_controllers={}\n",
        results.len(),
        results.iter().filter(|a| a.load_error.is_some()).count(),
        results.iter().filter(|a| !a.reparse_ok).count(),
        agg_lost_flush,
        agg_lost_export,
        agg_linked,
        agg_origin,
        agg_nan_new,
        agg_props_changed,
        results.iter().map(|a| a.excluded_controllers).sum::<usize>(),
    );
    eprint!("{summary}");
    report.push_str(&summary);
    if let Ok(report_path) = std::env::var("OPENARK_AUDIT_REPORT") {
        std::fs::write(&report_path, &report).expect("write audit report");
        eprintln!("audit report written to {report_path}");
    }
}

/// Fast (<2s) whole-save offline wire contract audit over Jon's real `TheIsland.ark`
/// (when present locally): verifies every single dino species' saved status subobject
/// name matches `stock_dino_status_subobject_name` (when present) and that `Salmon_Character_BP_C`
/// resolves to its real `DinoCharacterStatus_BP_C1` instead of a guessed name.
#[test]
fn audit_whole_save_dino_status_subobjects() {
    let save_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../ark-render/target/parity-1to1/TheIsland.ark");
    if !save_path.is_file() {
        return;
    }
    let bytes = std::fs::read(&save_path).expect("read local TheIsland.ark");
    let (world, _) = World::load_save_bytes(&bytes).expect("parse TheIsland.ark");
    let mut species_seen: BTreeMap<String, HashSet<String>> = BTreeMap::new();
    let mut mismatches: Vec<String> = Vec::new();
    for id in world.objects().iter_ids() {
        let Some(cls_ref) = world.objects().class_of(id) else {
            continue;
        };
        let cls = world.names().resolve(cls_ref);
        let Some((_, subobj_name, _)) = ark_server::net_bridge::find_actor_status_subobject(&world, id) else {
            continue;
        };
        species_seen
            .entry(cls.clone())
            .or_default()
            .insert(subobj_name.clone());
        if let Some(hardcoded) = ark_server::net_bridge::stock_dino_status_subobject_name(&cls)
            && hardcoded != subobj_name
            && mismatches.len() < 32
        {
            let msg = format!("{cls}: hardcoded={hardcoded} != real_save={subobj_name}");
            if !mismatches.contains(&msg) {
                mismatches.push(msg);
            }
        }
    }
    eprintln!(
        "whole-save status subobject audit: {} unique species checked, {} mismatches",
        species_seen.len(),
        mismatches.len()
    );
    assert!(
        mismatches.is_empty(),
        "hardcoded stock_dino_status_subobject_name disagrees with real TheIsland.ark save: {mismatches:?}"
    );
}
