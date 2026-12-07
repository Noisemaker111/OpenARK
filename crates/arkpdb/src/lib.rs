//! Reads ShooterGame.pdb: class layouts, virtual method signatures, Rust bindings,
//! persistent Win64/Linux binary indexes, and fast reverse-engineering queries.
pub mod analysis;
pub mod bindings;
pub mod index;
pub mod linux_index;
pub mod types;
