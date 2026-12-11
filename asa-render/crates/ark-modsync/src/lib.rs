// lib.rs — Standalone live mod sync server, SSE broadcaster, resumable CAS auto-downloader, Ed25519-signed manifests with last-known-good rollback, health status, and pull-mod CLI (`ark-modsync`).

pub mod client;
pub mod http;
pub mod manifest;
pub mod pull;
pub mod server;
pub mod state;
pub mod status;

pub use client::{
    sync_once, sync_watch, PostVerifyHook, SyncConfig, SyncError, SyncEvent, SyncSummary,
};
pub use manifest::{
    canonical_manifest_bytes, compute_manifest_digest, compute_mod_sha256,
    dir_metadata_fingerprint, is_hot_reloadable_path, mod_entry, scan_mods_dir, sign_manifest,
    validate_mod_id, validate_safe_rel_path, verify_manifest, ManifestError, ModEntry,
    ModFileEntry, ModManifest, MANIFEST_SCHEMA_VERSION, MANIFEST_SIG_DOMAIN,
};
pub use pull::{pull_mod, PullModOptions, PullModResult};
pub use server::{
    ManifestUpdatedEvent, RescanResponse, RunningServer, ServerConfig, SERVER_GENERATION_FILE,
};
pub use state::{GenerationRef, QuarantineEntry, RollbackRecord, SyncState};
pub use status::{status, ServerStatus, StatusReport};
