//! Drop-in UE4 `FWindowsPlatformFile` + 7-slot `IFileHandle` streaming client adapter.
//!
//! Matches the exact verified MSVC x64 `FMemFileHandle` contract in
//! `crates/ark-render/src/loadfix/mem_file.rs` (`Tell`, `Seek`, `SeekFromEnd`, `Read`,
//! `Write -> false`, `Size`), but streams missing FastCDC Zstd chunks on demand over a
//! persistent TCP connection with:
//! - Sequential read-ahead batching (turns 1 KiB `FArchiveFileReaderGeneric::InternalPrecache`
//!   reads into 1 batched RTT per N chunks instead of 1 RTT per read!)
//! - Server-driven predictive spatial prefetch (`prefetch_spatial_hint` driven by player
//!   `(x, y, vx, vy)` from `liblivemods.so`)!

use std::io::{self, BufReader, BufWriter, Read};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::cache::{CacheMetrics, SparseLruCache};
use crate::chunker::{FileManifest, VirtualCatalog};
use crate::normalize_virtual_path;
use crate::protocol::{
    read_chunks_response, read_u32, write_request, Request, RESP_OK,
};

struct RpcClient {
    reader: BufReader<TcpStream>,
    writer: BufWriter<TcpStream>,
    round_trips: u64,
}

impl RpcClient {
    fn connect(addr: SocketAddr) -> io::Result<Self> {
        let stream = TcpStream::connect(addr)?;
        stream.set_nodelay(true)?;
        let read_s = stream.try_clone()?;
        Ok(Self {
            reader: BufReader::with_capacity(256 * 1024, read_s),
            writer: BufWriter::with_capacity(64 * 1024, stream),
            round_trips: 0,
        })
    }

    fn fetch_catalog(&mut self) -> io::Result<(VirtualCatalog, usize)> {
        write_request(&mut self.writer, &Request::GetCatalog)?;
        self.round_trips += 1;
        let mut status = [0u8; 1];
        self.reader.read_exact(&mut status)?;
        if status[0] != RESP_OK {
            return Err(io::Error::new(io::ErrorKind::Other, "catalog fetch error"));
        }
        let raw_len = read_u32(&mut self.reader)? as usize;
        let wire_len = read_u32(&mut self.reader)? as usize;
        let mut zstd_buf = vec![0u8; wire_len];
        self.reader.read_exact(&mut zstd_buf)?;
        let json = crate::chunker::zstd_decompress_bytes(&zstd_buf)?;
        if json.len() != raw_len {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "catalog size mismatch"));
        }
        let cat: VirtualCatalog = serde_json::from_slice(&json)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        Ok((cat, wire_len))
    }

    fn fetch_chunks(&mut self, hashes: Vec<[u8; 32]>) -> io::Result<Vec<crate::protocol::WireChunk>> {
        write_request(&mut self.writer, &Request::FetchChunks(hashes))?;
        self.round_trips += 1;
        read_chunks_response(&mut self.reader)
    }

    fn spatial_hint(
        &mut self,
        x_cm: i32,
        y_cm: i32,
        vx_cm_s: i32,
        vy_cm_s: i32,
        radius_cm: i32,
        max_chunks: u32,
    ) -> io::Result<Vec<crate::protocol::WireChunk>> {
        write_request(
            &mut self.writer,
            &Request::SpatialHint {
                x_cm,
                y_cm,
                vx_cm_s,
                vy_cm_s,
                radius_cm,
                max_chunks,
            },
        )?;
        self.round_trips += 1;
        read_chunks_response(&mut self.reader)
    }
}

/// Shared streaming client backing `FWindowsPlatformFile` hooks (`FileExists`, `DirectoryExists`,
/// `FileSize`, `GetTimeStamp`, `OpenRead`).
pub struct VirtualPlatformFile {
    pub base_dir: Option<String>,
    pub catalog: VirtualCatalog,
    pub catalog_wire_bytes: usize,
    read_ahead_chunks: usize,
    rpc: Mutex<RpcClient>,
    cache: Mutex<SparseLruCache>,
    read_latencies_us: Mutex<Vec<u64>>,
}

#[derive(Clone, Debug)]
pub struct LatencySummary {
    pub samples: usize,
    pub p50_us: u64,
    pub p95_us: u64,
    pub p99_us: u64,
    pub max_us: u64,
    pub round_trips: u64,
}

impl VirtualPlatformFile {
    pub fn connect(
        addr: SocketAddr,
        base_dir: Option<String>,
        disk_cache_dir: Option<PathBuf>,
        max_ram_bytes: usize,
        max_disk_bytes: usize,
        read_ahead_chunks: usize,
    ) -> io::Result<Arc<Self>> {
        let mut rpc = RpcClient::connect(addr)?;
        let (catalog, catalog_wire_bytes) = rpc.fetch_catalog()?;
        let cache = SparseLruCache::new(disk_cache_dir, max_ram_bytes, max_disk_bytes)?;
        Ok(Arc::new(Self {
            base_dir,
            catalog,
            catalog_wire_bytes,
            read_ahead_chunks,
            rpc: Mutex::new(rpc),
            cache: Mutex::new(cache),
            read_latencies_us: Mutex::new(Vec::with_capacity(4096)),
        }))
    }

    pub fn set_read_ahead_chunks(&self, _n: usize) {}

    fn resolve<'a>(&'a self, raw_path: &str) -> Option<&'a FileManifest> {
        let norm = normalize_virtual_path(raw_path, self.base_dir.as_deref())?;
        self.catalog.files.get(&norm)
    }

    /// Mirrors `FWindowsPlatformFile::FileExists`.
    pub fn file_exists(&self, raw_path: &str) -> bool {
        self.resolve(raw_path).is_some()
    }

    /// Mirrors `FWindowsPlatformFile::DirectoryExists`.
    pub fn directory_exists(&self, raw_path: &str) -> bool {
        let Some(norm) = normalize_virtual_path(raw_path, self.base_dir.as_deref()) else {
            return false;
        };
        self.catalog.has_dir(&norm)
    }

    /// Mirrors `FWindowsPlatformFile::FileSize` (`-1` if missing).
    pub fn file_size(&self, raw_path: &str) -> i64 {
        self.resolve(raw_path)
            .map_or(-1, |m| m.file_size as i64)
    }

    /// Mirrors `FWindowsPlatformFile::GetTimeStamp`.
    pub fn get_timestamp(&self, raw_path: &str) -> i64 {
        self.resolve(raw_path).map_or(0, |m| m.mtime_ticks)
    }

    /// Mirrors `FWindowsPlatformFile::OpenRead`: returns a drop-in `IFileHandle` adapter
    /// without downloading a single chunk until `Read()` touches that byte range!
    pub fn open_read(self: &Arc<Self>, raw_path: &str) -> Option<StreamFileHandle> {
        let mf = self.resolve(raw_path)?.clone();
        Some(StreamFileHandle {
            vfs: Arc::clone(self),
            manifest: mf,
            pos: 0,
        })
    }

    /// Server-driven predictive spatial prefetch (called when `liblivemods.so` reports player
    /// `(x, y, vx, vy)` moving toward nearby sublevels/dinos). Populates L1+L2 before UE4 opens them!
    pub fn prefetch_spatial_hint(
        &self,
        x_cm: i32,
        y_cm: i32,
        vx_cm_s: i32,
        vy_cm_s: i32,
        radius_cm: i32,
        max_chunks: u32,
    ) -> io::Result<usize> {
        let chunks = {
            let mut rpc = self.rpc.lock().unwrap();
            rpc.spatial_hint(x_cm, y_cm, vx_cm_s, vy_cm_s, radius_cm, max_chunks)?
        };
        let mut inserted = 0;
        let mut cache = self.cache.lock().unwrap();
        for c in chunks {
            if !cache.contains_any(&c.hash) {
                cache.put_wire_chunk(c.hash, &c.wire_bytes, c.raw_len as usize, c.is_zstd, true)?;
                inserted += 1;
            }
        }
        Ok(inserted)
    }

    fn fetch_missing_batch(&self, mf: &FileManifest, needed_idx_start: usize, needed_idx_end: usize) -> io::Result<()> {
        let ra_end = (needed_idx_end + self.read_ahead_chunks).min(mf.chunks.len());
        let mut missing = Vec::new();
        {
            let cache = self.cache.lock().unwrap();
            let mut seen = std::collections::HashSet::new();
            for c in &mf.chunks[needed_idx_start..ra_end] {
                if !cache.contains_any(&c.hash) && seen.insert(c.hash) {
                    missing.push(c.hash);
                }
            }
        }
        if missing.is_empty() {
            return Ok(());
        }
        let fetched = {
            let mut rpc = self.rpc.lock().unwrap();
            rpc.fetch_chunks(missing)?
        };
        let mut cache = self.cache.lock().unwrap();
        for c in fetched {
            // Chunks beyond `needed_idx_end` were brought in via sequential read-ahead prefetch.
            let is_ra = mf.chunks[needed_idx_start..needed_idx_end]
                .iter()
                .all(|nc| nc.hash != c.hash);
            cache.put_wire_chunk(c.hash, &c.wire_bytes, c.raw_len as usize, c.is_zstd, is_ra)?;
        }
        Ok(())
    }

    pub fn clear_ram_cache(&self) {
        self.cache.lock().unwrap().clear_ram_only();
    }

    pub fn reset_stats(&self) {
        self.cache.lock().unwrap().reset_metrics();
        self.read_latencies_us.lock().unwrap().clear();
        self.rpc.lock().unwrap().round_trips = 0;
    }

    pub fn cache_metrics(&self) -> CacheMetrics {
        self.cache.lock().unwrap().metrics.clone()
    }

    pub fn measure_disk_bytes_on_fs(&self) -> u64 {
        self.cache.lock().unwrap().measure_disk_bytes_on_fs()
    }

    pub fn latency_summary(&self) -> LatencySummary {
        let mut v = self.read_latencies_us.lock().unwrap().clone();
        let rts = self.rpc.lock().unwrap().round_trips;
        if v.is_empty() {
            return LatencySummary {
                samples: 0,
                p50_us: 0,
                p95_us: 0,
                p99_us: 0,
                max_us: 0,
                round_trips: rts,
            };
        }
        v.sort_unstable();
        let pct = |p: f64| -> u64 {
            let idx = (((v.len() - 1) as f64) * p).round() as usize;
            v[idx.min(v.len() - 1)]
        };
        LatencySummary {
            samples: v.len(),
            p50_us: pct(0.50),
            p95_us: pct(0.95),
            p99_us: pct(0.99),
            max_us: *v.last().unwrap(),
            round_trips: rts,
        }
    }
}

/// Exact 7-method UE4 `IFileHandle` adapter matching `FMemFileHandle` (`mem_file.rs`):
/// - `Tell() -> i64`
/// - `Seek(new_pos: i64) -> bool`
/// - `SeekFromEnd(rel_end: i64) -> bool`
/// - `Read(dst: &mut [u8]) -> bool` (matches `FFileHandleWindows::Read` EOF & 0-byte semantics)
/// - `Write(&[u8]) -> bool` (always `false` for read-only assets)
/// - `Size() -> i64`
pub struct StreamFileHandle {
    vfs: Arc<VirtualPlatformFile>,
    manifest: FileManifest,
    pos: u64,
}

impl StreamFileHandle {
    pub fn tell(&self) -> i64 {
        self.pos as i64
    }

    pub fn seek(&mut self, new_pos: i64) -> bool {
        if new_pos < 0 {
            return false;
        }
        self.pos = new_pos as u64;
        true
    }

    pub fn seek_from_end(&mut self, rel_end: i64) -> bool {
        if rel_end > 0 {
            return false;
        }
        let Some(target) = (self.manifest.file_size as i64).checked_add(rel_end) else {
            return false;
        };
        if target < 0 {
            return false;
        }
        self.pos = target as u64;
        true
    }

    pub fn size(&self) -> i64 {
        self.manifest.file_size as i64
    }

    pub fn write(&mut self, _src: &[u8]) -> bool {
        false
    }

    /// Exact `FFileHandleWindows::Read` semantics (matching `mem_file_read` in `mem_file.rs`):
    /// - 0-byte read returns `true` immediately.
    /// - Reading at/past EOF returns `false`.
    /// - Partial read copies remaining available bytes, advances `pos`, and returns `false`.
    /// - Full read copies all requested bytes, advances `pos`, and returns `true`.
    pub fn read(&mut self, dst: &mut [u8]) -> bool {
        if dst.is_empty() {
            return true;
        }
        let available = self.manifest.file_size.saturating_sub(self.pos) as usize;
        if available == 0 {
            return false;
        }
        let t0 = Instant::now();
        let copy_len = dst.len().min(available);
        let end_off = self.pos + copy_len as u64;

        let first = self
            .manifest
            .chunks
            .partition_point(|c| c.file_offset + c.raw_len as u64 <= self.pos);
        let last = self
            .manifest
            .chunks
            .partition_point(|c| c.file_offset < end_off);
        if first >= last {
            return false;
        }

        // Batch-fetch any missing chunks (plus sequential read-ahead) in a single RPC round trip.
        let need_net = {
            let cache = self.vfs.cache.lock().unwrap();
            self.manifest.chunks[first..last]
                .iter()
                .any(|c| !cache.contains_any(&c.hash))
        };
        if need_net && self.vfs.fetch_missing_batch(&self.manifest, first, last).is_err() {
            return false;
        }

        // Copy slices from L1/L2 cache into `dst`.
        let mut written = 0usize;
        for c in &self.manifest.chunks[first..last] {
            let chunk_bytes = {
                let mut cache = self.vfs.cache.lock().unwrap();
                match cache.get(&c.hash) {
                    Ok(Some(b)) => b,
                    _ => return false,
                }
            };
            let req_start = self.pos + written as u64;
            let in_chunk_start = (req_start - c.file_offset) as usize;
            let in_chunk_avail = chunk_bytes.len().saturating_sub(in_chunk_start);
            let take = (copy_len - written).min(in_chunk_avail);
            dst[written..written + take]
                .copy_from_slice(&chunk_bytes[in_chunk_start..in_chunk_start + take]);
            written += take;
        }

        self.pos += written as u64;
        {
            let mut cache = self.vfs.cache.lock().unwrap();
            cache.metrics.raw_bytes_served += written as u64;
        }
        let us = t0.elapsed().as_micros() as u64;
        self.vfs.read_latencies_us.lock().unwrap().push(us);
        written == dst.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chunker::{CasStore, ChunkMode};
    use crate::server::{AssetServerHandle, NetProfile};
    use sha2::{Digest, Sha256};

    #[test]
    fn stream_file_handle_matches_ue4_ifilehandle_contract_and_sha256_parity() {
        let mut data = vec![0u8; 512 * 1024 + 137];
        for (i, b) in data.iter_mut().enumerate() {
            *b = ((i.wrapping_mul(17) ^ (i >> 3)) & 0xff) as u8;
        }
        let want_sha: [u8; 32] = Sha256::digest(&data).into();

        let mut cas = CasStore::in_memory(ChunkMode::fast_cdc_32k(), 3);
        let vpath = "shootergame/content/primalearth/dinos/rex/rex_character_bp.uasset".to_string();
        cas.ingest_bytes(&data, vpath.clone(), Some((1000, 2000))).unwrap();
        cas.finalize_catalog();

        let mut srv = AssetServerHandle::start(Arc::new(cas), NetProfile::LAN).unwrap();
        let vfs = VirtualPlatformFile::connect(
            srv.addr,
            Some(r"C:\ARK\ShooterGame\Binaries\Win64".into()),
            None,
            16 * 1024 * 1024,
            0,
            4,
        )
        .unwrap();

        let rel = "../../../ShooterGame/Content/PrimalEarth/Dinos/Rex/Rex_Character_BP.uasset";
        assert!(vfs.file_exists(rel));
        assert!(!vfs.file_exists("../../../ShooterGame/Content/DoesNotExist.uasset"));
        assert!(vfs.directory_exists("../../../ShooterGame/Content/PrimalEarth/Dinos/Rex"));
        assert_eq!(vfs.file_size(rel), data.len() as i64);

        let mut fh = vfs.open_read(rel).unwrap();
        assert_eq!(fh.size(), data.len() as i64);
        assert_eq!(fh.tell(), 0);
        assert!(!fh.write(&[1, 2, 3]));
        assert!(fh.read(&mut []));

        // UE4 `FArchiveFileReaderGeneric::InternalPrecache` reads in 1 KiB (`0x400`) slices.
        let mut full = Vec::with_capacity(data.len());
        let mut buf = [0u8; 1024];
        while (fh.tell() as usize) < data.len() {
            let rem = data.len() - fh.tell() as usize;
            let n = rem.min(buf.len());
            assert!(fh.read(&mut buf[..n]));
            full.extend_from_slice(&buf[..n]);
        }
        assert!(!fh.read(&mut [0u8; 1])); // EOF returns false
        assert_eq!(Sha256::digest(&full).as_slice(), &want_sha);

        // Random `Seek` + `SeekFromEnd` texture-mip read check.
        assert!(fh.seek_from_end(-2048));
        assert_eq!(fh.tell(), (data.len() - 2048) as i64);
        let mut tail = vec![0u8; 2048];
        assert!(fh.read(&mut tail));
        assert_eq!(tail, data[data.len() - 2048..]);
        assert!(!fh.seek(-1));
        assert!(!fh.seek_from_end(1));

        srv.stop();
    }

    #[test]
    fn predictive_spatial_prefetch_achieves_100pct_hit_rate_before_open() {
        let mut cas = CasStore::in_memory(ChunkMode::fast_cdc_32k(), 3);
        let payload = vec![0x42u8; 192 * 1024];
        let vpath = "shootergame/seekfreecontent/maps/theislandsubmaps/sub_a1.umap".to_string();
        // Place sublevel ahead of player along +X velocity vector (at x=50_000 cm).
        cas.ingest_bytes(&payload, vpath.clone(), Some((50_000, 0))).unwrap();
        cas.finalize_catalog();

        let mut srv = AssetServerHandle::start(Arc::new(cas), NetProfile::LAN).unwrap();
        let vfs = VirtualPlatformFile::connect(srv.addr, None, None, 16 * 1024 * 1024, 0, 0).unwrap();

        // Player at x=20_000 moving +10_000 cm/s -> predicted x=50_000 in 3s!
        let prefetched = vfs.prefetch_spatial_hint(20_000, 0, 10_000, 0, 15_000, 64).unwrap();
        assert!(prefetched > 0);
        vfs.reset_stats();

        let mut fh = vfs.open_read(&vpath).unwrap();
        let mut out = vec![0u8; payload.len()];
        assert!(fh.read(&mut out));
        assert_eq!(out, payload);

        let m = vfs.cache_metrics();
        assert_eq!(m.net_misses, 0, "predictive prefetch must eliminate all cold network misses!");
        assert_eq!(m.hit_rate_pct(), 100.0);
        srv.stop();
    }
}
