//! Raises `UNetDriver::InitialConnectTimeout` and `ConnectionTimeout` in place to 30 min so cold
//! Tiny first joins are never dropped at stock 300 s (`UNetConnection::Tick` reads both live from
//! `UWorld::NetDriver` every tick). Persisted across future starts/handovers by `panel/src/config.rs`.
use ark_contracts::kv::json_escape;

/// 30 minutes (matches testmaps and `panel/src/config.rs::CONNECT_TIMEOUT_SECS`).
pub const TARGET_CONNECT_TIMEOUT_SECS: f32 = 1800.0;
/// Live readback receipt written in the map state dir after checking/updating `UWorld::NetDriver`.
pub const CONNECT_TIMEOUT_JSON: &str = "connect-timeout.json";

/// Pure decision for whether a running `UNetDriver`'s timeouts need raising.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TimeoutPlan {
    pub next_initial: f32,
    pub next_connection: f32,
    pub changed: bool,
}

/// Raises each timeout to at least `target` while keeping any already-higher override intact.
pub fn plan_timeouts(cur_initial: f32, cur_connection: f32, target: f32) -> TimeoutPlan {
    let clamp_min = |cur: f32| if cur.is_finite() && cur >= target { cur } else { target };
    let next_initial = clamp_min(cur_initial);
    let next_connection = clamp_min(cur_connection);
    let changed = next_initial.to_bits() != cur_initial.to_bits()
        || next_connection.to_bits() != cur_connection.to_bits();
    TimeoutPlan { next_initial, next_connection, changed }
}

/// Snapshot of the live `UNetDriver` timeout readback written to [`CONNECT_TIMEOUT_JSON`].
#[derive(Clone, Debug, PartialEq)]
pub struct ConnectTimeoutReceipt {
    pub pid: u32,
    pub driver: usize,
    pub driver_class: String,
    pub initial_offset: usize,
    pub connection_offset: usize,
    pub before_initial_s: f32,
    pub before_connection_s: f32,
    pub initial_connect_timeout_s: f32,
    pub connection_timeout_s: f32,
    pub changed: bool,
    pub applied_unix: u64,
}

pub fn format_receipt(r: &ConnectTimeoutReceipt) -> String {
    format!(
        "{{\"pid\":{},\"driver\":\"{:#x}\",\"driver_class\":\"{}\",\"initial_offset\":\"{:#x}\",\"connection_offset\":\"{:#x}\",\"before_initial_s\":{:.1},\"before_connection_s\":{:.1},\"initial_connect_timeout_s\":{:.1},\"connection_timeout_s\":{:.1},\"changed\":{},\"applied_unix\":{}}}\n",
        r.pid,
        r.driver,
        json_escape(&r.driver_class),
        r.initial_offset,
        r.connection_offset,
        r.before_initial_s,
        r.before_connection_s,
        r.initial_connect_timeout_s,
        r.connection_timeout_s,
        r.changed,
        r.applied_unix,
    )
}

#[cfg(target_os = "linux")]
pub use live::{deactivate, tick};

#[cfg(target_os = "linux")]
mod live {
    use super::*;
    use ark_contracts::kv::atomic_write_logged;
    use ark_server_abi::world::{active_net_driver, read_net_driver_timeouts, write_net_driver_timeouts};
    use std::cell::RefCell;
    use std::path::Path;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[derive(Default)]
    struct State {
        last_driver: usize,
        logged_missing_driver: usize,
    }

    thread_local! {
        static STATE: RefCell<State> = RefCell::new(State::default());
    }

    pub fn deactivate() {
        STATE.with(|s| *s.borrow_mut() = State::default());
    }

    fn now_unix() -> u64 {
        SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
    }

    /// Game-thread 100 ms pass: ensures `UWorld::NetDriver`'s `InitialConnectTimeout` and
    /// `ConnectionTimeout` are at least 1800 s, writing live readback to `connect-timeout.json`.
    pub fn tick(dir: &Path) {
        let driver = active_net_driver();
        if driver == 0 {
            return;
        }
        let Some(before) = read_net_driver_timeouts(driver) else {
            STATE.with(|s| {
                let mut st = s.borrow_mut();
                if st.logged_missing_driver != driver {
                    st.logged_missing_driver = driver;
                    eprintln!("livemods: connect_timeout could not reflect timeout properties on driver {driver:#x}");
                }
            });
            return;
        };

        let plan = plan_timeouts(
            before.initial_connect_timeout,
            before.connection_timeout,
            TARGET_CONNECT_TIMEOUT_SECS,
        );
        let already_recorded = STATE.with(|s| s.borrow().last_driver == driver);
        if !plan.changed && already_recorded {
            return;
        }

        let after = if plan.changed {
            match write_net_driver_timeouts(driver, plan.next_initial, plan.next_connection) {
                Some(v) => v,
                None => {
                    eprintln!("livemods: connect_timeout failed to write timeouts on driver {driver:#x}");
                    return;
                }
            }
        } else {
            before.clone()
        };

        if plan.changed {
            eprintln!(
                "livemods: connect_timeout driver={:#x} ({}) InitialConnectTimeout {:.1} -> {:.1}s, ConnectionTimeout {:.1} -> {:.1}s (offsets {:#x}/{:#x})",
                after.driver,
                after.driver_class,
                before.initial_connect_timeout,
                after.initial_connect_timeout,
                before.connection_timeout,
                after.connection_timeout,
                after.initial_offset,
                after.connection_offset,
            );
        } else {
            eprintln!(
                "livemods: connect_timeout driver={:#x} ({}) already InitialConnectTimeout={:.1}s ConnectionTimeout={:.1}s (offsets {:#x}/{:#x})",
                after.driver,
                after.driver_class,
                after.initial_connect_timeout,
                after.connection_timeout,
                after.initial_offset,
                after.connection_offset,
            );
        }

        let receipt = ConnectTimeoutReceipt {
            pid: std::process::id(),
            driver: after.driver,
            driver_class: after.driver_class,
            initial_offset: after.initial_offset,
            connection_offset: after.connection_offset,
            before_initial_s: before.initial_connect_timeout,
            before_connection_s: before.connection_timeout,
            initial_connect_timeout_s: after.initial_connect_timeout,
            connection_timeout_s: after.connection_timeout,
            changed: plan.changed,
            applied_unix: now_unix(),
        };
        atomic_write_logged("livemods", &dir.join(CONNECT_TIMEOUT_JSON), &format_receipt(&receipt));
        STATE.with(|s| s.borrow_mut().last_driver = driver);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raises_stock_and_partial_timeouts_to_target() {
        let stock = plan_timeouts(300.0, 300.0, TARGET_CONNECT_TIMEOUT_SECS);
        assert_eq!(
            stock,
            TimeoutPlan { next_initial: 1800.0, next_connection: 1800.0, changed: true }
        );

        let partial = plan_timeouts(300.0, 1800.0, TARGET_CONNECT_TIMEOUT_SECS);
        assert_eq!(
            partial,
            TimeoutPlan { next_initial: 1800.0, next_connection: 1800.0, changed: true }
        );

        let non_finite = plan_timeouts(f32::NAN, 0.0, TARGET_CONNECT_TIMEOUT_SECS);
        assert_eq!(
            non_finite,
            TimeoutPlan { next_initial: 1800.0, next_connection: 1800.0, changed: true }
        );
    }

    #[test]
    fn preserves_timeouts_already_at_or_above_target() {
        let at_target = plan_timeouts(1800.0, 1800.0, TARGET_CONNECT_TIMEOUT_SECS);
        assert_eq!(
            at_target,
            TimeoutPlan { next_initial: 1800.0, next_connection: 1800.0, changed: false }
        );

        let higher = plan_timeouts(3600.0, 2400.0, TARGET_CONNECT_TIMEOUT_SECS);
        assert_eq!(
            higher,
            TimeoutPlan { next_initial: 3600.0, next_connection: 2400.0, changed: false }
        );
    }

    #[test]
    fn formats_live_readback_receipt_json() {
        let json = format_receipt(&ConnectTimeoutReceipt {
            pid: 4242,
            driver: 0x7f12_3400,
            driver_class: "SteamNetDriver".into(),
            initial_offset: 0x64,
            connection_offset: 0x68,
            before_initial_s: 300.0,
            before_connection_s: 300.0,
            initial_connect_timeout_s: 1800.0,
            connection_timeout_s: 1800.0,
            changed: true,
            applied_unix: 1_797_300_000,
        });
        assert!(json.contains("\"pid\":4242"), "{json}");
        assert!(json.contains("\"driver\":\"0x7f123400\""), "{json}");
        assert!(json.contains("\"driver_class\":\"SteamNetDriver\""), "{json}");
        assert!(json.contains("\"initial_offset\":\"0x64\""), "{json}");
        assert!(json.contains("\"connection_offset\":\"0x68\""), "{json}");
        assert!(json.contains("\"before_initial_s\":300.0"), "{json}");
        assert!(json.contains("\"initial_connect_timeout_s\":1800.0"), "{json}");
        assert!(json.contains("\"connection_timeout_s\":1800.0"), "{json}");
        assert!(json.contains("\"changed\":true"), "{json}");
    }
}
