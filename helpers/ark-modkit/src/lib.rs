//! Mod studio block library (Stage 61): the typed contract every proven mod
//! block is registered under, plus the pure halves of the blocks themselves.
//!
//! A block is one typed Rust module with a `BlockDescriptor` (see [`block`]),
//! a measured `CostCard`, and thin live adapters behind each host's existing
//! rails. This crate is pure and platform-free: no game pointers, offsets or
//! symbols live here. Game truth stays in `games/evolved/ark-server-abi`
//! (Linux server) and the payload's `ue`/`field` rails (client); raw pointer
//! work never appears in feature code.

pub mod block;
pub mod registry;
pub mod survivor;

pub use block::{BlockDescriptor, BlockKind, CostCard, OptTier, ProofRef, SaveImpact, Side, WireBudget};
pub use registry::BLOCKS;
pub use survivor::{Survivor, SurvivorAccess};
