//! Game-thread runtime for OpenARK's automatic engram unlocker.
//!
//! Reads the live `UPrimalGameData::EngramBlueprintEntries` catalog whenever active mods,
//! `EngramBlueprintEntries`, `OverrideEngramEntries`, or `live-settings.kv` change. Unlocks
//! missing eligible engrams for each connected player with zero double unlocks, zero spent/lost
//! engram points, zero notification/sound spam, and a single `SavePlayerData` + `ForceNetUpdate`
//! per player batch.

use super::{Config, EntryMeta, PlayerSyncKey, catalog_stats, plan_for_player, resolve_config};
use ark_contracts::kv::{atomic_write_logged, file_mtime, json_escape};
use ark_contracts::paths::{LIVE_AUTO_ENGRAMS_JSON, LIVE_SETTINGS_KV};
use ark_server_abi::engrams::{
    engram_catalog_len, game_state_of_world, live_player_states, read_engram_catalog,
    read_engram_override_hash, read_player_engram_classes, unlock_engrams_for_player,
    valid_engram_groups_mask,
};
use ark_server_abi::reflect;
use ark_server_abi::ue::is_valid_uobj;
use ark_server_abi::world::{active_mod_ids, get_world_from_actor};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::time::{Duration, Instant};

const CHECK_INTERVAL: Duration = Duration::from_millis(500);
const DUMP_REQ_FILE: &str = "auto-engrams.dump.req";
const DUMP_OUT_FILE: &str = "auto-engrams.dump.json";

#[derive(Default)]
struct LiveState {
    last_check: Option<Instant>,
    kv_mtime: (u64, u32),
    raw_kv: BTreeMap<String, String>,
    cfg: Config,
    cfg_logged: bool,
    force_resync: bool,
    last_mods: Vec<u64>,
    last_ov_hash: u64,
    last_catalog_len: usize,
    catalog_gen: u64,
    catalog: Vec<EntryMeta>,
    valid_groups_mask: i32,
    player_keys: HashMap<usize, PlayerSyncKey>,
    last_receipt: String,
    total_unlocked_by_us: HashMap<usize, usize>,
}

thread_local! {
    static STATE: RefCell<LiveState> = RefCell::new(LiveState::default());
}

/// Triggers a fresh player check on the next pass (called when `live_settings` updates).
pub fn force_resync() {
    STATE.with(|s| {
        let mut st = s.borrow_mut();
        st.force_resync = true;
        st.last_check = None;
    });
}

fn read_kv_file(path: &Path) -> BTreeMap<String, String> {
    let mut raw = BTreeMap::new();
    let Ok(text) = std::fs::read_to_string(path) else { return raw };
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        let (k, v) = (k.trim(), v.trim());
        if !k.is_empty() && !v.is_empty() {
            raw.insert(k.to_ascii_lowercase(), v.to_string());
        }
    }
    raw
}

fn player_character(ps: usize) -> Option<usize> {
    let pc = reflect::get::<usize>(ps, "Owner")?;
    if !unsafe { is_valid_uobj(pc) } {
        return None;
    }
    // Always resolve the survivor AShooterCharacter (never a possessed mount/dino).
    let (ch, _) = ark_server_abi::survivor::resolve_survivor(pc);
    (ch != 0 && unsafe { is_valid_uobj(ch) }).then_some(ch)
}

fn player_level(ps: usize) -> Option<i32> {
    let ch = player_character(ps)?;
    let sc = reflect::get::<usize>(ch, "MyCharacterStatusComponent")?;
    if !unsafe { is_valid_uobj(sc) } {
        return None;
    }
    // Stock `UPrimalCharacterStatusComponent::GetCharacterLevel` = `BaseCharacterLevel + ExtraCharacterLevel`.
    let base = reflect::get::<i32>(sc, "BaseCharacterLevel").unwrap_or(1);
    let extra = reflect::get::<u16>(sc, "ExtraCharacterLevel")
        .map(i32::from)
        .or_else(|| reflect::get::<i32>(sc, "ExtraCharacterLevel"))
        .unwrap_or(0);
    Some(base + extra)
}

fn player_inv(ps: usize) -> usize {
    player_character(ps)
        .and_then(|p| reflect::get::<usize>(p, "MyInventoryComponent"))
        .unwrap_or(0)
}

fn player_name(ps: usize) -> String {
    reflect::get_fstring(ps, "PlayerName")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("{ps:#x}"))
}

pub fn tick(dir: &Path, gm: usize, now: Instant) {
    if !unsafe { is_valid_uobj(gm) } {
        return;
    }
    let world = unsafe { get_world_from_actor(gm) };
    if world == 0 {
        return;
    }
    let gs = reflect::get::<usize>(gm, "GameState")
        .filter(|&p| unsafe { is_valid_uobj(p) })
        .unwrap_or_else(|| unsafe { game_state_of_world(world) });
    if !unsafe { is_valid_uobj(gs) } {
        return;
    }

    STATE.with(|cell| {
        let mut st = cell.borrow_mut();
        if st.last_check.is_some_and(|t| now.duration_since(t) < CHECK_INTERVAL) {
            return;
        }
        st.last_check = Some(now);

        let kv_path = dir.join(LIVE_SETTINGS_KV);
        let mt = file_mtime(&kv_path).unwrap_or((0, 0));
        let kv_changed = mt != st.kv_mtime;
        if kv_changed {
            st.kv_mtime = mt;
            st.raw_kv = read_kv_file(&kv_path);
        }

        let gm_legacy = reflect::get_bool(gm, "bAutoUnlockAllEngrams").unwrap_or(false);
        let mods = active_mod_ids();
        let mods_changed = mods != st.last_mods;
        let new_cfg = resolve_config(&st.raw_kv, gm_legacy, &mods);
        let cfg_changed = new_cfg != st.cfg || !st.cfg_logged;
        if cfg_changed || mods_changed {
            if new_cfg.workshop_mod_active && new_cfg.from_legacy_setting && !new_cfg.mode.is_enabled() {
                eprintln!(
                    "auto_engrams: Workshop Auto Engrams! (1428596566) active; standing down for legacy bAutoUnlockAllEngrams"
                );
            } else if cfg_changed {
                eprintln!(
                    "auto_engrams: mode={} include_tek={} exclude={} legacy={} workshop_mod={}",
                    new_cfg.mode.as_str(),
                    new_cfg.mode.include_tek(),
                    new_cfg.exclude.len(),
                    new_cfg.from_legacy_setting,
                    new_cfg.workshop_mod_active,
                );
            }
            if mods_changed {
                for v in super::always_ours_violations(&mods) {
                    eprintln!(
                        "auto_engrams: ALWAYS_OURS VIOLATION: Workshop mod {} ({}) is active but replaced by {}",
                        v.mod_id, v.workshop_name, v.openark_feature,
                    );
                }
            }
            st.cfg = new_cfg;
            st.cfg_logged = true;
            st.force_resync = true;
        }

        let ov_hash = unsafe { read_engram_override_hash(gm, gs) };
        let need_rebuild = if st.force_resync || mods_changed || ov_hash != st.last_ov_hash {
            true
        } else {
            unsafe { engram_catalog_len() != st.last_catalog_len }
        };

        if need_rebuild {
            let raw_cat = unsafe { read_engram_catalog(gm, gs) };
            st.catalog = raw_cat
                .into_iter()
                .map(|e| EntryMeta {
                    engram_index: e.engram_index,
                    engram_class: e.engram_class,
                    item_class_ptr: e.item_class_ptr,
                    item_class: e.item_class,
                    required_level: e.required_level,
                    required_points: e.required_points,
                    hidden: e.hidden,
                    remapped_away: e.remapped_away,
                    is_tek: e.is_tek,
                    engram_group_flag: e.engram_group_flag,
                    give_blueprint: e.give_blueprint,
                })
                .collect();
            st.valid_groups_mask = unsafe { valid_engram_groups_mask(world) };
            st.last_mods = mods;
            st.last_ov_hash = ov_hash;
            st.last_catalog_len = st.catalog.len();
            st.catalog_gen = st.catalog_gen.wrapping_add(1);
            st.force_resync = false;
        }

        let ps_list = unsafe { live_player_states(gs) };
        let active_set: std::collections::HashSet<usize> = ps_list.iter().copied().collect();
        st.player_keys.retain(|k, _| active_set.contains(k));
        st.total_unlocked_by_us.retain(|k, _| active_set.contains(k));

        let mut unlocked_last_pass = 0usize;
        let mut players_json = Vec::with_capacity(ps_list.len());
        let mut any_player_changed = false;

        for &ps in &ps_list {
            let Some(level) = player_level(ps) else { continue };
            let known = unsafe { read_player_engram_classes(ps) };
            let key = PlayerSyncKey {
                player_state: ps,
                level,
                known_count: known.len(),
                catalog_gen: st.catalog_gen,
            };
            let prev_key = st.player_keys.get(&ps).copied();
            let should_check = st.cfg.mode.is_enabled() && prev_key != Some(key);

            let (to_unlock, expected, already) =
                plan_for_player(&st.cfg, &st.catalog, level, st.valid_groups_mask, &known);
            let mut missing_after = to_unlock.len();
            let mut unlocked_now = 0usize;

            if should_check && !to_unlock.is_empty() {
                let batch: Vec<(usize, bool)> =
                    to_unlock.iter().map(|e| (e.item_class_ptr, e.give_blueprint)).collect();
                let inv = player_inv(ps);
                match unsafe { unlock_engrams_for_player(ps, world, inv, &batch) } {
                    Ok(res) => {
                        unlocked_now = res.unlocked;
                        unlocked_last_pass += res.unlocked;
                        missing_after = missing_after.saturating_sub(res.unlocked);
                        *st.total_unlocked_by_us.entry(ps).or_insert(0) += res.unlocked;
                        if res.unlocked > 0 {
                            any_player_changed = true;
                            eprintln!(
                                "auto_engrams: {} (lvl {level}) +{} engrams (known {} -> {}, free_pts {} -> {}, saved={})",
                                player_name(ps),
                                res.unlocked,
                                known.len(),
                                known.len() + res.unlocked,
                                res.free_points_before,
                                res.free_points_after,
                                res.saved,
                            );
                        }
                    }
                    Err(e) => {
                        eprintln!("auto_engrams: unlock failed for {}: {e}", player_name(ps));
                    }
                }
            }

            let updated_known_count = known.len() + unlocked_now;
            let catalog_gen = st.catalog_gen;
            st.player_keys.insert(
                ps,
                PlayerSyncKey {
                    player_state: ps,
                    level,
                    known_count: updated_known_count,
                    catalog_gen,
                },
            );
            let free_pts = reflect::get::<i32>(ps, "FreeEngramPoints").unwrap_or(0);
            let total_pts = reflect::get::<i32>(ps, "TotalEngramPoints").unwrap_or(0);
            let by_us = st.total_unlocked_by_us.get(&ps).copied().unwrap_or(0);
            players_json.push(format!(
                "{{\"name\":\"{}\",\"level\":{level},\"known\":{updated_known_count},\"expected\":{expected},\"already\":{already},\"missing\":{missing_after},\"free_points\":{free_pts},\"total_points\":{total_pts},\"unlocked_by_us\":{by_us}}}",
                json_escape(&player_name(ps)),
            ));
        }

        if need_rebuild || any_player_changed || st.last_receipt.is_empty() || cfg_changed || kv_changed {
            let cs = catalog_stats(&st.catalog);
            let excl_json = st
                .cfg
                .exclude
                .iter()
                .map(|s| format!("\"{}\"", json_escape(s)))
                .collect::<Vec<_>>()
                .join(",");
            let mods_json = st
                .last_mods
                .iter()
                .map(u64::to_string)
                .collect::<Vec<_>>()
                .join(",");
            let violations_json = super::always_ours_violations(&st.last_mods)
                .iter()
                .map(|v| v.mod_id.to_string())
                .collect::<Vec<_>>()
                .join(",");
            let receipt = format!(
                "{{\"mode\":\"{}\",\"include_tek\":{},\"from_legacy\":{},\"workshop_mod_active\":{},\"always_ours_violations\":[{violations_json}],\"exclude\":[{excl_json}],\"active_mods\":[{mods_json}],\"catalog_gen\":{},\"total_entries\":{},\"hidden\":{},\"remapped\":{},\"tek\":{},\"valid_groups_mask\":{},\"unlocked_last_pass\":{unlocked_last_pass},\"players\":[{}]}}\n",
                st.cfg.mode.as_str(),
                st.cfg.mode.include_tek(),
                st.cfg.from_legacy_setting,
                st.cfg.workshop_mod_active,
                st.catalog_gen,
                cs.total,
                cs.hidden,
                cs.remapped,
                cs.tek,
                st.valid_groups_mask,
                players_json.join(","),
            );
            if receipt != st.last_receipt {
                st.last_receipt = receipt.clone();
                atomic_write_logged("auto_engrams", &dir.join(LIVE_AUTO_ENGRAMS_JSON), &receipt);
            }
        }

        let dump_req = dir.join(DUMP_REQ_FILE);
        if dump_req.exists() {
            let _ = std::fs::remove_file(&dump_req);
            let known_0 = ps_list
                .first()
                .map(|&ps| unsafe { read_player_engram_classes(ps) })
                .unwrap_or_default();
            let mut rows = Vec::with_capacity(st.catalog.len());
            for e in &st.catalog {
                let has = known_0.contains(&e.item_class_ptr);
                rows.push(format!(
                    "{{\"idx\":{},\"engram\":\"{}\",\"item\":\"{}\",\"lvl\":{},\"pts\":{},\"hidden\":{},\"remapped\":{},\"tek\":{},\"group\":{},\"known\":{has}}}",
                    e.engram_index,
                    json_escape(&e.engram_class),
                    json_escape(&e.item_class),
                    e.required_level,
                    e.required_points,
                    e.hidden,
                    e.remapped_away,
                    e.is_tek,
                    e.engram_group_flag,
                ));
            }
            let body = format!("{{\"entries\":[{}]}}\n", rows.join(","));
            atomic_write_logged("auto_engrams", &dir.join(DUMP_OUT_FILE), &body);
        }
    });
}
