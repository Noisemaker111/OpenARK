//! Diagnostic snapshot writer (`spawn-diag.json`) reporting per-zone spawn timers and replacement samples.
use super::runtime::{
    SpawnState, ZM_CLOSE_STRUCT_DIST_OFF, ZM_DYN_MAX_ITERS_OFF, ZM_FORCE_RESPAWN_OFF, ZM_FULL_MAX_ITERS_OFF,
    ZM_INC_INTERVAL_MAX_OFF, ZM_INC_INTERVAL_OFF, ZM_LAST_INC_TIME_OFF, ZM_MAX_WORLD_TIME_FULL_OFF,
    ZM_MIN_PLAYER_DIST_OFF, ZM_MIN_STRUCT_DIST_OFF, ZM_MIN_TAME_DIST_OFF, ZM_NEXT_INC_INTERVAL_OFF,
    ZM_NUM_FAILURES_OFF, ZM_NUM_SPAWNED_OFF, ZM_TRIED_FULL_OFF, ZM_USE_DESIRED_OFF, ZM_USES_MANUAL_OFF,
    players_online_count, zone_is_enabled, zone_weight_and_touching_fast,
};
use ark_contracts::kv::{atomic_write_logged, json_quote, now_unix_s};
use ark_contracts::paths::SPAWN_DIAG_JSON;
use ark_server_abi::offsets::{WORLD_AUTH_GAME_MODE, WORLD_GAME_STATE, WORLD_LOADED_AT_TIME, WORLD_TIME_SECONDS};
use ark_server_abi::reflect;
use std::path::Path;

pub fn write_diag(st: &mut SpawnState, world: usize, dir: &Path) {
    let world_time = unsafe { *((world + WORLD_TIME_SECONDS) as *const f64) };
    let loaded_at = unsafe { *((world + WORLD_LOADED_AT_TIME) as *const f64) };
    let gs = unsafe { *((world + WORLD_GAME_STATE) as *const usize) };
    let gm = unsafe { *((world + WORLD_AUTH_GAME_MODE) as *const usize) };
    let day_num = if gs >= 0x10000 { reflect::get::<i32>(gs, "DayNumber").unwrap_or(-1) } else { -1 };
    let day_time = if gs >= 0x10000 { reflect::get::<f32>(gs, "DayTime").unwrap_or(0.0) } else { 0.0 };
    let dino_mult = if gm >= 0x10000 { reflect::get::<f32>(gm, "DinoCountMultiplier").unwrap_or(1.0) } else { 1.0 };
    let players_on = players_online_count(st, world);
    let enabled_spec = st.enabled_spec;

    let mut out = String::with_capacity(64 * 1024);
    out.push_str("{\n");
    out.push_str(&format!("  \"generated_at\": {},\n", now_unix_s()));
    out.push_str(&format!("  \"fast_enabled\": {},\n", st.fast_enabled));
    out.push_str(&format!(
        "  \"player_dist_cap\": {},\n",
        st.player_dist_cap.map(|v| format!("{v:.1}")).unwrap_or_else(|| "null".into())
    ));
    out.push_str(&format!("  \"world_time_s\": {world_time:.2},\n"));
    out.push_str(&format!("  \"world_time_h\": {:.4},\n", world_time / 3600.0));
    out.push_str(&format!("  \"loaded_at_time_s\": {loaded_at:.2},\n"));
    out.push_str(&format!("  \"day_number\": {day_num},\n"));
    out.push_str(&format!("  \"day_time\": {day_time:.2},\n"));
    out.push_str(&format!("  \"dino_count_multiplier\": {dino_mult:.3},\n"));
    out.push_str(&format!("  \"players_online\": {players_on},\n"));
    out.push_str(&format!("  \"total_fast_calls\": {},\n", st.total_fast_calls));
    out.push_str(&format!("  \"total_fast_spawns\": {},\n", st.total_fast_spawns));
    out.push_str(&format!("  \"last_scan_us\": {},\n", st.last_scan_us));
    out.push_str(&format!("  \"max_tick_us\": {},\n", st.max_tick_us));

    out.push_str("  \"zones\": [\n");
    for (i, zm) in st.zones.iter().enumerate() {
        let z = zm.ptr;
        let comma = if i + 1 < st.zones.len() { "," } else { "" };
        let enabled = unsafe { zone_is_enabled(z, enabled_spec) };
        let manual = unsafe { *((z + ZM_USES_MANUAL_OFF) as *const u8) } != 0;
        let min_des = reflect::get::<i32>(z, "MinDesiredNumberOfNPC").unwrap_or(0);
        let des_mult = reflect::get::<f32>(z, "DesiredNumberOfNPCMultiplier").unwrap_or(1.0);
        let max_npc = reflect::get::<i32>(z, "MaxNumberOfNPC").unwrap_or(0);
        let use_des = unsafe { *((z + ZM_USE_DESIRED_OFF) as *const i32) };
        let max_wt_full = unsafe { *((z + ZM_MAX_WORLD_TIME_FULL_OFF) as *const f32) };
        let min_pdist = unsafe { *((z + ZM_MIN_PLAYER_DIST_OFF) as *const f32) };
        let min_tdist = unsafe { *((z + ZM_MIN_TAME_DIST_OFF) as *const f32) };
        let min_sdist = unsafe { *((z + ZM_MIN_STRUCT_DIST_OFF) as *const f32) };
        let close_sdist = unsafe { *((z + ZM_CLOSE_STRUCT_DIST_OFF) as *const f32) };
        let inc_int = unsafe { *((z + ZM_INC_INTERVAL_OFF) as *const f32) };
        let inc_max = unsafe { *((z + ZM_INC_INTERVAL_MAX_OFF) as *const f32) };
        let next_int = unsafe { *((z + ZM_NEXT_INC_INTERVAL_OFF) as *const f32) };
        let full_iters = unsafe { *((z + ZM_FULL_MAX_ITERS_OFF) as *const i32) };
        let dyn_iters = unsafe { *((z + ZM_DYN_MAX_ITERS_OFF) as *const i32) };
        let num_spawned = unsafe { *((z + ZM_NUM_SPAWNED_OFF) as *const i32) };
        let num_fail = unsafe { *((z + ZM_NUM_FAILURES_OFF) as *const i32) };
        let last_inc = unsafe { *((z + ZM_LAST_INC_TIME_OFF) as *const f64) };
        let force_resp = unsafe { *((z + ZM_FORCE_RESPAWN_OFF) as *const u8) } != 0;
        let tried_full = unsafe { *((z + ZM_TRIED_FULL_OFF) as *const u8) } != 0;
        let (weight, touching) = zone_weight_and_touching_fast(z);

        out.push_str(&format!(
            "    {{\"name\":{},\"container\":{},\"enabled\":{enabled},\"manual\":{manual},\"touching\":{touching},\"weight\":{weight:.2},\"desired\":{use_des},\"min_desired\":{min_des},\"des_mult\":{des_mult:.3},\"max_npc\":{max_npc},\"max_world_time_full\":{max_wt_full:.1},\"inc_interval\":{inc_int:.1},\"inc_interval_max\":{inc_max:.1},\"next_inc_interval\":{next_int:.1},\"orig_inc_interval\":{:.1},\"orig_inc_interval_max\":{:.1},\"full_max_iters\":{full_iters},\"dyn_max_iters\":{dyn_iters},\"orig_dyn_max_iters\":{},\"min_player_dist\":{min_pdist:.0},\"orig_min_player_dist\":{:.0},\"min_tame_dist\":{min_tdist:.0},\"min_struct_dist\":{min_sdist:.0},\"close_struct_dist\":{close_sdist:.0},\"last_inc_time\":{last_inc:.2},\"force_respawn\":{force_resp},\"tried_full\":{tried_full},\"num_spawned\":{num_spawned},\"num_failures\":{num_fail},\"fail_streak\":{}}}{comma}\n",
            json_quote(&zm.name),
            json_quote(&zm.container),
            zm.orig.inc_interval,
            zm.orig.inc_interval_max,
            zm.orig.dyn_max_iters,
            zm.orig.min_player_dist,
            zm.fail_streak,
        ));
    }
    out.push_str("  ],\n");

    out.push_str("  \"replace_samples\": [\n");
    for (i, s) in st.samples.iter().enumerate() {
        let comma = if i + 1 < st.samples.len() { "," } else { "" };
        out.push_str(&format!(
            "    {{\"ts\":{},\"zone\":{},\"container\":{},\"fast_mode\":{},\"wall_ms\":{:.2},\"world_dt_s\":{:.3},\"count_at_drop\":{},\"count_after\":{},\"desired\":{},\"spawns_added\":{},\"world_time\":{:.2}}}{comma}\n",
            s.ts_unix,
            json_quote(&s.zone),
            json_quote(&s.container),
            s.fast_mode,
            s.wall_ms,
            s.world_dt_s,
            s.count_at_drop,
            s.count_after,
            s.desired,
            s.spawns_added,
            s.world_time,
        ));
    }
    out.push_str("  ]\n}\n");

    atomic_write_logged("livemods", &dir.join(SPAWN_DIAG_JSON), &out);
}
