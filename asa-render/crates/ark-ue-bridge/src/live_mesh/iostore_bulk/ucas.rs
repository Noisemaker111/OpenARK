//! `.ucas` multi-partition block reader, pluggable decompressor callback and bounded LRU cache.

use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;

use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct BulkSliceKey {
    pub(super) chunk_id: IoChunkId,
    pub(super) offset: u64,
    pub(super) length: usize,
}

/// Telemetry counters for [`IoStoreBulkReader`]'s bounded LRU cache and disk I/O.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IoStoreCacheStats {
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
    pub disk_block_reads: u64,
    pub cached_entries: usize,
    pub cached_bytes: usize,
    pub max_cache_bytes: usize,
}

pub(super) struct BoundedSliceLru {
    pub(super) max_bytes: usize,
    pub(super) current_bytes: usize,
    pub(super) next_tick: u64,
    pub(super) entries: HashMap<BulkSliceKey, (u64, Vec<u8>)>,
    pub(super) lru_order: BTreeMap<u64, BulkSliceKey>,
    pub(super) hits: u64,
    pub(super) misses: u64,
    pub(super) evictions: u64,
}

impl BoundedSliceLru {
    pub(super) fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            current_bytes: 0,
            next_tick: 1,
            entries: HashMap::new(),
            lru_order: BTreeMap::new(),
            hits: 0,
            misses: 0,
            evictions: 0,
        }
    }

    fn alloc_tick(&mut self) -> u64 {
        let t = self.next_tick;
        self.next_tick = self.next_tick.wrapping_add(1).max(1);
        t
    }

    pub(super) fn get(&mut self, key: &BulkSliceKey) -> Option<Vec<u8>> {
        let tick = self.alloc_tick();
        if let Some((old_tick, data)) = self.entries.get_mut(key) {
            let prev = *old_tick;
            *old_tick = tick;
            let cloned = data.clone();
            self.lru_order.remove(&prev);
            self.lru_order.insert(tick, *key);
            self.hits = self.hits.saturating_add(1);
            Some(cloned)
        } else {
            self.misses = self.misses.saturating_add(1);
            None
        }
    }

    pub(super) fn insert(&mut self, key: BulkSliceKey, data: Vec<u8>) {
        let size = data.len();
        if self.max_bytes == 0 || size == 0 || size > self.max_bytes {
            return;
        }
        if let Some((old_tick, old_data)) = self.entries.remove(&key) {
            self.lru_order.remove(&old_tick);
            self.current_bytes = self.current_bytes.saturating_sub(old_data.len());
        }
        while self.current_bytes.saturating_add(size) > self.max_bytes {
            let Some((_, victim_key)) = self.lru_order.pop_first() else {
                break;
            };
            if let Some((_, victim_data)) = self.entries.remove(&victim_key) {
                self.current_bytes = self.current_bytes.saturating_sub(victim_data.len());
                self.evictions = self.evictions.saturating_add(1);
            }
        }
        if self.current_bytes.saturating_add(size) <= self.max_bytes {
            let tick = self.alloc_tick();
            self.current_bytes += size;
            self.entries.insert(key, (tick, data));
            self.lru_order.insert(tick, key);
        }
    }

    pub(super) fn clear(&mut self) {
        self.entries.clear();
        self.lru_order.clear();
        self.current_bytes = 0;
    }
}

// ---------------------------------------------------------------------------
// Mounted Container Storage & Pluggable Block Decompressor
// ---------------------------------------------------------------------------

/// Optional block decompressor callback `(method_name, compressed_bytes, expected_uncompressed_len)`.
///
/// Uncompressed blocks (`compression_method_index == 0` / `"None"`) are read natively without
/// calling this callback. Live callers (e.g. `ark-renderer-host`) can supply Oodle Kraken or Zstd
/// decompression here while keeping `ark-ue-bridge` dependency-clean and offline-testable.
pub type BlockDecompressor = Box<dyn Fn(&str, &[u8], usize) -> Result<Vec<u8>, String> + Send + Sync>;

pub(super) enum ContainerBacking {
    /// Read-only `.ucas` file paths (`[0]` = `<stem>.ucas`, `[k]` = `<stem>_s{k}.ucas`).
    FilePartitions(Vec<PathBuf>),
    /// In-memory `.ucas` bytes for zero-disk-IO offline unit tests.
    Memory(Vec<u8>),
}

pub(super) struct MountedContainer {
    #[allow(dead_code)]
    pub(super) name: String,
    pub(super) index: UtocIndex,
    pub(super) backing: ContainerBacking,
}

impl MountedContainer {
    pub(super) fn read_raw_block(
        &self,
        block_index: usize,
        blk: &CompressedBlockEntry,
    ) -> Result<Vec<u8>, IoStoreBulkError> {
        let comp_len = blk.compressed_size as usize;
        if comp_len > format::MAX_SAFE_DECOMPRESSED_BLOCK_BYTES {
            return Err(IoStoreBulkError::SliceTooLarge {
                requested: comp_len,
                limit: format::MAX_SAFE_DECOMPRESSED_BLOCK_BYTES,
            });
        }
        match &self.backing {
            ContainerBacking::Memory(buf) => {
                let start = usize::try_from(blk.offset).map_err(|_| IoStoreBulkError::TruncatedBlock {
                    block_index,
                    expected: comp_len,
                    actual: 0,
                })?;
                let end = start.checked_add(comp_len).ok_or(IoStoreBulkError::TruncatedBlock {
                    block_index,
                    expected: comp_len,
                    actual: 0,
                })?;
                let slice = buf.get(start..end).ok_or_else(|| {
                    let avail = buf.len().saturating_sub(start);
                    IoStoreBulkError::TruncatedBlock {
                        block_index,
                        expected: comp_len,
                        actual: avail,
                    }
                })?;
                Ok(slice.to_vec())
            }
            ContainerBacking::FilePartitions(paths) => {
                let (part_idx, part_off) = if self.index.header.partition_count > 1
                    && self.index.header.partition_size > 0
                    && self.index.header.partition_size != u64::MAX
                {
                    let p = (blk.offset / self.index.header.partition_size) as usize;
                    let o = blk.offset % self.index.header.partition_size;
                    (p, o)
                } else {
                    (0usize, blk.offset)
                };
                let path = paths.get(part_idx).ok_or_else(|| {
                    IoStoreBulkError::Io(format!(
                        "missing .ucas partition {part_idx} for container {}",
                        self.name
                    ))
                })?;
                let mut file =
                    File::open(path).map_err(|e| IoStoreBulkError::Io(format!("open {}: {e}", path.display())))?;
                file.seek(SeekFrom::Start(part_off))
                    .map_err(|e| IoStoreBulkError::Io(format!("seek {}+{part_off}: {e}", path.display())))?;
                let mut raw = vec![0u8; comp_len];
                if let Err(e) = file.read_exact(&mut raw) {
                    if e.kind() == std::io::ErrorKind::UnexpectedEof {
                        return Err(IoStoreBulkError::TruncatedBlock {
                            block_index,
                            expected: comp_len,
                            actual: 0,
                        });
                    }
                    return Err(IoStoreBulkError::Io(format!(
                        "read {}+{part_off} ({comp_len} B): {e}",
                        path.display()
                    )));
                }
                Ok(raw)
            }
        }
    }
}

/// Summary returned by [`IoStoreBulkReader::mount_paks_dir`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MountDirReport {
    pub containers_mounted: usize,
    pub containers_skipped: usize,
    pub total_chunks_indexed: usize,
}

// ---------------------------------------------------------------------------
// Virtual Texture Chunk Slicing & High-Res Stitching Descriptors
// ---------------------------------------------------------------------------
