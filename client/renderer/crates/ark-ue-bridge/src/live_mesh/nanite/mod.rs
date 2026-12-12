//! Pure-Rust, zero-`unsafe` UE 5.8.3 (`ArkAscended.exe`, `TS=0x8B49AECB`) Nanite cluster decoder.
//!
//! Replaces ASA's ultra-low-poly fallback static meshes with decoded high-detail Nanite clusters
//! directly from resident `Nanite::FResources::RootData` (and streamable page buffers).
//!
//! Every struct offset, array stride, `FFixupChunk` header layout, and page constant in
//! [`offsets`] is binary-verified directly against `ArkAscended.exe` (`TS=0x8B49AECB`, UE 5.8.3)
//! via x86-64 disassembly (documented in `docs/NANITE_DECODER.md`).
//!
//! Layout: `format` (offsets/errors/decoded types), `meta` (resources header), `streaming`
//! (live memory readers), `hierarchy`/`selection`/`page` (fixup cut), `bitstream`, `ue58`,
//! `decode`/`cluster` (page + cluster decoders), and `budgeted` (entry points).

#![forbid(unsafe_code)]

pub mod bitstream;
pub mod budgeted;
pub mod cluster;
pub mod decode;
pub mod format;
pub mod hierarchy;
pub mod meta;
pub mod page;
pub mod selection;
pub mod streaming;
pub mod ue58;

pub use bitstream::*;
pub use budgeted::*;
pub use cluster::*;
pub use decode::*;
pub use format::*;
pub use hierarchy::*;
pub use meta::*;
pub use streaming::*;
pub use ue58::*;

#[cfg(test)]
mod tests_1;
#[cfg(test)]
mod tests_2;
#[cfg(test)]
mod tests_3;
#[cfg(test)]
mod tests_4;
#[cfg(test)]
mod tests_5;
#[cfg(test)]
mod tests_pagedep;
#[cfg(test)]
mod tests_support;
