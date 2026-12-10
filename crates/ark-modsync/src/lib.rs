// lib.rs — Standalone live mod sync server, SSE broadcaster, resumable CAS auto-downloader, and pull-mod CLI (`ark-modsync`).

pub mod client;
pub mod http;
pub mod manifest;
pub mod pull;
pub mod server;

pub use client::{sync_once, sync_watch, SyncConfig, SyncError, SyncEvent, SyncSummary};
pub use manifest::{
    compute_manifest_digest, dir_metadata_fingerprint, is_hot_reloadable_path, scan_mods_dir,
    sign_manifest_digest, validate_mod_id, validate_safe_rel_path, verify_manifest, ManifestError,
    ModEntry, ModFileEntry, ModManifest, MANIFEST_SCHEMA_VERSION,
};
pub use pull::{pull_mod, PullModOptions, PullModResult};
pub use server::{ManifestUpdatedEvent, RescanResponse, RunningServer, ServerConfig};
