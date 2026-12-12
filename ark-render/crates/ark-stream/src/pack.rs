//! Offline pre-compressed origin pack builder (`ark-stream pack-origin`) and zero-CPU,
//! lock-free `OriginPack` reader for `HttpServeHandle`.
//!
//! Eliminates the on-the-fly Zstd compression tail (`21.9 ms` cold p99 -> `< 1.5 ms` p99,
//! `>10x` lower server CPU/req) by compressing immutable 64 KiB blocks + optional `ark-texwire`
//! texture envelopes once offline into sharded binary files (`pack-XXXX.bin`) + a compact
//! SHA-256-verified O(1) index (`pack-index.bin`, 16 B/block).

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{sync_channel, SyncSender};
#[cfg(not(unix))]
use std::sync::Mutex;
use std::time::Instant;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::origin::{catalog_fingerprint, OriginFileMeta, OriginIndex, ORIGIN_BLOCK_SIZE};
use crate::texwire_codec::{try_encode_uasset_envelope, TexWirePackMode};
use crate::texwire_meta::{compress_block_with, WireCodec};
use crate::{hex_hash, StageMetric};

pub const PACK_INDEX_FILE: &str = "pack-index.bin";
pub const PACK_MANIFEST_FILE: &str = "pack-manifest.json";
pub const PACK_ENVELOPES_DIR: &str = "envelopes";

const PACK_MAGIC: [u8; 8] = *b"ARKPACK1";
const PACK_VERSION: u32 = 1;
const PACK_HEADER_LEN: usize = 96;
const PACK_ENTRY_LEN: usize = 16;
const DEFAULT_SHARD_MAX_BYTES: u64 = 1024 * 1024 * 1024; // 1 GiB per shard

#[derive(Clone, Debug)]
pub struct PackConfig {
    pub ark_root: PathBuf,
    pub out_dir: PathBuf,
    pub codec: WireCodec,
    pub texwire_mode: TexWirePackMode,
    pub skip_sm4: bool,
    pub threads: usize,
    pub max_shard_bytes: u64,
    pub dedup_blocks: bool,
}

impl Default for PackConfig {
    fn default() -> Self {
        let cpus = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);
        Self {
            ark_root: PathBuf::new(),
            out_dir: PathBuf::new(),
            codec: WireCodec::Zstd,
            texwire_mode: TexWirePackMode::Off,
            skip_sm4: true,
            threads: cpus.clamp(1, 16),
            max_shard_bytes: DEFAULT_SHARD_MAX_BYTES,
            dedup_blocks: true,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PackReport {
    pub ark_root: String,
    pub out_dir: String,
    pub catalog_fingerprint: String,
    pub codec: String,
    pub texwire_mode: String,
    pub files: usize,
    pub total_blocks: u64,
    pub unique_blocks: u64,
    pub dedup_saved_pct: f64,
    pub shards: usize,
    pub raw_bytes: u64,
    pub wire_bytes: u64,
    pub index_bytes: u64,
    pub wire_ratio: f64,
    pub texwire_envelopes: usize,
    pub texwire_raw_bytes: u64,
    pub texwire_wire_bytes: u64,
    pub elapsed_ms: f64,
    pub throughput_mb_s: f64,
    pub stages: Vec<StageMetric>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PackBlockEntry {
    pub shard_id: u16,
    pub offset: u64,
    pub wire_len: u32,
    pub raw_len: u32,
    pub codec: WireCodec,
}

impl PackBlockEntry {
    fn encode(&self) -> [u8; PACK_ENTRY_LEN] {
        let shard_and_off = ((self.shard_id as u64) << 48) | (self.offset & 0x0000_FFFF_FFFF_FFFF);
        let raw_and_codec = ((self.codec as u32) << 24) | (self.raw_len & 0x00FF_FFFF);
        let mut out = [0u8; PACK_ENTRY_LEN];
        out[0..8].copy_from_slice(&shard_and_off.to_le_bytes());
        out[8..12].copy_from_slice(&self.wire_len.to_le_bytes());
        out[12..16].copy_from_slice(&raw_and_codec.to_le_bytes());
        out
    }

    fn decode(b: &[u8; PACK_ENTRY_LEN]) -> io::Result<Self> {
        let shard_and_off = u64::from_le_bytes(b[0..8].try_into().unwrap());
        let wire_len = u32::from_le_bytes(b[8..12].try_into().unwrap());
        let raw_and_codec = u32::from_le_bytes(b[12..16].try_into().unwrap());
        let shard_id = (shard_and_off >> 48) as u16;
        let offset = shard_and_off & 0x0000_FFFF_FFFF_FFFF;
        let codec = WireCodec::from_byte((raw_and_codec >> 24) as u8)?;
        let raw_len = raw_and_codec & 0x00FF_FFFF;
        Ok(Self {
            shard_id,
            offset,
            wire_len,
            raw_len,
            codec,
        })
    }
}

struct CompressedBlockJob {
    raw_len: u32,
    codec: WireCodec,
    sha256: [u8; 32],
    wire_bytes: Vec<u8>,
}

struct FilePackWork {
    first: bool,
    last: bool,
    file_id: u32,
    blocks: Vec<CompressedBlockJob>,
    texwire_env: Option<(String, Vec<u8>, u64)>,
}

const RUN_BYTES: u64 = 8 * ORIGIN_BLOCK_SIZE as u64;

fn needs_envelope(meta: &OriginFileMeta, mode: TexWirePackMode) -> bool {
    mode != TexWirePackMode::Off && meta.lower_path.ends_with(".uasset")
        && (4096..=64 * 1024 * 1024).contains(&meta.size)
}

fn compress_run(
    ark_root: &Path,
    meta: &OriginFileMeta,
    codec: WireCodec,
    texwire_mode: TexWirePackMode,
    start: u64,
    tx: &SyncSender<io::Result<FilePackWork>>,
) -> io::Result<()> {
    let disk_path = ark_root.join(&meta.rel_path);
    let mut f = File::open(&disk_path)?;
    if start != 0 {
        f.seek(SeekFrom::Start(start))?;
    }

    // For potential UTexture2D .uasset files when texwire is active, read whole file once (capped at 64 MiB).
    let mut texwire_env = None;
    let whole_buf: Option<Vec<u8>> = if needs_envelope(meta, texwire_mode) {
        let mut buf = vec![0u8; meta.size as usize];
        f.read_exact(&mut buf)?;
        if let Ok(Some(env)) = try_encode_uasset_envelope(&buf, &meta.rel_path, texwire_mode) {
            let encoded = env.encode();
            texwire_env = Some((meta.rel_path.clone(), encoded, meta.size));
        }
        Some(buf)
    } else {
        None
    };

    // Hand off runs, never an entire file or archive. The writer consumes them
    // in catalog order, preserving offsets and the first occurrence of duplicates.
    let mut raw = vec![0u8; ORIGIN_BLOCK_SIZE.min(meta.size as usize)];
    let mut offset = start;
    loop {
        let first = offset == 0;
        let mut blocks = Vec::with_capacity(8);
        while offset < meta.size && blocks.len() < 8 {
            let want = (meta.size - offset).min(ORIGIN_BLOCK_SIZE as u64) as usize;
            let slice = if let Some(ref buf) = whole_buf {
                &buf[offset as usize..offset as usize + want]
            } else {
                f.read_exact(&mut raw[..want])?;
                &raw[..want]
            };
            let (wire_bytes, used_codec) = compress_block_with(slice, codec)?;
            blocks.push(CompressedBlockJob {
                raw_len: want as u32,
                codec: used_codec,
                sha256: Sha256::digest(slice).into(),
                wire_bytes,
            });
            offset += want as u64;
        }
        let last = whole_buf.is_none() || offset == meta.size;
        let work = FilePackWork {
            first, last, file_id: meta.file_id, blocks, texwire_env: texwire_env.take(),
        };
        tx.send(Ok(work)).map_err(|_| io::Error::other("pack writer stopped"))?;
        if last {
            return Ok(());
        }
    }
}

/// Offline pre-compressed origin pack builder.
/// Strictly read-only against `cfg.ark_root`; writes sharded wire blocks, optional `ark-texwire`
/// `.arkc` envelopes, SHA-256-verified `pack-index.bin`, and `pack-manifest.json` into `cfg.out_dir`.
pub fn pack_origin(cfg: &PackConfig) -> io::Result<PackReport> {
    if cfg.codec.is_texwire() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "base block codec must be zstd, lz4, or raw (use --texwire for texture envelopes)",
        ));
    }
    let run_id = format!("pack-origin-{}", std::process::id());
    let t_all = Instant::now();

    let t_scan = Instant::now();
    let index = OriginIndex::scan(&cfg.ark_root, cfg.skip_sm4)?;
    let scan_ms = t_scan.elapsed().as_secs_f64() * 1000.0;
    let fp = catalog_fingerprint(&index.files);

    fs::create_dir_all(&cfg.out_dir)?;
    let env_root = cfg.out_dir.join(PACK_ENVELOPES_DIR);
    if cfg.texwire_mode != TexWirePackMode::Off {
        fs::create_dir_all(&env_root)?;
    }

    let n_files = index.files.len();
    let t_comp = Instant::now();
    // Stripe consecutive runs across producers, so even one huge map can use all workers.
    // Textures need the whole asset for envelope generation; schedule each only once.
    let mut jobs = Vec::new();
    for meta in &index.files {
        let runs = if needs_envelope(meta, cfg.texwire_mode) { 1 } else { meta.size.div_ceil(RUN_BYTES).max(1) };
        jobs.extend((0..runs).map(|n| (meta, n * RUN_BYTES)));
    }
    let workers = cfg.threads.max(1).min(jobs.len().max(1));
    let mut shard_id: u16 = 0;
    let mut shard_off: u64 = 0;
    let open_shard = |dir: &Path, id: u16| -> io::Result<BufWriter<File>> {
        let p = dir.join(format!("pack-{id:04}.bin"));
        Ok(BufWriter::with_capacity(1 << 20, File::create(p)?))
    };
    let mut shard_writer = open_shard(&cfg.out_dir, shard_id)?;

    let mut file_block_offsets: Vec<u64> = Vec::with_capacity(n_files + 1);
    let mut entries: Vec<PackBlockEntry> = Vec::new();
    let mut dedup: HashMap<[u8; 32], PackBlockEntry> = HashMap::new();
    let mut unique_blocks = 0u64;
    let mut wire_bytes_written = 0u64;
    let mut texwire_envelopes = 0usize;
    let mut texwire_raw_bytes = 0u64;
    let mut texwire_wire_bytes = 0u64;

    let mut consume = |work: FilePackWork| -> io::Result<()> {
        if work.first {
            debug_assert_eq!(work.file_id as usize, file_block_offsets.len());
            file_block_offsets.push(entries.len() as u64);
        }

        if let Some((rel_path, env_bytes, raw_sz)) = work.texwire_env {
            let env_path = env_root.join(format!("{rel_path}.arkc"));
            if let Some(parent) = env_path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&env_path, &env_bytes)?;
            texwire_envelopes += 1;
            texwire_raw_bytes += raw_sz;
            texwire_wire_bytes += env_bytes.len() as u64;
        }

        for blk in work.blocks {
            if cfg.dedup_blocks {
                if let Some(&existing) = dedup.get(&blk.sha256) {
                    if existing.raw_len == blk.raw_len {
                        entries.push(existing);
                        continue;
                    }
                }
            }
            let wlen = blk.wire_bytes.len() as u64;
            if shard_off > 0 && shard_off + wlen > cfg.max_shard_bytes {
                shard_writer.flush()?;
                shard_id = shard_id.checked_add(1).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::Other, "exceeded 65535 pack shards")
                })?;
                shard_off = 0;
                shard_writer = open_shard(&cfg.out_dir, shard_id)?;
            }
            shard_writer.write_all(&blk.wire_bytes)?;
            let entry = PackBlockEntry {
                shard_id,
                offset: shard_off,
                wire_len: blk.wire_bytes.len() as u32,
                raw_len: blk.raw_len,
                codec: blk.codec,
            };
            shard_off += wlen;
            wire_bytes_written += wlen;
            unique_blocks += 1;
            if cfg.dedup_blocks {
                dedup.insert(blk.sha256, entry);
            }
            entries.push(entry);
        }
        Ok(())
    };
    std::thread::scope(|scope| -> io::Result<()> {
        let mut streams = Vec::with_capacity(workers);
        for worker in 0..workers {
            let (tx, rx) = sync_channel(0);
            streams.push(rx);
            let runs = &jobs;
            scope.spawn(move || {
                for &(meta, start) in runs.iter().skip(worker).step_by(workers) {
                    if let Err(e) = compress_run(&cfg.ark_root, meta, cfg.codec, cfg.texwire_mode, start, &tx) {
                        let _ = tx.send(Err(e));
                        return;
                    }
                }
            });
        }
        // Dropping all receivers on any error releases every waiting producer.
        for i in 0..jobs.len() {
            loop {
                let work = streams[i % workers].recv()
                    .map_err(|_| io::Error::other("pack worker disconnected"))??;
                let last = work.last;
                consume(work)?;
                if last {
                    break;
                }
            }
        }
        Ok(())
    })?;
    let comp_ms = t_comp.elapsed().as_secs_f64() * 1000.0;
    let t_write = Instant::now();
    file_block_offsets.push(entries.len() as u64);
    shard_writer.flush()?;
    let shard_count = (shard_id as usize) + 1;
    let total_blocks = entries.len() as u64;

    // Encode pack-index.bin with full SHA-256 integrity over metadata + offset table + entries.
    let mut body = Vec::with_capacity(file_block_offsets.len() * 8 + entries.len() * PACK_ENTRY_LEN);
    for &off in &file_block_offsets {
        body.extend_from_slice(&off.to_le_bytes());
    }
    for e in &entries {
        body.extend_from_slice(&e.encode());
    }

    let mut header = Vec::with_capacity(PACK_HEADER_LEN);
    header.extend_from_slice(&PACK_MAGIC);
    header.extend_from_slice(&PACK_VERSION.to_le_bytes());
    header.extend_from_slice(&(ORIGIN_BLOCK_SIZE as u32).to_le_bytes());
    header.extend_from_slice(&fp.to_le_bytes());
    header.extend_from_slice(&(n_files as u32).to_le_bytes());
    header.extend_from_slice(&(shard_count as u32).to_le_bytes());
    header.extend_from_slice(&total_blocks.to_le_bytes());
    header.extend_from_slice(&index.total_raw_bytes.to_le_bytes());
    header.extend_from_slice(&wire_bytes_written.to_le_bytes());
    header.push(cfg.codec as u8);
    header.push(u8::from(texwire_envelopes > 0));
    header.extend_from_slice(&[0u8; 6]); // reserved -> header[0..64]
    debug_assert_eq!(header.len(), 64);

    let mut hasher = Sha256::new();
    hasher.update(&header[8..64]);
    hasher.update(&body);
    let sha: [u8; 32] = hasher.finalize().into();
    header.extend_from_slice(&sha);
    debug_assert_eq!(header.len(), PACK_HEADER_LEN);

    let index_bytes = (header.len() + body.len()) as u64;
    let tmp_idx = cfg.out_dir.join("pack-index.bin.tmp");
    let final_idx = cfg.out_dir.join(PACK_INDEX_FILE);
    {
        let mut out = BufWriter::with_capacity(256 * 1024, File::create(&tmp_idx)?);
        out.write_all(&header)?;
        out.write_all(&body)?;
        out.flush()?;
    }
    fs::rename(&tmp_idx, &final_idx)?;
    let write_ms = t_write.elapsed().as_secs_f64() * 1000.0;
    let elapsed_ms = t_all.elapsed().as_secs_f64() * 1000.0;

    let stages = vec![
        StageMetric {
            run: run_id.clone(),
            stage: "pack_scan".into(),
            ms: scan_ms,
            bytes_in: index.total_raw_bytes,
            bytes_out: 0,
            items: n_files as u64,
        },
        StageMetric {
            run: run_id.clone(),
            stage: "pack_compress_and_write_shards".into(),
            ms: comp_ms,
            bytes_in: index.total_raw_bytes,
            bytes_out: wire_bytes_written,
            items: total_blocks,
        },
        StageMetric {
            run: run_id,
            stage: "pack_finalize_index".into(),
            ms: write_ms,
            bytes_in: total_blocks * PACK_ENTRY_LEN as u64,
            bytes_out: index_bytes,
            items: shard_count as u64,
        },
    ];

    let dedup_saved_pct = if total_blocks == 0 {
        0.0
    } else {
        (1.0 - unique_blocks as f64 / total_blocks as f64) * 100.0
    };
    let wire_ratio = if wire_bytes_written == 0 {
        0.0
    } else {
        index.total_raw_bytes as f64 / wire_bytes_written as f64
    };
    let throughput_mb_s = (index.total_raw_bytes as f64 / 1e6) / (elapsed_ms / 1000.0).max(1e-9);

    let report = PackReport {
        ark_root: cfg.ark_root.display().to_string(),
        out_dir: cfg.out_dir.display().to_string(),
        catalog_fingerprint: format!("{fp:016x}"),
        codec: cfg.codec.as_str().to_string(),
        texwire_mode: cfg.texwire_mode.as_str().to_string(),
        files: n_files,
        total_blocks,
        unique_blocks,
        dedup_saved_pct: (dedup_saved_pct * 100.0).round() / 100.0,
        shards: shard_count,
        raw_bytes: index.total_raw_bytes,
        wire_bytes: wire_bytes_written,
        index_bytes,
        wire_ratio: (wire_ratio * 1000.0).round() / 1000.0,
        texwire_envelopes,
        texwire_raw_bytes,
        texwire_wire_bytes,
        elapsed_ms: (elapsed_ms * 10.0).round() / 10.0,
        throughput_mb_s: (throughput_mb_s * 10.0).round() / 10.0,
        stages,
    };

    let manifest_path = cfg.out_dir.join(PACK_MANIFEST_FILE);
    if let Ok(json) = serde_json::to_string_pretty(&report) {
        let _ = fs::write(manifest_path, json);
    }

    Ok(report)
}

// ===========================================================================
// Zero-CPU Lock-Free Pre-Compressed Pack Reader (used by `HttpServeHandle`)
// ===========================================================================

#[cfg(unix)]
struct ShardHandle(File);

#[cfg(not(unix))]
struct ShardHandle(Mutex<File>);

impl ShardHandle {
    fn open(path: &Path) -> io::Result<Self> {
        let f = File::open(path)?;
        #[cfg(unix)]
        {
            Ok(Self(f))
        }
        #[cfg(not(unix))]
        {
            Ok(Self(Mutex::new(f)))
        }
    }

    fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::FileExt;
            let mut pos = 0usize;
            while pos < buf.len() {
                let n = self.0.read_at(&mut buf[pos..], offset + pos as u64)?;
                if n == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "unexpected EOF reading pre-compressed pack shard",
                    ));
                }
                pos += n;
            }
            Ok(())
        }
        #[cfg(not(unix))]
        {
            use std::io::{Seek, SeekFrom};
            let mut f = self.0.lock().unwrap();
            f.seek(SeekFrom::Start(offset))?;
            f.read_exact(buf)
        }
    }
}

/// Immutable, thread-safe, zero-CPU pre-compressed block store opened by `ark-stream serve --pack-dir`.
pub struct OriginPack {
    pub pack_dir: PathBuf,
    pub catalog_fingerprint: u64,
    pub default_codec: WireCodec,
    pub total_blocks: u64,
    pub wire_total_bytes: u64,
    pub envelopes_dir: Option<PathBuf>,
    file_block_offsets: Vec<u64>,
    entries: Vec<PackBlockEntry>,
    shards: Vec<ShardHandle>,
}

impl OriginPack {
    pub fn open(pack_dir: &Path, expected_fingerprint: u64) -> io::Result<Self> {
        let idx_path = pack_dir.join(PACK_INDEX_FILE);
        let bytes = fs::read(&idx_path)?;
        if bytes.len() < PACK_HEADER_LEN {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "pack-index.bin truncated"));
        }
        if &bytes[0..8] != PACK_MAGIC {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid pack-index.bin magic"));
        }
        let version = u32::from_le_bytes(bytes[8..12].try_into().unwrap());
        let block_size = u32::from_le_bytes(bytes[12..16].try_into().unwrap());
        if version != PACK_VERSION || block_size != ORIGIN_BLOCK_SIZE as u32 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unsupported pack version={version} block_size={block_size}"),
            ));
        }
        let fp = u64::from_le_bytes(bytes[16..24].try_into().unwrap());
        let file_count = u32::from_le_bytes(bytes[24..28].try_into().unwrap()) as usize;
        let shard_count = u32::from_le_bytes(bytes[28..32].try_into().unwrap()) as usize;
        let total_blocks = u64::from_le_bytes(bytes[32..40].try_into().unwrap());
        let _raw_total_bytes = u64::from_le_bytes(bytes[40..48].try_into().unwrap());
        let wire_total_bytes = u64::from_le_bytes(bytes[48..56].try_into().unwrap());
        let default_codec = WireCodec::from_byte(bytes[56])?;
        let expected_sha = &bytes[64..96];

        let body = &bytes[PACK_HEADER_LEN..];
        let want_body = (file_count + 1)
            .checked_mul(8)
            .and_then(|a| a.checked_add((total_blocks as usize).checked_mul(PACK_ENTRY_LEN)?))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "pack index size overflow"))?;
        if body.len() != want_body {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("pack index body size mismatch: got {} expected {want_body}", body.len()),
            ));
        }
        let mut hasher = Sha256::new();
        hasher.update(&bytes[8..64]);
        hasher.update(body);
        let actual_sha: [u8; 32] = hasher.finalize().into();
        if actual_sha.as_slice() != expected_sha {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "pack-index.bin SHA-256 mismatch (got {})",
                    hex_hash(&actual_sha)
                ),
            ));
        }

        if expected_fingerprint != 0 && fp != expected_fingerprint {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "pack catalog fingerprint mismatch: pack={fp:016x} index={expected_fingerprint:016x}"
                ),
            ));
        }

        let mut pos = 0usize;
        let mut file_block_offsets = Vec::with_capacity(file_count + 1);
        for _ in 0..=file_count {
            file_block_offsets.push(u64::from_le_bytes(body[pos..pos + 8].try_into().unwrap()));
            pos += 8;
        }
        let mut entries = Vec::with_capacity(total_blocks as usize);
        for _ in 0..total_blocks {
            let raw_e: [u8; PACK_ENTRY_LEN] = body[pos..pos + PACK_ENTRY_LEN].try_into().unwrap();
            let e = PackBlockEntry::decode(&raw_e)?;
            if (e.shard_id as usize) >= shard_count {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("pack entry references missing shard {}", e.shard_id),
                ));
            }
            entries.push(e);
            pos += PACK_ENTRY_LEN;
        }

        let mut shards = Vec::with_capacity(shard_count);
        for sid in 0..shard_count {
            let p = pack_dir.join(format!("pack-{sid:04}.bin"));
            shards.push(ShardHandle::open(&p)?);
        }

        let env_candidate = pack_dir.join(PACK_ENVELOPES_DIR);
        let envelopes_dir = env_candidate.is_dir().then_some(env_candidate);

        Ok(Self {
            pack_dir: pack_dir.to_path_buf(),
            catalog_fingerprint: fp,
            default_codec,
            total_blocks,
            wire_total_bytes,
            envelopes_dir,
            file_block_offsets,
            entries,
            shards,
        })
    }

    /// O(1) lock-free lookup of a pre-compressed block entry.
    #[inline]
    pub fn entry(&self, file_id: u32, block_idx: u32) -> Option<PackBlockEntry> {
        let fid = file_id as usize;
        let start = *self.file_block_offsets.get(fid)?;
        let end = *self.file_block_offsets.get(fid + 1)?;
        let idx = start.checked_add(block_idx as u64)?;
        if idx >= end {
            return None;
        }
        self.entries.get(idx as usize).copied()
    }

    /// Reads pre-compressed wire bytes for `[first..=last]` into `scratch` using coalesced `pread`
    /// syscalls (1 single syscall for contiguous runs!). Returns `(entry, start_in_scratch, end_in_scratch)`.
    pub fn read_run_into(
        &self,
        file_id: u32,
        first: u32,
        last: u32,
        scratch: &mut Vec<u8>,
    ) -> io::Result<Vec<(PackBlockEntry, usize, usize)>> {
        let count = (last - first + 1) as usize;
        let mut plan: Vec<PackBlockEntry> = Vec::with_capacity(count);
        let mut total_wire = 0usize;
        for b in first..=last {
            let e = self.entry(file_id, b).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("pack missing file_id={file_id} block={b}"),
                )
            })?;
            total_wire += e.wire_len as usize;
            plan.push(e);
        }
        scratch.resize(total_wire, 0);

        let mut spans = Vec::with_capacity(count);
        let mut dst_off = 0usize;
        let mut i = 0usize;
        while i < plan.len() {
            let shard_id = plan[i].shard_id;
            let run_file_off = plan[i].offset;
            let run_dst_start = dst_off;
            let mut run_bytes = plan[i].wire_len as usize;
            spans.push((plan[i], dst_off, dst_off + plan[i].wire_len as usize));
            dst_off += plan[i].wire_len as usize;
            let mut expected_next_off = run_file_off + plan[i].wire_len as u64;
            i += 1;
            while i < plan.len()
                && plan[i].shard_id == shard_id
                && plan[i].offset == expected_next_off
            {
                let len = plan[i].wire_len as usize;
                spans.push((plan[i], dst_off, dst_off + len));
                dst_off += len;
                run_bytes += len;
                expected_next_off += len as u64;
                i += 1;
            }
            self.shards[shard_id as usize]
                .read_exact_at(run_file_off, &mut scratch[run_dst_start..run_dst_start + run_bytes])?;
        }
        Ok(spans)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::texwire_codec::tests::make_synthetic_uasset_dxt1;
    use crate::texwire_meta::decompress_block_with;

    #[test]
    fn ordered_runs_keep_offsets_and_partial_tails_across_workers() {
        let base = std::env::temp_dir().join(format!("ark-pack-order-{}", std::process::id()));
        fs::create_dir(&base).unwrap();
        let root = base.join("root");
        let dir = root.join("ShooterGame/Content/PrimalEarth");
        fs::create_dir_all(&dir).unwrap();
        let mut expected = Vec::new();
        for i in 0..3 {
            let file: Vec<u8> = (0..RUN_BYTES as usize * 2 + i + 1)
                .map(|j| (j / ORIGIN_BLOCK_SIZE + i * 32) as u8).collect();
            fs::write(dir.join(format!("level{i}.umap")), &file).unwrap();
            expected.extend(file);
        }
        for threads in [1, 4] {
            let out = base.join(threads.to_string());
            pack_origin(&PackConfig {
                ark_root: root.clone(), out_dir: out.clone(), threads, codec: WireCodec::Raw,
                dedup_blocks: false, ..Default::default()
            }).unwrap();
            assert!(fs::read(out.join("pack-0000.bin")).unwrap() == expected);
        }
        assert_eq!(fs::read(base.join("1").join(PACK_INDEX_FILE)).unwrap(),
                   fs::read(base.join("4").join(PACK_INDEX_FILE)).unwrap());
        fs::remove_dir_all(base).unwrap();
    }

    // Run in its own process so VmHWM belongs to this workload alone.
    #[test]
    #[ignore = "1 GiB offline pack resource benchmark"]
    fn pack_memory_bench() {
        let base = std::env::temp_dir().join(format!("ark-pack-memory-{}", std::process::id()));
        fs::create_dir(&base).unwrap();
        let root = base.join("root");
        let dir = root.join("ShooterGame/Content/PrimalEarth");
        fs::create_dir_all(&dir).unwrap();
        for i in 0..8 {
            let file = File::create(dir.join(format!("level{i}.umap"))).unwrap();
            file.set_len(128 * 1024 * 1024).unwrap();
            file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000)).unwrap();
        }
        // Raw isolates staging overhead from codec cost. All blocks deduplicate to one.
        let out = base.join("out");
        let report = pack_origin(&PackConfig {
            ark_root: root, out_dir: out.clone(), threads: 4, codec: WireCodec::Raw,
            ..Default::default()
        }).unwrap();
        let status = fs::read_to_string("/proc/self/status").unwrap_or_default();
        println!("peak {:?} stages {:?} index {:x}", status.lines().find(|s| s.starts_with("VmHWM")),
            report.stages, Sha256::digest(fs::read(out.join(PACK_INDEX_FILE)).unwrap()));
        assert_eq!(report.total_blocks, 16384);
        assert_eq!(report.unique_blocks, 1);
        assert_eq!(fs::read(out.join("pack-0000.bin")).unwrap(), vec![0; ORIGIN_BLOCK_SIZE]);
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn pack_origin_roundtrips_blocks_dedup_and_texwire_envelopes() {
        let base = std::env::temp_dir().join(format!(
            "ark-pack-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let root = base.join("root");
        let pack_dir = base.join("pack");
        let dir = root.join("ShooterGame/Content/PrimalEarth");
        fs::create_dir_all(&dir).unwrap();

        // File 1: duplicate 64 KiB blocks to prove content dedup + coalesced/non-coalesced reads
        let blk_a: Vec<u8> = (0..ORIGIN_BLOCK_SIZE).map(|i| ((i * 7) % 19) as u8).collect();
        let blk_b: Vec<u8> = (0..ORIGIN_BLOCK_SIZE).map(|i| ((i * 13 + 3) % 23) as u8).collect();
        let mut f1 = Vec::new();
        f1.extend_from_slice(&blk_a);
        f1.extend_from_slice(&blk_b);
        f1.extend_from_slice(&blk_a); // exact dup of block 0!
        f1.extend_from_slice(&blk_b[..12345]);
        fs::write(dir.join("MeshA.uasset"), &f1).unwrap();

        // File 2: cooked DXT1 texture uasset
        let tex = make_synthetic_uasset_dxt1(128, 128);
        fs::write(dir.join("T_Rock_D.uasset"), &tex).unwrap();

        let report = pack_origin(&PackConfig {
            ark_root: root.clone(),
            out_dir: pack_dir.clone(),
            codec: WireCodec::Zstd,
            texwire_mode: TexWirePackMode::Rdo,
            skip_sm4: true,
            threads: 2,
            max_shard_bytes: 512 * 1024,
            dedup_blocks: true,
        })
        .unwrap();

        assert_eq!(report.files, 2);
        assert!(report.unique_blocks < report.total_blocks, "expected block dedup: {report:?}");
        assert_eq!(report.texwire_envelopes, 1, "expected 1 texwire envelope");
        assert!(report.wire_ratio > 1.5, "expected compression ratio > 1.5x, got {}", report.wire_ratio);

        let idx = OriginIndex::scan(&root, true).unwrap();
        let fp = catalog_fingerprint(&idx.files);
        let pack = OriginPack::open(&pack_dir, fp).unwrap();
        assert!(pack.envelopes_dir.is_some());

        // Verify every single block of MeshA decodes bit-for-bit identically!
        let f1_meta = idx.files.iter().find(|f| f.rel_path.ends_with("MeshA.uasset")).unwrap();
        let mut scratch = Vec::new();
        let spans = pack.read_run_into(f1_meta.file_id, 0, 3, &mut scratch).unwrap();
        let mut reconstructed = Vec::new();
        for (e, s, end) in spans {
            let dec = decompress_block_with(&scratch[s..end], e.raw_len as usize, e.codec).unwrap();
            reconstructed.extend_from_slice(&dec);
        }
        assert_eq!(reconstructed, f1);

        // Wrong fingerprint -> clear InvalidData error
        let err = OriginPack::open(&pack_dir, fp ^ 1).err().expect("fingerprint mismatch should fail");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);

        let _ = fs::remove_dir_all(&base);
    }
}
