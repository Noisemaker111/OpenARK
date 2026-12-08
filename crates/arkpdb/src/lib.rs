//! Reads ShooterGame.pdb: class layouts, virtual method signatures, Rust bindings,
//! persistent Win64/Linux binary indexes, and fast reverse-engineering queries.
pub mod bindings;
pub mod codec;
pub mod linux_index;
pub mod matcher;
pub mod query;
pub mod scan;
pub mod types;
pub mod win_index;

pub use query as analysis;
pub use win_index as index;
