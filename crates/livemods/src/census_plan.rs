//! When the dino census runs after `liblivemods.so` loads (pure, so it is tested on every
//! platform; `census.rs` acts on it on the Linux server). The full census walks every actor
//! on the map: 7.70 s on Gen2's 55,282 wild dinos paged out to swap, which held the game
//! thread through `ark promote`'s RCON check and rolled back a healthy build (2026-12-07).
use std::time::Duration;

/// How long after (re)load the automatic first pass waits, so the load itself and
/// `ark promote`'s health checks (receipt, ping, RCON) run on a free game thread.
pub const STARTUP_DEFER: Duration = Duration::from_secs(10);

/// The automatic first pass after this library loads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Startup {
    /// Too soon after load and nobody asked: leave the game thread alone.
    Wait,
    /// Find the spawn zones (needed for spawn/death tracking); the census file stays as is.
    ZonesOnly,
    /// Zones plus a full census written to `dino-census.json`.
    Full,
}

/// A request is answered at once; otherwise nothing runs before `STARTUP_DEFER`, and then
/// the full census only when no census exists on disk yet. `census_on_disk` is only looked
/// at once the deferral is over.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reload_never_runs_the_census_inside_the_promote_window() {
        // Hot-reload on a map with a census on disk: nothing for 10 s, then zones only.
        for ms in [0u64, 50, 1_000, 5_000, 9_999] {
            assert_eq!(plan_startup(false, Duration::from_millis(ms), || true), Startup::Wait, "{ms} ms");
        }
        assert_eq!(plan_startup(false, STARTUP_DEFER, || true), Startup::ZonesOnly);
        assert_eq!(plan_startup(false, Duration::from_secs(60), || true), Startup::ZonesOnly);
    }

    #[test]
    fn first_census_on_a_new_map_still_runs_after_the_deferral() {
        assert_eq!(plan_startup(false, Duration::from_secs(3), || panic!("disk not checked yet")), Startup::Wait);
        assert_eq!(plan_startup(false, STARTUP_DEFER, || false), Startup::Full);
    }

    #[test]
    fn a_request_is_answered_immediately() {
        assert_eq!(plan_startup(true, Duration::ZERO, || true), Startup::Full);
        assert_eq!(plan_startup(true, Duration::from_secs(30), || true), Startup::Full);
    }
}
