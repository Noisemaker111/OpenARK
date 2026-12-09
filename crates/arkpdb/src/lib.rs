//! Reads ShooterGame.pdb: class layouts, virtual method signatures, Rust bindings,
//! persistent Win64/Linux binary indexes, and fast reverse-engineering queries.
pub mod bindings;
pub mod codec;
pub mod compact_symbols;
pub mod filter;
pub mod linux_bin_index;
pub mod linux_index;
pub mod matcher;
pub mod out;
pub mod query;
pub mod scan;
pub mod sdk;
pub mod types;
pub mod win_index;
