//! Production safety gate facade: staging, promotion, rollback, rollout planning, and audit store.
pub mod plan;
pub mod promote;
pub mod rollback;
pub mod stage;
pub mod status;
pub mod store;

pub use ark_contracts::gate::pass_is_per_build;
pub use ark_contracts::paths::{
    block_file, blocked_dir, good_dir, live_changes_log, pass_file, passes_dir, staging_dir,
};
pub use ark_contracts::sha256::{
    bytes_have_hotswap_symbols, hash_mod, hash_spawns_mode, normalize_spawns_mode,
    sha256_bytes as hash_bytes, sha256_file as hash_file, short_hash,
};
pub use crate::util::now_unix;
pub use plan::{
    ApplyMode, HANDOVER_CONCURRENCY, RCON_CHECK_ATTEMPTS, RCON_CHECK_GAP, ReceiptCheck,
    RollbackAction, RolloutPlan, TargetState, check_hotswap_receipt, hotswap_receipt_matches,
    hotswap_receipt_needs_reload, library_is_current, plan_apply_mode, plan_arkfix_rollback,
    plan_canary_order, plan_rollout, retry_rcon, run_bounded,
};
pub use promote::cmd_promote;
pub use rollback::{
    RolledBack, arkfix_so_supports_hotswap, cmd_rollback, rollback_files, rollback_map, rollback_web,
};
pub use stage::cmd_stage;
pub use status::{cmd_gate, gate_status_json};
pub use store::{
    BlockRecord, CRASH_LOOP_LIMIT, CRASH_LOOP_WINDOW_SECS, ChangePart, DEFAULT_CANARY_WINDOW_SECS,
    DEFAULT_CRASH_WINDOW_SECS, KnownGoodManifest, LiveChangeEntry, PassRecord, PendingChange,
    SaveOutcome, append_live_change, atomic_copy, block_artifact, block_pending_change,
    canary_window_secs, change_running_since, check_blocked, check_pass, clear_pending_change,
    crash_window_secs, default_actor, find_fatal_log_lines, list_players_sync,
    load_known_good_manifest, pending_change_path, ping_arkfix, read_live_changes, read_pass,
    read_pending_change, read_tail_crash_reason, record_live_change, record_pass,
    restore_known_good, save_world_and_wait, save_world_and_wait_sync, seed_map_libraries,
    snapshot_known_good, stop_marker, target_supports_hotswap, unblock_artifact,
    wait_hotswap_receipt, write_pending_change,
};
