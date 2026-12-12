//! UE 5.8.3 `FByteBulkData` descriptor reader, `IoStoreBulkReader` mounting/slicing,
//! Nanite streamable leaf-page slicing and decoding.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use crate::extract::MemoryReader;

use super::format;
use super::*;
use crate::live_mesh::material_vt::MIP_BULK_DATA;
use crate::live_mesh::nanite::{
    self, decode_nanite_page, merge_clusters_to_mesh, read_nanite_page_streaming_states, read_nanite_root_page_bytes,
    read_nanite_streamable_page_bytes, read_static_mesh_nanite_header, read_streaming_manager_staged_pages,
    resolve_byte_bulk_data, DecodedNaniteCluster, DecodedNaniteMesh, PageStreamingState,
};

/// Snapshot of UE 5.8.3 `FByteBulkData` (`FBulkDataBase`, `0x28` bytes), used identically by
/// `Nanite::FResources::StreamablePages` (`+0x10`), `FVirtualTextureDataChunk::BulkData` (`+0x20`),
/// and `FTexture2DMipMap::BulkData` (`+0x20`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BulkDataDescriptor {
    pub raw_data_ptr: u64,
    pub resolved_cpu_ptr: u64,
    pub bulk_size: u64,
    pub bulk_offset: Option<u64>,
    pub lock_status: u8,
    pub flags: u32,
    pub chunk_id: IoChunkId,
}

impl BulkDataDescriptor {
    /// Constructs a descriptor directly from offline/synthetic IoStore bulk coordinates.
    #[inline]
    pub const fn from_iostore(chunk_id: IoChunkId, bulk_offset: u64, bulk_size: u64, flags: u32) -> Self {
        Self {
            raw_data_ptr: 0,
            resolved_cpu_ptr: 0,
            bulk_size,
            bulk_offset: Some(bulk_offset),
            lock_status: 0,
            flags,
            chunk_id,
        }
    }

    /// Reads and validates a UE 5.8.3 `FBulkDataBase` (`0x28` bytes) from live process memory,
    /// reusing [`nanite::resolve_byte_bulk_data`] for CPU/mapped pointer resolution.
    pub fn read_from_memory(reader: &impl MemoryReader, bulk_addr: u64) -> Option<Self> {
        let (raw_data_ptr, resolved_cpu_ptr, bulk_size, flags) = resolve_byte_bulk_data(reader, bulk_addr)?;

        let mut off_bytes = [0u8; 5];
        if !reader.read_bytes(bulk_addr + nanite::offsets::FBULKDATA_OFFSET_5B, &mut off_bytes) {
            return None;
        }
        let raw_offset = u64::from(off_bytes[0])
            | (u64::from(off_bytes[1]) << 8)
            | (u64::from(off_bytes[2]) << 16)
            | (u64::from(off_bytes[3]) << 24)
            | (u64::from(off_bytes[4]) << 32);
        let bulk_offset = (raw_offset < format::FBULKDATA_OFFSET_INVALID).then_some(raw_offset);

        let lock_status = reader
            .read_u8(bulk_addr + nanite::offsets::FBULKDATA_LOCK_STATUS)
            .unwrap_or(0);

        let mut cid_raw = [0u8; 12];
        if !reader.read_bytes(bulk_addr + format::FBULKDATA_CHUNK_ID, &mut cid_raw) {
            return None;
        }

        Some(Self {
            raw_data_ptr,
            resolved_cpu_ptr,
            bulk_size,
            bulk_offset,
            lock_status,
            flags,
            chunk_id: IoChunkId::from_raw(cid_raw),
        })
    }

    #[inline]
    pub const fn is_unused(&self) -> bool {
        (self.flags & format::BULKDATA_UNUSED) != 0
    }

    #[inline]
    pub const fn is_optional_payload(&self) -> bool {
        (self.flags & format::BULKDATA_OPTIONAL_PAYLOAD) != 0
            || matches!(self.chunk_id.chunk_type(), IoChunkType::OptionalBulkData)
    }

    #[inline]
    pub fn has_iostore_location(&self) -> bool {
        !self.is_unused() && self.bulk_size > 0 && self.bulk_offset.is_some() && self.chunk_id.is_valid()
    }
}

/// Reads `Nanite::FResources::StreamablePages` (`FByteBulkData` at `resources_ptr + 0x10`).
pub fn read_nanite_streamable_bulk_descriptor(
    reader: &impl MemoryReader,
    resources_ptr: u64,
) -> Option<BulkDataDescriptor> {
    let addr = resources_ptr.checked_add(nanite::offsets::FRESOURCES_STREAMABLE_PAGES)?;
    BulkDataDescriptor::read_from_memory(reader, addr)
}

/// Reads `FVirtualTextureDataChunk::BulkData` (`FByteBulkData` at `chunk_addr + 0x20`).
pub fn read_vt_chunk_bulk_descriptor(reader: &impl MemoryReader, chunk_addr: u64) -> Option<BulkDataDescriptor> {
    let addr = chunk_addr.checked_add(MIP_BULK_DATA)?;
    BulkDataDescriptor::read_from_memory(reader, addr)
}

// ---------------------------------------------------------------------------
// Bounded Byte-Budget LRU Cache (Zero-Unsafe, Exact O(log N) Eviction)
// ---------------------------------------------------------------------------

/// Read-only UE 5.8.3 `.utoc`/`.ucas` bulk reader with bounded LRU slice caching, direct Nanite
/// `StreamablePages` leaf-page decoding, and high-res (`512px`–`2048px`) Virtual Texture chunk
/// stitching + BC1/BC3/BC4/BC5/BC7 decoding.
///
/// Thread-safe for concurrent positional reads: the LRU is interior-locked only for the fast
/// pre-I/O `get` and post-decompress `insert` (never held across disk I/O or the pluggable
/// decompressor), block reads use persistent `&File` handles, and `disk_block_reads` is atomic.
pub struct IoStoreBulkReader {
    pub(super) containers: Vec<MountedContainer>,
    pub(super) decompressor: Option<BlockDecompressor>,
    pub(super) cache: Mutex<BoundedSliceLru>,
    pub(super) disk_block_reads: AtomicU64,
}

impl Default for IoStoreBulkReader {
    fn default() -> Self {
        Self::new(format::DEFAULT_CACHE_CAPACITY_BYTES)
    }
}

impl IoStoreBulkReader {
    /// Creates an empty reader with a bounded LRU cache (`max_cache_bytes` RAM ceiling).
    pub fn new(max_cache_bytes: usize) -> Self {
        Self {
            containers: Vec::new(),
            decompressor: None,
            cache: Mutex::new(BoundedSliceLru::new(max_cache_bytes)),
            disk_block_reads: AtomicU64::new(0),
        }
    }

    /// Creates an empty reader with a custom block decompressor callback (e.g. Oodle Kraken / Zstd).
    pub fn with_decompressor(max_cache_bytes: usize, decompressor: BlockDecompressor) -> Self {
        Self {
            containers: Vec::new(),
            decompressor: Some(decompressor),
            cache: Mutex::new(BoundedSliceLru::new(max_cache_bytes)),
            disk_block_reads: AtomicU64::new(0),
        }
    }

    /// Locks the LRU for a brief get/insert only; a poisoned lock recovers its inner value so
    /// one panicking worker cannot wedge every other reader thread.
    fn lock_cache(&self) -> MutexGuard<'_, BoundedSliceLru> {
        self.cache.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Installs or replaces the block decompressor callback used for compressed `.ucas` blocks.
    pub fn set_decompressor(&mut self, decompressor: BlockDecompressor) {
        self.decompressor = Some(decompressor);
    }

    /// Mounts a read-only `.utoc` file and automatically pairs `<stem>.ucas` (plus `<stem>_s{k}.ucas`
    /// for multi-partition containers). Returns the number of chunks indexed in the mounted container.
    pub fn mount_utoc_file(&mut self, utoc_path: impl AsRef<Path>) -> Result<usize, IoStoreBulkError> {
        let utoc_path = utoc_path.as_ref();
        let bytes =
            std::fs::read(utoc_path).map_err(|e| IoStoreBulkError::Io(format!("read {}: {e}", utoc_path.display())))?;
        let index = UtocIndex::parse(&bytes)?;
        let part_count = index.header.partition_count.max(1) as usize;
        let stem = utoc_path
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or_else(|| IoStoreBulkError::Io(format!("invalid utoc path {}", utoc_path.display())))?;
        let parent = utoc_path.parent().unwrap_or_else(|| Path::new("."));

        let mut ucas_paths = Vec::with_capacity(part_count);
        for p in 0..part_count {
            let fname = if p == 0 {
                format!("{stem}.ucas")
            } else {
                format!("{stem}_s{p}.ucas")
            };
            ucas_paths.push(parent.join(fname));
        }

        let files = open_file_partitions(&ucas_paths)?;
        let count = index.chunk_ids.len();
        self.containers.push(MountedContainer {
            name: stem.to_string(),
            index,
            backing: ContainerBacking::FilePartitions(files),
        });
        Ok(count)
    }

    /// Mounts an explicit `.utoc` + single-partition `.ucas` file pair read-only.
    pub fn mount_utoc_and_ucas(
        &mut self,
        utoc_path: impl AsRef<Path>,
        ucas_path: impl AsRef<Path>,
    ) -> Result<usize, IoStoreBulkError> {
        let utoc_path = utoc_path.as_ref();
        let bytes =
            std::fs::read(utoc_path).map_err(|e| IoStoreBulkError::Io(format!("read {}: {e}", utoc_path.display())))?;
        let index = UtocIndex::parse(&bytes)?;
        let files = open_file_partitions(&[ucas_path.as_ref().to_path_buf()])?;
        let count = index.chunk_ids.len();
        let name = utoc_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("utoc")
            .to_string();
        self.containers.push(MountedContainer {
            name,
            index,
            backing: ContainerBacking::FilePartitions(files),
        });
        Ok(count)
    }

    /// Scans a UE5 `Content/Paks/` directory read-only and mounts every non-encrypted `*.utoc`
    /// container in deterministic filename order (skipping encrypted or unreadable files cleanly).
    pub fn mount_paks_dir(&mut self, paks_dir: impl AsRef<Path>) -> Result<MountDirReport, IoStoreBulkError> {
        let dir = paks_dir.as_ref();
        let entries =
            std::fs::read_dir(dir).map_err(|e| IoStoreBulkError::Io(format!("read_dir {}: {e}", dir.display())))?;
        let mut utocs: Vec<PathBuf> = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("utoc"))
            {
                utocs.push(path);
            }
        }
        utocs.sort();

        let mut report = MountDirReport::default();
        for utoc in utocs {
            match self.mount_utoc_file(&utoc) {
                Ok(chunks) => {
                    report.containers_mounted += 1;
                    report.total_chunks_indexed += chunks;
                }
                Err(_) => {
                    report.containers_skipped += 1;
                }
            }
        }
        Ok(report)
    }

    /// Mounts an in-memory `.utoc`/`.ucas` container pair (zero filesystem I/O, ideal for offline tests).
    pub fn mount_memory_container(
        &mut self,
        name: impl Into<String>,
        utoc_bytes: &[u8],
        ucas_bytes: Vec<u8>,
    ) -> Result<usize, IoStoreBulkError> {
        let index = UtocIndex::parse(utoc_bytes)?;
        let count = index.chunk_ids.len();
        self.containers.push(MountedContainer {
            name: name.into(),
            index,
            backing: ContainerBacking::Memory(ucas_bytes),
        });
        Ok(count)
    }

    #[inline]
    pub fn container_count(&self) -> usize {
        self.containers.len()
    }

    pub fn total_indexed_chunks(&self) -> usize {
        self.containers.iter().map(|c| c.index.chunk_ids.len()).sum()
    }

    /// Returns a snapshot of bounded LRU cache hit/miss/eviction and block I/O telemetry.
    pub fn stats(&self) -> IoStoreCacheStats {
        let cache = self.lock_cache();
        IoStoreCacheStats {
            hits: cache.hits,
            misses: cache.misses,
            evictions: cache.evictions,
            disk_block_reads: self.disk_block_reads.load(Ordering::Relaxed),
            cached_entries: cache.entries.len(),
            cached_bytes: cache.current_bytes,
            max_cache_bytes: cache.max_bytes,
        }
    }

    /// Clears all cached bulk slices without unmounting containers.
    pub fn clear_cache(&self) {
        self.lock_cache().clear();
    }

    /// Finds `(container_index, toc_entry_index)` for `chunk_id` across all mounted `.utoc` indices.
    /// Searches in reverse mount order so newer patch containers override base containers (UE5 rule).
    pub(super) fn locate_chunk(&self, chunk_id: &IoChunkId) -> Option<(usize, usize)> {
        if !chunk_id.is_valid() {
            return None;
        }
        for (ci, container) in self.containers.iter().enumerate().rev() {
            if let Some(entry_idx) = container.index.lookup_chunk_index(chunk_id) {
                return Some((ci, entry_idx));
            }
        }
        None
    }

    /// True if `chunk_id` is present in any mounted `.utoc` index.
    pub fn contains_chunk(&self, chunk_id: &IoChunkId) -> bool {
        self.locate_chunk(chunk_id).is_some()
    }

    /// Returns the uncompressed byte length of `chunk_id` if present in any mounted container.
    pub fn chunk_length(&self, chunk_id: &IoChunkId) -> Option<u64> {
        let (ci, entry_idx) = self.locate_chunk(chunk_id)?;
        self.containers[ci]
            .index
            .offset_lengths
            .get(entry_idx)
            .map(|ol| ol.length)
    }

    /// Reads an exact uncompressed byte slice `[offset .. offset + length]` from `chunk_id`,
    /// decompressing ONLY the compression blocks that overlap the requested byte range and
    /// caching the result in the bounded LRU cache.
    pub fn read_chunk_slice(
        &self,
        chunk_id: IoChunkId,
        offset: u64,
        length: usize,
    ) -> Result<Vec<u8>, IoStoreBulkError> {
        if !chunk_id.is_valid() {
            return Err(IoStoreBulkError::InvalidChunkId);
        }
        if length > format::MAX_SAFE_BULK_SLICE_BYTES {
            return Err(IoStoreBulkError::SliceTooLarge {
                requested: length,
                limit: format::MAX_SAFE_BULK_SLICE_BYTES,
            });
        }
        if length == 0 {
            return Ok(Vec::new());
        }

        let cache_key = BulkSliceKey {
            chunk_id,
            offset,
            length,
        };
        // Fast path only: the LRU lock is released before any disk I/O or decompression below,
        // so worker threads never serialize on it during `read_raw_block` / Oodle decode.
        if let Some(hit) = self.lock_cache().get(&cache_key) {
            return Ok(hit);
        }

        let (container_idx, entry_idx) = self
            .locate_chunk(&chunk_id)
            .ok_or(IoStoreBulkError::ChunkNotFound(chunk_id))?;

        let container = &self.containers[container_idx];
        let ol = *container
            .index
            .offset_lengths
            .get(entry_idx)
            .ok_or(IoStoreBulkError::ChunkNotFound(chunk_id))?;

        let slice_end = offset
            .checked_add(length as u64)
            .ok_or(IoStoreBulkError::SliceOutOfBounds {
                offset,
                length,
                chunk_length: ol.length,
            })?;
        if slice_end > ol.length {
            return Err(IoStoreBulkError::SliceOutOfBounds {
                offset,
                length,
                chunk_length: ol.length,
            });
        }

        let block_size = u64::from(container.index.header.compression_block_size);
        let abs_start = ol
            .offset
            .checked_add(offset)
            .ok_or(IoStoreBulkError::SliceOutOfBounds {
                offset,
                length,
                chunk_length: ol.length,
            })?;
        let abs_end = abs_start
            .checked_add(length as u64)
            .ok_or(IoStoreBulkError::SliceOutOfBounds {
                offset,
                length,
                chunk_length: ol.length,
            })?;

        let first_block = usize::try_from(abs_start / block_size).map_err(|_| IoStoreBulkError::BlockOutOfBounds {
            block_index: usize::MAX,
            block_count: container.index.compression_blocks.len(),
        })?;
        let last_block =
            usize::try_from((abs_end - 1) / block_size).map_err(|_| IoStoreBulkError::BlockOutOfBounds {
                block_index: usize::MAX,
                block_count: container.index.compression_blocks.len(),
            })?;

        let mut out = Vec::with_capacity(length);
        let mut offset_in_block = (abs_start % block_size) as usize;
        let mut remaining = length;
        let mut blocks_read = 0u64;

        for bi in first_block..=last_block {
            if remaining == 0 {
                break;
            }
            let blk = container
                .index
                .compression_blocks
                .get(bi)
                .ok_or(IoStoreBulkError::BlockOutOfBounds {
                    block_index: bi,
                    block_count: container.index.compression_blocks.len(),
                })?;

            let expected_uncomp = blk.uncompressed_size as usize;
            if expected_uncomp == 0 || expected_uncomp > format::MAX_SAFE_DECOMPRESSED_BLOCK_BYTES {
                return Err(IoStoreBulkError::TruncatedBlock {
                    block_index: bi,
                    expected: expected_uncomp,
                    actual: 0,
                });
            }

            let raw = container.read_raw_block(bi, blk)?;
            blocks_read = blocks_read.saturating_add(1);

            let method = container.index.method_name(blk.compression_method_index)?;
            let decoded =
                if blk.compression_method_index == 0 || method.is_empty() || method.eq_ignore_ascii_case("none") {
                    if raw.len() != expected_uncomp {
                        return Err(IoStoreBulkError::TruncatedBlock {
                            block_index: bi,
                            expected: expected_uncomp,
                            actual: raw.len(),
                        });
                    }
                    raw
                } else {
                    let decomp = self
                        .decompressor
                        .as_ref()
                        .ok_or_else(|| IoStoreBulkError::UnsupportedCompressionMethod(method.to_string()))?;
                    let dec = decomp(method, &raw, expected_uncomp).map_err(|detail| {
                        IoStoreBulkError::DecompressionFailed {
                            method: method.to_string(),
                            detail,
                        }
                    })?;
                    if dec.len() != expected_uncomp {
                        return Err(IoStoreBulkError::DecompressionFailed {
                            method: method.to_string(),
                            detail: format!("decoded {} bytes, expected {}", dec.len(), expected_uncomp),
                        });
                    }
                    dec
                };

            if offset_in_block >= decoded.len() {
                return Err(IoStoreBulkError::TruncatedBlock {
                    block_index: bi,
                    expected: offset_in_block + 1,
                    actual: decoded.len(),
                });
            }
            let take = remaining.min(decoded.len() - offset_in_block);
            out.extend_from_slice(&decoded[offset_in_block..offset_in_block + take]);
            remaining -= take;
            offset_in_block = 0;
        }

        self.disk_block_reads.fetch_add(blocks_read, Ordering::Relaxed);

        if out.len() != length {
            return Err(IoStoreBulkError::TruncatedBlock {
                block_index: last_block,
                expected: length,
                actual: out.len(),
            });
        }

        self.lock_cache().insert(cache_key, out.clone());
        Ok(out)
    }

    /// Reads `[relative_offset .. relative_offset + length]` from a UE 5.8.3 [`BulkDataDescriptor`],
    /// validating `BulkDataOffset`, `BulkDataSize`, and `BulkChunkId` (handling both
    /// `EIoChunkType::BulkData` and `OptionalBulkData`).
    pub fn read_bulk_descriptor_slice(
        &self,
        desc: &BulkDataDescriptor,
        relative_offset: u64,
        length: usize,
    ) -> Result<Vec<u8>, IoStoreBulkError> {
        if desc.is_unused() {
            return Err(IoStoreBulkError::InvalidBulkDescriptor("BULKDATA_Unused flag is set"));
        }
        if !desc.chunk_id.is_valid() {
            return Err(IoStoreBulkError::InvalidChunkId);
        }
        let base_offset = desc.bulk_offset.ok_or(IoStoreBulkError::InvalidBulkDescriptor(
            "BulkDataOffset is INDEX_NONE (0xFFFFFFFFFF)",
        ))?;
        let rel_end = relative_offset
            .checked_add(length as u64)
            .ok_or(IoStoreBulkError::SliceOutOfBounds {
                offset: relative_offset,
                length,
                chunk_length: desc.bulk_size,
            })?;
        if rel_end > desc.bulk_size {
            return Err(IoStoreBulkError::SliceOutOfBounds {
                offset: relative_offset,
                length,
                chunk_length: desc.bulk_size,
            });
        }
        let chunk_offset = base_offset
            .checked_add(relative_offset)
            .ok_or(IoStoreBulkError::SliceOutOfBounds {
                offset: relative_offset,
                length,
                chunk_length: desc.bulk_size,
            })?;

        // Resolve exact chunk id first; if OptionalPayload flag is set on a BulkData id, fall back
        // to the paired OptionalBulkData (.uptnl) chunk cleanly.
        let resolved_id = if self.contains_chunk(&desc.chunk_id) {
            desc.chunk_id
        } else if desc.is_optional_payload() {
            let opt_id = desc.chunk_id.with_chunk_type(IoChunkType::OptionalBulkData);
            if self.contains_chunk(&opt_id) {
                opt_id
            } else {
                return Err(IoStoreBulkError::ChunkNotFound(desc.chunk_id));
            }
        } else {
            return Err(IoStoreBulkError::ChunkNotFound(desc.chunk_id));
        };

        self.read_chunk_slice(resolved_id, chunk_offset, length)
    }

    // -----------------------------------------------------------------------
    // Nanite StreamablePages Leaf-Page Resolution & Decoding (Closes E001)
    // -----------------------------------------------------------------------

    /// Fetches the raw bytes (`FFixupChunk` + `PageDiskData`) of one streaming leaf page from
    /// `Nanite::FResources::StreamablePages` using `FPageStreamingState::{bulk_offset, bulk_size}`.
    pub fn read_nanite_streamable_page_bytes(
        &self,
        streamable_pages: &BulkDataDescriptor,
        page_state: &PageStreamingState,
    ) -> Result<Vec<u8>, IoStoreBulkError> {
        let bulk_size = page_state.bulk_size as usize;
        if bulk_size == 0 {
            return Err(IoStoreBulkError::InvalidBulkDescriptor(
                "FPageStreamingState::bulk_size is 0",
            ));
        }
        if bulk_size > nanite::offsets::MAX_SAFE_PAGE_BYTES {
            return Err(IoStoreBulkError::SliceTooLarge {
                requested: bulk_size,
                limit: nanite::offsets::MAX_SAFE_PAGE_BYTES,
            });
        }
        self.read_bulk_descriptor_slice(streamable_pages, u64::from(page_state.bulk_offset), bulk_size)
    }

    /// Resolves one Nanite streaming leaf page from `.utoc`/`.ucas` by
    /// `FPageStreamingState::{bulk_offset, bulk_size}` and feeds it directly into
    /// [`nanite::decode_nanite_page`].
    pub fn decode_nanite_leaf_page(
        &self,
        streamable_pages: &BulkDataDescriptor,
        page_state: &PageStreamingState,
        position_precision: i32,
        normal_precision: i32,
        target_lod_error: f32,
    ) -> Result<Vec<DecodedNaniteCluster>, IoStoreBulkError> {
        let page_bytes = self.read_nanite_streamable_page_bytes(streamable_pages, page_state)?;
        let clusters = decode_nanite_page(&page_bytes, position_precision, normal_precision, target_lod_error)?;
        Ok(clusters)
    }

    /// End-to-end live-memory + IoStore Nanite decoder ready for `ark-renderer-host/src/live/cache_mesh.rs`.
    ///
    /// Resolution order for every streaming leaf page (`num_root_pages..states.len()`):
    /// 1. CPU-resident `StreamablePages` (`nanite::read_nanite_streamable_page_bytes`, zero disk I/O),
    /// 2. CPU-staged `Nanite::GStreamingManager::PendingPages` (when `exe_base != 0`),
    /// 3. Direct `.utoc`/`.ucas` bulk read via `StreamablePages` `BulkDataDescriptor` + bounded LRU cache.
    ///
    /// When streaming leaf pages decode at `target_lod_error <= 0.0`, `FULL_LEAF` / `STREAMING_LEAF`
    /// clusters supersede coarse `ROOT_LEAF` parents so triangles are never double-drawn.
    pub fn decode_static_mesh_nanite_with_iostore(
        &self,
        reader: &impl MemoryReader,
        exe_base: u64,
        static_mesh_ptr: u64,
        target_lod_error: f32,
    ) -> Result<DecodedNaniteMesh, IoStoreBulkError> {
        let meta = read_static_mesh_nanite_header(reader, static_mesh_ptr)
            .filter(|m| m.has_nanite_data())
            .ok_or(IoStoreBulkError::InvalidBulkDescriptor(
                "UStaticMesh has no valid Nanite::FResources",
            ))?;

        let states = read_nanite_page_streaming_states(reader, &meta)
            .filter(|s| !s.is_empty())
            .ok_or(IoStoreBulkError::InvalidBulkDescriptor(
                "Nanite::FResources::PageStreamingStates unreadable or empty",
            ))?;

        let streamable_desc = read_nanite_streamable_bulk_descriptor(reader, meta.resources_ptr);
        let root_count = meta.num_root_pages.min(states.len() as u32);

        let mut staged_pages =
            if exe_base != 0 && meta.is_registered_in_streaming_manager() && (states.len() as u32) > root_count {
                read_streaming_manager_staged_pages(reader, exe_base, &meta, &states)
            } else {
                BTreeMap::new()
            };

        let mut streaming_clusters: Vec<DecodedNaniteCluster> = Vec::new();
        let mut streaming_groups: BTreeSet<u32> = BTreeSet::new();
        let mut streamable_pages_decoded = 0usize;
        let total_streaming_pages = (states.len() as u32).saturating_sub(root_count) as usize;

        for page_idx in root_count..(states.len() as u32) {
            let state = &states[page_idx as usize];
            let page_bytes = read_nanite_streamable_page_bytes(reader, &meta, &states, page_idx)
                .or_else(|| staged_pages.remove(&page_idx))
                .or_else(|| {
                    let desc = streamable_desc.as_ref()?;
                    if !desc.has_iostore_location() {
                        return None;
                    }
                    self.read_nanite_streamable_page_bytes(desc, state).ok()
                });

            let Some(bytes) = page_bytes else {
                continue;
            };
            if let Ok(decoded) =
                decode_nanite_page(&bytes, meta.position_precision, meta.normal_precision, target_lod_error)
            {
                if !decoded.is_empty() {
                    for c in &decoded {
                        streaming_groups.insert(c.group_index);
                    }
                    streaming_clusters.extend(decoded);
                    streamable_pages_decoded += 1;
                }
            }
        }

        let mut root_clusters: Vec<DecodedNaniteCluster> = Vec::new();
        let mut root_pages_decoded = 0usize;
        if meta.has_resident_root_data() {
            for root_idx in 0..root_count {
                let Some(bytes) = read_nanite_root_page_bytes(reader, &meta, &states, root_idx) else {
                    continue;
                };
                if let Ok(decoded) =
                    decode_nanite_page(&bytes, meta.position_precision, meta.normal_precision, target_lod_error)
                {
                    if !decoded.is_empty() {
                        root_clusters.extend(decoded);
                        root_pages_decoded += 1;
                    }
                }
            }
        }

        let source_cluster_count = streaming_clusters.len() + root_clusters.len();
        if source_cluster_count == 0 {
            return Err(IoStoreBulkError::InvalidBulkDescriptor(
                "no Nanite root or streamable leaf pages could be decoded",
            ));
        }

        let selected: Vec<DecodedNaniteCluster> = if streamable_pages_decoded > 0 {
            let all_streaming_loaded = total_streaming_pages > 0 && streamable_pages_decoded == total_streaming_pages;
            let mut combined = Vec::with_capacity(source_cluster_count);
            for c in streaming_clusters {
                combined.push(c);
            }
            if target_lod_error <= 0.0 {
                for c in root_clusters {
                    let is_full_leaf = (c.flags & nanite::offsets::NANITE_CLUSTER_FLAG_FULL_LEAF) != 0;
                    let superseded = streaming_groups.contains(&c.group_index);
                    // Retain root FULL_LEAF clusters (no finer children) and uncovered root shells
                    // under partial streaming; never double-draw coarse ROOT_LEAF parents!
                    if is_full_leaf || (!all_streaming_loaded && !superseded) {
                        combined.push(c);
                    }
                }
            }
            combined
        } else {
            root_clusters
        };

        let selected_cluster_count = selected.len();
        let mut mesh = merge_clusters_to_mesh(&selected);
        mesh.source_cluster_count = source_cluster_count;
        mesh.selected_cluster_count = selected_cluster_count;
        mesh.root_pages_decoded = root_pages_decoded;
        mesh.streamable_pages_decoded = streamable_pages_decoded;

        if mesh.positions.is_empty() || mesh.indices.is_empty() {
            return Err(IoStoreBulkError::InvalidBulkDescriptor(
                "merged Nanite clusters produced zero triangles",
            ));
        }
        Ok(mesh)
    }

    // -----------------------------------------------------------------------
    // Virtual Texture High-Res (512px-2048px) Chunk Slicing & Decoding (Closes E003)
    // -----------------------------------------------------------------------
}
