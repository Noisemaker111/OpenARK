//! FastCDC content-defined chunking + fixed-block chunking + Zstd CAS store + virtual catalog.

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::texwire_meta::{TexWireMeta, WireCodec};

/// Default Zstd compression level (level 3 = measured Pareto optimum on real ASE assets:
/// ~2.56x–3.51x ratio, ~270–340 MB/s compress, ~1,100–1,430 MB/s single-core decompress).
pub const DEFAULT_ZSTD_LEVEL: i32 = 3;

/// Chunking strategy for ingesting `.uasset`/`.umap` packages into the content-addressed store.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChunkMode {
    /// Content-defined FastCDC via 64-bit Gear rolling hash (matches misaligned SeekFree assets!).
    FastCdc {
        min_size: usize,
        avg_mask: u64,
        max_size: usize,
    },
    /// Fixed-size block chunking (for A/B comparison against FastCDC).
    Fixed { block_size: usize },
}

impl ChunkMode {
    /// Balanced 64 KiB average FastCDC (16 KiB min, 64 KiB avg, 256 KiB max):
    /// uses top-16-bit Gear rolling hash mask (full 48–64 byte context window per USENIX ATC '16 FastCDC).
    pub const fn fast_cdc_64k() -> Self {
        Self::FastCdc {
            min_size: 16 * 1024,
            avg_mask: 0xffff_0000_0000_0000, // 1 in 65536
            max_size: 256 * 1024,
        }
    }

    /// Finer 32 KiB average FastCDC (8 KiB min, 32 KiB avg, 128 KiB max) for maximal dedup.
    pub const fn fast_cdc_32k() -> Self {
        Self::FastCdc {
            min_size: 8 * 1024,
            avg_mask: 0xfffe_0000_0000_0000, // 1 in 32768
            max_size: 128 * 1024,
        }
    }

    pub const fn fixed_256k() -> Self {
        Self::Fixed {
            block_size: 256 * 1024,
        }
    }
}

fn gear_table() -> &'static [u64; 256] {
    static TABLE: OnceLock<[u64; 256]> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut t = [0u64; 256];
        let mut s: u64 = 0x9e37_79b9_7f4a_7c15;
        for slot in &mut t {
            s ^= s >> 12;
            s ^= s << 25;
            s ^= s >> 27;
            *slot = s.wrapping_mul(0x2545_f491_4f6c_dd1d);
        }
        t
    })
}

/// Splits `data` into `(start, end)` chunk byte ranges according to `mode`.
pub fn chunk_ranges(data: &[u8], mode: ChunkMode) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let n = data.len();
    if n == 0 {
        return out;
    }
    match mode {
        ChunkMode::Fixed { block_size } => {
            let bs = block_size.max(4096);
            let mut off = 0;
            while off < n {
                let end = (off + bs).min(n);
                out.push((off, end));
                off = end;
            }
        }
        ChunkMode::FastCdc {
            min_size,
            avg_mask,
            max_size,
        } => {
            let gear = gear_table();
            let mut off = 0;
            while off < n {
                let max_end = (off + max_size).min(n);
                let mut end = max_end;
                let scan_start = off + min_size;
                if scan_start < max_end {
                    let mut fp: u64 = 0;
                    for (i, &byte) in data[scan_start..max_end].iter().enumerate() {
                        fp = (fp << 1).wrapping_add(gear[byte as usize]);
                        if (fp & avg_mask) == 0 {
                            end = scan_start + i + 1;
                            break;
                        }
                    }
                }
                out.push((off, end));
                off = end;
            }
        }
    }
    out
}

/// RFC 8878 Zstd compression. With the `native-zstd` feature this is libzstd (bundled
/// C 1.6.0, frame-compatible with `ruzstd`/zstd CLI/Bun `zstd`); otherwise pure-Rust
/// `ruzstd`. Measured on the real L2 corpus (`read-bench`): pure-Rust decode runs at
/// ~380 MB/s vs ~1,100+ MB/s for native libzstd — the cold/catalog/Steam-chunk legs
/// were paying ~3x for no format reason. Enable `native-zstd` where a C compiler is
/// available at build time (it is not required to run the resulting binary).
pub fn zstd_compress_bytes(raw: &[u8], level: i32) -> io::Result<Vec<u8>> {
    #[cfg(feature = "native-zstd")]
    {
        zstd::bulk::compress(raw, level)
    }
    #[cfg(not(feature = "native-zstd"))]
    {
        use ruzstd::encoding::{compress_to_vec, CompressionLevel};
        let _ = level;
        Ok(compress_to_vec(raw, CompressionLevel::Fastest))
    }
}

/// RFC 8878 Zstd decompression (native libzstd with `native-zstd`, else `ruzstd`;
/// the native path falls back to `ruzstd` if it ever rejects a frame).
pub fn zstd_decompress_bytes(compressed: &[u8]) -> io::Result<Vec<u8>> {
    #[cfg(feature = "native-zstd")]
    {
        match zstd::bulk::decompress(compressed, 0) {
            Ok(out) => return Ok(out),
            Err(native_err) => {
                let mut decoder = ruzstd::decoding::StreamingDecoder::new(compressed)
                    .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, format!("zstd header: {native_err}")))?;
                let mut out = Vec::new();
                decoder.read_to_end(&mut out)?;
                return Ok(out);
            }
        }
    }
    #[allow(unreachable_code)]
    {
        let mut decoder = ruzstd::decoding::StreamingDecoder::new(compressed)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("zstd header: {e}")))?;
        let mut out = Vec::new();
        decoder.read_to_end(&mut out)?;
        Ok(out)
    }
}

/// Which Zstd backend is compiled in (`"native"` / `"ruzstd"`), for bench/reporting.
pub const ZSTD_BACKEND: &str = if cfg!(feature = "native-zstd") { "native" } else { "ruzstd" };

/// Compresses a chunk with Zstd level `level`, automatically falling back to raw uncompressed
/// bytes if Zstd does not save at least 2% (e.g., already-compressed Ogg Vorbis audio `.uasset`).
pub fn compress_chunk(raw: &[u8], level: i32) -> io::Result<(Vec<u8>, bool)> {
    let compressed = zstd_compress_bytes(raw, level)?;
    if compressed.len() + (raw.len() / 50) < raw.len() {
        Ok((compressed, true))
    } else {
        Ok((raw.to_vec(), false))
    }
}

/// Decompresses a chunk blob (or returns raw copy if `!is_zstd`), verifying exact `raw_len`.
pub fn decompress_chunk(payload: &[u8], raw_len: usize, is_zstd: bool) -> io::Result<Vec<u8>> {
    if !is_zstd {
        if payload.len() != raw_len {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("raw chunk len mismatch: got {} expected {raw_len}", payload.len()),
            ));
        }
        return Ok(payload.to_vec());
    }
    let out = zstd_decompress_bytes(payload)?;
    if out.len() != raw_len {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("zstd chunk len mismatch: got {} expected {raw_len}", out.len()),
        ));
    }
    Ok(out)
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChunkRef {
    pub hash: [u8; 32],
    pub file_offset: u64,
    pub raw_len: u32,
    pub wire_len: u32,
    pub is_zstd: bool,
    /// Optional explicit wire codec tag (backward compatible: `None` means `Zstd` if `is_zstd` else `Raw`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codec: Option<WireCodec>,
    /// Optional `ark-texwire` (`>40x` AV1/Hybrid-VL/BCn-RDO) texture chunk descriptor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub texwire: Option<TexWireMeta>,
}

impl ChunkRef {
    /// Effective wire codec, preserving full compatibility with legacy manifests.
    #[inline]
    pub fn effective_codec(&self) -> WireCodec {
        self.codec
            .unwrap_or(if self.is_zstd { WireCodec::Zstd } else { WireCodec::Raw })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileManifest {
    pub virtual_path: String,
    pub file_size: u64,
    pub sha256: [u8; 32],
    pub mtime_ticks: i64,
    /// Optional spatial tag `(x_cm, y_cm)` representing sublevel or biome world center for
    /// server-driven predictive prefetch.
    pub world_xy: Option<(i32, i32)>,
    pub chunks: Vec<ChunkRef>,
}

impl FileManifest {
    /// Returns the minimal slice of `ChunkRef`s overlapping `[offset, offset + len)` in `O(log C)`.
    pub fn chunks_for_range(&self, offset: u64, len: usize) -> &[ChunkRef] {
        if len == 0 || offset >= self.file_size || self.chunks.is_empty() {
            return &[];
        }
        let end = offset.saturating_add(len as u64).min(self.file_size);
        let first = self.chunks.partition_point(|c| c.file_offset + c.raw_len as u64 <= offset);
        let last = self.chunks.partition_point(|c| c.file_offset < end);
        if first >= last {
            &[]
        } else {
            &self.chunks[first..last]
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct IngestStats {
    pub files: u64,
    pub total_raw_bytes: u64,
    pub total_chunks: u64,
    pub unique_chunks: u64,
    pub unique_raw_bytes: u64,
    pub unique_wire_bytes: u64,
    pub zstd_chunks: u64,
    pub raw_fallback_chunks: u64,
}

impl IngestStats {
    pub fn dedup_ratio(&self) -> f64 {
        if self.unique_raw_bytes == 0 {
            1.0
        } else {
            self.total_raw_bytes as f64 / self.unique_raw_bytes as f64
        }
    }

    pub fn zstd_ratio(&self) -> f64 {
        if self.unique_wire_bytes == 0 {
            1.0
        } else {
            self.unique_raw_bytes as f64 / self.unique_wire_bytes as f64
        }
    }

    pub fn combined_ratio(&self) -> f64 {
        if self.unique_wire_bytes == 0 {
            1.0
        } else {
            self.total_raw_bytes as f64 / self.unique_wire_bytes as f64
        }
    }
}

/// Complete catalog of all virtual ASE files served by the live asset server.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct VirtualCatalog {
    pub files: BTreeMap<String, FileManifest>,
    /// Precomputed set of lowercase directory prefixes for O(1) `DirectoryExists`.
    pub dirs: Vec<String>,
    pub stats: IngestStats,
}

impl VirtualCatalog {
    pub fn rebuild_dirs(&mut self) {
        let mut set = std::collections::BTreeSet::new();
        for path in self.files.keys() {
            let mut cur = path.as_str();
            while let Some(idx) = cur.rfind('/') {
                cur = &cur[..idx];
                if !cur.is_empty() {
                    set.insert(cur.to_string());
                }
            }
        }
        self.dirs = set.into_iter().collect();
    }

    pub fn has_dir(&self, norm_dir: &str) -> bool {
        self.dirs.binary_search_by(|d| d.as_str().cmp(norm_dir)).is_ok()
    }
}

/// Stored chunk blob (already Zstd-compressed or raw fallback) in the server's CAS store.
#[derive(Clone, Debug)]
pub struct StoredChunk {
    pub raw_len: u32,
    pub is_zstd: bool,
    pub wire_bytes: Vec<u8>,
}

/// Content-addressed chunk store backing the live asset server.
/// Supports in-memory storage (for ultra-fast serving / testing) or disk-backed chunk files.
pub struct CasStore {
    root: Option<PathBuf>,
    chunks: HashMap<[u8; 32], StoredChunk>,
    pub catalog: VirtualCatalog,
    pub mode: ChunkMode,
    pub zstd_level: i32,
}

impl CasStore {
    pub fn in_memory(mode: ChunkMode, zstd_level: i32) -> Self {
        Self {
            root: None,
            chunks: HashMap::new(),
            catalog: VirtualCatalog::default(),
            mode,
            zstd_level,
        }
    }

    pub fn disk_backed(root: PathBuf, mode: ChunkMode, zstd_level: i32) -> io::Result<Self> {
        fs::create_dir_all(root.join("chunks"))?;
        Ok(Self {
            root: Some(root),
            chunks: HashMap::new(),
            catalog: VirtualCatalog::default(),
            mode,
            zstd_level,
        })
    }

    /// Strictly read-only ingest of a real file on disk into the CAS store.
    pub fn ingest_file(
        &mut self,
        disk_path: &Path,
        virtual_path: String,
        world_xy: Option<(i32, i32)>,
        max_bytes: Option<usize>,
    ) -> io::Result<u64> {
        let mut f = File::open(disk_path)?;
        let meta = f.metadata()?;
        let take = max_bytes
            .map(|m| (meta.len() as usize).min(m))
            .unwrap_or(meta.len() as usize);
        let mut buf = vec![0u8; take];
        f.read_exact(&mut buf)?;
        self.ingest_bytes(&buf, virtual_path, world_xy)?;
        Ok(take as u64)
    }

    /// Ingests an in-memory buffer into the CAS store, deduplicating and Zstd-compressing chunks.
    pub fn ingest_bytes(
        &mut self,
        data: &[u8],
        virtual_path: String,
        world_xy: Option<(i32, i32)>,
    ) -> io::Result<()> {
        let file_sha: [u8; 32] = Sha256::digest(data).into();
        let ranges = chunk_ranges(data, self.mode);
        let mut chunk_refs = Vec::with_capacity(ranges.len());

        for (start, end) in ranges {
            let slice = &data[start..end];
            let hash: [u8; 32] = Sha256::digest(slice).into();
            self.catalog.stats.total_chunks += 1;

            let (wire_len, is_zstd) = if let Some(existing) = self.chunks.get(&hash) {
                (existing.wire_bytes.len() as u32, existing.is_zstd)
            } else {
                let (wire_bytes, is_zstd) = compress_chunk(slice, self.zstd_level)?;
                let wire_len = wire_bytes.len() as u32;
                self.catalog.stats.unique_chunks += 1;
                self.catalog.stats.unique_raw_bytes += slice.len() as u64;
                self.catalog.stats.unique_wire_bytes += wire_len as u64;
                if is_zstd {
                    self.catalog.stats.zstd_chunks += 1;
                } else {
                    self.catalog.stats.raw_fallback_chunks += 1;
                }
                if let Some(root) = &self.root {
                    let h = crate::hex_hash(&hash);
                    let dir = root.join("chunks").join(&h[..2]);
                    fs::create_dir_all(&dir)?;
                    let path = dir.join(&h);
                    if !path.exists() {
                        fs::write(path, &wire_bytes)?;
                    }
                }
                self.chunks.insert(
                    hash,
                    StoredChunk {
                        raw_len: slice.len() as u32,
                        is_zstd,
                        wire_bytes,
                    },
                );
                (wire_len, is_zstd)
            };

            chunk_refs.push(ChunkRef {
                hash,
                file_offset: start as u64,
                raw_len: slice.len() as u32,
                wire_len,
                is_zstd,
                codec: Some(if is_zstd { WireCodec::Zstd } else { WireCodec::Raw }),
                texwire: None,
            });
        }

        self.catalog.stats.files += 1;
        self.catalog.stats.total_raw_bytes += data.len() as u64;

        self.catalog.files.insert(
            virtual_path.clone(),
            FileManifest {
                virtual_path,
                file_size: data.len() as u64,
                sha256: file_sha,
                mtime_ticks: 638_700_000_000_000_000,
                world_xy,
                chunks: chunk_refs,
            },
        );
        Ok(())
    }

    pub fn finalize_catalog(&mut self) {
        self.catalog.rebuild_dirs();
    }

    pub fn get_chunk(&self, hash: &[u8; 32]) -> Option<&StoredChunk> {
        self.chunks.get(hash)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fastcdc_deduplicates_misaligned_assets_where_fixed_fails() {
        // Shared 512 KiB pseudo-random texture payload embedded at offset 0 in file A
        // and shifted by 7,319 bytes in file B (simulating SeekFree inline packaging).
        let mut shared = vec![0u8; 512 * 1024];
        let mut state: u64 = 0x1234_5678_9abc_def0;
        for b in &mut shared {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            *b = (state & 0xff) as u8;
        }
        let mut file_a = Vec::new();
        file_a.extend_from_slice(&shared);
        file_a.extend_from_slice(&vec![0xAA; 16 * 1024]);

        let mut file_b = vec![0x55; 7_319]; // misaligned prefix like SeekFree inline offset!
        file_b.extend_from_slice(&shared);
        file_b.extend_from_slice(&vec![0xBB; 16 * 1024]);

        let mut cdc = CasStore::in_memory(ChunkMode::fast_cdc_32k(), 3);
        cdc.ingest_bytes(&file_a, "shootergame/content/a.uasset".into(), None).unwrap();
        cdc.ingest_bytes(&file_b, "shootergame/seekfreecontent/b.umap".into(), None).unwrap();

        let mut fixed = CasStore::in_memory(ChunkMode::Fixed { block_size: 32 * 1024 }, 3);
        fixed.ingest_bytes(&file_a, "shootergame/content/a.uasset".into(), None).unwrap();
        fixed.ingest_bytes(&file_b, "shootergame/seekfreecontent/b.umap".into(), None).unwrap();

        assert!(
            cdc.catalog.stats.dedup_ratio() > 1.55,
            "FastCDC must deduplicate shifted shared payload, got {:.2}x",
            cdc.catalog.stats.dedup_ratio()
        );
        assert!(
            fixed.catalog.stats.dedup_ratio() < 1.05,
            "Fixed chunking misses shifted payload, got {:.2}x",
            fixed.catalog.stats.dedup_ratio()
        );
    }

    #[test]
    fn chunks_for_range_returns_exact_minimal_overlap() {
        let data: Vec<u8> = (0..(300 * 1024)).map(|i| (i % 251) as u8).collect();
        let mut cas = CasStore::in_memory(ChunkMode::fast_cdc_32k(), 3);
        cas.ingest_bytes(&data, "shootergame/content/test.uasset".into(), None).unwrap();
        let mf = &cas.catalog.files["shootergame/content/test.uasset"];

        // Single-byte read at arbitrary offset touches exactly 1 chunk.
        let hit = mf.chunks_for_range(123_456, 1);
        assert_eq!(hit.len(), 1);
        assert!(hit[0].file_offset <= 123_456);
        assert!(hit[0].file_offset + hit[0].raw_len as u64 > 123_456);

        // Full-file range touches every chunk.
        assert_eq!(mf.chunks_for_range(0, data.len()).len(), mf.chunks.len());
    }
}
