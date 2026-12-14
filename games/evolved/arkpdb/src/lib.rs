//! Reads ShooterGame.pdb: class layouts, virtual method signatures, Rust bindings,
//! persistent Win64/Linux binary indexes, Layer-1 CVar provenance (`parity-cvar`), and ASE world atlas (`atlas`).
pub mod atlas;
pub mod bindings;
pub mod codec;
pub mod compact_symbols;
pub mod filter;
pub mod image;
pub mod linux_bin_index;
pub mod linux_index;
pub mod linux_layout;
pub mod prologue;
pub mod map;
pub mod matcher;
pub mod modules;
pub mod out;
pub mod parity;
pub mod query;
pub mod scan;
pub mod sdk;
pub mod types;
pub mod win_index;
