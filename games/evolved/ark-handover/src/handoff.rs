//! Live Delta Handoff & Integrity Verifier (`src/handoff.rs`).
//!
//! Coordinates fresh `.ark` v9 + `.arkprofile` / `.arktribe` freeze-and-load handoff between
//! outgoing and standby server processes:
//! - Splits `.ark` v9 saves into reference-consistent `warm.ark` (untamed wild creatures + world
//!   singletons) and `delta.ark` (players, tames, structures, items, inventories, world singletons)
//!   with zero dangling `ObjectProperty` references.
//! - Computes full entity censuses across actors, dinos (`DinoID1:DinoID2`), structures, items,
//!   inventories, player pawns, `.arkprofile`s, and `.arktribe`s.
//! - Verifies 0 lost entities and 0 structural diffs via `ark_save::diff::diff` + `ArkProfile` /
//!   `ArkTribe` round-trip validation BEFORE releasing the outgoing server (failing closed and
//!   rolling back cleanly if any diff appears).

use crate::{atomic_write_bytes, fnv1a_64};
use ark_mods_runtime::profiles::{ArkProfile, ArkTribe};
use ark_native_diag::json::JsonObj;
use ark_save::diff::{self as save_diff, Report as SaveDiffReport};
use ark_save::dinos;
use ark_save::{Save, Tag};
use ark_world::store::ObjectKind;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Property names whose presence indicates a player/tribe-owned object (matching `panel/arksplit.rs`).
const OWNED_PROPERTY_NAMES: &[&str] = &[
    "TamerString",
    "TamedOnServerName",
    "TribeName",
    "OwningPlayerID",
    "OwningPlayerName",
    "ImprinterName",
    "bIsTamed",
    "TamedTimeStamp",
    "TamedAtTime",
];

/// Verified digest of one `.arkprofile` player profile file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfileDigest {
    pub file_name: String,
    pub unique_id: String,
    pub player_data_id: u64,
    pub player_name: String,
    pub byte_len: usize,
    pub fnv1a: u64,
    pub roundtrip_byte_identical: bool,
}

/// Verified digest of one `.arktribe` tribe file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TribeDigest {
    pub file_name: String,
    pub tribe_id: i32,
    pub tribe_name: String,
    pub owner_player_data_id: u64,
    pub member_count: usize,
    pub log_count: usize,
    pub byte_len: usize,
    pub fnv1a: u64,
    pub roundtrip_byte_identical: bool,
}

/// Complete entity & persistence census of a world save + its sibling `.arkprofile`/`.arktribe` files.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SaveCensus {
    pub save_bytes: usize,
    pub save_fnv1a: u64,
    pub objects_total: usize,
    pub actors_with_location: usize,
    pub dinos_total: usize,
    pub wild_dinos: usize,
    pub tamed_dinos: usize,
    pub dino_ids: BTreeSet<String>,
    pub structures_total: usize,
    pub items_total: usize,
    pub inventories_total: usize,
    pub player_pawns_total: usize,
    pub profiles: BTreeMap<String, ProfileDigest>,
    pub tribes: BTreeMap<i32, TribeDigest>,
    pub by_class: BTreeMap<String, usize>,
}

impl SaveCensus {
    pub fn to_json(&self) -> String {
        let mut o = JsonObj::new();
        o.u64("save_bytes", self.save_bytes as u64)
            .str("save_fnv1a", &format!("{:016x}", self.save_fnv1a))
            .u64("objects_total", self.objects_total as u64)
            .u64("actors_with_location", self.actors_with_location as u64)
            .u64("dinos_total", self.dinos_total as u64)
            .u64("wild_dinos", self.wild_dinos as u64)
            .u64("tamed_dinos", self.tamed_dinos as u64)
            .u64("dino_id_pairs", self.dino_ids.len() as u64)
            .u64("structures_total", self.structures_total as u64)
            .u64("items_total", self.items_total as u64)
            .u64("inventories_total", self.inventories_total as u64)
            .u64("player_pawns_total", self.player_pawns_total as u64)
            .u64("profiles_total", self.profiles.len() as u64)
            .u64("tribes_total", self.tribes.len() as u64);
        o.finish()
    }
}

/// Computes a full [`SaveCensus`] from parsed `.ark` v9 save bytes and optional sibling profile/tribe dir.
pub fn census_from_save(
    save_bytes: &[u8],
    save: &Save,
    profile_tribe_dir: Option<&Path>,
) -> Result<SaveCensus, String> {
    let mut c = SaveCensus {
        save_bytes: save_bytes.len(),
        save_fnv1a: fnv1a_64(save_bytes),
        objects_total: save.objects.len(),
        ..SaveCensus::default()
    };

    for obj in &save.objects {
        let cls = save.name(obj.class);
        *c.by_class.entry(cls.clone()).or_default() += 1;
        if obj.location.is_some() {
            c.actors_with_location += 1;
        }
        let kind = ObjectKind::classify(&cls, obj.is_item != 0, obj.location.is_some());
        match kind {
            ObjectKind::Dino => {
                c.dinos_total += 1;
                if is_object_owned(save, obj) {
                    c.tamed_dinos += 1;
                } else {
                    c.wild_dinos += 1;
                }
            }
            ObjectKind::Structure => c.structures_total += 1,
            ObjectKind::Item => c.items_total += 1,
            ObjectKind::Inventory => c.inventories_total += 1,
            ObjectKind::Character if cls.contains("PlayerPawn") => {
                c.player_pawns_total += 1;
            }
            _ => {}
        }
    }

    for d in dinos::dinos(save) {
        c.dino_ids.insert(d.ids);
    }

    if let Some(dir) = profile_tribe_dir {
        load_profile_tribe_digests(dir, &mut c.profiles, &mut c.tribes)?;
    }

    Ok(c)
}

/// Scans `dir` for `*.arkprofile` and `*.arktribe` files, decoding each with `ark-mods-runtime`
/// and verifying byte-identical round-trip fidelity.
pub fn load_profile_tribe_digests(
    dir: &Path,
    profiles_out: &mut BTreeMap<String, ProfileDigest>,
    tribes_out: &mut BTreeMap<i32, TribeDigest>,
) -> Result<(), String> {
    let rd = std::fs::read_dir(dir)
        .map_err(|e| format!("read save dir {}: {e}", dir.display()))?;
    let mut paths: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.is_file()).collect();
    paths.sort();

    for path in paths {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string();
        match ext.as_str() {
            "arkprofile" => {
                let bytes = std::fs::read(&path)
                    .map_err(|e| format!("read profile {}: {e}", path.display()))?;
                let profile = ArkProfile::read(&bytes)
                    .map_err(|e| format!("decode profile {}: {e}", path.display()))?;
                let rewritten = profile.write();
                let roundtrip_byte_identical = rewritten == bytes;
                let unique_id = profile
                    .unique_id()
                    .map(|u| u.id)
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| stem.clone());
                let player_data_id = profile.player_data_id().unwrap_or(0);
                let player_name = profile
                    .player_name()
                    .or_else(|| profile.character_name())
                    .unwrap_or_default();
                profiles_out.insert(
                    file_name.clone(),
                    ProfileDigest {
                        file_name,
                        unique_id,
                        player_data_id,
                        player_name,
                        byte_len: bytes.len(),
                        fnv1a: fnv1a_64(&bytes),
                        roundtrip_byte_identical,
                    },
                );
            }
            "arktribe" => {
                let bytes = std::fs::read(&path)
                    .map_err(|e| format!("read tribe {}: {e}", path.display()))?;
                let tribe = ArkTribe::read(&bytes)
                    .map_err(|e| format!("decode tribe {}: {e}", path.display()))?;
                let rewritten = tribe.write();
                let roundtrip_byte_identical = rewritten == bytes;
                let tribe_id = tribe
                    .tribe_id()
                    .or_else(|| stem.parse::<i32>().ok())
                    .unwrap_or(0);
                let tribe_name = tribe
                    .tribe_name()
                    .unwrap_or_else(|| format!("Tribe_{tribe_id}"));
                let owner_player_data_id = tribe.owner_player_data_id().unwrap_or(0) as u64;
                let member_count = tribe.members_player_data_ids().len();
                let log_count = tribe.tribe_log().len();
                tribes_out.insert(
                    tribe_id,
                    TribeDigest {
                        file_name,
                        tribe_id,
                        tribe_name,
                        owner_player_data_id,
                        member_count,
                        log_count,
                        byte_len: bytes.len(),
                        fnv1a: fnv1a_64(&bytes),
                        roundtrip_byte_identical,
                    },
                );
            }
            _ => {}
        }
    }
    Ok(())
}

/// Statistics and byte payloads produced by [`split_v9_warm_delta`].
#[derive(Clone, Debug)]
pub struct WarmDeltaSplit {
    pub warm_bytes: Vec<u8>,
    pub delta_bytes: Vec<u8>,
    pub total_objects: usize,
    pub warm_objects: usize,
    pub delta_objects: usize,
    pub shared_singleton_objects: usize,
    pub split_ms: f64,
}

/// Splits a `.ark` v9 [`Save`] into reference-consistent `warm.ark` (untamed wild creatures +
/// core world singletons) and `delta.ark` (players, tames, structures, items, inventories,
/// singletons), remapping all `ObjectProperty` and `ArrayProperty<ObjectProperty>` indices so
/// neither file contains a single dangling reference.
pub fn split_v9_warm_delta(save: &Save) -> Result<WarmDeltaSplit, String> {
    let t0 = Instant::now();
    let n = save.objects.len();
    let mut owned = vec![false; n];
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];

    for (idx, obj) in save.objects.iter().enumerate() {
        owned[idx] = is_object_owned(save, obj);
        for target in object_references(save, obj, n) {
            adj[idx].push(target);
            adj[target].push(idx);
        }
    }

    // Seed delta with everything that is NOT an untamed wild creature, then flood-fill
    // connected components so zero object-index references cross warm <-> delta.
    let mut is_delta: Vec<bool> = (0..n)
        .map(|i| {
            let cls = save.name(save.objects[i].class);
            !is_wild_creature_class(&cls) || save.objects[i].is_item != 0 || owned[i]
        })
        .collect();
    let mut stack: Vec<usize> = (0..n).filter(|&i| is_delta[i]).collect();
    while let Some(u) = stack.pop() {
        for &v in &adj[u] {
            if !is_delta[v] {
                is_delta[v] = true;
                stack.push(v);
            }
        }
    }

    let mut is_warm: Vec<bool> = (0..n).map(|i| !is_delta[i]).collect();
    // Seed core world singletons into warm as well so standby has GameState/GameMode/DayCycle.
    let mut wstack: Vec<usize> = (0..n)
        .filter(|&i| !is_warm[i] && is_world_singleton_class(&save.name(save.objects[i].class)))
        .collect();
    for &i in &wstack {
        is_warm[i] = true;
    }
    while let Some(u) = wstack.pop() {
        for &v in &adj[u] {
            if !is_warm[v] {
                is_warm[v] = true;
                wstack.push(v);
            }
        }
    }

    let warm_ids: Vec<usize> = (0..n).filter(|&i| is_warm[i]).collect();
    let delta_ids: Vec<usize> = (0..n).filter(|&i| is_delta[i]).collect();
    let shared_singleton_objects = (0..n).filter(|&i| is_warm[i] && is_delta[i]).count();

    let warm_save = build_subset_save(save, &warm_ids)?;
    let delta_save = build_subset_save(save, &delta_ids)?;

    let warm_bytes = ark_save::write(&warm_save);
    let delta_bytes = ark_save::write(&delta_save);

    Ok(WarmDeltaSplit {
        warm_bytes,
        delta_bytes,
        total_objects: n,
        warm_objects: warm_ids.len(),
        delta_objects: delta_ids.len(),
        shared_singleton_objects,
        split_ms: t0.elapsed().as_secs_f64() * 1_000.0,
    })
}

fn build_subset_save(save: &Save, subset: &[usize]) -> Result<Save, String> {
    let mut remap: HashMap<usize, i32> = HashMap::with_capacity(subset.len());
    for (new_idx, &old_idx) in subset.iter().enumerate() {
        remap.insert(old_idx, new_idx as i32);
    }

    let mut objects = Vec::with_capacity(subset.len());
    for &old_idx in subset {
        let mut obj = save.objects[old_idx].clone();
        remap_object_properties(save, &mut obj, &remap, save.objects.len())?;
        objects.push(obj);
    }

    Ok(Save {
        version: save.version,
        header_zero: save.header_zero,
        game_time: save.game_time,
        save_count: save.save_count,
        data_files: save.data_files.clone(),
        embedded: save.embedded.clone(),
        object_map: save.object_map.clone(),
        objects,
        hibernation: save.hibernation.clone(),
        names: save.names.clone(),
    })
}

fn is_wild_creature_class(c: &str) -> bool {
    if c.contains("PlayerPawn") {
        return false;
    }
    c.contains("_Character_")
        || c.starts_with("DinoCharacterStatusComponent_")
        || c.starts_with("DinoDeathHarvestingComponent_")
        || c.starts_with("NPCZoneManager")
}

fn is_world_singleton_class(c: &str) -> bool {
    c.contains("GameState")
        || c.contains("GameMode")
        || c.contains("DayCycle")
        || c.contains("WorldSettings")
}

fn is_object_owned(save: &Save, obj: &ark_save::Object) -> bool {
    for p in &obj.properties {
        let pname = save.name(p.name);
        if OWNED_PROPERTY_NAMES.contains(&pname.as_str()) {
            return true;
        }
        if pname == "TargetingTeam"
            && p.value.len() == 4
            && i32::from_le_bytes(p.value[..4].try_into().unwrap()) >= 50_000
        {
            return true;
        }
    }
    false
}

fn object_references(save: &Save, obj: &ark_save::Object, total_objs: usize) -> Vec<usize> {
    let mut refs = Vec::new();
    for p in &obj.properties {
        let ty = save.name(p.ty);
        if ty == "ObjectProperty" && p.value.len() >= 8 {
            let ot = i32::from_le_bytes(p.value[0..4].try_into().unwrap());
            if ot == 0 {
                let oid = i32::from_le_bytes(p.value[4..8].try_into().unwrap());
                if oid >= 0 && (oid as usize) < total_objs {
                    refs.push(oid as usize);
                }
            }
        } else if ty == "ArrayProperty"
            && let Tag::Array(elem_ty) = p.tag
            && save.name(elem_ty) == "ObjectProperty"
            && p.value.len() >= 4
        {
            let count = i32::from_le_bytes(p.value[0..4].try_into().unwrap()).max(0) as usize;
            let mut pos = 4usize;
            for _ in 0..count {
                if pos + 4 > p.value.len() {
                    break;
                }
                let ot = i32::from_le_bytes(p.value[pos..pos + 4].try_into().unwrap());
                pos += 4;
                if ot == 0 && pos + 4 <= p.value.len() {
                    let oid = i32::from_le_bytes(p.value[pos..pos + 4].try_into().unwrap());
                    pos += 4;
                    if oid >= 0 && (oid as usize) < total_objs {
                        refs.push(oid as usize);
                    }
                } else if ot == 1 && pos + 4 <= p.value.len() {
                    let slen = i32::from_le_bytes(p.value[pos..pos + 4].try_into().unwrap());
                    pos += 4;
                    let advance = if slen >= 0 {
                        slen as usize
                    } else {
                        (-slen) as usize * 2
                    };
                    if pos + advance > p.value.len() {
                        break;
                    }
                    pos += advance;
                } else {
                    break;
                }
            }
        }
    }
    refs
}

fn remap_object_properties(
    save: &Save,
    obj: &mut ark_save::Object,
    remap: &HashMap<usize, i32>,
    total_objs: usize,
) -> Result<(), String> {
    for p in &mut obj.properties {
        let ty = save.name(p.ty);
        if ty == "ObjectProperty" && p.value.len() >= 8 {
            let ot = i32::from_le_bytes(p.value[0..4].try_into().unwrap());
            if ot == 0 {
                let oid = i32::from_le_bytes(p.value[4..8].try_into().unwrap());
                if oid >= 0 && (oid as usize) < total_objs {
                    let new_id = *remap.get(&(oid as usize)).ok_or_else(|| {
                        format!("dangling ObjectProperty ref {oid} after warm/delta split")
                    })?;
                    p.value[4..8].copy_from_slice(&new_id.to_le_bytes());
                }
            }
        } else if ty == "ArrayProperty"
            && let Tag::Array(elem_ty) = p.tag
            && save.name(elem_ty) == "ObjectProperty"
            && p.value.len() >= 4
        {
            let count = i32::from_le_bytes(p.value[0..4].try_into().unwrap()).max(0) as usize;
            let mut pos = 4usize;
            for _ in 0..count {
                if pos + 4 > p.value.len() {
                    break;
                }
                let ot = i32::from_le_bytes(p.value[pos..pos + 4].try_into().unwrap());
                pos += 4;
                if ot == 0 && pos + 4 <= p.value.len() {
                    let oid = i32::from_le_bytes(p.value[pos..pos + 4].try_into().unwrap());
                    if oid >= 0 && (oid as usize) < total_objs {
                        let new_id = *remap.get(&(oid as usize)).ok_or_else(|| {
                            format!("dangling ArrayProperty<ObjectProperty> ref {oid} after split")
                        })?;
                        p.value[pos..pos + 4].copy_from_slice(&new_id.to_le_bytes());
                    }
                    pos += 4;
                } else if ot == 1 && pos + 4 <= p.value.len() {
                    let slen = i32::from_le_bytes(p.value[pos..pos + 4].try_into().unwrap());
                    pos += 4;
                    let advance = if slen >= 0 {
                        slen as usize
                    } else {
                        (-slen) as usize * 2
                    };
                    if pos + advance > p.value.len() {
                        break;
                    }
                    pos += advance;
                } else {
                    break;
                }
            }
        }
    }
    Ok(())
}

/// Strictness policy for handoff integrity verification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandoffPolicy {
    /// Frozen-world byte-identical verification (`before_bytes == after_bytes`, 0 structural diffs,
    /// 0 profile/tribe diffs).
    StrictByteIdentical,
    /// Structural zero-loss verification: 0 lost actors/dinos/structures/items/inventories/
    /// player pawns/profiles/tribes and 0 property diffs (allows `game_time`/`save_count` header
    /// advance when comparing snapshots separated by live ticks).
    ZeroLossStructural,
}

/// Complete fail-closed integrity verification report produced before releasing an outgoing server.
#[derive(Clone, Debug)]
pub struct HandoffIntegrityReport {
    pub passed: bool,
    pub policy: HandoffPolicy,
    pub byte_identical: bool,
    pub before: SaveCensus,
    pub after: SaveCensus,
    pub save_diff: SaveDiffReport,
    pub lost_actors: usize,
    pub lost_dinos: usize,
    pub lost_structures: usize,
    pub lost_items: usize,
    pub lost_inventories: usize,
    pub lost_player_pawns: usize,
    pub lost_profiles: usize,
    pub lost_tribes: usize,
    pub changed_profiles: usize,
    pub changed_tribes: usize,
    pub violations: Vec<String>,
    pub verify_ms: f64,
}

impl HandoffIntegrityReport {
    pub fn to_json(&self) -> String {
        let mut o = JsonObj::new();
        o.bool("passed", self.passed)
            .bool("byte_identical", self.byte_identical)
            .u64("objects_before", self.before.objects_total as u64)
            .u64("objects_after", self.after.objects_total as u64)
            .u64("dinos_before", self.before.dinos_total as u64)
            .u64("dinos_after", self.after.dinos_total as u64)
            .u64("structures_before", self.before.structures_total as u64)
            .u64("structures_after", self.after.structures_total as u64)
            .u64("items_before", self.before.items_total as u64)
            .u64("items_after", self.after.items_total as u64)
            .u64("inventories_before", self.before.inventories_total as u64)
            .u64("inventories_after", self.after.inventories_total as u64)
            .u64("profiles_before", self.before.profiles.len() as u64)
            .u64("profiles_after", self.after.profiles.len() as u64)
            .u64("tribes_before", self.before.tribes.len() as u64)
            .u64("tribes_after", self.after.tribes.len() as u64)
            .u64("save_only_a", self.save_diff.only_a as u64)
            .u64("save_only_b", self.save_diff.only_b as u64)
            .u64("save_changed", self.save_diff.changed as u64)
            .u64("lost_actors", self.lost_actors as u64)
            .u64("lost_dinos", self.lost_dinos as u64)
            .u64("lost_structures", self.lost_structures as u64)
            .u64("lost_items", self.lost_items as u64)
            .u64("lost_inventories", self.lost_inventories as u64)
            .u64("lost_profiles", self.lost_profiles as u64)
            .u64("lost_tribes", self.lost_tribes as u64)
            .u64("violation_count", self.violations.len() as u64)
            .f64("verify_ms", (self.verify_ms * 100.0).round() / 100.0);
        o.finish()
    }
}

/// Verifies zero-loss integrity between `before` (outgoing frozen snapshot) and `after` (staged or
/// post-load standby export) across `.ark` v9, `.arkprofile`, and `.arktribe` files.
pub fn verify_handoff_integrity(
    before_ark_bytes: &[u8],
    after_ark_bytes: &[u8],
    before_dir: Option<&Path>,
    after_dir: Option<&Path>,
    policy: HandoffPolicy,
) -> Result<HandoffIntegrityReport, String> {
    let t0 = Instant::now();
    let before_save = ark_save::read(before_ark_bytes)
        .map_err(|e| format!("parse outgoing .ark v9: {e}"))?;
    let after_save = ark_save::read(after_ark_bytes)
        .map_err(|e| format!("parse incoming .ark v9: {e}"))?;

    let before = census_from_save(before_ark_bytes, &before_save, before_dir)?;
    let after = census_from_save(after_ark_bytes, &after_save, after_dir)?;
    let byte_identical = before_ark_bytes == after_ark_bytes;

    let save_diff = if byte_identical {
        SaveDiffReport {
            objects: (before_save.objects.len(), after_save.objects.len()),
            matched: before_save.objects.len(),
            ..SaveDiffReport::default()
        }
    } else {
        save_diff::diff(&before_save, &after_save)
    };

    let mut violations = Vec::new();

    if policy == HandoffPolicy::StrictByteIdentical && !byte_identical {
        violations.push(format!(
            ".ark v9 bytes differ (before={} B fnv={:016x}, after={} B fnv={:016x})",
            before.save_bytes, before.save_fnv1a, after.save_bytes, after.save_fnv1a
        ));
    }

    if save_diff.only_a > 0 {
        violations.push(format!("{} object(s) lost in after save", save_diff.only_a));
    }
    if save_diff.only_b > 0 {
        violations.push(format!("{} unexpected extra object(s) in after save", save_diff.only_b));
    }
    if save_diff.changed > 0 {
        let top: Vec<String> = save_diff
            .changed_props
            .iter()
            .take(5)
            .map(|(k, n)| format!("{k}({n})"))
            .collect();
        violations.push(format!(
            "{} matched object(s) mutated [{}]",
            save_diff.changed,
            top.join(", ")
        ));
    }
    if policy == HandoffPolicy::StrictByteIdentical && !save_diff.header.is_empty() {
        violations.push(format!("save header differs: {}", save_diff.header.join("; ")));
    }
    if !save_diff.class_counts.is_empty() {
        let top: Vec<String> = save_diff
            .class_counts
            .iter()
            .take(5)
            .map(|(c, a, b)| format!("{c}:{a}->{b}"))
            .collect();
        violations.push(format!("class counts differ [{}]", top.join(", ")));
    }

    let missing_dinos: usize = before
        .dino_ids
        .difference(&after.dino_ids)
        .count()
        .max(before.dinos_total.saturating_sub(after.dinos_total));
    if missing_dinos > 0 {
        violations.push(format!("{missing_dinos} dino(s) lost across handoff"));
    }

    let lost_actors = save_diff
        .only_a
        .max(before.objects_total.saturating_sub(after.objects_total));
    let lost_structures = before.structures_total.saturating_sub(after.structures_total);
    let lost_items = before.items_total.saturating_sub(after.items_total);
    let lost_inventories = before.inventories_total.saturating_sub(after.inventories_total);
    let lost_player_pawns = before.player_pawns_total.saturating_sub(after.player_pawns_total);

    if lost_structures > 0 {
        violations.push(format!("{lost_structures} structure(s) lost"));
    }
    if lost_items > 0 {
        violations.push(format!("{lost_items} item(s) lost"));
    }
    if lost_inventories > 0 {
        violations.push(format!("{lost_inventories} inventory component(s) lost"));
    }
    if lost_player_pawns > 0 {
        violations.push(format!("{lost_player_pawns} player pawn(s) lost"));
    }

    let mut lost_profiles = 0usize;
    let mut changed_profiles = 0usize;
    for (fname, bp) in &before.profiles {
        if !bp.roundtrip_byte_identical {
            violations.push(format!("outgoing profile {fname} failed round-trip check"));
        }
        match after.profiles.get(fname) {
            None => {
                lost_profiles += 1;
                violations.push(format!("profile {fname} ({}) lost", bp.unique_id));
            }
            Some(ap) => {
                if !ap.roundtrip_byte_identical {
                    violations.push(format!("incoming profile {fname} failed round-trip check"));
                }
                if ap.fnv1a != bp.fnv1a || ap.byte_len != bp.byte_len {
                    changed_profiles += 1;
                    violations.push(format!(
                        "profile {fname} mutated ({} B {:016x} -> {} B {:016x})",
                        bp.byte_len, bp.fnv1a, ap.byte_len, ap.fnv1a
                    ));
                }
            }
        }
    }

    let mut lost_tribes = 0usize;
    let mut changed_tribes = 0usize;
    for (tid, bt) in &before.tribes {
        if !bt.roundtrip_byte_identical {
            violations.push(format!("outgoing tribe {tid} ({}) failed round-trip check", bt.file_name));
        }
        match after.tribes.get(tid) {
            None => {
                lost_tribes += 1;
                violations.push(format!("tribe {tid} ({}) lost", bt.tribe_name));
            }
            Some(at) => {
                if !at.roundtrip_byte_identical {
                    violations.push(format!("incoming tribe {tid} ({}) failed round-trip check", at.file_name));
                }
                if at.fnv1a != bt.fnv1a || at.byte_len != bt.byte_len {
                    changed_tribes += 1;
                    violations.push(format!(
                        "tribe {tid} ({}) mutated ({} B {:016x} -> {} B {:016x})",
                        bt.tribe_name, bt.byte_len, bt.fnv1a, at.byte_len, at.fnv1a
                    ));
                }
            }
        }
    }

    let passed = violations.is_empty();
    Ok(HandoffIntegrityReport {
        passed,
        policy,
        byte_identical,
        before,
        after,
        save_diff,
        lost_actors,
        lost_dinos: missing_dinos,
        lost_structures,
        lost_items,
        lost_inventories,
        lost_player_pawns,
        lost_profiles,
        lost_tribes,
        changed_profiles,
        changed_tribes,
        violations,
        verify_ms: t0.elapsed().as_secs_f64() * 1_000.0,
    })
}

/// Fault modes that can be injected into a staged handoff bundle to prove fail-closed rollback.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FaultInjection {
    #[default]
    None,
    /// Drops one actor/object from the staged `.ark` v9 save before integrity verification.
    DropActor,
    /// Drops one dino (`_Character_`) from the staged `.ark` v9 save.
    DropDino,
    /// Drops one item (`is_item != 0`) from the staged `.ark` v9 save.
    DropItem,
    /// Mutates one property byte inside the staged `.ark` v9 save.
    MutateProperty,
    /// Corrupts/truncates the staged `.ark` v9 save bytes so parsing fails closed.
    CorruptSaveBytes,
    /// Omits one `.arkprofile` file from the staged handoff directory.
    DropProfile,
    /// Corrupts one `.arktribe` file in the staged handoff directory.
    CorruptTribe,
}

impl FaultInjection {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::DropActor => "drop-actor",
            Self::DropDino => "drop-dino",
            Self::DropItem => "drop-item",
            Self::MutateProperty => "mutate-property",
            Self::CorruptSaveBytes => "corrupt-save-bytes",
            Self::DropProfile => "drop-profile",
            Self::CorruptTribe => "corrupt-tribe",
        }
    }
}

/// Result of staging a `.ark` v9 save + `.arkprofile` + `.arktribe` bundle into a handoff directory.
#[derive(Clone, Debug)]
pub struct StagedBundle {
    pub save_path: PathBuf,
    pub save_dir: PathBuf,
    pub profiles_staged: usize,
    pub tribes_staged: usize,
    pub stage_ms: f64,
}

/// Atomically stages `src_ark` plus all sibling `*.arkprofile` and `*.arktribe` files from
/// `src_profile_dir` into `dst_dir` (applying optional `fault` for rollback verification).
pub fn stage_handoff_bundle(
    src_ark: &Path,
    src_profile_dir: Option<&Path>,
    dst_dir: &Path,
    dst_ark_name: &str,
    fault: FaultInjection,
) -> Result<StagedBundle, String> {
    let t0 = Instant::now();
    std::fs::create_dir_all(dst_dir)
        .map_err(|e| format!("create staging dir {}: {e}", dst_dir.display()))?;

    let mut ark_bytes = std::fs::read(src_ark)
        .map_err(|e| format!("read {}: {e}", src_ark.display()))?;

    // Apply `.ark`-level fault injection if requested.
    match fault {
        FaultInjection::None | FaultInjection::DropProfile | FaultInjection::CorruptTribe => {}
        FaultInjection::CorruptSaveBytes => {
            if ark_bytes.len() > 32 {
                ark_bytes.truncate(ark_bytes.len() / 2);
            } else {
                ark_bytes.clear();
            }
        }
        FaultInjection::DropActor | FaultInjection::DropDino | FaultInjection::DropItem => {
            let mut save = ark_save::read(&ark_bytes)?;
            let target_idx = match fault {
                FaultInjection::DropDino => save
                    .objects
                    .iter()
                    .rposition(|o| save.name(o.class).contains("_Character_")),
                FaultInjection::DropItem => save.objects.iter().rposition(|o| o.is_item != 0),
                _ => save.objects.len().checked_sub(1),
            }
            .or_else(|| save.objects.len().checked_sub(1));
            if let Some(idx) = target_idx {
                save.objects.remove(idx);
            }
            ark_bytes = ark_save::write(&save);
        }
        FaultInjection::MutateProperty => {
            let mut save = ark_save::read(&ark_bytes)?;
            let mut mutated = false;
            for obj in &mut save.objects {
                for p in &mut obj.properties {
                    if !p.value.is_empty() {
                        p.value[0] ^= 0xFF;
                        mutated = true;
                        break;
                    }
                }
                if mutated {
                    break;
                }
            }
            if !mutated {
                save.save_count = save.save_count.wrapping_add(1);
            }
            ark_bytes = ark_save::write(&save);
        }
    }

    let dst_ark = dst_dir.join(dst_ark_name);
    atomic_write_bytes(&dst_ark, &ark_bytes)?;

    let mut profiles_staged = 0usize;
    let mut tribes_staged = 0usize;
    let mut dropped_one_profile = false;
    let mut corrupted_one_tribe = false;

    if let Some(pdir) = src_profile_dir {
        let mut entries: Vec<PathBuf> = std::fs::read_dir(pdir)
            .map_err(|e| format!("read {}: {e}", pdir.display()))?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file())
            .collect();
        entries.sort();

        for path in entries {
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let Some(fname) = path.file_name() else {
                continue;
            };
            match ext.as_str() {
                "arkprofile" => {
                    if fault == FaultInjection::DropProfile && !dropped_one_profile {
                        dropped_one_profile = true;
                        continue;
                    }
                    let bytes = std::fs::read(&path)
                        .map_err(|e| format!("read {}: {e}", path.display()))?;
                    atomic_write_bytes(&dst_dir.join(fname), &bytes)?;
                    profiles_staged += 1;
                }
                "arktribe" => {
                    let mut bytes = std::fs::read(&path)
                        .map_err(|e| format!("read {}: {e}", path.display()))?;
                    if fault == FaultInjection::CorruptTribe && !corrupted_one_tribe {
                        corrupted_one_tribe = true;
                        if let Some(last) = bytes.last_mut() {
                            *last ^= 0xA5;
                        } else {
                            bytes.push(0xFF);
                        }
                    }
                    atomic_write_bytes(&dst_dir.join(fname), &bytes)?;
                    tribes_staged += 1;
                }
                _ => {}
            }
        }
    }

    Ok(StagedBundle {
        save_path: dst_ark,
        save_dir: dst_dir.to_path_buf(),
        profiles_staged,
        tribes_staged,
        stage_ms: t0.elapsed().as_secs_f64() * 1_000.0,
    })
}

/// Convenience helper: verifies two `.ark` save files on disk (and their optional sibling
/// profile/tribe directories) under `policy`.
pub fn verify_handoff_files(
    before_ark: &Path,
    after_ark: &Path,
    before_dir: Option<&Path>,
    after_dir: Option<&Path>,
    policy: HandoffPolicy,
) -> Result<HandoffIntegrityReport, String> {
    let before_bytes = std::fs::read(before_ark)
        .map_err(|e| format!("read {}: {e}", before_ark.display()))?;
    let after_bytes = std::fs::read(after_ark)
        .map_err(|e| format!("read {}: {e}", after_ark.display()))?;
    verify_handoff_integrity(&before_bytes, &after_bytes, before_dir, after_dir, policy)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_save::{NameRef, Object, Property, VERSION};
    use std::sync::atomic::{AtomicU64, Ordering};

    fn tmp_dir(tag: &str) -> PathBuf {
        static N: AtomicU64 = AtomicU64::new(1);
        let dir = std::env::temp_dir().join(format!(
            "ark-handover-handoff-{tag}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn make_synthetic_save() -> Save {
        let names = [
            "None",
            "Dodo_Character_BP_C",
            "DinoCharacterStatusComponent_BP_Dodo_C",
            "PlayerPawnTest_Male_C",
            "StructureBP_Wall_Stone_C",
            "PrimalItemResource_Stone_C",
            "PrimalInventoryBP_StorageBox_C",
            "ShooterGameState",
            "MyCharacterStatusComponent",
            "ObjectProperty",
            "TargetingTeam",
            "IntProperty",
            "DinoID1",
            "DinoID2",
            "UInt32Property",
            "Health",
            "FloatProperty",
            "TamerString",
            "StrProperty",
        ];
        let n = |i: usize| NameRef { index: i as i32 + 1, instance: 0 };
        let inst = |i: usize, inst_id: i32| NameRef { index: i as i32 + 1, instance: inst_id };
        let fstr_bytes = |s: &str| {
            let mut v = (s.len() as i32 + 1).to_le_bytes().to_vec();
            v.extend_from_slice(s.as_bytes());
            v.push(0);
            v
        };
        let obj_ref_prop = |prop_name_idx: usize, target_oid: i32| Property {
            name: n(prop_name_idx),
            ty: n(9), // ObjectProperty
            size: 8,
            index: 0,
            tag: Tag::None,
            value: {
                let mut v = 0i32.to_le_bytes().to_vec();
                v.extend_from_slice(&target_oid.to_le_bytes());
                v
            },
        };
        let i32_prop = |prop_name_idx: usize, val: i32| Property {
            name: n(prop_name_idx),
            ty: n(11),
            size: 4,
            index: 0,
            tag: Tag::None,
            value: val.to_le_bytes().to_vec(),
        };
        let u32_prop = |prop_name_idx: usize, val: u32| Property {
            name: n(prop_name_idx),
            ty: n(14),
            size: 4,
            index: 0,
            tag: Tag::None,
            value: val.to_le_bytes().to_vec(),
        };
        let f32_prop = |prop_name_idx: usize, val: f32| Property {
            name: n(prop_name_idx),
            ty: n(16),
            size: 4,
            index: 0,
            tag: Tag::None,
            value: val.to_le_bytes().to_vec(),
        };

        let objects = vec![
            // 0: Wild Dodo -> refs obj 1 (status)
            Object {
                guid: [1; 16],
                class: n(1),
                is_item: 0,
                names: vec![inst(1, 1)],
                from_data_file: 0,
                data_file_index: 0,
                location: Some([100.0, 200.0, 300.0, 0.0, 0.0, 0.0]),
                properties_offset: 0,
                trailing: 0,
                properties: vec![
                    obj_ref_prop(8, 1),
                    i32_prop(10, 2),
                    u32_prop(12, 1111),
                    u32_prop(13, 2222),
                    f32_prop(15, 40.0),
                ],
                extra: vec![0, 0, 0, 0],
            },
            // 1: Wild Dodo status
            Object {
                guid: [2; 16],
                class: n(2),
                is_item: 0,
                names: vec![inst(2, 1), inst(1, 1)],
                from_data_file: 0,
                data_file_index: 0,
                location: None,
                properties_offset: 0,
                trailing: 0,
                properties: vec![],
                extra: vec![],
            },
            // 2: Tamed Dodo -> refs obj 3 (status)
            Object {
                guid: [3; 16],
                class: n(1),
                is_item: 0,
                names: vec![inst(1, 2)],
                from_data_file: 0,
                data_file_index: 0,
                location: Some([500.0, 600.0, 300.0, 0.0, 90.0, 0.0]),
                properties_offset: 0,
                trailing: 0,
                properties: vec![
                    obj_ref_prop(8, 3),
                    i32_prop(10, 50_001),
                    u32_prop(12, 3333),
                    u32_prop(13, 4444),
                    Property {
                        name: n(17),
                        ty: n(18),
                        size: fstr_bytes("TribeAlpha").len() as i32,
                        index: 0,
                        tag: Tag::None,
                        value: fstr_bytes("TribeAlpha"),
                    },
                ],
                extra: vec![0, 0, 0, 0],
            },
            // 3: Tamed Dodo status
            Object {
                guid: [4; 16],
                class: n(2),
                is_item: 0,
                names: vec![inst(2, 2), inst(1, 2)],
                from_data_file: 0,
                data_file_index: 0,
                location: None,
                properties_offset: 0,
                trailing: 0,
                properties: vec![],
                extra: vec![],
            },
            // 4: PlayerPawn
            Object {
                guid: [5; 16],
                class: n(3),
                is_item: 0,
                names: vec![inst(3, 1)],
                from_data_file: 0,
                data_file_index: 0,
                location: Some([510.0, 610.0, 300.0, 0.0, 0.0, 0.0]),
                properties_offset: 0,
                trailing: 0,
                properties: vec![i32_prop(10, 50_001)],
                extra: vec![],
            },
            // 5: Structure
            Object {
                guid: [6; 16],
                class: n(4),
                is_item: 0,
                names: vec![inst(4, 1)],
                from_data_file: 0,
                data_file_index: 0,
                location: Some([520.0, 620.0, 300.0, 0.0, 0.0, 0.0]),
                properties_offset: 0,
                trailing: 0,
                properties: vec![i32_prop(10, 50_001), f32_prop(15, 10_000.0)],
                extra: vec![],
            },
            // 6: Inventory
            Object {
                guid: [7; 16],
                class: n(6),
                is_item: 0,
                names: vec![inst(6, 1), inst(4, 1)],
                from_data_file: 0,
                data_file_index: 0,
                location: None,
                properties_offset: 0,
                trailing: 0,
                properties: vec![],
                extra: vec![],
            },
            // 7: Item
            Object {
                guid: [8; 16],
                class: n(5),
                is_item: 1,
                names: vec![inst(5, 1), inst(6, 1)],
                from_data_file: 0,
                data_file_index: 0,
                location: None,
                properties_offset: 0,
                trailing: 0,
                properties: vec![],
                extra: vec![],
            },
            // 8: World singleton (ShooterGameState)
            Object {
                guid: [9; 16],
                class: n(7),
                is_item: 0,
                names: vec![inst(7, 1)],
                from_data_file: 0,
                data_file_index: 0,
                location: None,
                properties_offset: 0,
                trailing: 0,
                properties: vec![],
                extra: vec![],
            },
        ];

        let raw = Save {
            version: VERSION,
            header_zero: 0,
            game_time: 1000.0,
            save_count: 5,
            data_files: vec![ark_save::ArkStr::new("TheIsland")],
            embedded: vec![],
            object_map: vec![],
            objects,
            hibernation: vec![0; 16],
            names: names.iter().map(|s| ark_save::ArkStr::new(s)).collect(),
        };
        let bytes = ark_save::write(&raw);
        ark_save::read(&bytes).unwrap()
    }

    #[test]
    fn warm_delta_split_preserves_connected_components_and_remaps_refs() {
        let save = make_synthetic_save();
        let split = split_v9_warm_delta(&save).unwrap();
        assert_eq!(split.total_objects, 9);
        assert_eq!(split.warm_objects, 3); // wild dodo + wild status + ShooterGameState
        assert_eq!(split.delta_objects, 7); // tamed dodo + status + pawn + struct + inv + item + GameState
        assert_eq!(split.shared_singleton_objects, 1);

        let warm = ark_save::read(&split.warm_bytes).unwrap();
        let delta = ark_save::read(&split.delta_bytes).unwrap();
        assert_eq!(warm.objects.len(), 3);
        assert_eq!(delta.objects.len(), 7);
        // Verify tamed dodo (old 2 -> delta 0) now points to tamed status (old 3 -> delta 1)
        let ref_val = &delta.objects[0].properties[0].value;
        assert_eq!(i32::from_le_bytes(ref_val[4..8].try_into().unwrap()), 1);
    }

    #[test]
    fn clean_handoff_passes_and_every_injected_fault_fails_closed() {
        let src_dir = tmp_dir("src");
        let save = make_synthetic_save();
        let ark_bytes = ark_save::write(&save);
        let src_ark = src_dir.join("TheIsland.ark");
        atomic_write_bytes(&src_ark, &ark_bytes).unwrap();

        // Add synthetic `.arkprofile` and `.arktribe`
        let profile = ArkProfile::new_minimal(
            "76561198090602628",
            10001,
            "Jon",
            "Bob",
            Some(1103873111),
            "TheIsland",
        );
        atomic_write_bytes(&src_dir.join("76561198090602628.arkprofile"), &profile.write())
            .unwrap();
        let tribe = ArkTribe::new_minimal(1103873111, "TribeAlpha", 10001, "Jon", "TheIsland");
        atomic_write_bytes(&src_dir.join("1103873111.arktribe"), &tribe.write()).unwrap();

        // Clean staging -> PASS (0 diffs across actors, dinos, structures, items, inventories, profiles, tribes)
        let clean_dir = tmp_dir("clean");
        let staged = stage_handoff_bundle(
            &src_ark,
            Some(&src_dir),
            &clean_dir,
            "TheIsland.ark",
            FaultInjection::None,
        )
        .unwrap();
        assert_eq!((staged.profiles_staged, staged.tribes_staged), (1, 1));
        let report = verify_handoff_files(
            &src_ark,
            &staged.save_path,
            Some(&src_dir),
            Some(&staged.save_dir),
            HandoffPolicy::StrictByteIdentical,
        )
        .unwrap();
        assert!(report.passed, "expected pass, got {:?}", report.violations);
        assert!(report.byte_identical);
        assert_eq!(report.before.dinos_total, 2);
        assert_eq!(report.before.structures_total, 1);
        assert_eq!(report.before.items_total, 1);
        assert_eq!(report.before.inventories_total, 1);
        assert_eq!(report.before.profiles.len(), 1);
        assert_eq!(report.before.tribes.len(), 1);

        // Every single fault mode MUST fail closed (either Err on corrupt parse or passed == false)
        for fault in [
            FaultInjection::DropActor,
            FaultInjection::DropDino,
            FaultInjection::DropItem,
            FaultInjection::MutateProperty,
            FaultInjection::CorruptSaveBytes,
            FaultInjection::DropProfile,
            FaultInjection::CorruptTribe,
        ] {
            let fdir = tmp_dir(fault.as_str());
            let bad = stage_handoff_bundle(
                &src_ark,
                Some(&src_dir),
                &fdir,
                "TheIsland.ark",
                fault,
            )
            .unwrap();
            let res = verify_handoff_files(
                &src_ark,
                &bad.save_path,
                Some(&src_dir),
                Some(&bad.save_dir),
                HandoffPolicy::StrictByteIdentical,
            );
            match res {
                Ok(rep) => assert!(
                    !rep.passed && !rep.violations.is_empty(),
                    "fault {:?} unexpectedly passed!",
                    fault
                ),
                Err(_) => {
                    // Parse failure on corrupt save/tribe is also a clean fail-closed rejection!
                }
            }
            let _ = std::fs::remove_dir_all(&fdir);
        }

        let _ = std::fs::remove_dir_all(&src_dir);
        let _ = std::fs::remove_dir_all(&clean_dir);
    }
}
