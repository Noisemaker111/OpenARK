//! Retroactive world mutation passes for stats, spoil timers, stacks, breeding, corpses, fuel, and spawners.
use super::expand::{f32_of, parse_bool};
use ark_server_abi::offsets::{
    CLASS_CDO, GET_MAX_ITEM_QUANTITY, GET_MAX_ITEM_QUANTITY_PROLOGUE, OBJ_CLASS, PRIMAL_ITEM_ID,
    RECALC_SPOILING_TIME, RECALC_SPOILING_TIME_PROLOGUE, RESCALE_ALL_STATS, RESCALE_ALL_STATS_PROLOGUE,
    SERVER_SPLIT_ITEM_STACK, SERVER_SPLIT_ITEM_STACK_PROLOGUE, SLOT_PROCESS_EVENT, STRUCT_SUPER, WILD_TEAM_MAX,
    ZONE_USE_DESIRED_DELTA, prologue_ok,
};
use ark_server_abi::reflect;
use ark_server_abi::ue::{TArray, is_valid_uobj};
use ark_server_abi::world::{call_by_name, find_function};
use std::collections::BTreeMap;
use std::sync::OnceLock;

#[derive(Default)]
pub struct RetroCounts {
    pub game_state_synced: bool,
    pub world_settings_synced: bool,
    pub players_rescaled: usize,
    pub tamed_dinos_rescaled: usize,
    pub wild_dinos_rescaled: usize,
    pub spoil_items_recalced: usize,
    pub stacks_updated: usize,
    pub stacks_split: usize,
    pub babies_rescaled: usize,
    pub mating_rescaled: usize,
    pub dropped_items_rescaled: usize,
    pub corpses_rescaled: usize,
    pub fuel_containers_rescaled: usize,
    pub spawners_scaled: usize,
    pub engrams_unlocked: usize,
    pub xp_caps_updated: usize,
}

pub struct RetroPlan {
    pub is_first: bool,
    pub do_rescale_stats: bool,
    pub do_spoil: bool,
    pub global_spoil_mult: f32,
    pub spoil_ratio: Option<f32>,
    pub do_stacks: bool,
    pub cuddle_ratio: Option<(f32, f32)>,
    pub mating_ratio: Option<f32>,
    pub dino_count_ratio: Option<f32>,
    pub decomp_ratio: Option<f32>,
    pub corpse_ratio: Option<f32>,
    pub fuel_ratio: Option<f32>,
    pub unlock_engrams: bool,
    pub max_xp_player: Option<i32>,
    pub max_xp_dino: Option<i32>,
}

impl RetroPlan {
    pub fn build(
        prev_raw: Option<&BTreeMap<String, String>>,
        prev_eff: Option<&BTreeMap<String, String>>,
        raw: &BTreeMap<String, String>,
        effective: &BTreeMap<String, String>,
        gm_spoil_mult: Option<f32>,
    ) -> Self {
        let is_first = prev_raw.is_none();
        let do_rescale_stats = is_first
            || any_prefix_changed(prev_eff, effective, "perlevelstatsmultiplier_")
            || any_prefix_changed(prev_eff, effective, "playerbasestatmultipliers")
            || value_changed(prev_eff, effective, "babyimprintingstatscalemultiplier")
            || value_changed(prev_eff, effective, "disableimprintdinobuff")
            || value_changed(prev_raw, raw, "busesingleplayersettings");
        let do_spoil = (is_first
            && (effective.contains_key("globalspoilingtimemultiplier") || effective.contains_key("clampitemspoilingtimes")))
            || (!is_first
                && (value_changed(prev_eff, effective, "globalspoilingtimemultiplier")
                    || value_changed(prev_eff, effective, "clampitemspoilingtimes")));
        let global_spoil_mult = effective
            .get("globalspoilingtimemultiplier")
            .and_then(|s| s.parse::<f32>().ok())
            .or(gm_spoil_mult)
            .unwrap_or(1.0)
            .max(0.01);
        let spoil_ratio = eff_ratio(prev_eff, effective, "globalspoilingtimemultiplier", 1.0).map(|(r, _)| r);
        let do_stacks = (is_first && effective.contains_key("itemstacksizemultiplier"))
            || (!is_first && value_changed(prev_eff, effective, "itemstacksizemultiplier"));
        let cuddle_ratio = eff_ratio(prev_eff, effective, "babycuddleintervalmultiplier", 1.0);
        let mating_ratio = eff_ratio(prev_eff, effective, "matingintervalmultiplier", 1.0).map(|(r, _)| r);
        let dino_count_ratio = eff_ratio(prev_eff, effective, "dinocountmultiplier", 1.0).map(|(r, _)| r);
        let decomp_ratio = eff_ratio(prev_eff, effective, "globalitemdecompositiontimemultiplier", 1.0).map(|(r, _)| r);
        let corpse_ratio = {
            let r1 = eff_ratio(prev_eff, effective, "globalcorpsedecompositiontimemultiplier", 1.0).map(|(r, _)| r);
            let r2 = eff_ratio(prev_eff, effective, "usecorpselifespanmultiplier", 1.0).map(|(r, _)| r);
            match (r1, r2) {
                (Some(a), Some(b)) => Some(a * b),
                (Some(a), None) => Some(a),
                (None, Some(b)) => Some(b),
                (None, None) => None,
            }
        };
        let fuel_ratio = eff_ratio(prev_eff, effective, "fuelconsumptionintervalmultiplier", 1.0).map(|(r, _)| r);
        let unlock_engrams = !is_first
            && effective.get("bautounlockallengrams").map(|s| parse_bool(s)).unwrap_or(false)
            && value_changed(prev_eff, effective, "bautounlockallengrams");
        let max_xp_player = if is_first || value_changed(prev_eff, effective, "overridemaxexperiencepointsplayer") {
            effective.get("overridemaxexperiencepointsplayer").and_then(|s| s.parse::<i32>().ok()).filter(|&n| n > 0)
        } else {
            None
        };
        let max_xp_dino = if is_first || value_changed(prev_eff, effective, "overridemaxexperiencepointsdino") {
            effective.get("overridemaxexperiencepointsdino").and_then(|s| s.parse::<i32>().ok()).filter(|&n| n > 0)
        } else {
            None
        };
        Self {
            is_first,
            do_rescale_stats,
            do_spoil,
            global_spoil_mult,
            spoil_ratio,
            do_stacks,
            cuddle_ratio,
            mating_ratio,
            dino_count_ratio,
            decomp_ratio,
            corpse_ratio,
            fuel_ratio,
            unlock_engrams,
            max_xp_player,
            max_xp_dino,
        }
    }

    pub fn needs_actor_walk(&self) -> bool {
        self.do_rescale_stats
            || self.do_spoil
            || self.do_stacks
            || self.cuddle_ratio.is_some()
            || self.mating_ratio.is_some()
            || self.dino_count_ratio.is_some()
            || self.decomp_ratio.is_some()
            || self.corpse_ratio.is_some()
            || self.fuel_ratio.is_some()
            || self.max_xp_player.is_some()
            || self.max_xp_dino.is_some()
    }
}

fn value_changed(prev: Option<&BTreeMap<String, String>>, cur: &BTreeMap<String, String>, key: &str) -> bool {
    match prev {
        None => true,
        Some(p) => p.get(key) != cur.get(key),
    }
}

fn any_prefix_changed(prev: Option<&BTreeMap<String, String>>, cur: &BTreeMap<String, String>, prefix: &str) -> bool {
    let Some(p) = prev else { return true };
    cur.iter().any(|(k, v)| k.starts_with(prefix) && p.get(k) != Some(v))
        || p.iter().any(|(k, v)| k.starts_with(prefix) && cur.get(k) != Some(v))
}

fn eff_ratio(prev: Option<&BTreeMap<String, String>>, cur: &BTreeMap<String, String>, key: &str, def: f32) -> Option<(f32, f32)> {
    let p = prev?;
    let old_v = f32_of(p, key, def);
    let new_v = f32_of(cur, key, def);
    if old_v > 0.0 && new_v > 0.0 && (new_v - old_v).abs() > 1e-6 {
        Some((new_v / old_v, new_v))
    } else {
        None
    }
}

pub fn force_net_update(actor: usize) {
    let _ = call_by_name(actor, "ForceNetUpdate 0 0 0");
}

pub fn get_max_item_quantity(item: usize) -> Option<i32> {
    if !unsafe { is_valid_uobj(item) } || !unsafe { prologue_ok(GET_MAX_ITEM_QUANTITY, GET_MAX_ITEM_QUANTITY_PROLOGUE) } {
        return None;
    }
    let f: extern "C" fn(usize, usize) -> i32 = unsafe { std::mem::transmute(GET_MAX_ITEM_QUANTITY) };
    Some(f(item, 0))
}

pub fn read_f32_12(obj: usize, field: &'static str) -> Option<[f32; 12]> {
    let off = reflect::offset(obj, field)?;
    let mut out = [0.0f32; 12];
    unsafe { std::ptr::copy_nonoverlapping((obj + off) as *const f32, out.as_mut_ptr(), 12) };
    Some(out)
}

pub fn read_u8_12(obj: usize, field: &'static str) -> Option<[u8; 12]> {
    let off = reflect::offset(obj, field)?;
    let mut out = [0u8; 12];
    unsafe { std::ptr::copy_nonoverlapping((obj + off) as *const u8, out.as_mut_ptr(), 12) };
    Some(out)
}

fn rescale_all_stats(status_comp: usize) -> bool {
    if !unsafe { is_valid_uobj(status_comp) } || !unsafe { prologue_ok(RESCALE_ALL_STATS, RESCALE_ALL_STATS_PROLOGUE) } {
        return false;
    }
    let f: extern "C" fn(usize) = unsafe { std::mem::transmute(RESCALE_ALL_STATS) };
    f(status_comp);
    true
}

fn recalc_spoiling_time(item: usize, world_time: f64, remaining_frac: f32, owner_inv: usize) -> bool {
    if !unsafe { is_valid_uobj(item) } || !unsafe { prologue_ok(RECALC_SPOILING_TIME, RECALC_SPOILING_TIME_PROLOGUE) } {
        return false;
    }
    let f: extern "C" fn(usize, f64, f32, usize) = unsafe { std::mem::transmute(RECALC_SPOILING_TIME) };
    f(item, world_time, remaining_frac, owner_inv);
    true
}

fn split_item_stack(inv: usize, item_id: u64, amount_to_split: i32) -> bool {
    if !unsafe { is_valid_uobj(inv) }
        || amount_to_split <= 0
        || !unsafe { prologue_ok(SERVER_SPLIT_ITEM_STACK, SERVER_SPLIT_ITEM_STACK_PROLOGUE) }
    {
        return false;
    }
    let f: extern "C" fn(usize, u64, i32) = unsafe { std::mem::transmute(SERVER_SPLIT_ITEM_STACK) };
    f(inv, item_id, amount_to_split);
    true
}

#[repr(C)]
struct SyncMaxStatusParams {
    new_max: TArray<f32>,
    new_base: TArray<f32>,
}

fn find_status_rpc(sc: usize, name: &str) -> usize {
    let mut cls = unsafe { *((sc + OBJ_CLASS) as *const usize) };
    for _ in 0..16 {
        if cls < 0x10000 {
            break;
        }
        let func = find_function(cls, name);
        if func >= 0x10000 {
            return func;
        }
        cls = unsafe { *((cls + STRUCT_SUPER) as *const usize) };
    }
    0
}

/// Pushes recalculated `MaxStatusValues` + `BaseLevelMaxStatusValues` directly to connected clients
/// via ARK's native `ClientSyncMaxStatusValues` (players) / `NetSyncMaxStatusValues` (tamed dinos)
/// RPCs, matching `UPrimalCharacterStatusComponent::ServerApplyLevelUp` (`0x57d4df..0x57d51b`).
fn push_max_status_rpc(sc: usize, is_player: bool) -> bool {
    static CLIENT_SYNC_FN: OnceLock<usize> = OnceLock::new();
    static NET_SYNC_FN: OnceLock<usize> = OnceLock::new();
    let (Some(max_vals), Some(base_vals)) =
        (read_f32_12(sc, "MaxStatusValues"), read_f32_12(sc, "BaseLevelMaxStatusValues"))
    else {
        return false;
    };
    let func = if is_player {
        *CLIENT_SYNC_FN.get_or_init(|| find_status_rpc(sc, "ClientSyncMaxStatusValues"))
    } else {
        *NET_SYNC_FN.get_or_init(|| find_status_rpc(sc, "NetSyncMaxStatusValues"))
    };
    if func < 0x10000 {
        return false;
    }
    let mut params = SyncMaxStatusParams {
        new_max: TArray { data: max_vals.as_ptr() as *mut f32, num: 12, max: 12 },
        new_base: TArray { data: base_vals.as_ptr() as *mut f32, num: 12, max: 12 },
    };
    unsafe {
        let vt = *(sc as *const *const usize);
        if vt.is_null() {
            return false;
        }
        let process: extern "C" fn(usize, usize, usize) = std::mem::transmute(*vt.add(SLOT_PROCESS_EVENT));
        process(sc, func, (&mut params as *mut SyncMaxStatusParams) as usize);
    }
    true
}

fn sync_replicated_status_arrays(sc: usize, is_player: bool, push_rpc: bool) {
    let _ = call_by_name(sc, "ServerSyncReplicatedValues");
    for (src_name, dst_name) in [
        ("MaxStatusValues", "ReplicatedGlobalMaxStatusValues"),
        ("BaseLevelMaxStatusValues", "ReplicatedBaseLevelMaxStatusValues"),
        ("CurrentStatusValues", "ReplicatedCurrentStatusValues"),
        ("CurrentStatusValues", "ReplicatedGlobalCurrentStatusValues"),
    ] {
        if let (Some(so), Some(do_)) = (reflect::offset(sc, src_name), reflect::offset(sc, dst_name)) {
            unsafe { std::ptr::copy_nonoverlapping((sc + so) as *const f32, (sc + do_) as *mut f32, 12) };
        }
    }
    if push_rpc {
        let _ = push_max_status_rpc(sc, is_player);
    }
}

fn rescale_character_stats(actor: usize, sc: usize, is_player: bool, is_tamed: bool) -> bool {
    let old_max = read_f32_12(sc, "MaxStatusValues");
    let old_cur = read_f32_12(sc, "CurrentStatusValues");
    if !rescale_all_stats(sc) {
        return false;
    }
    if let (Some(om), Some(oc), Some(nm), Some(cur_off)) = (
        old_max,
        old_cur,
        read_f32_12(sc, "MaxStatusValues"),
        reflect::offset(sc, "CurrentStatusValues"),
    ) {
        let cur_ptr = (sc + cur_off) as *mut f32;
        for idx in [0usize, 1, 3, 4, 5] {
            if om[idx] > 0.01 && nm[idx] > om[idx] + 0.001 {
                let ratio = (oc[idx] / om[idx]).clamp(0.0, 1.0);
                unsafe { *cur_ptr.add(idx) = nm[idx] * ratio };
            }
        }
        if is_player {
            unsafe { *cur_ptr.add(10) = nm[10] };
        }
    }
    // Only send ClientSyncMaxStatusValues / NetSyncMaxStatusValues RPCs for players and tamed dinos
    // (never flood the network with 27,000+ wild dino multicast RPCs).
    sync_replicated_status_arrays(sc, is_player, is_player || is_tamed);
    force_net_update(actor);
    true
}

fn sync_item_base_spoil_time(item: usize, global_spoil_mult: f32) {
    if global_spoil_mult <= 0.0 {
        return;
    }
    let Some(spoil_off) = reflect::offset(item, "SpoilingTime") else { return };
    let cls = unsafe { *((item + OBJ_CLASS) as *const usize) };
    if cls < 0x10000 {
        return;
    }
    let cdo = unsafe { *((cls + CLASS_CDO) as *const usize) };
    if cdo < 0x10000 {
        return;
    }
    let cdo_spoil = unsafe { *((cdo + spoil_off) as *const f32) };
    if cdo_spoil > 0.0 {
        unsafe { *((item + spoil_off) as *mut f32) = cdo_spoil * global_spoil_mult };
    }
}

fn fixup_inventory(inv: usize, world_time: f64, plan: &RetroPlan, retro: &mut RetroCounts) {
    if !unsafe { is_valid_uobj(inv) } {
        return;
    }
    for arr_name in ["InventoryItems", "EquippedItems"] {
        let Some(arr_off) = reflect::offset(inv, arr_name) else { continue };
        let data = unsafe { *((inv + arr_off) as *const *const usize) };
        let num = unsafe { *((inv + arr_off + 8) as *const i32) };
        if data.is_null() || num <= 0 || num > 10_000 {
            continue;
        }
        // Snapshot item pointers first because splitting stacks can reallocate InventoryItems.
        let items: Vec<usize> = (0..(num as usize))
            .map(|i| unsafe { *data.add(i) })
            .filter(|&it| unsafe { is_valid_uobj(it) })
            .collect();

        for item in items {
            let mut touched = false;
            if plan.do_spoil
                && let (Some(next_spoil), Some(last_spoil)) = (
                    reflect::get::<f64>(item, "NextSpoilingTime"),
                    reflect::get::<f64>(item, "LastSpoilingTime"),
                )
                && next_spoil > world_time
                && last_spoil > 0.01
            {
                let frac = ((next_spoil - world_time) / last_spoil).clamp(0.0, 1.0) as f32;
                sync_item_base_spoil_time(item, plan.global_spoil_mult);
                if recalc_spoiling_time(item, world_time, frac, inv) {
                    retro.spoil_items_recalced += 1;
                    touched = true;
                }
            }
            if plan.do_stacks
                && let (Some(qty), Some(new_max)) = (reflect::get::<i32>(item, "ItemQuantity"), get_max_item_quantity(item))
                && new_max >= 1
            {
                if arr_name == "InventoryItems" && qty > new_max {
                    let item_id = unsafe { std::ptr::read_unaligned((item + PRIMAL_ITEM_ID) as *const u64) };
                    if item_id != 0 {
                        let mut remaining = qty;
                        let mut guards = 0;
                        while remaining > new_max && guards < 64 {
                            let chunk = (remaining - new_max).min(new_max);
                            if !split_item_stack(inv, item_id, chunk) {
                                break;
                            }
                            remaining -= chunk;
                            retro.stacks_split += 1;
                            guards += 1;
                        }
                    }
                }
                retro.stacks_updated += 1;
                touched = true;
            }
            if touched {
                let _ = call_by_name(item, "UpdatedItem 0");
            }
        }
    }
}

pub fn run_actor_passes(actors: &[usize], world_time: f64, plan: &RetroPlan, retro: &mut RetroCounts) {
    for &a in actors {
        let is_player = reflect::is_a(a, "ShooterCharacter");
        let is_dino = !is_player && reflect::is_a(a, "PrimalDinoCharacter");

        if is_player || is_dino {
            let team = if is_dino { reflect::get::<i32>(a, "TargetingTeam").unwrap_or(0) } else { WILD_TEAM_MAX };
            let is_tamed = is_dino && team >= WILD_TEAM_MAX;

            if let Some(ratio) = plan.corpse_ratio
                && let Some(dest) = reflect::get::<f64>(a, "CorpseDestructionTime")
                && dest > world_time
            {
                let updated = world_time + ((dest - world_time) * (ratio as f64)).max(1.0);
                if reflect::set::<f64>(a, "CorpseDestructionTime", updated) {
                    force_net_update(a);
                    retro.corpses_rescaled += 1;
                }
            }

            let sc = reflect::get::<usize>(a, "MyCharacterStatusComponent").unwrap_or(0);
            if unsafe { is_valid_uobj(sc) } {
                if plan.do_rescale_stats
                    && (is_player || is_tamed || !plan.is_first)
                    && rescale_character_stats(a, sc, is_player, is_tamed)
                {
                    if is_player {
                        retro.players_rescaled += 1;
                    } else if is_tamed {
                        retro.tamed_dinos_rescaled += 1;
                    } else {
                        retro.wild_dinos_rescaled += 1;
                    }
                }
                if is_player {
                    if let Some(cap) = plan.max_xp_player
                        && reflect::set::<f32>(sc, "MaxExperiencePoints", cap as f32)
                    {
                        force_net_update(a);
                        retro.xp_caps_updated += 1;
                    }
                } else if is_tamed
                    && let Some(cap) = plan.max_xp_dino
                    && reflect::set::<f32>(sc, "MaxExperiencePoints", cap as f32)
                {
                    force_net_update(a);
                    retro.xp_caps_updated += 1;
                }
            }

            if is_tamed {
                if let Some((ratio, new_mult)) = plan.cuddle_ratio
                    && reflect::get_bool(a, "bIsBaby").unwrap_or(false)
                    && let Some(next_cuddle) = reflect::get::<f64>(a, "BabyNextCuddleTime")
                    && next_cuddle > world_time
                {
                    let rem = (next_cuddle - world_time) * (ratio as f64);
                    let max_rem = 28800.0 * (new_mult as f64);
                    let updated = world_time + rem.min(max_rem).max(1.0);
                    if reflect::set::<f64>(a, "BabyNextCuddleTime", updated) {
                        force_net_update(a);
                        retro.babies_rescaled += 1;
                    }
                }
                if let Some(ratio) = plan.mating_ratio
                    && let Some(next_mate) = reflect::get::<f64>(a, "NextAllowedMatingTime")
                    && next_mate > world_time
                {
                    let updated = world_time + ((next_mate - world_time) * (ratio as f64)).max(1.0);
                    if reflect::set::<f64>(a, "NextAllowedMatingTime", updated) {
                        force_net_update(a);
                        retro.mating_rescaled += 1;
                    }
                }
            }
        } else if reflect::is_a(a, "DroppedItem") {
            if let Some(ratio) = plan.spoil_ratio
                && let Some(item) = reflect::get::<usize>(a, "MyItem").filter(|&p| unsafe { is_valid_uobj(p) })
                && let (Some(next_s), Some(last_s)) = (
                    reflect::get::<f64>(item, "NextSpoilingTime"),
                    reflect::get::<f64>(item, "LastSpoilingTime"),
                )
                && next_s > world_time
                && last_s > 0.01
            {
                let new_rem = ((next_s - world_time) * (ratio as f64)).max(1.0);
                let new_last = (last_s * (ratio as f64)).max(1.0);
                let _ = reflect::set::<f64>(item, "LastSpoilingTime", new_last);
                let _ = reflect::set::<f64>(item, "NextSpoilingTime", world_time + new_rem);
                let _ = call_by_name(item, "UpdatedItem 0");
                retro.spoil_items_recalced += 1;
            }
            if let Some(ratio) = plan.decomp_ratio
                && let Some(dest) = reflect::get::<f64>(a, "DroppedItemDestructionTime")
                && dest > world_time
            {
                let new_rem = ((dest - world_time) * (ratio as f64)).max(1.0);
                let updated = world_time + new_rem;
                if reflect::set::<f64>(a, "DroppedItemDestructionTime", updated) {
                    let _ = call_by_name(a, &format!("SetLifeSpan {new_rem:.2}"));
                    force_net_update(a);
                    retro.dropped_items_rescaled += 1;
                }
            }
        } else if reflect::is_a(a, "PrimalStructureItemContainer") {
            if let Some(ratio) = plan.fuel_ratio
                && reflect::get_bool(a, "bHasFuel").unwrap_or(false)
                && let Some(fuel_t) = reflect::get::<f64>(a, "CurrentFuelTimeCache")
                && fuel_t > 0.01
            {
                let updated = (fuel_t * (ratio as f64)).max(1.0);
                if reflect::set::<f64>(a, "CurrentFuelTimeCache", updated) {
                    force_net_update(a);
                    retro.fuel_containers_rescaled += 1;
                }
            }
            if let Some(ratio) = plan.corpse_ratio.or(plan.decomp_ratio)
                && reflect::get::<f64>(a, "DeathCacheCreationTime").unwrap_or(0.0) > 0.0
                && let Some(dest) = reflect::get::<f64>(a, "NetDestructionTime")
                && dest > world_time
            {
                let updated = world_time + ((dest - world_time) * (ratio as f64)).max(1.0);
                if reflect::set::<f64>(a, "NetDestructionTime", updated) {
                    force_net_update(a);
                    retro.corpses_rescaled += 1;
                }
            }
        } else if let Some(ratio) = plan.dino_count_ratio
            && reflect::is_a(a, "NPCZoneManager")
            && let Some(min_off) = reflect::offset(a, "MinDesiredNumberOfNPC")
        {
            let ptr = (a + min_off + ZONE_USE_DESIRED_DELTA) as *mut i32;
            let cur_n = unsafe { *ptr };
            if cur_n > 0 {
                let next_n = ((cur_n as f32) * ratio).round().max(1.0) as i32;
                unsafe { *ptr = next_n };
                if let Some(max_n) = reflect::get::<i32>(a, "MaxNumberOfNPC")
                    && max_n > 0
                {
                    let next_max = ((max_n as f32) * ratio).round().max(1.0) as i32;
                    let _ = reflect::set::<i32>(a, "MaxNumberOfNPC", next_max);
                }
                retro.spawners_scaled += 1;
            }
        }

        if (plan.do_spoil || plan.do_stacks)
            && !(is_dino && reflect::get::<i32>(a, "TargetingTeam").unwrap_or(0) < WILD_TEAM_MAX)
            && let Some(inv) = reflect::get::<usize>(a, "MyInventoryComponent")
            && inv != 0
        {
            fixup_inventory(inv, world_time, plan, retro);
        }
    }
}

pub fn unlock_player_engrams(gs: usize, retro: &mut RetroCounts) {
    if gs == 0 {
        return;
    }
    let Some(pa_off) = reflect::offset(gs, "PlayerArray") else { return };
    let data = unsafe { *((gs + pa_off) as *const *const usize) };
    let num = unsafe { *((gs + pa_off + 8) as *const i32) };
    if data.is_null() || num <= 0 || num >= 512 {
        return;
    }
    for i in 0..(num as usize) {
        let ps = unsafe { *data.add(i) };
        let pc = reflect::get::<usize>(ps, "Owner").unwrap_or(0);
        if pc != 0 && call_by_name(pc, "GiveEngrams") {
            retro.engrams_unlocked += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_max_status_params_matches_ue4_two_tarray_abi_and_plan_detects_stat_changes() {
        assert_eq!(std::mem::size_of::<SyncMaxStatusParams>(), 32);
        assert_eq!(std::mem::offset_of!(SyncMaxStatusParams, new_max), 0);
        assert_eq!(std::mem::offset_of!(SyncMaxStatusParams, new_base), 16);

        let mut prev = BTreeMap::new();
        prev.insert("perlevelstatsmultiplier_dinotamed[7]".into(), "3.0".into());
        let mut cur = prev.clone();
        let unchanged = RetroPlan::build(Some(&prev), Some(&prev), &cur, &cur, None);
        assert!(!unchanged.do_rescale_stats);

        cur.insert("perlevelstatsmultiplier_dinotamed[7]".into(), "4.0".into());
        let tamed_changed = RetroPlan::build(Some(&prev), Some(&prev), &cur, &cur, None);
        assert!(tamed_changed.do_rescale_stats);

        let mut base_cur = prev.clone();
        base_cur.insert("playerbasestatmultipliers[7]".into(), "2.0".into());
        let base_changed = RetroPlan::build(Some(&prev), Some(&prev), &base_cur, &base_cur, None);
        assert!(base_changed.do_rescale_stats);
    }
}
