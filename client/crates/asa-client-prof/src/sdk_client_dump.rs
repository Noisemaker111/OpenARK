// sdk_client_dump.rs — Opt-in (`ASA_DUMP_SDK=1`) ArkAscended.exe UE 5.8.3 reflection SDK dumper hook.
// Delegates to shared `games/ascended/asa-sdk-dump` (`CLIENT_98_15_CONFIG`) with zero overhead when unset.

use std::sync::atomic::{AtomicBool, Ordering};

pub use asa_sdk_dump::{CLIENT_98_15_CONFIG, TargetDumpConfig};

/// Environment variable that arms the one-shot client reflection SDK dump (`sdk-client.json`).
pub const ENV_VAR: &str = "ASA_DUMP_SDK";

static WATCHER_ARMED: AtomicBool = AtomicBool::new(false);

/// Pure opt-in env predicate (`ASA_DUMP_SDK=1` strictly; unset or any other value = zero overhead).
#[inline]
pub fn is_requested_fn<F>(get: F) -> bool
where
    F: Fn(&str) -> Option<String>,
{
    get(ENV_VAR).as_deref() == Some("1")
}

/// Returns `true` iff `ASA_DUMP_SDK=1` is set in the current process environment.
#[inline]
pub fn is_requested() -> bool {
    is_requested_fn(|k| std::env::var(k).ok())
}

/// Return the verified `ArkAscended.exe` (`98.15`, `0x8B49AECB`) target dump config.
#[inline]
pub const fn client_config() -> TargetDumpConfig {
    CLIENT_98_15_CONFIG
}

/// Arm the background `GUObjectArray` reflection dumper watcher if `ASA_DUMP_SDK=1` is set and
/// the current process matches `CLIENT_98_15_CONFIG`. Must be called outside `DllMain` loader lock.
/// Zero overhead (single env lookup, no PE reads, no threads) when `ASA_DUMP_SDK` is unset.
pub fn ensure_started_if_requested() -> bool {
    if !is_requested() {
        return false;
    }
    if WATCHER_ARMED.load(Ordering::Acquire) {
        return true;
    }
    let armed = asa_sdk_dump::dump_if_requested(CLIENT_98_15_CONFIG);
    if armed {
        WATCHER_ARMED.store(true, Ordering::Release);
    }
    armed
}

/// Stop the watcher thread cleanly on payload detach (and flush final dump if still pending).
/// Zero-cost no-op when the watcher was never armed.
pub fn shutdown() {
    if WATCHER_ARMED.swap(false, Ordering::AcqRel) {
        asa_sdk_dump::shutdown_watcher(None);
    }
}

/// Returns `true` if the watcher is currently armed in this payload generation.
#[inline]
pub fn is_armed() -> bool {
    WATCHER_ARMED.load(Ordering::Acquire)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opt_in_gate_requires_exact_one() {
        assert!(!is_requested_fn(|_| None));
        assert!(!is_requested_fn(|_| Some(String::new())));
        assert!(!is_requested_fn(|_| Some("0".into())));
        assert!(!is_requested_fn(|_| Some("false".into())));
        assert!(!is_requested_fn(|_| Some("true".into())));
        assert!(!is_requested_fn(|_| Some(" 1 ".into())));
        assert!(is_requested_fn(|k| (k == ENV_VAR).then(|| "1".into())));
    }

    #[test]
    fn client_98_15_config_matches_verified_arkascended_rvas() {
        let cfg = client_config();
        assert_eq!(cfg.target_name, "client");
        assert_eq!(cfg.expected_timestamp, 0x8B49_AECB);
        assert_eq!(cfg.expected_image_size, 0x0EE8_1000);
        assert_eq!(cfg.guobject_array_rva, 0x0DA3_F740);
        assert_eq!(cfg.fname_pool_rva, 0x0DE0_01C0);
        assert_eq!(cfg.fname_pool_init_rva, 0x0DDD_B92D);
        assert_eq!(cfg.readiness_ptr_rva, 0x0DEF_5260);
        assert_eq!(cfg.default_output_filename, "sdk-client.json");
    }

    #[test]
    fn ensure_started_and_shutdown_are_zero_overhead_noops_when_unset() {
        if std::env::var(ENV_VAR).ok().as_deref() != Some("1") {
            assert!(!ensure_started_if_requested());
            assert!(!is_armed());
            shutdown();
            assert!(!is_armed());
        }
    }
}
