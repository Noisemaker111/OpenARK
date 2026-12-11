//! Re-exports the shared Linux inotify directory watcher from `ark-contracts`.
pub use ark_contracts::watch::{Changed, parse_events};
#[cfg(target_os = "linux")]
pub use ark_contracts::watch::DirWatch;
