//! Standalone native Rust ARK: Survival Evolved (UE 4.5) dedicated server (`games/evolved/ark-server`).
//!
//! Wires all 10 standalone native Rust server crates (`ue-archive`, `ark-save`, `ark-package`,
//! `ark-world`, `ark-physics`, `ark-movement`, `ark-bpvm`, `ark-server-net`, `ark-ai`,
//! `ark-gameplay`, `ark-mods-runtime`) plus structured boot diagnostics (`ark-native-diag`)
//! into one live dedicated server binary with real UDP UE 4.5 networking, A2S queries,
//! Source RCON, 30 Hz UE 4.5 tick groups + timers, and byte-accurate `.ark` v9 persistence.

pub mod boot;
pub mod bp_rpc_bridge;
pub mod cdo_compiler;
pub mod combat_ammo;
pub mod cli;
pub mod diag;
pub mod foliage_visibility;
pub mod gameplay_world;
pub mod gamestate_config;
pub use ark_package::item_cdo;
pub mod live_world_sync;
pub mod mounted_movement;
pub mod mounted_speed;
pub mod mount_rules;
pub mod pawn_movement;
pub mod net_bridge;
pub mod physics_bridge;
pub mod rpc_combat;
pub mod rpc_dinos_cluster;
pub mod rpc_inventory;
pub mod rpc_structures;
pub mod rpc_tribe_social;
pub mod rpc_world_tools;
pub mod runtime;
pub mod schema_sync;
pub mod smoke_client;
mod structure_spatial;
pub mod wire_audit;
pub mod world_cdo;

#[cfg(test)]
mod tests;

pub use boot::{BootedServer, SERVER_VERSION};
pub use cli::LaunchConfig;
pub use runtime::RunSummary;
pub use smoke_client::{SmokeReport, run_smoke_client};

use std::sync::atomic::{AtomicBool, Ordering};

static GRACEFUL_SHUTDOWN: AtomicBool = AtomicBool::new(false);

/// Requests graceful shutdown of the active server tick loop (async-signal-safe).
pub fn request_graceful_shutdown() {
    GRACEFUL_SHUTDOWN.store(true, Ordering::Relaxed);
}

/// Returns true if a process-level graceful shutdown (`SIGTERM`/`SIGINT`) was requested.
#[inline]
pub fn shutdown_requested() -> bool {
    GRACEFUL_SHUTDOWN.load(Ordering::Relaxed)
}

/// Boots and runs a standalone native ASE dedicated server from parsed [`LaunchConfig`].
pub fn run_server(launch: LaunchConfig) -> Result<RunSummary, String> {
    GRACEFUL_SHUTDOWN.store(false, Ordering::Relaxed);
    let booted = BootedServer::boot(launch)?;
    booted.run(None)
}
