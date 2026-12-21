//! Event-driven waits for ARK server startup, save flush, hot-swap receipts, and canary checks.
pub mod inotify;
pub mod rcon;
pub mod stream;
pub mod target;

pub use inotify::{DirWatch, spawn_pid_watch, wait_until_in_dir};
pub use rcon::run_with_output;
pub use stream::{
    fork_save_sync, snapshot_save_files, wait_players, wait_ready, wait_save_file_advanced, wait_stopped,
    watch_canary,
};
pub use target::{
    log_sibling_paths, resolve_active_log_path, resolve_target, target_from_cluster_map,
    target_from_testmap,
};

use crate::config::Config;

/// CLI entrypoint: `ark wait <map|testmap> ready|stopped|players [--count N | --empty]`.
pub fn cmd_wait(c: &Config, args: &[&str]) -> Result<(), String> {
    if args.len() < 2 {
        return Err("usage: ark wait <map|testmap> ready|stopped|players [--count N | --empty]".into());
    }
    let target = resolve_target(c, args[0])?;
    match args[1] {
        "ready" => wait_ready(&target),
        "stopped" => wait_stopped(&target),
        "players" => {
            let mut min_count = 1usize;
            let mut want_empty = false;
            let mut i = 2;
            while i < args.len() {
                match args[i] {
                    "--empty" => {
                        want_empty = true;
                        min_count = 0;
                        i += 1;
                    }
                    "--count" if i + 1 < args.len() => {
                        min_count = args[i + 1].parse().map_err(|_| "invalid --count")?;
                        want_empty = min_count == 0;
                        i += 2;
                    }
                    other => return Err(format!("unknown option '{other}' for 'ark wait ... players'")),
                }
            }
            wait_players(&target, min_count, want_empty)
        }
        other => Err(format!("unknown wait condition '{other}'; expected ready, stopped, or players")),
    }
}
