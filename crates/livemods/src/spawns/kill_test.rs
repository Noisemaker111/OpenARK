//! Testmap-only kill-to-replacement spawn latency profiler (`spawn-kill-test.req` -> `spawn-kill-test.json`).
use super::runtime::{
    SpawnState, ZM_LINKED_VOLUMES_OFF, ZM_NUM_SPAWNED_OFF, ZM_USE_DESIRED_OFF, ZM_USES_MANUAL_OFF,
    zone_is_enabled, zone_weight_and_touching_fast,
};
use ark_contracts::kv::{atomic_write_logged, json_quote};
use ark_contracts::paths::SPAWN_KILL_TEST_JSON;
use ark_server_abi::offsets::{
    APPLY_DAMAGE, APPLY_DAMAGE_PROLOGUE, VOL_OVERLAPPED_DINOS, WILD_TEAM_MAX, WORLD_TIME_SECONDS, prologue_ok,
};
use ark_server_abi::reflect;
use ark_server_abi::ue::{WeakPtr, read_tarray, weak_get};
use ark_server_abi::world::call_by_name;
use std::path::Path;
use std::time::Instant;

pub struct KillTest {
    zone_ptr: usize,
    zone_name: String,
    container: String,
    fast_mode: bool,
    method: &'static str,
    killed_species: String,
    killed_level: i32,
    desired: i32,
    count_before: i32,
    weight_before: f32,
    spawned_before: i32,
    started: Instant,
    started_world_time: f64,
    weight_dropped_ms: Option<f64>,
    count_after_kill: i32,
    weight_after_kill: f32,
    spawned_ms: Option<f64>,
    spawned_world_dt_s: Option<f64>,
    count_after_spawn: i32,
    pub done: bool,
    error: Option<String>,
}

fn can_call_apply_damage(st: &mut SpawnState) -> bool {
    *st.apply_damage_ok.get_or_insert_with(|| unsafe { prologue_ok(APPLY_DAMAGE, APPLY_DAMAGE_PROLOGUE) })
}

#[inline]
unsafe fn call_apply_damage(actor: usize, dmg: f32) {
    let f: extern "C" fn(usize, f32, usize, usize, usize, f32) = unsafe { std::mem::transmute(APPLY_DAMAGE) };
    f(actor, dmg, 0, 0, 0, 0.0);
}

fn find_live_wild_dino_in_zone(zone: usize) -> Option<(usize, String, i32)> {
    let (vdata_raw, vnum) = unsafe { read_tarray(zone + ZM_LINKED_VOLUMES_OFF) };
    if vdata_raw.is_null() {
        return None;
    }
    let vdata = vdata_raw as *const usize;
    for vi in 0..vnum {
        let vol = unsafe { *vdata.add(vi) };
        if vol < 0x10000 {
            continue;
        }
        let (odata_raw, onum) = unsafe { read_tarray(vol + VOL_OVERLAPPED_DINOS) };
        if odata_raw.is_null() {
            continue;
        }
        let odata = odata_raw as *const WeakPtr;
        for oi in 0..onum {
            let wp = unsafe { *odata.add(oi) };
            let ptr = weak_get(&wp);
            if ptr < 0x10000 {
                continue;
            }
            if reflect::get_bool(ptr, "bPendingKillPending").unwrap_or(false)
                || reflect::get_bool(ptr, "bIsDead").unwrap_or(false)
            {
                continue;
            }
            if reflect::get::<i32>(ptr, "TargetingTeam").unwrap_or(0) >= WILD_TEAM_MAX {
                continue;
            }
            if !reflect::get_fstring(ptr, "TamerString").unwrap_or_default().is_empty() {
                continue;
            }
            let species = reflect::get_fstring(ptr, "DescriptiveName")
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| reflect::class_name(ptr));
            let level = reflect::get::<usize>(ptr, "MyCharacterStatusComponent")
                .filter(|&sc| sc >= 0x10000)
                .map(|sc| {
                    let b = reflect::get::<i32>(sc, "BaseCharacterLevel").unwrap_or(1);
                    let e = reflect::get::<u16>(sc, "ExtraCharacterLevel").unwrap_or(0) as i32;
                    (b + e).max(1)
                })
                .unwrap_or(1);
            return Some((ptr, species, level));
        }
    }
    None
}

pub fn start_kill_test(st: &mut SpawnState, world: usize, spec: &str, dir: &Path) {
    let world_time = unsafe { *((world + WORLD_TIME_SECONDS) as *const f64) };
    let parts: Vec<&str> = spec.trim().split_whitespace().collect();
    let method = if parts.first().copied() == Some("destroy") { "destroy" } else { "die" };
    let filter = parts.get(1).copied().unwrap_or("");
    let enabled_spec = st.enabled_spec;

    let mut best: Option<(usize, i32, i32, f32)> = None;
    for zm in &st.zones {
        let z = zm.ptr;
        let enabled = unsafe { zone_is_enabled(z, enabled_spec) };
        let manual = unsafe { *((z + ZM_USES_MANUAL_OFF) as *const u8) } != 0;
        let desired = unsafe { *((z + ZM_USE_DESIRED_OFF) as *const i32) };
        if !enabled || manual || desired <= 1 {
            continue;
        }
        if !filter.is_empty()
            && !zm.name.to_ascii_lowercase().contains(&filter.to_ascii_lowercase())
            && !zm.container.to_ascii_lowercase().contains(&filter.to_ascii_lowercase())
        {
            continue;
        }
        let (weight, touching) = zone_weight_and_touching_fast(z);
        if touching > 0 && touching <= desired {
            let score = desired - touching;
            if best.is_none_or(|(_, b_score, _, _)| score < b_score) && find_live_wild_dino_in_zone(z).is_some() {
                best = Some((z, score, touching, weight));
                if score == 0 {
                    break;
                }
            }
        }
    }

    let Some((z, _, count_before, weight_before)) = best else {
        atomic_write_logged(
            "livemods",
            &dir.join(SPAWN_KILL_TEST_JSON),
            "{\"error\":\"no suitable full/near-full zone with a live wild dino found\"}\n",
        );
        return;
    };
    let Some((dino, species, level)) = find_live_wild_dino_in_zone(z) else {
        atomic_write_logged(
            "livemods",
            &dir.join(SPAWN_KILL_TEST_JSON),
            "{\"error\":\"live wild dino vanished before kill\"}\n",
        );
        return;
    };

    let desired = unsafe { *((z + ZM_USE_DESIRED_OFF) as *const i32) };
    let spawned_before = unsafe { *((z + ZM_NUM_SPAWNED_OFF) as *const i32) };
    let (zname, zcont) = st
        .zone_idx
        .get(&z)
        .and_then(|&i| st.zones.get(i))
        .map(|m| (m.name.clone(), m.container.clone()))
        .unwrap_or_default();

    let started = Instant::now();
    if method == "die" && can_call_apply_damage(st) {
        unsafe { call_apply_damage(dino, 1_000_000.0) };
    } else {
        let _ = call_by_name(dino, "K2_DestroyActor");
    }

    let (w_after, c_after) = zone_weight_and_touching_fast(z);
    let dropped_immediately = (c_after < count_before || w_after < weight_before - 0.01)
        .then(|| started.elapsed().as_secs_f64() * 1000.0);

    let kt = KillTest {
        zone_ptr: z,
        zone_name: zname.clone(),
        container: zcont,
        fast_mode: st.fast_enabled,
        method,
        killed_species: species.clone(),
        killed_level: level,
        desired,
        count_before,
        weight_before,
        spawned_before,
        started,
        started_world_time: world_time,
        weight_dropped_ms: dropped_immediately,
        count_after_kill: c_after,
        weight_after_kill: w_after,
        spawned_ms: None,
        spawned_world_dt_s: None,
        count_after_spawn: c_after,
        done: false,
        error: None,
    };
    eprintln!(
        "livemods/spawns: kill test started ({method}) on {zname}: killed {species} Lv{level}, count {count_before}->{c_after}/{desired} (fast={})",
        st.fast_enabled
    );
    write_kill_test(&kt, dir);
    st.kill_test = Some(kt);
}

pub fn poll_kill_test(st: &mut SpawnState, world: usize, dir: &Path) {
    let Some(kt) = st.kill_test.as_mut() else { return };
    if kt.done {
        return;
    }
    let z = kt.zone_ptr;
    let elapsed_ms = kt.started.elapsed().as_secs_f64() * 1000.0;
    let world_time = unsafe { *((world + WORLD_TIME_SECONDS) as *const f64) };
    let (w_now, c_now) = zone_weight_and_touching_fast(z);
    let spawned_now = unsafe { *((z + ZM_NUM_SPAWNED_OFF) as *const i32) };

    let mut changed = false;
    if kt.weight_dropped_ms.is_none() && (c_now < kt.count_before || w_now < kt.weight_before - 0.01) {
        kt.weight_dropped_ms = Some(elapsed_ms);
        kt.count_after_kill = c_now;
        kt.weight_after_kill = w_now;
        changed = true;
    }
    if spawned_now > kt.spawned_before {
        kt.spawned_ms = Some(elapsed_ms);
        kt.spawned_world_dt_s = Some(world_time - kt.started_world_time);
        kt.count_after_spawn = c_now;
        kt.done = true;
        changed = true;
        eprintln!(
            "livemods/spawns: kill test DONE on {}: weight_drop={:?} ms, replacement_spawn={:.1} ms (world_dt={:.2} s, fast={})",
            kt.zone_name,
            kt.weight_dropped_ms,
            elapsed_ms,
            world_time - kt.started_world_time,
            kt.fast_mode
        );
    } else if elapsed_ms > 300_000.0 {
        kt.done = true;
        kt.error = Some("timeout after 300 s waiting for replacement spawn".into());
        changed = true;
    }
    if changed {
        write_kill_test(kt, dir);
    }
}

fn write_kill_test(kt: &KillTest, dir: &Path) {
    let wdrop = kt.weight_dropped_ms.map(|v| format!("{v:.2}")).unwrap_or_else(|| "null".into());
    let spms = kt.spawned_ms.map(|v| format!("{v:.2}")).unwrap_or_else(|| "null".into());
    let wdt = kt.spawned_world_dt_s.map(|v| format!("{v:.3}")).unwrap_or_else(|| "null".into());
    let err = kt.error.as_deref().map(json_quote).unwrap_or_else(|| "null".into());
    let elapsed = kt.started.elapsed().as_secs_f64() * 1000.0;
    let body = format!(
        "{{\"done\":{},\"fast_mode\":{},\"method\":{},\"zone\":{},\"container\":{},\"killed_species\":{},\"killed_level\":{},\"desired\":{},\"count_before\":{},\"weight_before\":{:.2},\"count_after_kill\":{},\"weight_after_kill\":{:.2},\"count_after_spawn\":{},\"weight_dropped_ms\":{wdrop},\"replacement_spawn_ms\":{spms},\"world_dt_s\":{wdt},\"elapsed_ms\":{elapsed:.2},\"error\":{err}}}\n",
        kt.done,
        kt.fast_mode,
        json_quote(kt.method),
        json_quote(&kt.zone_name),
        json_quote(&kt.container),
        json_quote(&kt.killed_species),
        kt.killed_level,
        kt.desired,
        kt.count_before,
        kt.weight_before,
        kt.count_after_kill,
        kt.weight_after_kill,
        kt.count_after_spawn,
    );
    atomic_write_logged("livemods", &dir.join(SPAWN_KILL_TEST_JSON), &body);
}
