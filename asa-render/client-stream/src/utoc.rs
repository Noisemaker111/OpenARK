//! UE 5.8.3 IoStore (.utoc v8 + .ucas) container for the streaming server — thin adapter over canonical `helpers/iostore` (Wave 3I). Parsing delegates to `iostore::utoc::Utoc`; only streaming glue stays here: paired `.ucas` paths, `virtual_ucas_size`/`block_slot_len` alignment math (byte-identical block serving), raw `.ucas` reads, and `load_paks_dir` discovery. Working-set analysis moved to `crate::bench` (re-exported below, API unchanged). Block decompression stays on the zenzstd path in `server.rs`/`bench.rs`, so the helpers `codec` feature is NOT enabled.
//! Divergence log (fork vs helpers; fail-closed only, never loosened):
//! - Magic/short-file: fork error text preserved by explicit pre-check; other helpers errors map to `InvalidData` (fork kind), text = helpers'.
//! - Encrypted: fork parsed them, helpers rejects (`Error::Encrypted`). Accepted-stricter; ASA containers are unencrypted (flags 0x09).
//! - `compression_block_size` 0/>16 MiB, `header_size` <144/>file len, block-entry stride <12 with blocks: helpers rejects, fork accepted/panicked. Accepted-stricter; real ASA = 64 KiB/144/12.
//! - Truncated sections: fork panicked on slicing, helpers returns bounds-checked `Truncated`. Accepted-stricter.
//! - Directory index: helpers validates all dir/file/string indices, bounds walk depth/budget (cycles fail closed vs fork panic/loop), trims ALL trailing FString NULs (fork: one). Valid real trees identical.
//! - Entry metas: helpers reads exact v8 24-byte stride (33-byte pre-v8, flags +32) gated on remaining length; fork used remaining/count stride, flags +20. Real v8 tails identical; truncated tails now yield no metas.
//! - Perfect-hash/overflow: helpers reads only for version >= 6 (UE layout); fork blind-skipped count*4 at any version. v8 identical.
//! - `IoChunkId::chunk_type()` keeps fork `u8` return (helpers: `ChunkType` enum) via local raw wrapper, so `main.rs` is untouched.
//! - `TocHeader` keeps fork field names mapped from helpers names, so literal constructions in `sidecar.rs`/`server.rs` tests are untouched.

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

pub use crate::bench::{BucketStats, analyze_working_sets, classify_asset_bucket};
pub use iostore::{
    CompressedBlockEntry as CompressionBlockEntry, DirectoryFile as FileEntry, OffsetAndLength as ChunkOffsetLength,
    TocEntryMeta as ChunkMeta,
};

pub const TOC_MAGIC: &[u8; 16] = &iostore::utoc::UTOC_MAGIC;

#[derive(Debug, Clone)]
pub struct TocHeader {
    pub version: u8,
    pub header_size: u32,
    pub entry_count: u32,
    pub compressed_block_entry_count: u32,
    pub compressed_block_entry_size: u32,
    pub compression_method_name_count: u32,
    pub compression_method_name_length: u32,
    pub compression_block_size: u32,
    pub directory_index_size: u32,
    pub partition_count: u32,
    pub container_id: u64,
    pub container_flags: u8,
    pub chunk_perfect_hash_seeds_count: u32,
    pub partition_size: u64,
    pub chunks_without_perfect_hash_count: u32,
}

impl From<&iostore::UtocHeader> for TocHeader {
    fn from(h: &iostore::UtocHeader) -> Self {
        Self {
            version: h.version,
            header_size: h.header_size,
            entry_count: h.entry_count,
            compressed_block_entry_count: h.compressed_block_count,
            compressed_block_entry_size: h.compressed_block_entry_size,
            compression_method_name_count: h.compression_method_count,
            compression_method_name_length: h.compression_method_name_len,
            compression_block_size: h.compression_block_size,
            directory_index_size: h.directory_index_size,
            partition_count: h.partition_count,
            container_id: h.container_id,
            container_flags: h.container_flags,
            chunk_perfect_hash_seeds_count: h.perfect_hash_seeds_count,
            partition_size: h.partition_size,
            chunks_without_perfect_hash_count: h.overflow_count,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct IoChunkId {
    pub raw: [u8; 12],
}

impl IoChunkId {
    pub fn chunk_id(&self) -> u64 {
        u64::from_le_bytes(self.raw[0..8].try_into().unwrap())
    }
    pub fn chunk_index(&self) -> u16 {
        u16::from_le_bytes(self.raw[8..10].try_into().unwrap())
    }
    pub fn chunk_type(&self) -> u8 {
        self.raw[11]
    }
}

#[derive(Debug, Clone)]
pub struct IoStoreContainer {
    pub name: String,
    pub utoc_path: PathBuf,
    pub ucas_path: PathBuf,
    pub utoc_size: u64,
    pub ucas_size: u64,
    pub virtual_ucas_size: u64,
    pub header: TocHeader,
    pub chunk_ids: Vec<IoChunkId>,
    pub offset_lengths: Vec<ChunkOffsetLength>,
    pub compression_blocks: Vec<CompressionBlockEntry>,
    pub compression_methods: Vec<String>,
    pub mount_point: String,
    pub files: Vec<FileEntry>,
    pub chunk_metas: Vec<ChunkMeta>,
}

impl IoStoreContainer {
    pub fn open(utoc_path: impl AsRef<Path>) -> io::Result<Self> {
        let utoc_path = utoc_path.as_ref().to_path_buf();
        let ucas_path = utoc_path.with_extension("ucas");
        let name = utoc_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("unknown")
            .to_string();
        let data = fs::read(&utoc_path)?;
        let utoc_size = data.len() as u64;
        let ucas_size = fs::metadata(&ucas_path).map(|m| m.len()).unwrap_or(0);
        if data.len() < 144 || &data[0..16] != TOC_MAGIC {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Invalid .utoc magic in {}", utoc_path.display()),
            ));
        }
        let parsed = iostore::utoc::Utoc::parse(&data)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("{e} in {}", utoc_path.display())))?;
        let max_block_end = parsed
            .compression_blocks
            .iter()
            .fold(0u64, |m, b| m.max(b.offset + b.compressed_size as u64));
        Ok(Self {
            name,
            utoc_path,
            ucas_path,
            utoc_size,
            ucas_size,
            virtual_ucas_size: (max_block_end + 15) & !15,
            header: TocHeader::from(&parsed.header),
            chunk_ids: parsed.chunk_ids.into_iter().map(|c| IoChunkId { raw: c.raw }).collect(),
            offset_lengths: parsed.offset_lengths,
            compression_blocks: parsed.compression_blocks,
            compression_methods: parsed.compression_methods,
            mount_point: parsed.mount_point,
            files: parsed.files,
            chunk_metas: parsed.metas,
        })
    }

    pub fn blocks_for_entry(&self, toc_entry_index: usize) -> Option<std::ops::Range<usize>> {
        let ol = self.offset_lengths.get(toc_entry_index)?;
        let bs = self.header.compression_block_size as u64;
        if bs == 0 || ol.length == 0 {
            return Some(0..0);
        }
        let first = (ol.offset / bs) as usize;
        let end = (((ol.offset + ol.length - 1) / bs) as usize + 1).min(self.compression_blocks.len());
        (first <= end).then_some(first..end)
    }

    pub fn effective_ucas_size(&self) -> u64 {
        (self.ucas_size > 0)
            .then_some(self.ucas_size)
            .unwrap_or(self.virtual_ucas_size)
    }

    pub fn block_slot_len(&self, bi: usize) -> u32 {
        let blk = self.compression_blocks[bi];
        let aligned = (blk.compressed_size as u64 + 15) & !15;
        let next_off = self
            .compression_blocks
            .get(bi + 1)
            .map_or_else(|| self.effective_ucas_size(), |n| n.offset);
        aligned
            .min(next_off.saturating_sub(blk.offset))
            .max(blk.compressed_size as u64) as u32
    }

    pub fn blocks_overlapping_ucas_range(&self, start: u64, end: u64) -> Vec<usize> {
        let blocks = &self.compression_blocks;
        if blocks.is_empty() || end < start {
            return Vec::new();
        }
        let mut lo = 0usize;
        let mut hi = blocks.len();
        while lo < hi {
            let mid = (lo + hi) / 2;
            if blocks[mid].offset + self.block_slot_len(mid) as u64 <= start {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        (lo..blocks.len())
            .take_while(|&i| blocks[i].offset <= end)
            .filter(|&i| blocks[i].offset + self.block_slot_len(i) as u64 > start)
            .collect()
    }

    pub fn find_entry_by_chunk_id(&self, id: [u8; 12]) -> Option<usize> {
        self.chunk_ids.iter().position(|c| c.raw == id)
    }

    pub fn find_entry_by_io_hash(&self, hash: [u8; 20]) -> Option<usize> {
        self.chunk_metas.iter().position(|m| m.io_hash == hash)
    }

    pub fn read_raw_block(&self, file: &mut File, block_idx: usize) -> io::Result<Vec<u8>> {
        let blk = self.compression_blocks.get(block_idx).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("block_idx {block_idx} out of range"),
            )
        })?;
        file.seek(SeekFrom::Start(blk.offset))?;
        let mut buf = vec![0u8; blk.compressed_size as usize];
        file.read_exact(&mut buf)?;
        Ok(buf)
    }

    pub fn unique_block_bytes(&self, entry_indices: &[usize]) -> (usize, u64, u64) {
        let mut seen = vec![false; self.compression_blocks.len()];
        let (mut count, mut comp_bytes, mut uncomp_bytes) = (0usize, 0u64, 0u64);
        for b in entry_indices.iter().filter_map(|&i| self.blocks_for_entry(i)).flatten() {
            if !seen[b] {
                seen[b] = true;
                count += 1;
                comp_bytes += self.compression_blocks[b].compressed_size as u64;
                uncomp_bytes += self.compression_blocks[b].uncompressed_size as u64;
            }
        }
        (count, comp_bytes, uncomp_bytes)
    }
}

/// Load every `.utoc` container inside a `Paks` directory, sorted by filename.
pub fn load_paks_dir(paks_dir: impl AsRef<Path>) -> io::Result<Vec<IoStoreContainer>> {
    let mut utocs: Vec<PathBuf> = fs::read_dir(paks_dir)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("utoc"))
        .collect();
    utocs.sort();
    utocs.iter().map(|p| IoStoreContainer::open(p)).collect()
}

/// Normalize mount-relative path so `ShooterGame/Content/...` and `...` share one canonical prefix.
pub fn normalize_virtual_path(path: &str) -> String {
    let p = path.replace('\\', "/");
    if let Some(rest) = p.strip_prefix("ShooterGame/Content/") {
        rest.to_string()
    } else if let Some(rest) = p.strip_prefix("ShooterGame/Plugins/") {
        format!("Plugins/{rest}")
    } else {
        p
    }
}
