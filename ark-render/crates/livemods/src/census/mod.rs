//! Live wild dino census coordinator and hot-reload startup deferral policy (`dino-census.req`).
#[cfg(target_os = "linux")]
pub(crate) mod aggression;
#[cfg(target_os = "linux")]
mod scan;
#[cfg(target_os = "linux")]
mod zones;

use std::time::Duration;

/// Wait after `liblivemods.so` loads before running the first zone/census pass so `ark promote`'s
/// RCON check never hits a 55k-actor scan stall on swapped-out maps.
pub const STARTUP_DEFER: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Startup {
    Wait,
    ZonesOnly,
    Full,
}

pub fn plan_startup(req_pending: bool, since_load: Duration, census_on_disk: impl FnOnce() -> bool) -> Startup {
    if req_pending {
        Startup::Full
    } else if since_load < STARTUP_DEFER {
        Startup::Wait
    } else if census_on_disk() {
        Startup::ZonesOnly
    } else {
        Startup::Full
    }
}

#[cfg(target_os = "linux")]
mod runtime {
    use super::scan::{CensusState, write_census};
    use super::zones::{ZONE_DELTA_MS, poll_zones, refresh_zone_cache};
    use super::{Startup, plan_startup};
    use ark_contracts::paths::{DINO_CENSUS_JSON, DINO_CENSUS_REQ};
    use ark_server_abi::watch::Changed;
    use ark_server_abi::world::game_world;
    use std::cell::RefCell;
    use std::path::Path;
    use std::time::Instant;

    thread_local! {
        static STATE: RefCell<Option<CensusState>> = const { RefCell::new(None) };
    }

    #[derive(Clone, Copy, Debug, Default)]
    pub struct CensusTelemetry {
        pub wild_dinos: Option<u32>,
        pub tamed_dinos: Option<u32>,
        pub total_actors: Option<u32>,
    }

    /// O(1) snapshot of cached wild/tamed/actor counts (never walks actors).
    pub fn telemetry_snapshot() -> CensusTelemetry {
        STATE.with(|cell| {
            let Ok(guard) = cell.try_borrow() else {
                return CensusTelemetry::default();
            };
            let Some(st) = guard.as_ref() else {
                return CensusTelemetry::default();
            };
            let wild_dinos = st
                .last_total_wild
                .or_else(|| st.initial_done.then_some(st.seen_wild.len() as u32));
            CensusTelemetry {
                wild_dinos,
                tamed_dinos: st.last_total_tamed,
                total_actors: st.last_total_actors,
            }
        })
    }

    pub fn tick(dir: &Path, ch: &Changed) {
        STATE.with(|cell| {
            let mut guard = cell.borrow_mut();
            let st = guard.get_or_insert_with(CensusState::new);
            let now = Instant::now();

            let world = game_world();
            if world == 0 {
                return;
            }

            if !st.initial_done {
                if ch.has(DINO_CENSUS_REQ) && dir.join(DINO_CENSUS_REQ).exists() {
                    st.req_seen_during_defer = true;
                }
                let plan = plan_startup(st.req_seen_during_defer, now.duration_since(st.loaded_at), || {
                    dir.join(DINO_CENSUS_JSON).exists()
                });
                if plan == Startup::Wait {
                    return;
                }
                refresh_zone_cache(st, world, false);
                if !st.zone_order.is_empty() {
                    st.initial_done = true;
                    st.req_seen_during_defer = false;
                    st.last_zone_check = Some(now);
                    if plan == Startup::Full {
                        write_census(st, world, dir);
                        let _ = std::fs::remove_file(dir.join(DINO_CENSUS_REQ));
                    }
                }
                return;
            }

            let req_path = dir.join(DINO_CENSUS_REQ);
            if ch.has(DINO_CENSUS_REQ) && std::fs::remove_file(&req_path).is_ok() {
                st.last_zone_check = Some(now);
                write_census(st, world, dir);
                return;
            }

            if st.last_poll.is_some_and(|t| now.duration_since(t).as_millis() < 1000) {
                return;
            }
            st.last_poll = Some(now);
            let periodic = st.last_zone_check.is_none_or(|t| now.duration_since(t).as_millis() >= ZONE_DELTA_MS);
            if periodic {
                st.last_zone_check = Some(now);
            }
            poll_zones(st, world, periodic);
        });
    }
}

#[cfg(target_os = "linux")]
pub use runtime::{CensusTelemetry, telemetry_snapshot, tick};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hot_reload_waits_past_promote_gate_then_skips_full_scan_when_file_exists() {
        assert_eq!(plan_startup(false, Duration::from_secs(0), || panic!("must not stat yet")), Startup::Wait);
        assert_eq!(plan_startup(false, STARTUP_DEFER - Duration::from_millis(1), || panic!("must not stat yet")), Startup::Wait);
        assert_eq!(plan_startup(false, STARTUP_DEFER, || true), Startup::ZonesOnly);
    }

    #[test]
    fn first_ever_boot_without_census_file_writes_one_after_defer() {
        assert_eq!(plan_startup(false, STARTUP_DEFER, || false), Startup::Full);
    }

    #[test]
    fn explicit_request_runs_immediately() {
        assert_eq!(plan_startup(true, Duration::ZERO, || panic!("request always runs full")), Startup::Full);
    }
}
