//! Canonical UE 5.8.3 IoStore (`.utoc`) TOC parser + perfect-hash chunk lookup.
//!
//! The ONE parser/writer shared by the bridge (`ark-ue-bridge`), the ASA
//! inspector (`asa-iostore`, thin shim over this crate) and the renderer
//! host. Parse-only by default (zero dependencies); block decompression
//! lives behind the opt-in `codec` feature so live clients stay lean.
//! The writer (`Utoc::encode`/`write_to_file`, `mod write`) is always on.

#[cfg(feature = "codec")]
pub mod codec;
pub(crate) mod directory;
pub mod hash;
pub mod utoc;
pub mod write;

pub use directory::encode_directory_index;
pub use hash::{build_perfect_hash, build_perfect_hash_reordered};
pub use utoc::{
    ChunkType, CompressedBlockEntry, DirectoryFile, Error, IoChunkId, IoChunkType, OffsetAndLength, TocEntryMeta, Utoc,
    UtocHeader, hash_chunk_id_with_seed, lookup_chunk_index,
};
