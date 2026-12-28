//! Shared, game-agnostic mechanics for talking to a live game process:
//! validity-checked typed pointers ([`ptr`]), Unreal array/object layouts
//! ([`ue`]), typed function pointers and vtable calls ([`call`]), RAII
//! page-protection patching ([`patch`]), hook installation ([`hook`]), and
//! fix-module scaffolding ([`fix`]), fetch-ahead for pointer-chasing loops ([`warm`]), 
//! new versions of a loaded mod ([`mod_reload`]),
//! the garbage collector's walks over every object ([`objects`]), and in-place shader swaps ([`d3d11`]).
//!
//! Game-specific facts (offsets, name-table layout, hook backends) stay in
//! the consumer crates behind the small traits here; consumer code written
//! against this crate contains no raw pointer casts, transmutes, or hex
//! offsets. Builds on Windows (`x86_64-pc-windows-msvc`) and Linux
//! (`x86_64-unknown-linux-gnu`).

pub mod call;
pub mod d3d11;
pub mod fix;
pub mod hook;
pub mod mod_reload;
pub mod objects;
pub mod patch;
pub mod ptr;
pub mod ue;
pub mod warm;

pub use glam::{Affine3A, Mat4, Quat, Vec2, Vec3, Vec4};
/// Re-exported so `counters!` expansions can paste `inc_<field>` method
/// names without consumers depending on `paste` directly.
pub use paste::paste;
