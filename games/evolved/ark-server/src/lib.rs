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
pub mod cli;
pub mod diag;
pub mod gameplay_world;
pub mod item_cdo;
pub mod live_world_sync;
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
pub mod world_cdo;

#[cfg(test)]
mod tests;

pub use boot::{BootedServer, SERVER_VERSION};
pub use cli::LaunchConfig;
pub use runtime::RunSummary;
pub use smoke_client::{SmokeReport, run_smoke_client};

/// Boots and runs a standalone native ASE dedicated server from parsed [`LaunchConfig`].
pub fn run_server(launch: LaunchConfig) -> Result<RunSummary, String> {
    let booted = BootedServer::boot(launch)?;
    booted.run(None)
}
