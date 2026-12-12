//! UE 5.8.3 IoStore (`.utoc`) inspector — thin adapter over canonical
//! `helpers/iostore` (Wave 3H). Parse/lookup directory semantics delegate to
//! `iostore::utoc::Utoc`; asatool glue (target resolution, summary/find
//! formatting, chunk compressed-size estimate) stays here. Errors surface as
//! `String` (helpers `Error` Display); helpers' fail-closed checks (encrypted
//! rejected, block size 0/>16MiB rejected, header_size<144 rejected, corrupt
//! directory rejected at parse) replace the fork's lenient paths.

use std::borrow::Cow;
use std::env;
use std::path::PathBuf;

pub use iostore::utoc::{CompressedBlockEntry, IoChunkId, OffsetAndLength, UtocHeader};

pub const DEFAULT_SERVER_UTOC_PRIMARY: &str =
    r"C:\Users\Jk101\asa-server\server\ShooterGame\Content\Paks\pakchunk0-WindowsServer.utoc";
pub const DEFAULT_SERVER_UTOC_FALLBACK: &str =
    r"C:\Users\Jk101\asa-server\server\ShooterGame\Content\Paks\pakchunk0-Windows.utoc";
pub const DEFAULT_CLIENT_UTOC: &str = r"C:\Program Files (x86)\Steam\steamapps\common\ARK Survival Ascended\ShooterGame\Content\Paks\pakchunk0-Windows.utoc";

/// Resolve `server`, `client`, or explicit `.utoc` path.
pub fn resolve_utoc_target(arg: &str) -> PathBuf {
    let env_or = |key: &str| env::var(key).ok().filter(|v| !v.trim().is_empty()).map(PathBuf::from);
    if arg.eq_ignore_ascii_case("server") {
        env_or("ASA_SERVER_UTOC").unwrap_or_else(|| {
            let primary = PathBuf::from(DEFAULT_SERVER_UTOC_PRIMARY);
            if primary.exists() {
                primary
            } else {
                PathBuf::from(DEFAULT_SERVER_UTOC_FALLBACK)
            }
        })
    } else if arg.eq_ignore_ascii_case("client") {
        env_or("ASA_CLIENT_UTOC").unwrap_or_else(|| PathBuf::from(DEFAULT_CLIENT_UTOC))
    } else {
        PathBuf::from(arg)
    }
}

/// Fork-era label: unknown chunk types read `"Other"` (helpers `ChunkType::name` says `"Unknown"`).
fn chunk_type_label(id: &IoChunkId) -> &'static str {
    match id.chunk_type() {
        iostore::ChunkType::Unknown(_) => "Other",
        t => t.name(),
    }
}

/// Borrowed-lifetime view over a `.utoc` buffer, backed by owned `iostore::Utoc` tables.
pub struct UtocView<'a> {
    pub header: UtocHeader,
    inner: iostore::utoc::Utoc,
    shallow: bool,
    pub compression_methods: Vec<String>,
    pub total_compressed_bytes: u64,
    pub total_uncompressed_bytes: u64,
    pub codec_block_counts: Vec<u64>,
    _buf: std::marker::PhantomData<&'a [u8]>,
}

impl<'a> UtocView<'a> {
    pub fn parse(buf: &'a [u8]) -> Result<Self, String> {
        Self::parse_inner(buf, true)
    }
    /// Fork-era shallow parse: totals/codec counts stay zero, `chunk_compressed_bytes` returns length.
    pub fn parse_shallow(buf: &'a [u8]) -> Result<Self, String> {
        Self::parse_inner(buf, false)
    }
    fn parse_inner(buf: &'a [u8], compute_prefix: bool) -> Result<Self, String> {
        let inner = iostore::utoc::Utoc::parse(buf).map_err(|e| e.to_string())?;
        // Fork rejected stride<12 even with 0 blocks; helpers only checks when blocks exist.
        if inner.header.compressed_block_entry_size < 12 {
            return Err(format!(
                "invalid compressed_block_entry_size {}",
                inner.header.compressed_block_entry_size
            ));
        }
        let (mut total_c, mut total_u) = (0u64, 0u64);
        let mut codec_block_counts = vec![0u64; inner.compression_methods.len() + 1];
        if compute_prefix {
            for b in &inner.compression_blocks {
                total_c += b.compressed_size as u64;
                total_u += b.uncompressed_size as u64;
                if (b.compression_method_index as usize) < codec_block_counts.len() {
                    codec_block_counts[b.compression_method_index as usize] += 1;
                }
            }
        }
        Ok(Self {
            header: inner.header.clone(),
            compression_methods: inner.compression_methods.clone(),
            inner,
            shallow: !compute_prefix,
            total_compressed_bytes: total_c,
            total_uncompressed_bytes: total_u,
            codec_block_counts,
            _buf: std::marker::PhantomData,
        })
    }
    #[inline]
    pub fn chunk_id(&self, idx: usize) -> Option<IoChunkId> {
        self.inner.chunk_ids.get(idx).copied()
    }
    #[inline]
    pub fn offset_length(&self, idx: usize) -> Option<OffsetAndLength> {
        self.inner.offset_lengths.get(idx).copied()
    }
    #[inline]
    pub fn block(&self, idx: usize) -> Option<CompressedBlockEntry> {
        self.inner.compression_blocks.get(idx).copied()
    }
    /// Estimate exact compressed bytes for a chunk (fork algorithm: proportional partial boundary blocks).
    pub fn chunk_compressed_bytes(&self, ol: OffsetAndLength) -> u64 {
        let bs = self.header.compression_block_size as u64;
        let blocks = &self.inner.compression_blocks;
        if self.shallow || ol.length == 0 || bs == 0 || blocks.is_empty() {
            return ol.length;
        }
        let b0 = ((ol.offset / bs) as usize).min(blocks.len() - 1);
        let b1 = (((ol.offset + ol.length - 1) / bs) as usize).min(blocks.len() - 1);
        let prop = |part: u64, blk: &CompressedBlockEntry| -> u64 {
            ((part as u128 * blk.compressed_size as u128) / blk.uncompressed_size as u128) as u64
        };
        if b0 == b1 {
            let blk = &blocks[b0];
            return if blk.uncompressed_size == 0 || ol.length >= blk.uncompressed_size as u64 {
                blk.compressed_size as u64
            } else {
                prop(ol.length, blk)
            };
        }
        let (blk0, blk1) = (&blocks[b0], &blocks[b1]);
        let off_in_b0 = ol.offset % bs;
        let first = if off_in_b0 == 0 || blk0.uncompressed_size == 0 {
            blk0.compressed_size as u64
        } else {
            prop((blk0.uncompressed_size as u64).saturating_sub(off_in_b0), blk0)
        };
        let interior: u64 = blocks[b0 + 1..b1].iter().map(|b| b.compressed_size as u64).sum();
        let end_in_b1 = ((ol.offset + ol.length - 1) % bs) + 1;
        let last = if blk1.uncompressed_size == 0 || end_in_b1 >= blk1.uncompressed_size as u64 {
            blk1.compressed_size as u64
        } else {
            prop(end_in_b1, blk1)
        };
        first + interior + last
    }
    pub fn parse_directory(&self) -> Result<DirectoryIndex<'_>, String> {
        Ok(DirectoryIndex {
            mount_point: Cow::Borrowed(&self.inner.mount_point),
            files: &self.inner.files,
        })
    }
}

pub struct DirectoryIndex<'a> {
    pub mount_point: Cow<'a, str>,
    files: &'a [iostore::DirectoryFile],
}

impl<'a> DirectoryIndex<'a> {
    pub fn file_count(&self) -> usize {
        self.files.len()
    }
    pub fn for_each_file<F: FnMut(&str, u32)>(&self, mut cb: F) {
        for f in self.files {
            cb(&f.path, f.toc_entry_index);
        }
    }
}

mod cmd;

#[allow(unused_imports)]
pub use cmd::{run_utoc_find, run_utoc_summary, search_utoc, DirStats, FindMatch};
