//! Production safety gate facade: staging, promotion, atomic releases, rollback, rollout planning, and audit store.
pub mod plan;
pub mod promote;
pub mod release;
pub mod reload_check;
pub mod rollback;
pub mod stage;
mod staging_pick;
pub mod status;
pub mod store;
pub mod swarm;
mod target;
pub mod verify;

pub use ark_contracts::paths::{good_dir, staging_dir};
pub use ark_contracts::sha256::{hash_mod, sha256_bytes as hash_bytes, sha256_file as hash_file, short_hash};
pub use crate::util::now_unix;
pub use plan::plan_canary_order;
pub use promote::cmd_promote;
pub use release::cmd_release;
pub use reload_check::cmd_reload_check;
pub use rollback::cmd_rollback;
pub use stage::{cmd_stage, stage_mod_live};
pub use status::{cmd_gate, gate_status_json};
pub use store::{
    ChangePart, PendingChange, SaveOutcome, check_blocked, check_pass, default_actor,
    load_known_good_manifest, read_live_changes, read_pending_change, record_live_change,
    save_world_and_wait, seed_map_libraries, snapshot_known_good, stop_marker,
    write_pending_change,
};
// Only the Linux supervisor (handover/, `#[cfg(unix)]`) restores, copies and counts crashes.
#[cfg(unix)]
pub use store::{
    CRASH_LOOP_LIMIT, CRASH_LOOP_WINDOW_SECS, LiveChangeEntry, append_live_change, atomic_copy,
    block_pending_change, change_running_since, clear_pending_change, crash_window_secs,
    read_tail_crash_reason, restore_known_good,
};
