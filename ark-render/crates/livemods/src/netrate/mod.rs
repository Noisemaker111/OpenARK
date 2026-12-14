//! High-rate nearby replication and animated dedicated-server hitboxes (`net-rate.kv`).
#[cfg(target_os = "linux")]
pub(crate) mod anim;
mod plan;
#[cfg(target_os = "linux")]
mod telemetry;

pub use plan::{
    AnimFlags, AnimPlan, DEFAULT_NEAR_HZ, DEFAULT_RADIUS_CM, DEFAULT_RATE_BPS, Knobs, RatePlan, parse_knobs,
    plan_anim, plan_rates,
};

#[cfg(target_os = "linux")]
pub use live::{NetrateTelemetry, telemetry_snapshot, tick};

#[cfg(target_os = "linux")]
mod live {
    use super::anim::{
        apply_anim_enable, apply_anim_restore, check_rel_time_prologue, check_tick_fn_prologue, nearby_characters,
        read_anim_flags,
    };
    use super::plan::{AnimFlags, Knobs, parse_knobs, plan_anim, plan_rates};
    use super::telemetry::{TelemetryInput, write_sample};
    use crate::players;
    use ark_contracts::paths::NET_RATE_KV;
    use ark_server_abi::offsets::{
        MESH_LAST_GAMEPLAY_RELEVANT_TIME_9A8, TICK_BIT_ENABLED, TICK_BIT_REGISTERED, WORLD_TIME_SECONDS, read_tick_flags,
    };
    use ark_server_abi::reflect;
    use ark_server_abi::ue::{WeakPtr, weak_get, weak_of};
    use ark_server_abi::watch::Changed;
    use ark_server_abi::world::{actor_location_arr, game_world};
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::path::Path;
    use std::time::Instant;

    #[derive(Clone, Copy, Debug, Default)]
    pub struct NetrateTelemetry {
        pub synced_targets: u32,
        pub animated_targets: u32,
        pub last_tick_ms: f64,
    }

    #[derive(Default)]
    struct State {
        knobs: Knobs,
        last_log: Option<Instant>,
        log_raised: usize,
        log_reenforced: usize,
        log_restored: usize,
        saved_driver_rates: Option<(i32, i32)>,
        saved_conn_speeds: HashMap<usize, i32>,
        raised: HashMap<usize, f32>,
        animated: HashMap<usize, AnimFlags>,
        weak: HashMap<usize, WeakPtr>,
        last_bone_local: HashMap<usize, [f32; 3]>,
        logged_params: bool,
        tick_fn_ok: Option<bool>,
        rel_time_ok: Option<bool>,
        last_tick_ms: f64,
    }

    /// O(1) snapshot of high-rate netrate target counts and pass cost for live server telemetry.
    pub fn telemetry_snapshot() -> NetrateTelemetry {
        STATE.with(|s| {
            let Ok(st) = s.try_borrow() else {
                return NetrateTelemetry::default();
            };
            NetrateTelemetry {
                synced_targets: st.raised.len() as u32,
                animated_targets: st.animated.len() as u32,
                last_tick_ms: st.last_tick_ms,
            }
        })
    }

    thread_local! {
        static STATE: RefCell<State> = RefCell::new(State::default());
    }

    fn set_hz(c: usize, hz: f32) {
        if let Some(o) = reflect::offset(c, "NetUpdateFrequency") {
            unsafe { *((c + o) as *mut f32) = hz };
        }
    }

    pub fn tick(dir: &Path, gm: usize, ch: &Changed) {
        if ch.has(NET_RATE_KV) {
            let loaded = std::fs::read_to_string(dir.join(NET_RATE_KV));
            STATE.with(|s| {
                s.borrow_mut().knobs = match loaded {
                    Ok(t) => parse_knobs(&t),
                    Err(_) => Knobs::default(),
                };
            });
        }

        let (knobs, nothing_tracked) = STATE.with(|s| {
            let st = s.borrow();
            (
                st.knobs,
                st.raised.is_empty()
                    && st.animated.is_empty()
                    && st.saved_driver_rates.is_none()
                    && st.saved_conn_speeds.is_empty(),
            )
        });
        if knobs.rate.is_none() && knobs.near_hz.is_none() && !knobs.near_anim && !knobs.log && nothing_tracked {
            STATE.with(|s| s.borrow_mut().last_tick_ms = 0.0);
            return;
        }

        let t0 = Instant::now();
        let world = game_world();
        if world == 0 {
            return;
        }

        let mut conns = Vec::new();
        if let Some(driver) = reflect::get::<usize>(world, "NetDriver").filter(|&d| d != 0) {
            let o_mcr = reflect::offset(driver, "MaxClientRate");
            let o_micr = reflect::offset(driver, "MaxInternetClientRate");
            if let Some(rate) = knobs.rate {
                STATE.with(|s| {
                    let mut st = s.borrow_mut();
                    if st.saved_driver_rates.is_none()
                        && let (Some(o1), Some(o2)) = (o_mcr, o_micr)
                    {
                        st.saved_driver_rates = Some(unsafe {
                            (*((driver + o1) as *const i32), *((driver + o2) as *const i32))
                        });
                    }
                });
                for o in [o_mcr, o_micr].into_iter().flatten() {
                    unsafe { *((driver + o) as *mut i32) = rate };
                }
            } else {
                let restore = STATE.with(|s| s.borrow_mut().saved_driver_rates.take());
                if let (Some((r1, r2)), Some(o1), Some(o2)) = (restore, o_mcr, o_micr) {
                    unsafe {
                        *((driver + o1) as *mut i32) = r1;
                        *((driver + o2) as *mut i32) = r2;
                    }
                }
            }
            if let Some((data, n)) = reflect::offset(driver, "ClientConnections")
                .map(|o| unsafe { (*((driver + o) as *const usize), *((driver + o + 8) as *const i32)) })
            {
                let mut live_conns = Vec::new();
                for i in 0..n.clamp(0, 256) as usize {
                    let c = unsafe { *((data + i * 8) as *const usize) };
                    if c == 0 {
                        continue;
                    }
                    live_conns.push(c);
                    if let Some(o) = reflect::offset(c, "CurrentNetSpeed") {
                        if let Some(rate) = knobs.rate {
                            STATE.with(|s| {
                                s.borrow_mut()
                                    .saved_conn_speeds
                                    .entry(c)
                                    .or_insert_with(|| unsafe { *((c + o) as *const i32) });
                            });
                            unsafe { *((c + o) as *mut i32) = rate };
                        } else if let Some(orig) = STATE.with(|s| s.borrow_mut().saved_conn_speeds.remove(&c)) {
                            unsafe { *((c + o) as *mut i32) = orig };
                        }
                    }
                    conns.push(reflect::get::<i32>(c, "CurrentNetSpeed").unwrap_or(-1));
                }
                STATE.with(|s| {
                    let mut st = s.borrow_mut();
                    if knobs.rate.is_none() {
                        st.saved_conn_speeds.clear();
                    } else {
                        st.saved_conn_speeds.retain(|k, _| live_conns.contains(k));
                    }
                });
            }
        }

        let mut near_rates: Vec<(usize, f32)> = Vec::new();
        let mut near_anims: Vec<(usize, AnimFlags)> = Vec::new();
        let mut players_at = Vec::new();
        let need_scan = knobs.near_hz.is_some() || knobs.near_anim || knobs.log;
        for p in players::connected(gm) {
            let pawn = reflect::get::<usize>(p.pc, "Pawn").unwrap_or(0);
            if let Some(at) = actor_location_arr(pawn) {
                players_at.push(at);
                if need_scan {
                    let near = STATE.with(|s| nearby_characters(world, at, knobs.radius, &mut s.borrow_mut().logged_params));
                    for c in near {
                        if !near_rates.iter().any(|n| n.0 == c) {
                            let hz = reflect::get::<f32>(c, "NetUpdateFrequency").unwrap_or(0.0);
                            near_rates.push((c, hz));
                            if knobs.near_anim
                                && let Some(af) = read_anim_flags(c)
                            {
                                near_anims.push((c, af));
                            }
                        }
                    }
                }
            }
        }

        let rplan = STATE.with(|s| plan_rates(&s.borrow().raised, &near_rates, knobs.near_hz));
        let aplan = STATE.with(|s| plan_anim(&s.borrow().animated, &near_anims, knobs.near_anim));
        let tick_ok = STATE.with(|s| *s.borrow_mut().tick_fn_ok.get_or_insert_with(check_tick_fn_prologue));
        let rel_ok = STATE.with(|s| *s.borrow_mut().rel_time_ok.get_or_insert_with(check_rel_time_prologue));
        let world_time = if rel_ok { unsafe { *((world + WORLD_TIME_SECONDS) as *const f64) } } else { 0.0 };

        let mut anim_registered = 0usize;
        let mut anim_enabled = 0usize;
        let mut anim_has_inst = 0usize;

        STATE.with(|s| {
            let mut st = s.borrow_mut();
            st.log_raised += rplan.raise.len();
            st.log_reenforced += rplan.reenforce.len();
            st.log_restored += rplan.restore.len();
            if let Some(hz) = knobs.near_hz {
                for &(c, own) in &rplan.raise {
                    set_hz(c, hz);
                    st.raised.insert(c, own);
                    st.weak.entry(c).or_insert_with(|| weak_of(c));
                }
                for &c in &rplan.reenforce {
                    set_hz(c, hz);
                }
            }
            for &(c, own) in &rplan.restore {
                if st.weak.get(&c).is_some_and(|w| weak_get(w) == c) {
                    set_hz(c, own);
                }
                st.raised.remove(&c);
                if !st.animated.contains_key(&c) {
                    st.weak.remove(&c);
                }
            }
            for &(c, saved) in &aplan.enable {
                apply_anim_enable(c, saved, tick_ok);
                st.animated.insert(c, saved);
                st.weak.entry(c).or_insert_with(|| weak_of(c));
            }
            for &c in &aplan.reenforce {
                if let Some(cur) = read_anim_flags(c) {
                    apply_anim_enable(c, cur, tick_ok);
                }
            }
            let clear_rel = rel_ok && !knobs.near_anim;
            for &(c, saved) in &aplan.restore {
                if st.weak.get(&c).is_some_and(|w| weak_get(w) == c) {
                    apply_anim_restore(c, saved, tick_ok, clear_rel);
                }
                st.animated.remove(&c);
                if !st.raised.contains_key(&c) {
                    st.weak.remove(&c);
                }
            }
            if knobs.near_anim {
                if rel_ok && world_time.is_finite() && world_time > 0.0 {
                    for &(c, _) in &near_rates {
                        if let Some(mesh) = reflect::get::<usize>(c, "Mesh").filter(|&m| m != 0) {
                            unsafe { *((mesh + MESH_LAST_GAMEPLAY_RELEVANT_TIME_9A8) as *mut f64) = world_time };
                        }
                    }
                }
                for &c in st.animated.keys() {
                    if st.weak.get(&c).is_some_and(|w| weak_get(w) == c)
                        && let Some(mesh) = reflect::get::<usize>(c, "Mesh").filter(|&m| m != 0)
                    {
                        let tf = unsafe { read_tick_flags(mesh) };
                        if tf & TICK_BIT_REGISTERED != 0 {
                            anim_registered += 1;
                        }
                        if tf & TICK_BIT_ENABLED != 0 {
                            anim_enabled += 1;
                        }
                        if reflect::get::<usize>(mesh, "AnimScriptInstance").is_some_and(|a| a != 0) {
                            anim_has_inst += 1;
                        }
                    }
                }
            }
        });

        let tick_ms = t0.elapsed().as_secs_f64() * 1000.0;
        STATE.with(|s| s.borrow_mut().last_tick_ms = tick_ms);

        let should_log = knobs.log
            && STATE.with(|s| {
                let mut st = s.borrow_mut();
                let due = st.last_log.is_none_or(|t| t.elapsed().as_secs_f32() >= 1.0);
                if due {
                    st.last_log = Some(Instant::now());
                }
                due
            });
        if should_log {
            STATE.with(|s| {
                let mut st = s.borrow_mut();
                let (animated_n, raised_n, reenforced_n, restored_n) =
                    (st.animated.len(), st.log_raised, st.log_reenforced, st.log_restored);
                st.log_raised = 0;
                st.log_reenforced = 0;
                st.log_restored = 0;
                let inp = TelemetryInput {
                    dir,
                    knobs,
                    world_time,
                    players_n: players_at.len(),
                    conns: &conns,
                    near_rates: &near_rates,
                    animated_n,
                    anim_registered,
                    anim_enabled,
                    anim_has_inst,
                    raised_n,
                    reenforced_n,
                    restored_n,
                    ms: tick_ms,
                };
                write_sample(&inp, &mut st.last_bone_local);
            });
        }
    }
}
