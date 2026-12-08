//! Diagnostic snapshot serializer (`live-diag.json`) reporting live settings and sampled world actors.
use super::retro::{get_max_item_quantity, read_f32_12, read_u8_12};
use ark_contracts::kv::{atomic_write_logged, json_escape};
use ark_contracts::paths::LIVE_DIAG_JSON;
use ark_server_abi::offsets::{WILD_TEAM_MAX, ZONE_USE_DESIRED_DELTA};
use ark_server_abi::reflect;
use ark_server_abi::ue::is_valid_uobj;
use std::path::Path;

pub fn write_diag_snapshot(dir: &Path, gm: usize, gs: usize, ws: usize, world_time: f64, actors: &[usize]) {
    let mut players_json = Vec::new();
    let mut tames_json = Vec::new();
    let mut wild_sample_json = Vec::new();
    let mut sample_items_json = Vec::new();
    let mut dropped_json = Vec::new();
    let mut fuel_json = Vec::new();
    let mut spawner_desired_sum: i64 = 0;
    let mut spawner_count: usize = 0;

    let fmt_f = |arr: Option<[f32; 12]>| -> String {
        match arr {
            Some(v) => format!("[{}]", v.iter().map(|x| format!("{x:.2}")).collect::<Vec<_>>().join(",")),
            None => "null".into(),
        }
    };
    let fmt_u = |arr: Option<[u8; 12]>| -> String {
        match arr {
            Some(v) => format!("[{}]", v.iter().map(|x| x.to_string()).collect::<Vec<_>>().join(",")),
            None => "null".into(),
        }
    };

    for &a in actors {
        let is_player = reflect::is_a(a, "ShooterCharacter");
        let is_dino = !is_player && reflect::is_a(a, "PrimalDinoCharacter");
        if is_player {
            let pname = reflect::get_fstring(a, "PlayerName").unwrap_or_default();
            let sc = reflect::get::<usize>(a, "MyCharacterStatusComponent").unwrap_or(0);
            let maxs = if sc != 0 { read_f32_12(sc, "MaxStatusValues") } else { None };
            let curs = if sc != 0 { read_f32_12(sc, "CurrentStatusValues") } else { None };
            let pts = if sc != 0 { read_u8_12(sc, "NumberOfLevelUpPointsApplied") } else { None };
            let max_xp = if sc != 0 { reflect::get::<f32>(sc, "MaxExperiencePoints").unwrap_or(0.0) } else { 0.0 };
            players_json.push(format!(
                "{{\"name\":\"{}\",\"max\":{},\"cur\":{},\"pts\":{},\"max_xp\":{max_xp:.1}}}",
                json_escape(&pname),
                fmt_f(maxs),
                fmt_f(curs),
                fmt_u(pts),
            ));
        } else if is_dino {
            let team = reflect::get::<i32>(a, "TargetingTeam").unwrap_or(0);
            let cname = reflect::class_name(a);
            let sc = reflect::get::<usize>(a, "MyCharacterStatusComponent").unwrap_or(0);
            if team >= WILD_TEAM_MAX {
                let maxs = if sc != 0 { read_f32_12(sc, "MaxStatusValues") } else { None };
                let pts_w = if sc != 0 { read_u8_12(sc, "NumberOfLevelUpPointsApplied") } else { None };
                let pts_t = if sc != 0 { read_u8_12(sc, "NumberOfLevelUpPointsAppliedTamed") } else { None };
                let imprint = if sc != 0 { reflect::get::<f32>(sc, "DinoImprintingQuality").unwrap_or(0.0) } else { 0.0 };
                let max_xp = if sc != 0 { reflect::get::<f32>(sc, "MaxExperiencePoints").unwrap_or(0.0) } else { 0.0 };
                let is_baby = reflect::get_bool(a, "bIsBaby").unwrap_or(false);
                let baby_age = reflect::get::<f32>(a, "BabyAge").unwrap_or(1.0);
                let next_cuddle = reflect::get::<f64>(a, "BabyNextCuddleTime").unwrap_or(0.0);
                let cuddle_rem = if next_cuddle > world_time { next_cuddle - world_time } else { 0.0 };
                let next_mate = reflect::get::<f64>(a, "NextAllowedMatingTime").unwrap_or(0.0);
                let mate_rem = if next_mate > world_time { next_mate - world_time } else { 0.0 };
                tames_json.push(format!(
                    "{{\"class\":\"{}\",\"max\":{},\"pts_wild\":{},\"pts_tamed\":{},\"imprint\":{imprint:.3},\"max_xp\":{max_xp:.1},\"is_baby\":{is_baby},\"baby_age\":{baby_age:.4},\"cuddle_rem_s\":{cuddle_rem:.1},\"mating_rem_s\":{mate_rem:.1}}}",
                    json_escape(&cname),
                    fmt_f(maxs),
                    fmt_u(pts_w),
                    fmt_u(pts_t),
                ));
            } else if wild_sample_json.len() < 8 {
                let maxs = if sc != 0 { read_f32_12(sc, "MaxStatusValues") } else { None };
                let pts_w = if sc != 0 { read_u8_12(sc, "NumberOfLevelUpPointsApplied") } else { None };
                if let Some(p) = pts_w
                    && p.iter().any(|&v| v > 0)
                {
                    wild_sample_json.push(format!(
                        "{{\"class\":\"{}\",\"max\":{},\"pts_wild\":{}}}",
                        json_escape(&cname),
                        fmt_f(maxs),
                        fmt_u(pts_w),
                    ));
                }
            }
        } else if reflect::is_a(a, "NPCZoneManager") {
            if let Some(min_off) = reflect::offset(a, "MinDesiredNumberOfNPC") {
                let cur_n = unsafe { *((a + min_off + ZONE_USE_DESIRED_DELTA) as *const i32) };
                if cur_n > 0 {
                    spawner_desired_sum += cur_n as i64;
                    spawner_count += 1;
                }
            }
        } else if reflect::is_a(a, "DroppedItem") && dropped_json.len() < 8 {
            let dest = reflect::get::<f64>(a, "DroppedItemDestructionTime").unwrap_or(0.0);
            let rem = if dest > world_time { dest - world_time } else { 0.0 };
            dropped_json.push(format!("{{\"decomp_rem_s\":{rem:.1}}}"));
        } else if reflect::is_a(a, "PrimalStructureItemContainer") && fuel_json.len() < 8 {
            if reflect::get_bool(a, "bHasFuel").unwrap_or(false) {
                let cache_t = reflect::get::<f64>(a, "CurrentFuelTimeCache").unwrap_or(0.0);
                if cache_t > 0.0 {
                    fuel_json.push(format!("{{\"fuel_cache_s\":{cache_t:.1}}}"));
                }
            }
        }

        if sample_items_json.len() < 24
            && !(is_dino && reflect::get::<i32>(a, "TargetingTeam").unwrap_or(0) < WILD_TEAM_MAX)
            && let Some(inv) = reflect::get::<usize>(a, "MyInventoryComponent").filter(|&p| unsafe { is_valid_uobj(p) })
            && let Some(arr_off) = reflect::offset(inv, "InventoryItems")
        {
            let data = unsafe { *((inv + arr_off) as *const *const usize) };
            let num = unsafe { *((inv + arr_off + 8) as *const i32) };
            if !data.is_null() && num > 0 && num < 5000 {
                for i in 0..(num as usize) {
                    if sample_items_json.len() >= 24 {
                        break;
                    }
                    let it = unsafe { *data.add(i) };
                    if !unsafe { is_valid_uobj(it) } {
                        continue;
                    }
                    let iname = reflect::class_name(it);
                    let qty = reflect::get::<i32>(it, "ItemQuantity").unwrap_or(0);
                    let max_q = get_max_item_quantity(it).unwrap_or(0);
                    let next_s = reflect::get::<f64>(it, "NextSpoilingTime").unwrap_or(0.0);
                    let last_s = reflect::get::<f64>(it, "LastSpoilingTime").unwrap_or(0.0);
                    if max_q > 1 || next_s > world_time {
                        let rem = if next_s > world_time { next_s - world_time } else { 0.0 };
                        sample_items_json.push(format!(
                            "{{\"class\":\"{}\",\"qty\":{qty},\"max_qty\":{max_q},\"spoil_rem_s\":{rem:.1},\"spoil_dur_s\":{last_s:.1}}}",
                            json_escape(&iname),
                        ));
                    }
                }
            }
        }
    }

    let gm_stack = reflect::get::<f32>(gm, "ItemStackSizeMultiplier").unwrap_or(0.0);
    let gs_stack = if gs != 0 { reflect::get::<f32>(gs, "ItemStackSizeMultiplier").unwrap_or(0.0) } else { 0.0 };
    let gs_crosshair = if gs != 0 { reflect::get_bool(gs, "bServerCrosshair").unwrap_or(false) } else { false };
    let gs_flyer_spd = if gs != 0 { reflect::get_bool(gs, "bAllowFlyerSpeedLeveling").unwrap_or(false) } else { false };
    let gs_spoil = if gs != 0 { reflect::get::<f32>(gs, "GlobalSpoilingTimeMultiplier").unwrap_or(0.0) } else { 0.0 };
    let gs_hatch = if gs != 0 { reflect::get::<f32>(gs, "EggHatchSpeedMultiplier").unwrap_or(0.0) } else { 0.0 };
    let gs_pickup = if gs != 0 { reflect::get_bool(gs, "bAlwaysAllowStructurePickup").unwrap_or(false) } else { false };
    let gs_map_pin = if gs != 0 { reflect::get_bool(gs, "bMapPlayerLocation").unwrap_or(false) } else { false };
    let gs_third = if gs != 0 { reflect::get_bool(gs, "bAllowThirdPersonPlayer").unwrap_or(false) } else { false };
    let gs_cave = if gs != 0 { reflect::get_bool(gs, "bAllowCaveBuildingPvE").unwrap_or(false) } else { false };
    let gs_nocoll = if gs != 0 { reflect::get_bool(gs, "bDisableStructurePlacementCollision").unwrap_or(false) } else { false };
    let ws_day = if ws != 0 { reflect::get::<f32>(ws, "DayTimeSpeedScale").unwrap_or(0.0) } else { 0.0 };
    let gs_day = if gs != 0 { reflect::get::<f32>(gs, "DayTimeSpeedScale").unwrap_or(0.0) } else { 0.0 };

    let json = format!(
        "{{\"world_time\":{world_time:.1},\"gm_stack_mult\":{gm_stack:.2},\"gs_stack_mult\":{gs_stack:.2},\"gs_crosshair\":{gs_crosshair},\"gs_flyer_speed\":{gs_flyer_spd},\"gs_spoil_mult\":{gs_spoil:.2},\"gs_hatch_mult\":{gs_hatch:.2},\"gs_pickup\":{gs_pickup},\"gs_map_pin\":{gs_map_pin},\"gs_third_person\":{gs_third},\"gs_cave_pve\":{gs_cave},\"gs_no_collision\":{gs_nocoll},\"ws_day_scale\":{ws_day:.2},\"gs_day_scale\":{gs_day:.2},\"spawner_count\":{spawner_count},\"spawner_desired_sum\":{spawner_desired_sum},\"players\":[{}],\"tames\":[{}],\"wild_sample\":[{}],\"items\":[{}],\"dropped\":[{}],\"fuel\":[{}]}}\n",
        players_json.join(","),
        tames_json.join(","),
        wild_sample_json.join(","),
        sample_items_json.join(","),
        dropped_json.join(","),
        fuel_json.join(","),
    );
    atomic_write_logged("livemods", &dir.join(LIVE_DIAG_JSON), &json);
}
