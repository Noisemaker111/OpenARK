//! When the world conversion after a live mod mount (`item_remap::convert_world_items("post_mount")`)
//! runs: once every connected DLL client has mounted the mod, or after a short wait.
//!
//! A client whose mount failed would not see stacks converted into the mod's classes, so the
//! conversion waits while one is on, and runs once that client has caught up (`mounted`) or
//! left. It never gives up: TheIsland, Dec 14 2026, refused the remap for good when one old
//! payload failed its mount, and nothing ever ran it again.

/// Longest wait for connected DLL clients to say `mounted` before the conversion runs anyway.
pub const POST_MOUNT_REMAP_WAIT: std::time::Duration = std::time::Duration::from_secs(4);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PostMountRemapDecision {
    /// Clients are still mounting; ask again next tick.
    Wait,
    Run,
    /// A connected client failed its mount; ask again until it catches up or leaves.
    Defer,
}

pub fn decide_post_mount_remap(
    capable_count: usize,
    mounted_count: usize,
    mount_failed_count: usize,
    elapsed_s: f64,
) -> PostMountRemapDecision {
    if mount_failed_count > 0 {
        return PostMountRemapDecision::Defer;
    }
    if capable_count == 0 || mounted_count >= capable_count {
        return PostMountRemapDecision::Run;
    }
    if elapsed_s >= POST_MOUNT_REMAP_WAIT.as_secs_f64() {
        PostMountRemapDecision::Run
    } else {
        PostMountRemapDecision::Wait
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_for_mounts_runs_on_ack_and_defers_while_a_failed_client_is_on() {
        // 0 DLL players -> run immediately.
        assert_eq!(decide_post_mount_remap(0, 0, 0, 0.0), PostMountRemapDecision::Run);
        // 2 players online, 1 mounted, 0 failed, <4 s -> wait.
        assert_eq!(decide_post_mount_remap(2, 1, 0, 0.5), PostMountRemapDecision::Wait);
        assert_eq!(decide_post_mount_remap(2, 1, 0, 3.9), PostMountRemapDecision::Wait);
        // All 2 players mounted -> run immediately.
        assert_eq!(decide_post_mount_remap(2, 2, 0, 0.2), PostMountRemapDecision::Run);
        // 4 s elapsed with zero mount failures -> run.
        assert_eq!(decide_post_mount_remap(2, 1, 0, 4.0), PostMountRemapDecision::Run);
        // A failed client defers, however long it has been.
        assert_eq!(decide_post_mount_remap(2, 1, 1, 0.1), PostMountRemapDecision::Defer);
        assert_eq!(decide_post_mount_remap(2, 1, 1, 10.0), PostMountRemapDecision::Defer);
        // TheIsland, Dec 14 2026: Sismeel mounted, Jon's old payload failed. Jon leaves (or his
        // catch-up says `mounted`), so the failure is gone, 4 s have long passed -> run.
        assert_eq!(decide_post_mount_remap(1, 1, 0, 5_400.0), PostMountRemapDecision::Run);
        assert_eq!(decide_post_mount_remap(2, 1, 0, 5_400.0), PostMountRemapDecision::Run);
    }
}
