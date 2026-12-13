//! Single source of truth for ARK server/panel staging gate hashes, release schemas, KV parsing, map-state paths, map social and tames wire contracts, JSON receipts, and inotify watching.
pub mod agent;
pub mod agent_ui;
pub mod client_options;
pub mod diag_report;
pub mod flags;
pub mod gate;
pub mod handover;
pub mod kv;
pub mod log_sink;
pub mod map_social;
pub mod map_tames;
pub mod paths;
pub mod receipts;
pub mod release;
pub mod sha256;
pub mod stream_origin;
pub mod watch;
