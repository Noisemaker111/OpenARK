//! Thin compatibility shim for callers outside Stage 115.2 (`modsync.rs`, `agent/ui.rs`).
//!
//! The independent Steam UGC polling model (`mod_panel/model.rs`) and second centered mod
//! panel window (`tiny_overlay/modpaint.rs`) are deleted in Stage 115.2: the single overlay
//! renders `JoinSnapshot.mods` directly, and `join::native_hide` suppresses ARK's native
//! `"Installing N Mods"` string for the entire active join.

/// No-op compatibility shim while `modsync.rs` waits on Stage 114.1.
pub fn offer_ids(_ids: &[u64]) {}

/// No-op compatibility shim while `modsync.rs` waits on Stage 114.1.
pub fn clear_offered() {}

/// True while mods are actively syncing (`agent/ui.rs` screen classifier).
pub fn downloading(_now_ms: u64) -> bool {
    crate::join::is_syncing_mods()
}
