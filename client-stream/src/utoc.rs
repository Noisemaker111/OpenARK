//! UE 5.8.3 IoStore (.utoc v8 + .ucas) parser, block mapper, and working-set analyzer.
//! Reads real Wildcard ASA IoStore containers directly (read-only) without copying or mutating game files.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

pub const TOC_MAGIC: &[u8; 16] = b"-==--==--==--==-";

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

#[derive(Debug, Clone, Copy)]
pub struct ChunkOffsetLength {
    pub offset: u64,
    pub length: u64,
}

#[derive(Debug, Clone, Copy)]
pub struct CompressionBlockEntry {
    /// Byte offset inside the `.ucas` container file.
    pub offset: u64,
    /// Stored (compressed) byte size in `.ucas`.
    pub compressed_size: u32,
    /// Uncompressed payload size (up to `compression_block_size`, 64 KiB in ASA).
    pub uncompressed_size: u32,
    /// `0` = Uncompressed, `1..=N` = index into `compression_methods` (`1` = "Oodle" in ASA).
    pub compression_method_index: u8,
}

#[derive(Debug, Clone, Copy)]
pub struct ChunkMeta {
    pub io_hash: [u8; 20],
    pub flags: u8,
}

#[derive(Debug, Clone)]
pub struct FileEntry {
    pub path: String,
    pub toc_entry_index: u32,
}

#[derive(Debug, Clone)]
pub struct IoStoreContainer {
    pub name: String,
    pub utoc_path: PathBuf,
    pub ucas_path: PathBuf,
    pub utoc_size: u64,
    pub ucas_size: u64,
    /// Logical `.ucas` size derived from `.utoc` compression blocks (16-byte aligned), valid even when `.ucas` is absent on disk.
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

fn read_u32_le(b: &[u8], off: usize) -> io::Result<u32> {
    let slice: [u8; 4] = b
        .get(off..off + 4)
        .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "truncated u32"))?
        .try_into()
        .unwrap();
    Ok(u32::from_le_bytes(slice))
}

fn read_u64_le(b: &[u8], off: usize) -> io::Result<u64> {
    let slice: [u8; 8] = b
        .get(off..off + 8)
        .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "truncated u64"))?
        .try_into()
        .unwrap();
    Ok(u64::from_le_bytes(slice))
}

fn read_u40_be(b: &[u8]) -> u64 {
    ((b[0] as u64) << 32)
        | ((b[1] as u64) << 24)
        | ((b[2] as u64) << 16)
        | ((b[3] as u64) << 8)
        | (b[4] as u64)
}

fn read_u40_le(b: &[u8]) -> u64 {
    (b[0] as u64)
        | ((b[1] as u64) << 8)
        | ((b[2] as u64) << 16)
        | ((b[3] as u64) << 24)
        | ((b[4] as u64) << 32)
}

fn read_u24_le(b: &[u8]) -> u32 {
    (b[0] as u32) | ((b[1] as u32) << 8) | ((b[2] as u32) << 16)
}

impl IoStoreContainer {
    /// Parse a UE 5.8.3 `.utoc` file (version 6..=8) and link it to its sibling `.ucas`.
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

        let version = data[16];
        let header_size = read_u32_le(&data, 20)?;
        let entry_count = read_u32_le(&data, 24)?;
        let compressed_block_entry_count = read_u32_le(&data, 28)?;
        let compressed_block_entry_size = read_u32_le(&data, 32)?;
        let compression_method_name_count = read_u32_le(&data, 36)?;
        let compression_method_name_length = read_u32_le(&data, 40)?;
        let compression_block_size = read_u32_le(&data, 44)?;
        let directory_index_size = read_u32_le(&data, 48)?;
        let partition_count = read_u32_le(&data, 52)?;
        let container_id = read_u64_le(&data, 56)?;
        let container_flags = data[80];
        let chunk_perfect_hash_seeds_count = read_u32_le(&data, 84)?;
        let partition_size = read_u64_le(&data, 88)?;
        let chunks_without_perfect_hash_count = read_u32_le(&data, 96)?;

        let header = TocHeader {
            version,
            header_size,
            entry_count,
            compressed_block_entry_count,
            compressed_block_entry_size,
            compression_method_name_count,
            compression_method_name_length,
            compression_block_size,
            directory_index_size,
            partition_count,
            container_id,
            container_flags,
            chunk_perfect_hash_seeds_count,
            partition_size,
            chunks_without_perfect_hash_count,
        };

        let mut off = header_size as usize;

        // 1. Chunk IDs (12 bytes each)
        let mut chunk_ids = Vec::with_capacity(entry_count as usize);
        for _ in 0..entry_count {
            let mut raw = [0u8; 12];
            raw.copy_from_slice(&data[off..off + 12]);
            chunk_ids.push(IoChunkId { raw });
            off += 12;
        }

        // 2. Chunk offset & lengths (10 bytes each: 5B BE offset + 5B BE length)
        let mut offset_lengths = Vec::with_capacity(entry_count as usize);
        for _ in 0..entry_count {
            let offset = read_u40_be(&data[off..off + 5]);
            let length = read_u40_be(&data[off + 5..off + 10]);
            offset_lengths.push(ChunkOffsetLength { offset, length });
            off += 10;
        }

        // 3. Perfect hash tables
        off += (chunk_perfect_hash_seeds_count as usize) * 4;
        off += (chunks_without_perfect_hash_count as usize) * 4;

        // 4. Compression blocks (12 bytes each)
        let mut compression_blocks = Vec::with_capacity(compressed_block_entry_count as usize);
        for _ in 0..compressed_block_entry_count {
            let block_offset = read_u40_le(&data[off..off + 5]);
            let compressed_size = read_u24_le(&data[off + 5..off + 8]);
            let uncompressed_size = read_u24_le(&data[off + 8..off + 11]);
            let compression_method_index = data[off + 11];
            compression_blocks.push(CompressionBlockEntry {
                offset: block_offset,
                compressed_size,
                uncompressed_size,
                compression_method_index,
            });
            off += compressed_block_entry_size as usize;
        }

        // 5. Compression method names
        let mut compression_methods = Vec::with_capacity(compression_method_name_count as usize);
        for _ in 0..compression_method_name_count {
            let raw = &data[off..off + compression_method_name_length as usize];
            let end = raw.iter().position(|&c| c == 0).unwrap_or(raw.len());
            compression_methods.push(String::from_utf8_lossy(&raw[..end]).to_string());
            off += compression_method_name_length as usize;
        }

        // 6. Optional signatures if signed flag (0x04) is set
        if (container_flags & 0x04) != 0 {
            let hash_size = read_u32_le(&data, off)? as usize;
            off += 4 + hash_size * 2 + (compressed_block_entry_count as usize) * 20;
        }

        // 7. DirectoryIndex
        let (mount_point, files) = if directory_index_size > 0 {
            let dir_slice = &data[off..off + directory_index_size as usize];
            parse_directory_index(dir_slice)?
        } else {
            (String::new(), Vec::new())
        };
        off += directory_index_size as usize;

        // 8. ChunkMetas (UE 5.8 v8 = 24 bytes: 20B FIoHash BLAKE3-160 + 1B flags + 3B pad)
        let remaining = data.len().saturating_sub(off);
        let meta_stride = if entry_count > 0 {
            remaining / (entry_count as usize)
        } else {
            0
        };
        let mut chunk_metas = Vec::with_capacity(entry_count as usize);
        if meta_stride >= 21 {
            for _ in 0..entry_count {
                let mut io_hash = [0u8; 20];
                io_hash.copy_from_slice(&data[off..off + 20]);
                let flags = data[off + 20];
                chunk_metas.push(ChunkMeta { io_hash, flags });
                off += meta_stride;
            }
        }

        let max_block_end = compression_blocks
            .iter()
            .map(|b| b.offset + b.compressed_size as u64)
            .max()
            .unwrap_or(0);
        let virtual_ucas_size = (max_block_end + 15) & !15;

        Ok(Self {
            name,
            utoc_path,
            ucas_path,
            utoc_size,
            ucas_size,
            virtual_ucas_size,
            header,
            chunk_ids,
            offset_lengths,
            compression_blocks,
            compression_methods,
            mount_point,
            files,
            chunk_metas,
        })
    }

    /// Return the inclusive-exclusive range of `compression_blocks` covering `toc_entry_index`.
    pub fn blocks_for_entry(&self, toc_entry_index: usize) -> Option<std::ops::Range<usize>> {
        let ol = self.offset_lengths.get(toc_entry_index)?;
        let bs = self.header.compression_block_size as u64;
        if bs == 0 || ol.length == 0 {
            return Some(0..0);
        }
        let first = (ol.offset / bs) as usize;
        let last = ((ol.offset + ol.length - 1) / bs) as usize;
        let end = (last + 1).min(self.compression_blocks.len());
        if first <= end {
            Some(first..end)
        } else {
            None
        }
    }

    /// Return the effective `.ucas` size (disk size if present, else `.utoc`-derived 16-byte aligned virtual size).
    pub fn effective_ucas_size(&self) -> u64 {
        if self.ucas_size > 0 {
            self.ucas_size
        } else {
            self.virtual_ucas_size
        }
    }

    /// Return the 16-byte aligned on-disk slot length for compression block `bi`
    /// (preserves exact inter-block alignment bytes for bit-exact HTTP Range parity).
    pub fn block_slot_len(&self, bi: usize) -> u32 {
        let blk = self.compression_blocks[bi];
        let aligned = (blk.compressed_size as u64 + 15) & !15;
        let next_off = self
            .compression_blocks
            .get(bi + 1)
            .map(|n| n.offset)
            .unwrap_or_else(|| self.effective_ucas_size());
        let max_avail = next_off.saturating_sub(blk.offset);
        aligned.min(max_avail).max(blk.compressed_size as u64) as u32
    }

    /// Return all `compression_blocks` indices whose 16-byte aligned slot `[offset, offset + slot_len)` overlaps inclusive `[start, end]`.
    pub fn blocks_overlapping_ucas_range(&self, start: u64, end: u64) -> Vec<usize> {
        let blocks = &self.compression_blocks;
        if blocks.is_empty() || end < start {
            return Vec::new();
        }
        // Binary search for first block with (offset + slot_len) > start
        let mut lo = 0usize;
        let mut hi = blocks.len();
        while lo < hi {
            let mid = (lo + hi) / 2;
            let b = blocks[mid];
            if b.offset + self.block_slot_len(mid) as u64 <= start {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        let mut out = Vec::new();
        for i in lo..blocks.len() {
            let b = blocks[i];
            if b.offset > end {
                break;
            }
            if b.offset + self.block_slot_len(i) as u64 > start {
                out.push(i);
            }
        }
        out
    }

    /// Find TOC entry index by 12-byte `FIoChunkId`.
    pub fn find_entry_by_chunk_id(&self, id: [u8; 12]) -> Option<usize> {
        self.chunk_ids.iter().position(|c| c.raw == id)
    }

    /// Find TOC entry index by 20-byte BLAKE3-160 `FIoHash`.
    pub fn find_entry_by_io_hash(&self, hash: [u8; 20]) -> Option<usize> {
        self.chunk_metas.iter().position(|m| m.io_hash == hash)
    }

    /// Read the exact raw stored bytes of a single `.ucas` compression block.
    pub fn read_raw_block(&self, file: &mut File, block_idx: usize) -> io::Result<Vec<u8>> {
        let blk = self.compression_blocks.get(block_idx).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, format!("block_idx {block_idx} out of range"))
        })?;
        file.seek(SeekFrom::Start(blk.offset))?;
        let mut buf = vec![0u8; blk.compressed_size as usize];
        file.read_exact(&mut buf)?;
        Ok(buf)
    }

    /// Total compressed bytes stored across all blocks referenced by `entry_indices` (deduplicated by block index).
    pub fn unique_block_bytes(&self, entry_indices: &[usize]) -> (usize, u64, u64) {
        let mut seen = vec![false; self.compression_blocks.len()];
        let mut count = 0usize;
        let mut comp_bytes = 0u64;
        let mut uncomp_bytes = 0u64;
        for &idx in entry_indices {
            if let Some(range) = self.blocks_for_entry(idx) {
                for b in range {
                    if !seen[b] {
                        seen[b] = true;
                        count += 1;
                        comp_bytes += self.compression_blocks[b].compressed_size as u64;
                        uncomp_bytes += self.compression_blocks[b].uncompressed_size as u64;
                    }
                }
            }
        }
        (count, comp_bytes, uncomp_bytes)
    }
}

fn parse_fstring(buf: &[u8], pos: &mut usize) -> io::Result<String> {
    let raw_len = i32::from_le_bytes(
        buf.get(*pos..*pos + 4)
            .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "fstring len"))?
            .try_into()
            .unwrap(),
    );
    *pos += 4;
    if raw_len == 0 {
        return Ok(String::new());
    }
    if raw_len > 0 {
        let n = raw_len as usize;
        let slice = buf
            .get(*pos..*pos + n)
            .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "fstring utf8"))?;
        *pos += n;
        let trimmed = slice.strip_suffix(&[0]).unwrap_or(slice);
        Ok(String::from_utf8_lossy(trimmed).to_string())
    } else {
        let n = (-raw_len) as usize;
        let byte_len = n * 2;
        let slice = buf
            .get(*pos..*pos + byte_len)
            .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "fstring utf16"))?;
        *pos += byte_len;
        let mut u16s = Vec::with_capacity(n);
        for chunk in slice.chunks_exact(2) {
            u16s.push(u16::from_le_bytes([chunk[0], chunk[1]]));
        }
        if u16s.last() == Some(&0) {
            u16s.pop();
        }
        Ok(String::from_utf16_lossy(&u16s))
    }
}

fn parse_directory_index(buf: &[u8]) -> io::Result<(String, Vec<FileEntry>)> {
    let mut pos = 0usize;
    let mount_point = parse_fstring(buf, &mut pos)?;

    let dir_count = read_u32_le(buf, pos)? as usize;
    pos += 4;
    let mut dirs = Vec::with_capacity(dir_count);
    for _ in 0..dir_count {
        dirs.push((
            read_u32_le(buf, pos)?,
            read_u32_le(buf, pos + 4)?,
            read_u32_le(buf, pos + 8)?,
            read_u32_le(buf, pos + 12)?,
        ));
        pos += 16;
    }

    let file_count = read_u32_le(buf, pos)? as usize;
    pos += 4;
    let mut files_raw = Vec::with_capacity(file_count);
    for _ in 0..file_count {
        files_raw.push((
            read_u32_le(buf, pos)?,
            read_u32_le(buf, pos + 4)?,
            read_u32_le(buf, pos + 8)?,
        ));
        pos += 12;
    }

    let str_count = read_u32_le(buf, pos)? as usize;
    pos += 4;
    let mut strings = Vec::with_capacity(str_count);
    for _ in 0..str_count {
        strings.push(parse_fstring(buf, &mut pos)?);
    }

    let mut out = Vec::with_capacity(file_count);
    if !dirs.is_empty() {
        walk_dir(0, "", &dirs, &files_raw, &strings, &mut out);
    }
    Ok((mount_point, out))
}

fn walk_dir(
    dir_idx: usize,
    prefix: &str,
    dirs: &[(u32, u32, u32, u32)],
    files: &[(u32, u32, u32)],
    strings: &[String],
    out: &mut Vec<FileEntry>,
) {
    let (name_idx, first_child, _next_sib, first_file) = dirs[dir_idx];
    let cur = if name_idx == u32::MAX {
        prefix.to_string()
    } else {
        let name = &strings[name_idx as usize];
        if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        }
    };

    let mut f = first_file;
    while f != u32::MAX {
        let (fname_idx, next_f, user_data) = files[f as usize];
        let fname = &strings[fname_idx as usize];
        let full = if cur.is_empty() {
            fname.clone()
        } else {
            format!("{cur}/{fname}")
        };
        out.push(FileEntry {
            path: full,
            toc_entry_index: user_data,
        });
        f = next_f;
    }

    let mut c = first_child;
    while c != u32::MAX {
        walk_dir(c as usize, &cur, dirs, files, strings, out);
        c = dirs[c as usize].2;
    }
}

/// Load every `.utoc` container inside a `Paks` directory, sorted by filename.
pub fn load_paks_dir(paks_dir: impl AsRef<Path>) -> io::Result<Vec<IoStoreContainer>> {
    let mut utocs: Vec<PathBuf> = fs::read_dir(paks_dir)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("utoc"))
        .collect();
    utocs.sort();

    let mut out = Vec::with_capacity(utocs.len());
    for p in utocs {
        out.push(IoStoreContainer::open(p)?);
    }
    Ok(out)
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

/// Categorize a virtual asset path into a high-level map/subsystem bucket for working-set analysis.
pub fn classify_asset_bucket(path: &str) -> String {
    let p = normalize_virtual_path(path);
    let parts: Vec<&str> = p.split('/').collect();
    if parts.len() >= 2
        && (parts[0].eq_ignore_ascii_case("Maps")
            || parts[0].eq_ignore_ascii_case("Mods")
            || parts[0].eq_ignore_ascii_case("PrimalEarth")
            || parts[0].eq_ignore_ascii_case("Genesis")
            || parts[0].eq_ignore_ascii_case("Genesis2")
            || parts[0].eq_ignore_ascii_case("Aberration")
            || parts[0].eq_ignore_ascii_case("Extinction")
            || parts[0].eq_ignore_ascii_case("ScorchedEarth")
            || parts[0].eq_ignore_ascii_case("Plugins"))
    {
        return format!("{}/{}", parts[0], parts[1]);
    }
    if !parts.is_empty() {
        return parts[0].to_string();
    }
    "Other".to_string()
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct BucketStats {
    pub bucket: String,
    pub files: usize,
    pub unique_blocks: usize,
    pub compressed_bytes: u64,
    pub uncompressed_bytes: u64,
    pub pct_of_total_ucas: f64,
}

/// Compute per-bucket working-set size across all loaded containers.
pub fn analyze_working_sets(containers: &[IoStoreContainer]) -> (u64, Vec<BucketStats>) {
    let total_ucas: u64 = containers.iter().map(|c| c.ucas_size).sum();

    // Map bucket -> (container_idx -> list of toc entry indices)
    let mut per_bucket: HashMap<String, HashMap<usize, Vec<usize>>> = HashMap::new();
    let mut file_counts: HashMap<String, usize> = HashMap::new();

    for (c_idx, c) in containers.iter().enumerate() {
        for f in &c.files {
            let bucket = classify_asset_bucket(&f.path);
            *file_counts.entry(bucket.clone()).or_default() += 1;
            per_bucket
                .entry(bucket)
                .or_default()
                .entry(c_idx)
                .or_default()
                .push(f.toc_entry_index as usize);
        }
    }

    let mut stats: Vec<BucketStats> = per_bucket
        .into_iter()
        .map(|(bucket, by_c)| {
            let mut blocks = 0usize;
            let mut comp = 0u64;
            let mut uncomp = 0u64;
            for (c_idx, entries) in by_c {
                let (b, cb, ub) = containers[c_idx].unique_block_bytes(&entries);
                blocks += b;
                comp += cb;
                uncomp += ub;
            }
            let pct = if total_ucas > 0 {
                (comp as f64 / total_ucas as f64) * 100.0
            } else {
                0.0
            };
            BucketStats {
                files: file_counts.get(&bucket).copied().unwrap_or(0),
                bucket,
                unique_blocks: blocks,
                compressed_bytes: comp,
                uncompressed_bytes: uncomp,
                pct_of_total_ucas: pct,
            }
        })
        .collect();

    stats.sort_by(|a, b| b.compressed_bytes.cmp(&a.compressed_bytes));
    (total_ucas, stats)
}
