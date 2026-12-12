//! Pure-Rust, `#![forbid(unsafe_code)]` offline-verified UE 5.8.3 IoStore (`.utoc`/`.ucas`)
//! bulk reader for full leaf-detail Nanite `StreamablePages` and `512px`–`2048px` Virtual Texture
//! (`FVirtualTextureBuiltData`) chunks.
//!
//! Eliminates the CPU-resident ceiling where `nanite.rs` stops at coarse `RootData` (`E001`) and
//! `material_vt.rs` stops at low-res mip-tails (`E003`) whenever UE5 keeps bulk payloads out of
//! CPU RAM. Every `.utoc` v8 layout, `FIoStoreTocResource::HashChunkIdWithSeed` hash constant,
//! and `FBulkDataBase` (`FByteBulkData`) field offset matches `client/crates/asa-iostore` and
//! `ArkAscended.exe` (`TS=0x8B49AECB`, verified at `0x017EC050`, `0x017EBD28`, `0x017ECEF0`).

#![forbid(unsafe_code)]

pub mod bulk;
pub mod ucas;
pub mod utoc;
pub mod vt;

pub use bulk::*;
pub use ucas::*;
pub use utoc::*;
pub use vt::*;

#[cfg(test)]
mod tests_bulk;
#[cfg(test)]
mod tests_support;
#[cfg(test)]
mod tests_utoc;
