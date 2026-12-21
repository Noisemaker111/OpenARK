//! Production live read-only origin directory server & block-addressed Zstd streaming client.
//!
//! Unlike the upfront in-memory `CasStore` prototype (which ingests a small sample into RAM),
//! `OriginServer` indexes an entire `338.54 GB` (`139,561`-file) ARK installation read-only
//! in ~1–2 seconds using metadata-only directory walks, serves a compact Zstd-compressed binary
//! file table (`~1.5–2.0 MiB` wire), and streams `256 KiB` Zstd-compressed blocks on demand
//! with zero writes to the origin directory.
//!
//! `OriginClient` provides:
//! - O(1) `file_exists`, `dir_exists`, `file_size`, `get_timestamp`, and original-casing `list_dir`
//!   (for UE4 `FWindowsPlatformFile::IterateDirectory` / `IterateDirectoryRecursively`)
//! - Two-tier bounded sparse LRU cache (L1 decompressed RAM + L2 Zstd disk with hard byte cap)
//! - Batched sequential read-ahead on foreground misses + dedicated non-blocking background
//!   prefetch connection driven by active map loads & `[!CanSee]` visibility-prioritized spatial hints
//! - Lock-free / reservoir-sampled read latency telemetry (`p50`/`p95`/`p99`)

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, UNIX_EPOCH};

use crate::chunker::{zstd_compress_bytes, zstd_decompress_bytes, DEFAULT_ZSTD_LEVEL};
use crate::http_origin::{Http1KeepAliveTransport, HttpOriginUrl, HttpRangeTransport, RetryPolicy};
use crate::normalize_virtual_path;
use crate::protocol::{read_i32, read_u32, write_i32, write_u32, RESP_ERR, RESP_OK};
use crate::server::NetProfile;
pub use crate::texwire_meta::{
    compress_block_with, decompress_block_with, decompress_or_decode_block, ChunkEnvelope,
    TexWireDecoder, TexWireMeta, TexWirePixelFormat, TexWireRole, WireCodec,
};
use sha2::{Digest, Sha256};

/// Append downloads without a rotating limit. Finite capacities are used by replay tests.
pub const KEEP_DOWNLOADS_BYTES: usize = usize::MAX;
pub const L2_RING_FILE_NAME: &str = "ark-stream-l2.bin";
pub const L2_INDEX_FILE_NAME: &str = "ark-stream-l2.idx";
const L2_INDEX_MAGIC: [u8; 8] = *b"ARKL2IDX";
const L2_INDEX_VERSION: u32 = 1;
const L2_INDEX_HEADER_LEN: usize = 88;
const L2_INDEX_ENTRY_LEN: usize = 28;

/// Deterministic 64-bit FNV-1a catalog fingerprint so persisted L2 ring indexes automatically
/// invalidate if the origin catalog layout or file metadata changes.
pub fn catalog_fingerprint(files: &[OriginFileMeta]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mix = |h: &mut u64, bytes: &[u8]| {
        for &b in bytes {
            *h ^= b as u64;
            *h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    mix(&mut h, &(files.len() as u64).to_le_bytes());
    for f in files {
        mix(&mut h, &f.file_id.to_le_bytes());
        mix(&mut h, &f.size.to_le_bytes());
        mix(&mut h, &f.mtime_ticks.to_le_bytes());
        mix(&mut h, f.lower_path.as_bytes());
        mix(&mut h, &[0xff]);
    }
    h.max(1)
}

/// 64 KiB aligned streaming block size:
/// - Minimizes read amplification on random `Seek` + `Read` texture/export reads inside giant
///   3.3 GiB SeekFree files (`4x` less over-fetch than 256 KiB blocks!)
/// - Single-block fetch for tiny Blueprint/Material `.uasset` files (`<= 64 KiB`)
/// - Satisfies 64 consecutive UE4 1 KiB `InternalPrecache` reads from L1 RAM at 0 us
/// - Sequential reads adaptively batch up to 8-16 blocks (512 KiB - 1 MiB) per RPC RTT
pub const ORIGIN_BLOCK_SIZE: usize = 64 * 1024;

const OP_ORIGIN_FILE_TABLE: u8 = 10;
const OP_ORIGIN_READ_BLOCKS: u8 = 11;
const OP_ORIGIN_SPATIAL_PREFETCH: u8 = 12;

/// UE4 `FDateTime` ticks (100 ns intervals since 0001-01-01) at Unix epoch (1970-01-01).
const UE4_UNIX_EPOCH_TICKS: i64 = 621_355_968_000_000_000;

/// Pack `(file_id, block_idx)` into a single 64-bit cache key.
#[inline]
pub const fn block_key(file_id: u32, block_idx: u32) -> u64 {
    ((file_id as u64) << 32) | (block_idx as u64)
}

#[inline]
pub const fn split_block_key(key: u64) -> (u32, u32) {
    ((key >> 32) as u32, key as u32)
}

/// Positional read (`pread`): no shared cursor, safe from many threads on handle clones.
/// Every L2 read uses it so decode never needs the cache lock or a seek.
pub(crate) fn read_at_exact(file: &File, offset: u64, buf: &mut [u8]) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileExt;
        let mut done = 0;
        while done < buf.len() {
            let n = file.seek_read(&mut buf[done..], offset + done as u64)?;
            if n == 0 {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "short pread"));
            }
            done += n;
        }
        Ok(())
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileExt;
        let mut done = 0;
        while done < buf.len() {
            let n = file.read_at(&mut buf[done..], offset + done as u64)?;
            if n == 0 {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "short pread"));
            }
            done += n;
        }
        Ok(())
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = (file, offset, buf);
        Err(io::Error::new(io::ErrorKind::Unsupported, "pread unsupported on this target"))
    }
}

/// Positional write (`pwrite`): counterpart of `read_at_exact` for ring appends.
pub(crate) fn write_at_exact(file: &File, offset: u64, buf: &[u8]) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileExt;
        let mut done = 0;
        while done < buf.len() {
            let n = file.seek_write(&buf[done..], offset + done as u64)?;
            if n == 0 {
                return Err(io::Error::new(io::ErrorKind::WriteZero, "short pwrite"));
            }
            done += n;
        }
        Ok(())
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileExt;
        let mut done = 0;
        while done < buf.len() {
            let n = file.write_at(&buf[done..], offset + done as u64)?;
            if n == 0 {
                return Err(io::Error::new(io::ErrorKind::WriteZero, "short pwrite"));
            }
            done += n;
        }
        Ok(())
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = (file, offset, buf);
        Err(io::Error::new(io::ErrorKind::Unsupported, "pwrite unsupported on this target"))
    }
}

fn write_u64(w: &mut impl Write, v: u64) -> io::Result<()> {
    w.write_all(&v.to_le_bytes())
}

fn read_u64(r: &mut impl Read) -> io::Result<u64> {
    let mut b = [0u8; 8];
    r.read_exact(&mut b)?;
    Ok(u64::from_le_bytes(b))
}

fn write_i64(w: &mut impl Write, v: i64) -> io::Result<()> {
    w.write_all(&v.to_le_bytes())
}

fn read_i64(r: &mut impl Read) -> io::Result<i64> {
    let mut b = [0u8; 8];
    r.read_exact(&mut b)?;
    Ok(i64::from_le_bytes(b))
}

fn write_u16(w: &mut impl Write, v: u16) -> io::Result<()> {
    w.write_all(&v.to_le_bytes())
}

fn read_u16(r: &mut impl Read) -> io::Result<u16> {
    let mut b = [0u8; 2];
    r.read_exact(&mut b)?;
    Ok(u16::from_le_bytes(b))
}

/// Metadata for one virtual file served by `OriginServer`.
#[derive(Clone, Debug)]
pub struct OriginFileMeta {
    pub file_id: u32,
    /// Original-casing `/` separated path relative to ARK root (e.g. `ShooterGame/SeekFreeContent/...`).
    pub rel_path: String,
    pub lower_path: String,
    pub size: u64,
    pub mtime_ticks: i64,
    pub world_xy: Option<(i32, i32)>,
}

// One u32 per bucket. Store the catalog row, never a second owned copy
// of its path. Exact comparisons resolve collisions and preserve the last
// matching file on duplicate names, even with an unsorted network catalog.
struct CatalogIndex {
    rows: Box<[u32]>,
    hash: std::collections::hash_map::RandomState,
}

impl CatalogIndex {
    fn slot(&self, files: &[OriginFileMeta], path: &str) -> usize {
        use std::hash::BuildHasher;
        let mask = self.rows.len() - 1;
        let mut i = self.hash.hash_one(path) as usize & mask;
        while self.rows[i] != u32::MAX && files[self.rows[i] as usize].lower_path != path {
            i = (i + 1) & mask;
        }
        i
    }

    fn new(files: &[OriginFileMeta]) -> io::Result<Self> {
        if files.len() > u32::MAX as usize {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "too many catalog files"));
        }
        // Immutable, no deletions. At most half full, so every probe terminates.
        let buckets = (files.len() * 2).next_power_of_two();
        let mut index = Self { rows: vec![u32::MAX; buckets].into_boxed_slice(), hash: Default::default() };
        for (row, file) in files.iter().enumerate() {
            let slot = index.slot(files, &file.lower_path);
            index.rows[slot] = row as u32;
        }
        Ok(index)
    }

    fn get(&self, files: &[OriginFileMeta], path: &str) -> Option<u32> {
        let row = self.rows[self.slot(files, path)];
        files.get(row as usize).map(|f| f.file_id)
    }
}

/// Directory child returned by `OriginClient::list_dir` for UE4 `IterateDirectory`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirChild {
    /// Original filename casing (e.g. `TheIsland.umap`).
    pub name: String,
    /// Lowercased filename for deduplication against local disk entries.
    pub lower_name: String,
    pub is_dir: bool,
}

/// Infers approximate world `(x_cm, y_cm)` coordinates for ARK sublevel `.umap` tiles across
/// all 13 official maps (`A1_Near_WIP`, `AB_A1_Near`, `AQ_A5_Far`, `Ragnarok_G5_...`,
/// `A10_Near_Eden_2`, `SE_C2_...`, `_x<N>_y<M>`).
pub fn infer_world_xy(lower_path: &str) -> Option<(i32, i32)> {
    crate::maps::infer_all_maps_world_xy(lower_path)
}

/// Extracts the canonical active map group key (e.g. `"theisland"`, `"ragnarok"`, `"gen2"`,
/// `"aberration"`, `"aquatica"`, `"fjordur"`, or `"mod:<id>"`) from a normalized lowercase
/// virtual `.umap` path when a map or sublevel is opened.
pub fn map_group_from_path(lower_path: &str) -> Option<String> {
    if !lower_path.ends_with(".umap") {
        return None;
    }
    match crate::maps::classify_virtual_path(lower_path) {
        crate::maps::VirtualAssetBucket::Map(key) => Some(key.to_string()),
        crate::maps::VirtualAssetBucket::WorkshopMod(id) => Some(format!("mod:{id}")),
        crate::maps::VirtualAssetBucket::SharedContent => {
            crate::maps::canonical_map_key(lower_path).map(str::to_string)
        }
        _ => None,
    }
}

pub(crate) fn encode_file_table(files: &[OriginFileMeta]) -> io::Result<Vec<u8>> {
    let mut raw = Vec::with_capacity(files.len() * 64);
    write_u32(&mut raw, files.len() as u32)?;
    for f in files {
        write_u32(&mut raw, f.file_id)?;
        write_u64(&mut raw, f.size)?;
        write_i64(&mut raw, f.mtime_ticks)?;
        match f.world_xy {
            Some((x, y)) => {
                raw.push(1);
                write_i32(&mut raw, x)?;
                write_i32(&mut raw, y)?;
            }
            None => raw.push(0),
        }
        let pb = f.rel_path.as_bytes();
        write_u16(&mut raw, pb.len() as u16)?;
        raw.extend_from_slice(pb);
    }
    Ok(raw)
}

pub(crate) fn decode_file_table(raw: &[u8]) -> io::Result<Vec<OriginFileMeta>> {
    let mut cur = io::Cursor::new(raw);
    let count = read_u32(&mut cur)? as usize;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let file_id = read_u32(&mut cur)?;
        let size = read_u64(&mut cur)?;
        let mtime_ticks = read_i64(&mut cur)?;
        let mut has_xy = [0u8; 1];
        cur.read_exact(&mut has_xy)?;
        let world_xy = if has_xy[0] != 0 {
            Some((read_i32(&mut cur)?, read_i32(&mut cur)?))
        } else {
            None
        };
        let plen = read_u16(&mut cur)? as usize;
        let mut pbuf = vec![0u8; plen];
        cur.read_exact(&mut pbuf)?;
        let rel_path = String::from_utf8(pbuf)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let lower_path = rel_path.to_ascii_lowercase();
        out.push(OriginFileMeta {
            file_id,
            rel_path,
            lower_path,
            size,
            mtime_ticks,
            world_xy,
        });
    }
    Ok(out)
}

// ===========================================================================
// Server side: Live read-only directory OriginServer
// ===========================================================================

/// The game subtrees every origin catalog covers (directory scan and Steam manifest alike).
pub const ORIGIN_SCAN_SUBTREES: [&str; 6] = [
    "ShooterGame/Content",
    "ShooterGame/SeekFreeContent",
    "ShooterGame/Plugins",
    "Engine/Content",
    "Engine/SeekFreeContent",
    "Engine/Plugins",
];

/// `mtime_ticks` for catalog entries whose origin has no file times (fallback in `scan`, Steam manifests).
pub const DEFAULT_MTIME_TICKS: i64 = 638_700_000_000_000_000;

#[derive(Clone, Debug)]
pub struct OriginIndex {
    pub ark_root: PathBuf,
    pub files: Vec<OriginFileMeta>,
    pub total_raw_bytes: u64,
    pub scan_ms: f64,
}

impl OriginIndex {
    /// Strictly read-only metadata scan of the ARK root directory over [`ORIGIN_SCAN_SUBTREES`].
    pub fn scan(ark_root: &Path, skip_sm4: bool) -> io::Result<Self> {
        let t0 = Instant::now();
        let mut files: Vec<OriginFileMeta> = Vec::with_capacity(140_000);
        let mut total_raw_bytes = 0u64;

        for sub in ORIGIN_SCAN_SUBTREES {
            let root = ark_root.join(sub);
            if !root.is_dir() {
                continue;
            }
            let mut stack: Vec<(PathBuf, String)> = vec![(root, sub.to_string())];
            while let Some((dir_path, rel_prefix)) = stack.pop() {
                let Ok(rd) = fs::read_dir(&dir_path) else { continue };
                for entry in rd.flatten() {
                    let Ok(ft) = entry.file_type() else { continue };
                    let name = entry.file_name().to_string_lossy().into_owned();
                    let rel_path = format!("{rel_prefix}/{name}");
                    if ft.is_dir() {
                        stack.push((entry.path(), rel_path));
                    } else if ft.is_file() {
                        let lower_path = rel_path.to_ascii_lowercase();
                        if skip_sm4 && lower_path.ends_with(".sm4") {
                            continue;
                        }
                        let Ok(meta) = entry.metadata() else { continue };
                        let size = meta.len();
                        let mtime_ticks = meta
                            .modified()
                            .ok()
                            .and_then(|st| st.duration_since(UNIX_EPOCH).ok())
                            .map(|d| {
                                UE4_UNIX_EPOCH_TICKS
                                    + (d.as_secs() as i64) * 10_000_000
                                    + (d.subsec_nanos() / 100) as i64
                            })
                            .unwrap_or(DEFAULT_MTIME_TICKS);
                        let world_xy = infer_world_xy(&lower_path);
                        let file_id = files.len() as u32;
                        total_raw_bytes += size;
                        files.push(OriginFileMeta {
                            file_id,
                            rel_path,
                            lower_path,
                            size,
                            mtime_ticks,
                            world_xy,
                        });
                    }
                }
            }
        }

        // Sort deterministically by lowercase virtual path so `file_id` assignments and
        // persisted L2 ring cache keys `(file_id, block_idx)` remain 100% stable across restarts.
        files.sort_unstable_by(|a, b| a.lower_path.cmp(&b.lower_path));
        for (idx, f) in files.iter_mut().enumerate() {
            f.file_id = idx as u32;
        }

        Ok(Self {
            ark_root: ark_root.to_path_buf(),
            files,
            total_raw_bytes,
            scan_ms: t0.elapsed().as_secs_f64() * 1000.0,
        })
    }

    pub fn disk_path(&self, file_id: u32) -> Option<PathBuf> {
        let meta = self.files.get(file_id as usize)?;
        Some(self.ark_root.join(&meta.rel_path))
    }
}

#[derive(Default)]
pub struct OriginServerStats {
    pub rpcs_handled: AtomicU64,
    pub blocks_sent: AtomicU64,
    pub raw_bytes_sent: AtomicU64,
    pub wire_bytes_sent: AtomicU64,
    pub cache_hits: AtomicU64,
    pub spatial_hints: AtomicU64,
}

#[derive(Clone)]
pub(crate) struct ServerCachedBlock {
    pub(crate) raw_len: u32,
    pub(crate) codec: WireCodec,
    pub(crate) wire_bytes: Arc<Vec<u8>>,
}

pub(crate) struct ServerBlockCache {
    map: HashMap<u64, ServerCachedBlock>,
    order: VecDeque<u64>,
    bytes: usize,
    max_bytes: usize,
}

impl ServerBlockCache {
    pub(crate) fn new(max_bytes: usize) -> Self {
        Self {
            map: HashMap::with_capacity(512),
            order: VecDeque::with_capacity(512),
            bytes: 0,
            max_bytes,
        }
    }

    pub(crate) fn bytes(&self) -> usize {
        self.bytes
    }

    pub(crate) fn len(&self) -> usize {
        self.map.len()
    }

    pub(crate) fn get(&self, key: u64) -> Option<ServerCachedBlock> {
        self.map.get(&key).cloned()
    }

    pub(crate) fn insert(&mut self, key: u64, blk: ServerCachedBlock) {
        let len = blk.wire_bytes.len();
        if self.max_bytes == 0 || len > self.max_bytes || self.map.contains_key(&key) {
            return;
        }
        while self.bytes.saturating_add(len) > self.max_bytes {
            let Some(old_k) = self.order.pop_front() else { break };
            if let Some(old) = self.map.remove(&old_k) {
                self.bytes = self.bytes.saturating_sub(old.wire_bytes.len());
            }
        }
        self.bytes += len;
        self.order.push_back(key);
        self.map.insert(key, blk);
    }
}

/// Per-worker open read-only file handle LRU so sequential block reads don't call `CreateFileW` per block.
struct OpenFilePool {
    handles: HashMap<u32, File>,
    order: VecDeque<u32>,
    cap: usize,
}

impl OpenFilePool {
    fn new(cap: usize) -> Self {
        Self {
            handles: HashMap::with_capacity(cap),
            order: VecDeque::with_capacity(cap),
            cap,
        }
    }

    fn read_block(&mut self, index: &OriginIndex, file_id: u32, block_idx: u32) -> io::Result<Vec<u8>> {
        let meta = index
            .files
            .get(file_id as usize)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "invalid file_id"))?;
        let offset = (block_idx as u64).saturating_mul(ORIGIN_BLOCK_SIZE as u64);
        if offset >= meta.size {
            return Ok(Vec::new());
        }
        let want = ((meta.size - offset) as usize).min(ORIGIN_BLOCK_SIZE);

        if !self.handles.contains_key(&file_id) {
            if self.handles.len() >= self.cap {
                if let Some(evict_id) = self.order.pop_front() {
                    self.handles.remove(&evict_id);
                }
            }
            let disk_path = index
                .disk_path(file_id)
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "missing disk path"))?;
            let f = File::open(disk_path)?;
            self.handles.insert(file_id, f);
            self.order.push_back(file_id);
        }

        let f = self.handles.get_mut(&file_id).unwrap();
        f.seek(SeekFrom::Start(offset))?;
        let mut buf = vec![0u8; want];
        f.read_exact(&mut buf)?;
        Ok(buf)
    }
}

/// Live multi-client TCP origin server reading strictly read-only from an ARK installation.
pub struct OriginServerHandle {
    pub addr: SocketAddr,
    pub file_count: usize,
    pub total_raw_bytes: u64,
    pub catalog_wire_bytes: usize,
    pub scan_ms: f64,
    pub stats: Arc<OriginServerStats>,
    shutdown: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl OriginServerHandle {
    pub fn start(
        index: Arc<OriginIndex>,
        bind_addr: &str,
        net: NetProfile,
        server_cache_bytes: usize,
    ) -> io::Result<Self> {
        Self::start_with_codec(index, bind_addr, net, server_cache_bytes, WireCodec::Lz4)
    }

    pub fn start_with_codec(
        index: Arc<OriginIndex>,
        bind_addr: &str,
        net: NetProfile,
        server_cache_bytes: usize,
        codec: WireCodec,
    ) -> io::Result<Self> {
        let listener = TcpListener::bind(bind_addr)?;
        let addr = listener.local_addr()?;
        listener.set_nonblocking(true)?;

        let table_raw = encode_file_table(&index.files)?;
        let table_zstd = Arc::new(zstd_compress_bytes(&table_raw, DEFAULT_ZSTD_LEVEL)?);
        let table_raw_len = table_raw.len() as u32;
        let catalog_wire_bytes = table_zstd.len();
        let file_count = index.files.len();
        let total_raw_bytes = index.total_raw_bytes;
        let scan_ms = index.scan_ms;

        let shutdown = Arc::new(AtomicBool::new(false));
        let stats = Arc::new(OriginServerStats::default());
        let block_cache = Arc::new(Mutex::new(ServerBlockCache::new(server_cache_bytes)));

        let sh = Arc::clone(&shutdown);
        let st = Arc::clone(&stats);
        let idx = Arc::clone(&index);
        let tbl = Arc::clone(&table_zstd);
        let bc = Arc::clone(&block_cache);

        let join = thread::Builder::new()
            .name("ark-origin-accept".into())
            .spawn(move || {
                let mut workers: Vec<JoinHandle<()>> = Vec::new();
                while !sh.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((stream, _peer)) => {
                            let _ = stream.set_nodelay(true);
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
                            let idx_c = Arc::clone(&idx);
                            let tbl_c = Arc::clone(&tbl);
                            let st_c = Arc::clone(&st);
                            let sh_c = Arc::clone(&sh);
                            let bc_c = Arc::clone(&bc);
                            if let Ok(w) = thread::Builder::new()
                                .name("ark-origin-worker".into())
                                .spawn(move || {
                                    let _ = handle_origin_client(
                                        stream,
                                        &idx_c,
                                        &tbl_c,
                                        table_raw_len,
                                        &bc_c,
                                        &st_c,
                                        &sh_c,
                                        net,
                                        codec,
                                    );
                                })
                            {
                                workers.push(w);
                            }
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(1));
                        }
                        Err(_) => break,
                    }
                }
                for w in workers {
                    let _ = w.join();
                }
            })?;

        Ok(Self {
            addr,
            file_count,
            total_raw_bytes,
            catalog_wire_bytes,
            scan_ms,
            stats,
            shutdown,
            join: Some(join),
        })
    }

    pub fn stop(&mut self) {
        let Some(j) = self.join.take() else { return };
        self.shutdown.store(true, Ordering::Release);
        crate::server::wake_listener(self.addr);
        let _ = j.join();
    }
}

impl Drop for OriginServerHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

fn load_or_compress_block(
    index: &OriginIndex,
    pool: &mut OpenFilePool,
    cache: &Mutex<ServerBlockCache>,
    stats: &OriginServerStats,
    file_id: u32,
    block_idx: u32,
    preferred_codec: WireCodec,
) -> Option<ServerCachedBlock> {
    let key = block_key(file_id, block_idx);
    if let Ok(c) = cache.lock() {
        if let Some(hit) = c.get(key) {
            stats.cache_hits.fetch_add(1, Ordering::Relaxed);
            return Some(hit);
        }
    }
    let raw = pool.read_block(index, file_id, block_idx).ok()?;
    if raw.is_empty() {
        return None;
    }
    let raw_len = raw.len() as u32;
    let (wire, codec) = compress_block_with(&raw, preferred_codec).ok()?;
    let blk = ServerCachedBlock {
        raw_len,
        codec,
        wire_bytes: Arc::new(wire),
    };
    if let Ok(mut c) = cache.lock() {
        c.insert(key, blk.clone());
    }
    Some(blk)
}

/// Ranks spatial-prefetch blocks exactly as the origin server does: velocity-predicted
/// centre (+3 s), radius gate, nearest-first, up to 2 blocks/file, `max_blocks` cap.
/// Shared server+client so client-side cache filtering cannot drift from wire ranking.
fn spatial_prefetch_blocks(
    files: &[OriginFileMeta],
    x_cm: i32,
    y_cm: i32,
    vx_cm_s: i32,
    vy_cm_s: i32,
    radius_cm: i32,
    max_blocks: usize,
    map_filter: &str,
) -> Vec<(u32, u32)> {
    if max_blocks == 0 {
        return Vec::new();
    }
    let map_filter = map_filter.to_ascii_lowercase();
    let pred_x = x_cm as f64 + (vx_cm_s as f64) * 3.0;
    let pred_y = y_cm as f64 + (vy_cm_s as f64) * 3.0;
    let r2 = (radius_cm as f64) * (radius_cm as f64);
    let mut scored: Vec<(f64, &OriginFileMeta)> = files
        .iter()
        .filter_map(|mf| {
            let (wx, wy) = mf.world_xy?;
            if !crate::maps::path_matches_map_filter(&mf.lower_path, &map_filter) {
                return None;
            }
            let dx = wx as f64 - pred_x;
            let dy = wy as f64 - pred_y;
            let d2 = dx * dx + dy * dy;
            (d2 <= r2).then_some((d2, mf))
        })
        .collect();
    scored.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut out: Vec<(u32, u32)> = Vec::with_capacity(max_blocks.min(scored.len() * 2));
    'outer: for (_, mf) in scored {
        let n_blk = mf.size.div_ceil(ORIGIN_BLOCK_SIZE as u64).min(2) as u32;
        for bidx in 0..n_blk {
            if out.len() >= max_blocks {
                break 'outer;
            }
            out.push((mf.file_id, bidx));
        }
    }
    out
}

fn simulate_net_delay(net: NetProfile, wire_bytes: usize) {
    let mut delay_us: u64 = net.rtt_ms * 1000;
    if let Some(mbps) = net.bw_mbps {
        if mbps > 0.0 && wire_bytes > 0 {
            let bits = (wire_bytes as f64) * 8.0;
            let tx_us = (bits / (mbps * 1_000_000.0)) * 1_000_000.0;
            delay_us += tx_us as u64;
        }
    }
    if delay_us > 0 {
        thread::sleep(Duration::from_micros(delay_us));
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_origin_client(
    stream: TcpStream,
    index: &OriginIndex,
    table_zstd: &[u8],
    table_raw_len: u32,
    cache: &Mutex<ServerBlockCache>,
    stats: &OriginServerStats,
    shutdown: &AtomicBool,
    net: NetProfile,
    codec: WireCodec,
) -> io::Result<()> {
    let read_stream = stream.try_clone()?;
    let mut reader = BufReader::with_capacity(64 * 1024, read_stream);
    let mut writer = BufWriter::with_capacity(1024 * 1024, stream);
    let mut pool = OpenFilePool::new(64);

    loop {
        if shutdown.load(Ordering::Acquire) {
            break;
        }
        let mut op = [0u8; 1];
        match reader.read_exact(&mut op) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => break,
            Err(e)
                if e.kind() == io::ErrorKind::WouldBlock
                    || e.kind() == io::ErrorKind::TimedOut =>
            {
                continue;
            }
            Err(e) => return Err(e),
        }
        stats.rpcs_handled.fetch_add(1, Ordering::Relaxed);
        match op[0] {
            OP_ORIGIN_FILE_TABLE => {
                simulate_net_delay(net, table_zstd.len());
                writer.write_all(&[RESP_OK])?;
                write_u32(&mut writer, table_raw_len)?;
                write_u32(&mut writer, table_zstd.len() as u32)?;
                writer.write_all(table_zstd)?;
                writer.flush()?;
                stats
                    .wire_bytes_sent
                    .fetch_add(table_zstd.len() as u64, Ordering::Relaxed);
            }
            OP_ORIGIN_READ_BLOCKS => {
                let count = read_u32(&mut reader)? as usize;
                let mut reqs = Vec::with_capacity(count.min(256));
                for _ in 0..count {
                    let fid = read_u32(&mut reader)?;
                    let bidx = read_u32(&mut reader)?;
                    reqs.push((fid, bidx));
                }
                let mut out: Vec<(u32, u32, ServerCachedBlock)> = Vec::with_capacity(reqs.len());
                let mut wire_sum = 0usize;
                let mut raw_sum = 0u64;
                if reqs.len() >= 4 {
                    // Parallel read + compress across up to 4 threads for multi-block / sibling-dir batches
                    let n_threads = reqs.len().min(4);
                    let chunk_sz = reqs.len().div_ceil(n_threads);
                    let mut slots: Vec<Vec<(u32, u32, ServerCachedBlock)>> =
                        (0..n_threads).map(|_| Vec::new()).collect();
                    thread::scope(|s| {
                        for (slot, slice) in slots.iter_mut().zip(reqs.chunks(chunk_sz)) {
                            s.spawn(move || {
                                let mut local_pool = OpenFilePool::new(16);
                                for &(fid, bidx) in slice {
                                    if let Some(blk) = load_or_compress_block(
                                        index,
                                        &mut local_pool,
                                        cache,
                                        stats,
                                        fid,
                                        bidx,
                                        codec,
                                    ) {
                                        slot.push((fid, bidx, blk));
                                    }
                                }
                            });
                        }
                    });
                    for part in slots {
                        for (fid, bidx, blk) in part {
                            wire_sum += blk.wire_bytes.len();
                            raw_sum += blk.raw_len as u64;
                            out.push((fid, bidx, blk));
                        }
                    }
                } else {
                    for (fid, bidx) in reqs {
                        if let Some(blk) =
                            load_or_compress_block(index, &mut pool, cache, stats, fid, bidx, codec)
                        {
                            wire_sum += blk.wire_bytes.len();
                            raw_sum += blk.raw_len as u64;
                            out.push((fid, bidx, blk));
                        }
                    }
                }
                simulate_net_delay(net, wire_sum);
                writer.write_all(&[RESP_OK])?;
                write_u32(&mut writer, out.len() as u32)?;
                for (fid, bidx, blk) in &out {
                    write_u32(&mut writer, *fid)?;
                    write_u32(&mut writer, *bidx)?;
                    write_u32(&mut writer, blk.raw_len)?;
                    writer.write_all(&[blk.codec as u8])?;
                    write_u32(&mut writer, blk.wire_bytes.len() as u32)?;
                    writer.write_all(&blk.wire_bytes)?;
                }
                writer.flush()?;
                stats.blocks_sent.fetch_add(out.len() as u64, Ordering::Relaxed);
                stats.raw_bytes_sent.fetch_add(raw_sum, Ordering::Relaxed);
                stats
                    .wire_bytes_sent
                    .fetch_add(wire_sum as u64, Ordering::Relaxed);
            }
            OP_ORIGIN_SPATIAL_PREFETCH => {
                stats.spatial_hints.fetch_add(1, Ordering::Relaxed);
                let x_cm = read_i32(&mut reader)?;
                let y_cm = read_i32(&mut reader)?;
                let vx_cm_s = read_i32(&mut reader)?;
                let vy_cm_s = read_i32(&mut reader)?;
                let radius_cm = read_i32(&mut reader)?;
                let max_blocks = read_u32(&mut reader)?.min(64) as usize;
                let prefix_len = read_u16(&mut reader)? as usize;
                let mut pbuf = vec![0u8; prefix_len];
                reader.read_exact(&mut pbuf)?;
                let map_filter = String::from_utf8_lossy(&pbuf).to_ascii_lowercase();

                let ranked = spatial_prefetch_blocks(
                    &index.files, x_cm, y_cm, vx_cm_s, vy_cm_s, radius_cm, usize::MAX, &map_filter,
                );

                let mut out: Vec<(u32, u32, ServerCachedBlock)> = Vec::new();
                let mut wire_sum = 0usize;
                let mut raw_sum = 0u64;
                for (fid, bidx) in ranked {
                    if out.len() >= max_blocks {
                        break;
                    }
                    if let Some(blk) = load_or_compress_block(index, &mut pool, cache, stats, fid, bidx, codec) {
                        wire_sum += blk.wire_bytes.len();
                        raw_sum += blk.raw_len as u64;
                        out.push((fid, bidx, blk));
                    }
                }
                simulate_net_delay(net, wire_sum);
                writer.write_all(&[RESP_OK])?;
                write_u32(&mut writer, out.len() as u32)?;
                for (fid, bidx, blk) in &out {
                    write_u32(&mut writer, *fid)?;
                    write_u32(&mut writer, *bidx)?;
                    write_u32(&mut writer, blk.raw_len)?;
                    writer.write_all(&[blk.codec as u8])?;
                    write_u32(&mut writer, blk.wire_bytes.len() as u32)?;
                    writer.write_all(&blk.wire_bytes)?;
                }
                writer.flush()?;
                stats.blocks_sent.fetch_add(out.len() as u64, Ordering::Relaxed);
                stats.raw_bytes_sent.fetch_add(raw_sum, Ordering::Relaxed);
                stats
                    .wire_bytes_sent
                    .fetch_add(wire_sum as u64, Ordering::Relaxed);
            }
            _ => {
                writer.write_all(&[RESP_ERR])?;
                writer.flush()?;
            }
        }
    }
    Ok(())
}

// ===========================================================================
// Client side: Two-tier bounded BlockLruCache + Dual-channel OriginClient
// ===========================================================================

#[derive(Clone, Debug, Default)]
pub struct OriginClientMetrics {
    pub catalog_files: usize,
    pub catalog_wire_bytes: usize,
    pub files_opened: u64,
    pub unique_files_opened: u64,
    pub read_calls: u64,
    pub raw_bytes_served: u64,
    pub raw_bytes_fetched: u64,
    pub wire_bytes_fetched: u64,
    pub l1_ram_hits: u64,
    pub l2_disk_hits: u64,
    pub net_misses: u64,
    pub prefetch_blocks: u64,
    pub prefetch_hits: u64,
    pub l1_evictions: u64,
    pub l2_evictions: u64,
    pub l1_bytes: usize,
    pub l2_bytes: usize,
    pub l2_peak_bytes: usize,
    pub l2_restored_blocks: u64,
    pub l2_corrupt_recoveries: u64,
    pub tcp_reconnects: u64,
    pub http_range_requests: u64,
    pub texwire_decoded_blocks: u64,
    pub rpc_round_trips: u64,
    pub latency_samples: usize,
    pub p50_us: u64,
    pub p95_us: u64,
    pub p99_us: u64,
    pub max_us: u64,
    /// Chunk-layer counters when the origin is an [`OriginSource`] such as the Steam CDN.
    pub chunk: Option<ChunkOriginStats>,
    /// Cumulative read-path stage times (ms, summed across readers): lock wait/hold,
    /// disk, decode, copy, origin fetch — the in-situ load attribution (`read_bench`).
    pub read_lock_ms: f64,
    pub read_disk_ms: f64,
    pub read_decode_ms: f64,
    pub read_copy_ms: f64,
    pub read_net_ms: f64,
}

/// Chunk-origin telemetry (Steam CDN): whole-chunk GETs under the 64 KiB block cache.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ChunkOriginStats {
    pub chunk_gets: u64,
    pub chunk_get_failures: u64,
    /// Bytes on the wire (encrypted chunk bodies).
    pub network_bytes: u64,
    /// Bytes the block cache asked the origin for.
    pub requested_bytes: u64,
    pub memo_hits: u64,
    pub memo_misses: u64,
    /// Reads that waited on another thread's in-flight GET of the same chunk.
    pub single_flight_waits: u64,
    pub fetch_p50_ms: f64,
    pub fetch_p95_ms: f64,
}

impl ChunkOriginStats {
    /// Network bytes per requested byte (first-touch amplification of whole-chunk GETs).
    pub fn amplification(&self) -> f64 {
        if self.requested_bytes == 0 {
            0.0
        } else {
            self.network_bytes as f64 / self.requested_bytes as f64
        }
    }

    pub fn memo_hit_rate_pct(&self) -> f64 {
        let tot = self.memo_hits + self.memo_misses;
        if tot == 0 { 0.0 } else { self.memo_hits as f64 * 100.0 / tot as f64 }
    }
}

impl OriginClientMetrics {
    pub fn hit_rate_pct(&self) -> f64 {
        let tot = self.l1_ram_hits + self.l2_disk_hits + self.net_misses;
        if tot == 0 {
            0.0
        } else {
            ((self.l1_ram_hits + self.l2_disk_hits) as f64 / tot as f64) * 100.0
        }
    }

    pub fn compression_ratio(&self) -> f64 {
        if self.wire_bytes_fetched == 0 {
            1.0
        } else {
            self.raw_bytes_fetched as f64 / self.wire_bytes_fetched as f64
        }
    }
}

struct BlockRamEntry {
    data: Arc<Vec<u8>>,
    gen_id: u64,
    from_prefetch: bool,
    counted_prefetch_hit: bool,
}

// This struct lives once per downloaded block (millions on a warm install).
// Keep the existing persistent index format. Valid decoded sizes are 1..=65536.
struct BlockDiskEntry {
    offset: u64,
    wire_len: u32,
    raw_minus_one: u16,
    codec: WireCodec,
    flags: u8,
}

impl BlockDiskEntry {
    const PREFETCH: u8 = 1;
    const COUNTED: u8 = 2;

    fn raw_len(&self) -> usize {
        usize::from(self.raw_minus_one) + 1
    }

    fn take_prefetch_hit(&mut self) -> bool {
        let first = self.flags == Self::PREFETCH;
        self.flags |= Self::COUNTED;
        first
    }
}

const _: () = assert!(ORIGIN_BLOCK_SIZE == 65536 && size_of::<BlockDiskEntry>() == 16);

struct LoadedRingIndex {
    ring_write_pos: u64,
    disk: HashMap<u64, BlockDiskEntry>,
    ring_order: VecDeque<(u64, u64)>,
    disk_bytes: usize,
}

fn try_load_ring_index(
    idx_path: &Path,
    bin_path: &Path,
    max_disk_bytes: usize,
    expected_fingerprint: u64,
) -> Option<LoadedRingIndex> {
    let bytes = fs::read(idx_path).ok()?;
    let bin_len = fs::metadata(bin_path).ok()?.len();
    if bytes.len() < L2_INDEX_HEADER_LEN {
        return None;
    }
    if &bytes[0..8] != L2_INDEX_MAGIC {
        return None;
    }
    let version = u32::from_le_bytes(bytes[8..12].try_into().ok()?);
    let block_size = u32::from_le_bytes(bytes[12..16].try_into().ok()?);
    if version != L2_INDEX_VERSION || block_size != ORIGIN_BLOCK_SIZE as u32 {
        return None;
    }
    let _saved_cap = u64::from_le_bytes(bytes[16..24].try_into().ok()?);
    let ring_write_pos = u64::from_le_bytes(bytes[24..32].try_into().ok()?);
    let saved_bin_len = u64::from_le_bytes(bytes[32..40].try_into().ok()?);
    let saved_fp = u64::from_le_bytes(bytes[40..48].try_into().ok()?);
    let entry_count = u32::from_le_bytes(bytes[48..52].try_into().ok()?) as usize;
    let expected_sha = &bytes[56..88];

    // Verify full SHA-256 over header metadata (bytes 8..56) + entire entry body (bytes 88..).
    let body = &bytes[L2_INDEX_HEADER_LEN..];
    if body.len() != entry_count.checked_mul(L2_INDEX_ENTRY_LEN)? {
        return None;
    }
    let mut hasher = Sha256::new();
    hasher.update(&bytes[8..56]);
    hasher.update(body);
    let actual_sha: [u8; 32] = hasher.finalize().into();
    if actual_sha.as_slice() != expected_sha {
        return None;
    }

    // Validate catalog fingerprint (when caller specifies non-zero) and hard cap bounds.
    if expected_fingerprint != 0 && saved_fp != expected_fingerprint {
        return None;
    }
    let cap = max_disk_bytes as u64;
    if cap == 0 || bin_len > cap || saved_bin_len > bin_len || ring_write_pos > cap {
        return None;
    }

    let mut disk = HashMap::with_capacity(entry_count.max(64));
    // Leave space for new downloads without doubling a large restored queue on the first miss.
    let mut ring_order = VecDeque::with_capacity(entry_count.saturating_add(4096));
    let mut intervals: Vec<(u64, u64)> = Vec::with_capacity(entry_count);
    let mut disk_bytes: usize = 0;

    for i in 0..entry_count {
        let base = i * L2_INDEX_ENTRY_LEN;
        let key = u64::from_le_bytes(body[base..base + 8].try_into().ok()?);
        let offset = u64::from_le_bytes(body[base + 8..base + 16].try_into().ok()?);
        let wire_len = u32::from_le_bytes(body[base + 16..base + 20].try_into().ok()?) as usize;
        let raw_len = u32::from_le_bytes(body[base + 20..base + 24].try_into().ok()?) as usize;
        let codec = WireCodec::from_byte(body[base + 24]).ok()?;
        let flags = body[base + 25];

        if wire_len == 0 || raw_len == 0 || raw_len > ORIGIN_BLOCK_SIZE || codec.is_texwire() {
            return None;
        }
        let end = offset.checked_add(wire_len as u64)?;
        if end > bin_len || end > cap {
            return None;
        }
        if disk.contains_key(&key) {
            return None;
        }
        disk_bytes = disk_bytes.checked_add(wire_len)?;
        if disk_bytes > max_disk_bytes {
            return None;
        }
        intervals.push((offset, end));
        disk.insert(
            key,
            BlockDiskEntry {
                offset,
                wire_len: wire_len as u32,
                raw_minus_one: (raw_len - 1) as u16,
                codec,
                flags: (flags & BlockDiskEntry::PREFETCH) | BlockDiskEntry::COUNTED,
            },
        );
        ring_order.push_back((key, offset));
    }

    // Verify no two live ring entries overlap in `ark-stream-l2.bin`.
    intervals.sort_unstable_by_key(|&(s, _)| s);
    for pair in intervals.windows(2) {
        if pair[0].1 > pair[1].0 {
            return None;
        }
    }

    Some(LoadedRingIndex {
        ring_write_pos,
        disk,
        ring_order,
        disk_bytes,
    })
}

/// Block resolved under the lock: L1 hit, or disk slice to `pread`+decode after release.
pub enum BlockSnapshot {
    Ram(Arc<Vec<u8>>),
    Disk {
        file: Arc<File>,
        offset: u64,
        wire_len: usize,
        raw_len: usize,
        codec: WireCodec,
        was_prefetch: bool,
    },
}

pub struct BlockLruCache {
    disk_dir: Option<PathBuf>,
    ring_file: Option<Arc<File>>,
    ring_write_pos: u64,
    max_ram_bytes: usize,
    max_disk_bytes: usize,
    catalog_fingerprint: u64,
    remaining_write_budget: u64,
    dirty_writes: u64,
    last_index_flush: Instant,

    ram: HashMap<u64, BlockRamEntry>,
    ram_lru: VecDeque<(u64, u64)>,
    ram_bytes: usize,

    disk: HashMap<u64, BlockDiskEntry>,
    ring_order: VecDeque<(u64, u64)>,
    disk_bytes: usize,

    next_gen: u64,

    pub l1_ram_hits: u64,
    pub l2_disk_hits: u64,
    pub net_misses: u64,
    pub prefetch_blocks: u64,
    pub prefetch_hits: u64,
    pub l1_evictions: u64,
    pub l2_evictions: u64,
    pub raw_bytes_fetched: u64,
    pub wire_bytes_fetched: u64,
    pub l2_peak_bytes: usize,
    pub l2_restored_blocks: u64,
    pub l2_corrupt_recoveries: u64,
}

impl BlockLruCache {
    pub fn new(disk_dir: Option<PathBuf>, max_ram_bytes: usize, max_disk_bytes: usize) -> io::Result<Self> {
        Self::open_with_fingerprint(disk_dir, max_ram_bytes, max_disk_bytes, 0)
    }

    /// Opens the single-file L2 ring cache (`ark-stream-l2.bin`) and reloads persisted entries
    /// from `ark-stream-l2.idx` when valid & matching `catalog_fingerprint`. If the index is
    /// missing, corrupt, truncated, or exceeds the configured cap, cleanly resets the ring.
    pub fn open_with_fingerprint(
        disk_dir: Option<PathBuf>,
        max_ram_bytes: usize,
        max_disk_bytes: usize,
        catalog_fingerprint: u64,
    ) -> io::Result<Self> {
        let mut ring_file = None;
        let mut ring_write_pos = 0u64;
        let mut disk = HashMap::with_capacity(4096);
        let mut ring_order = VecDeque::with_capacity(4096);
        let mut disk_bytes = 0usize;
        let mut l2_restored_blocks = 0u64;
        let mut l2_corrupt_recoveries = 0u64;

        if let Some(ref d) = disk_dir {
            fs::create_dir_all(d)?;
            if max_disk_bytes > 0 {
                let bin_path = d.join(L2_RING_FILE_NAME);
                let idx_path = d.join(L2_INDEX_FILE_NAME);
                let idx_existed = idx_path.exists();

                if idx_existed {
                    if let Some(loaded) = try_load_ring_index(
                        &idx_path,
                        &bin_path,
                        max_disk_bytes,
                        catalog_fingerprint,
                    ) {
                        if let Ok(f) = OpenOptions::new().read(true).write(true).open(&bin_path) {
                            l2_restored_blocks = loaded.disk.len() as u64;
                            // An old bounded cache can have live data beyond its wrap cursor.
                            ring_write_pos = if max_disk_bytes == KEEP_DOWNLOADS_BYTES {
                                f.metadata()?.len()
                            } else {
                                loaded.ring_write_pos
                            };
                            disk = loaded.disk;
                            ring_order = loaded.ring_order;
                            disk_bytes = loaded.disk_bytes;
                            ring_file = Some(Arc::new(f));
                        }
                    }
                    if ring_file.is_none() {
                        l2_corrupt_recoveries = 1;
                        let _ = fs::remove_file(&idx_path);
                    }
                }

                if ring_file.is_none() {
                    ring_file = Some(Arc::new(
                        OpenOptions::new()
                            .create(true)
                            .read(true)
                            .write(true)
                            .truncate(true)
                            .open(&bin_path)?,
                    ));
                }
            }
        }

        Ok(Self {
            disk_dir,
            ring_file,
            ring_write_pos,
            max_ram_bytes: max_ram_bytes.max(4 * 1024 * 1024),
            max_disk_bytes,
            catalog_fingerprint,
            remaining_write_budget: 0,
            dirty_writes: 0,
            last_index_flush: Instant::now(),
            ram: HashMap::with_capacity(1024),
            ram_lru: VecDeque::with_capacity(2048),
            ram_bytes: 0,
            disk,
            ring_order,
            disk_bytes,
            next_gen: 1,
            l1_ram_hits: 0,
            l2_disk_hits: 0,
            net_misses: 0,
            prefetch_blocks: 0,
            prefetch_hits: 0,
            l1_evictions: 0,
            l2_evictions: 0,
            raw_bytes_fetched: 0,
            wire_bytes_fetched: 0,
            l2_peak_bytes: disk_bytes,
            l2_restored_blocks,
            l2_corrupt_recoveries,
        })
    }

    /// Atomically persists the live L2 ring index to `ark-stream-l2.idx` (temp file + rename)
    /// so subsequent launches hit >95–100% warm L2 cache with zero cold re-fetches.
    pub fn flush_index(&mut self) -> io::Result<()> {
        let (Some(dir), Some(f)) = (&self.disk_dir, &self.ring_file) else {
            return Ok(());
        };
        // Ring writes are positional `pwrite`s (unbuffered): nothing to flush.
        let bin_len = f.metadata()?.len();

        // Every live key has a queue entry. When lengths match there are no
        // stale entries, so serialize in FIFO order without building a second
        // index or staging a vector of references under the read-path lock.
        let mut seen = (self.ring_order.len() != self.disk.len())
            .then(|| HashSet::with_capacity(self.disk.len()));
        let mut body = Vec::with_capacity(self.disk.len() * L2_INDEX_ENTRY_LEN);
        for &(k, off) in &self.ring_order {
            let Some(e) = self.disk.get(&k) else { continue };
            if e.offset != off || seen.as_mut().is_some_and(|keys| !keys.insert(k)) {
                continue;
            }
            body.extend_from_slice(&k.to_le_bytes());
            body.extend_from_slice(&e.offset.to_le_bytes());
            body.extend_from_slice(&e.wire_len.to_le_bytes());
            body.extend_from_slice(&(e.raw_len() as u32).to_le_bytes());
            body.push(e.codec as u8);
            body.push(e.flags & BlockDiskEntry::PREFETCH);
            body.extend_from_slice(&[0u8; 2]);
        }

        let mut header = Vec::with_capacity(L2_INDEX_HEADER_LEN);
        header.extend_from_slice(&L2_INDEX_MAGIC);
        header.extend_from_slice(&L2_INDEX_VERSION.to_le_bytes());
        header.extend_from_slice(&(ORIGIN_BLOCK_SIZE as u32).to_le_bytes());
        header.extend_from_slice(&(self.max_disk_bytes as u64).to_le_bytes());
        header.extend_from_slice(&self.ring_write_pos.to_le_bytes());
        header.extend_from_slice(&bin_len.to_le_bytes());
        header.extend_from_slice(&self.catalog_fingerprint.to_le_bytes());
        let count = body.len() / L2_INDEX_ENTRY_LEN;
        debug_assert_eq!(count, self.disk.len());
        header.extend_from_slice(&(count as u32).to_le_bytes());
        header.extend_from_slice(&0u32.to_le_bytes()); // reserved
        let mut hasher = Sha256::new();
        hasher.update(&header[8..56]);
        hasher.update(&body);
        let sha: [u8; 32] = hasher.finalize().into();
        header.extend_from_slice(&sha);
        debug_assert_eq!(header.len(), L2_INDEX_HEADER_LEN);

        let tmp_path = dir.join("ark-stream-l2.idx.tmp");
        let idx_path = dir.join(L2_INDEX_FILE_NAME);
        {
            let mut out = File::create(&tmp_path)?;
            out.write_all(&header)?;
            out.write_all(&body)?;
            out.flush()?;
        }
        fs::rename(&tmp_path, &idx_path)?;
        self.dirty_writes = 0;
        self.last_index_flush = Instant::now();
        Ok(())
    }

    fn alloc_gen(&mut self) -> u64 {
        let g = self.next_gen;
        self.next_gen = self.next_gen.wrapping_add(1).max(1);
        g
    }

    pub fn contains_any(&self, key: u64) -> bool {
        self.ram.contains_key(&key) || self.disk.contains_key(&key)
    }

    /// Looks up a block in L1 RAM.
    pub fn lookup_ram(&mut self, key: u64) -> Option<Arc<Vec<u8>>> {
        let gen_id = self.alloc_gen();
        if let Some(entry) = self.ram.get_mut(&key) {
            entry.gen_id = gen_id;
            if entry.from_prefetch && !entry.counted_prefetch_hit {
                entry.counted_prefetch_hit = true;
                self.prefetch_hits += 1;
            }
            let data = Arc::clone(&entry.data);
            self.ram_lru.push_back((key, gen_id));
            self.l1_ram_hits += 1;
            self.compact_ram_lru();
            return Some(data);
        }
        None
    }

    /// Resolves a block under the lock WITHOUT disk IO/decode: L1 clones, L2 becomes a
    /// `Disk` snapshot loaded via `pread` after the lock drops. Hit accounting unchanged.
    pub fn snapshot_block(&mut self, key: u64) -> Option<BlockSnapshot> {
        if let Some(hit) = self.lookup_ram(key) {
            return Some(BlockSnapshot::Ram(hit));
        }
        let d = self.disk.get_mut(&key)?;
        let was_prefetch = d.take_prefetch_hit();
        Some(BlockSnapshot::Disk {
            file: Arc::clone(self.ring_file.as_ref()?),
            offset: d.offset,
            wire_len: d.wire_len as usize,
            raw_len: d.raw_len(),
            codec: d.codec,
            was_prefetch,
        })
    }

    /// Loads + decodes a `Disk` snapshot with NO lock held (`pread` + decompress).
    /// `Raw` blocks reuse the wire buffer instead of copying it again.
    pub fn load_disk_snapshot(
        file: &File,
        offset: u64,
        wire_len: usize,
        raw_len: usize,
        codec: WireCodec,
    ) -> io::Result<Vec<u8>> {
        let mut wire = vec![0u8; wire_len];
        read_at_exact(file, offset, &mut wire)?;
        match codec {
            WireCodec::Raw => {
                if wire.len() != raw_len {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, "raw len mismatch"));
                }
                Ok(wire)
            }
            other => decompress_block_with(&wire, raw_len, other),
        }
    }

    /// Promotes a lock-free-decoded block into L1 and books the L2 hit. Brief lock only.
    pub fn finish_disk_hit(&mut self, key: u64, raw: Arc<Vec<u8>>, was_prefetch: bool) {
        self.insert_ram(key, raw, false);
        self.l2_disk_hits += 1;
        if was_prefetch {
            self.prefetch_hits += 1;
        }
    }

    /// Drops a disk entry whose bytes failed to load/decode so the caller re-fetches it.
    pub fn evict_disk_block(&mut self, key: u64) {
        if let Some(removed) = self.disk.remove(&key) {
            self.disk_bytes = self.disk_bytes.saturating_sub(removed.wire_len as usize);
            self.dirty_writes += 1;
        }
    }

    /// Reads from L1 RAM or single-file L2 ring cache (promoting to L1 on L2 hit).
    /// If a persisted L2 block fails read/decompression, evicts that entry and returns `Ok(None)`
    /// so the caller transparently re-fetches from the origin.
    pub fn get(&mut self, key: u64) -> io::Result<Option<Arc<Vec<u8>>>> {
        match self.snapshot_block(key) {
            Some(BlockSnapshot::Ram(hit)) => Ok(Some(hit)),
            Some(BlockSnapshot::Disk { file, offset, wire_len, raw_len, codec, was_prefetch }) => {
                match Self::load_disk_snapshot(&file, offset, wire_len, raw_len, codec) {
                    Ok(raw_vec) => {
                        let raw = Arc::new(raw_vec);
                        self.finish_disk_hit(key, Arc::clone(&raw), was_prefetch);
                        Ok(Some(raw))
                    }
                    Err(_) => {
                        self.evict_disk_block(key);
                        Ok(None)
                    }
                }
            }
            None => Ok(None),
        }
    }

    /// Inserts an already-decompressed block + its wire representation into L2 ring file and L1 RAM.
    pub fn put_decompressed(
        &mut self,
        key: u64,
        raw: Arc<Vec<u8>>,
        wire_bytes: &[u8],
        codec: WireCodec,
        from_prefetch: bool,
    ) -> io::Result<()> {
        if from_prefetch {
            self.prefetch_blocks += 1;
        } else {
            self.net_misses += 1;
        }
        self.raw_bytes_fetched += raw.len() as u64;
        self.wire_bytes_fetched += wire_bytes.len() as u64;
        // Store native raw/LZ4/Zstd representation in L2 so persisted warm reads require 0 ms
        // texture re-transcode (`docs/TEXTURE_WIRE_40X.md` Section 6).
        if codec.is_texwire() {
            let (l2_wire, l2_codec) = compress_block_with(&raw, WireCodec::Lz4)?;
            self.insert_disk(key, &l2_wire, raw.len(), l2_codec, from_prefetch)?;
        } else {
            self.insert_disk(key, wire_bytes, raw.len(), codec, from_prefetch)?;
        }
        self.insert_ram(key, raw, from_prefetch);
        Ok(())
    }

    fn insert_ram(&mut self, key: u64, data: Arc<Vec<u8>>, from_prefetch: bool) {
        let len = data.len();
        if len > self.max_ram_bytes {
            return;
        }
        if let Some(prev) = self.ram.remove(&key) {
            self.ram_bytes = self.ram_bytes.saturating_sub(prev.data.len());
        }
        while self.ram_bytes.saturating_add(len) > self.max_ram_bytes {
            if !self.evict_ram_one() {
                break;
            }
        }
        let gen_id = self.alloc_gen();
        self.ram_bytes += len;
        self.ram.insert(
            key,
            BlockRamEntry {
                data,
                gen_id,
                from_prefetch,
                counted_prefetch_hit: false,
            },
        );
        self.ram_lru.push_back((key, gen_id));
    }

    fn evict_ring_front(&mut self) {
        if let Some((old_k, old_off)) = self.ring_order.pop_front() {
            if self.disk.get(&old_k).is_some_and(|e| e.offset == old_off) {
                if let Some(removed) = self.disk.remove(&old_k) {
                    self.disk_bytes = self.disk_bytes.saturating_sub(removed.wire_len as usize);
                    self.l2_evictions += 1;
                }
            }
        }
    }

    fn insert_disk(
        &mut self,
        key: u64,
        wire_bytes: &[u8],
        raw_len: usize,
        codec: WireCodec,
        from_prefetch: bool,
    ) -> io::Result<()> {
        let wlen = wire_bytes.len();
        if self.ring_file.is_none() || self.max_disk_bytes == 0 || wlen > self.max_disk_bytes {
            return Ok(());
        }
        if !(1..=ORIGIN_BLOCK_SIZE).contains(&raw_len) || wlen == 0 || wlen > u32::MAX as usize {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid disk block size"));
        }
        if self.max_disk_bytes == KEEP_DOWNLOADS_BYTES {
            if self.disk.contains_key(&key) {
                return Ok(());
            }
            // Recheck free space every 16 MiB. Leave room for saves and index
            // checkpoints. If space runs low keep serving from RAM and never wrap.
            if self.remaining_write_budget < wlen as u64 {
                let dir = self.disk_dir.as_ref().expect("open data file has a directory");
                let free = fs2::available_space(dir).unwrap_or(0);
                self.remaining_write_budget = free.saturating_sub(1 << 30).min(16 << 20);
            }
            if self.remaining_write_budget < wlen as u64
                || self.ring_write_pos.saturating_add(wlen as u64) > self.max_disk_bytes as u64
            {
                return Ok(());
            }
            self.remaining_write_budget -= wlen as u64;
        }
        if let Some(prev) = self.disk.remove(&key) {
            self.disk_bytes = self.disk_bytes.saturating_sub(prev.wire_len as usize);
        }

        let cap = self.max_disk_bytes as u64;
        // If this block doesn't fit before end-of-ring, evict remaining tail entries and wrap to 0.
        if self.ring_write_pos + (wlen as u64) > cap {
            let prev_pos = self.ring_write_pos;
            while let Some(&(old_k, old_off)) = self.ring_order.front() {
                let stale = !self.disk.get(&old_k).is_some_and(|e| e.offset == old_off);
                if stale || old_off >= prev_pos {
                    self.evict_ring_front();
                } else {
                    break;
                }
            }
            self.ring_write_pos = 0;
        }

        let start = self.ring_write_pos;
        let end = start + wlen as u64;
        // Evict any front entries overlapped by [start, end) or exceeding cap.
        while let Some(&(old_k, old_off)) = self.ring_order.front() {
            let stale_or_overlapping = self.disk.get(&old_k).is_none_or(|e| {
                e.offset != old_off || (old_off < end && old_off + u64::from(e.wire_len) > start)
            });
            if stale_or_overlapping || self.disk_bytes.saturating_add(wlen) > self.max_disk_bytes {
                self.evict_ring_front();
            } else {
                break;
            }
        }

        if let Some(ref f) = self.ring_file {
            write_at_exact(f, start, wire_bytes)?;
        }
        self.ring_write_pos = end;
        self.disk_bytes += wlen;
        if self.disk_bytes > self.l2_peak_bytes {
            self.l2_peak_bytes = self.disk_bytes;
        }
        self.disk.insert(
            key,
            BlockDiskEntry {
                offset: start,
                wire_len: wlen as u32,
                raw_minus_one: (raw_len - 1) as u16,
                codec,
                flags: u8::from(from_prefetch),
            },
        );
        self.ring_order.push_back((key, start));
        self.dirty_writes += 1;
        // Periodically checkpoint index so unexpected process termination retains warm L2 cache.
        if self.dirty_writes >= (self.disk.len() as u64 / 32).clamp(256, 8192)
            || (self.dirty_writes > 0 && self.last_index_flush.elapsed() >= Duration::from_secs(5))
        {
            let _ = self.flush_index();
        }
        Ok(())
    }

    fn evict_ram_one(&mut self) -> bool {
        while let Some((k, g)) = self.ram_lru.pop_front() {
            if self.ram.get(&k).is_some_and(|e| e.gen_id == g) {
                if let Some(removed) = self.ram.remove(&k) {
                    self.ram_bytes = self.ram_bytes.saturating_sub(removed.data.len());
                    self.l1_evictions += 1;
                    return true;
                }
            }
        }
        false
    }

    fn compact_ram_lru(&mut self) {
        if self.ram_lru.len() > self.ram.len().saturating_mul(4).max(2048) {
            let mut live: Vec<(u64, u64)> = self.ram.iter().map(|(k, v)| (*k, v.gen_id)).collect();
            live.sort_unstable_by_key(|(_, g)| *g);
            self.ram_lru = live.into();
        }
    }

    pub fn measure_disk_bytes_on_fs(&self) -> u64 {
        let Some(ref dir) = self.disk_dir else { return 0 };
        let p = dir.join(L2_RING_FILE_NAME);
        fs::metadata(p).map(|m| m.len()).unwrap_or(0)
    }
}

impl Drop for BlockLruCache {
    fn drop(&mut self) {
        if self.dirty_writes > 0 {
            let _ = self.flush_index();
        }
    }
}

struct TcpSocketPair {
    reader: BufReader<TcpStream>,
    writer: BufWriter<TcpStream>,
}

/// Auto-reconnecting persistent binary TCP RPC connection with exponential backoff.
struct OriginRpcConn {
    addr: SocketAddr,
    conn: Option<TcpSocketPair>,
    policy: RetryPolicy,
    shutdown: Arc<AtomicBool>,
    reconnects: u64,
}

struct WireBlock {
    file_id: u32,
    block_idx: u32,
    raw_len: u32,
    codec: WireCodec,
    texwire: Option<TexWireMeta>,
    wire_bytes: Vec<u8>,
}

impl OriginRpcConn {
    fn connect(addr: SocketAddr, policy: RetryPolicy, shutdown: Arc<AtomicBool>) -> io::Result<Self> {
        let pair = Self::dial(addr, policy)?;
        Ok(Self {
            addr,
            conn: Some(pair),
            policy,
            shutdown,
            reconnects: 0,
        })
    }

    fn dial(addr: SocketAddr, policy: RetryPolicy) -> io::Result<TcpSocketPair> {
        let stream = TcpStream::connect_timeout(&addr, policy.connect_timeout)?;
        stream.set_nodelay(true)?;
        stream.set_read_timeout(Some(policy.io_timeout))?;
        stream.set_write_timeout(Some(policy.io_timeout))?;
        let read_s = stream.try_clone()?;
        Ok(TcpSocketPair {
            reader: BufReader::with_capacity(512 * 1024, read_s),
            writer: BufWriter::with_capacity(64 * 1024, stream),
        })
    }

    fn execute_with_reconnect<T, F>(&mut self, mut op: F) -> io::Result<T>
    where
        F: FnMut(&mut TcpSocketPair) -> io::Result<T>,
    {
        let mut last_err: Option<io::Error> = None;
        for attempt in 0..=self.policy.max_retries {
            if attempt > 0 {
                if self.shutdown.load(Ordering::Acquire) {
                    break;
                }
                thread::sleep(self.policy.backoff_for(attempt - 1));
            }
            if self.conn.is_none() {
                match Self::dial(self.addr, self.policy) {
                    Ok(pair) => {
                        if attempt > 0 {
                            self.reconnects += 1;
                        }
                        self.conn = Some(pair);
                    }
                    Err(e) => {
                        last_err = Some(e);
                        continue;
                    }
                }
            }
            match op(self.conn.as_mut().unwrap()) {
                Ok(v) => return Ok(v),
                Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                    self.conn = None;
                    return Err(e);
                }
                Err(e) => {
                    self.conn = None;
                    last_err = Some(e);
                }
            }
        }
        Err(last_err.unwrap_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "TCP origin disconnected")))
    }

    fn fetch_file_table(&mut self) -> io::Result<(Vec<OriginFileMeta>, usize)> {
        self.execute_with_reconnect(|pair| {
            pair.writer.write_all(&[OP_ORIGIN_FILE_TABLE])?;
            pair.writer.flush()?;
            let mut status = [0u8; 1];
            pair.reader.read_exact(&mut status)?;
            if status[0] != RESP_OK {
                return Err(io::Error::new(io::ErrorKind::Other, "origin file table error"));
            }
            let raw_len = read_u32(&mut pair.reader)? as usize;
            let wire_len = read_u32(&mut pair.reader)? as usize;
            let mut zstd_buf = vec![0u8; wire_len];
            pair.reader.read_exact(&mut zstd_buf)?;
            let raw = zstd_decompress_bytes(&zstd_buf)?;
            if raw.len() != raw_len {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "file table size mismatch"));
            }
            Ok((decode_file_table(&raw)?, wire_len))
        })
    }

    fn read_blocks(&mut self, reqs: &[(u32, u32)]) -> io::Result<Vec<WireBlock>> {
        self.execute_with_reconnect(|pair| {
            pair.writer.write_all(&[OP_ORIGIN_READ_BLOCKS])?;
            write_u32(&mut pair.writer, reqs.len() as u32)?;
            for &(fid, bidx) in reqs {
                write_u32(&mut pair.writer, fid)?;
                write_u32(&mut pair.writer, bidx)?;
            }
            pair.writer.flush()?;
            Self::read_wire_blocks(&mut pair.reader)
        })
    }

    fn read_wire_blocks(r: &mut impl Read) -> io::Result<Vec<WireBlock>> {
        let mut status = [0u8; 1];
        r.read_exact(&mut status)?;
        if status[0] != RESP_OK {
            return Err(io::Error::new(io::ErrorKind::Other, "origin block read error"));
        }
        let count = read_u32(r)? as usize;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            let file_id = read_u32(r)?;
            let block_idx = read_u32(r)?;
            let raw_len = read_u32(r)?;
            let mut flag = [0u8; 1];
            r.read_exact(&mut flag)?;
            let codec = WireCodec::from_byte(flag[0])?;
            let texwire = if codec.is_texwire() {
                let mut raw_meta = [0u8; TexWireMeta::COMPACT_LEN];
                r.read_exact(&mut raw_meta)?;
                Some(TexWireMeta::decode_compact(&raw_meta)?)
            } else {
                None
            };
            let wire_len = read_u32(r)? as usize;
            let mut wire_bytes = vec![0u8; wire_len];
            r.read_exact(&mut wire_bytes)?;
            out.push(WireBlock {
                file_id,
                block_idx,
                raw_len,
                codec,
                texwire,
                wire_bytes,
            });
        }
        Ok(out)
    }
}

enum PrefetchTask {
    Blocks(Vec<(u32, u32)>),
    SpatialHint {
        x_cm: i32,
        y_cm: i32,
        vx_cm_s: i32,
        vy_cm_s: i32,
        radius_cm: i32,
        max_blocks: u32,
        map_filter: String,
    },
}

struct LatencyReservoir {
    samples: Vec<u64>,
    cap: usize,
    total_seen: u64,
    max_us: u64,
}

impl LatencyReservoir {
    fn new(cap: usize) -> Self {
        Self {
            samples: Vec::with_capacity(cap.min(16_384)),
            cap,
            total_seen: 0,
            max_us: 0,
        }
    }

    fn record(&mut self, us: u64) {
        self.total_seen += 1;
        if us > self.max_us {
            self.max_us = us;
        }
        if self.samples.len() < self.cap {
            self.samples.push(us);
        } else {
            // Deterministic stride replacement (fast, zero RNG dependency).
            let slot = (self.total_seen as usize).wrapping_mul(2_654_435_761) % self.cap;
            self.samples[slot] = us;
        }
    }

    fn percentiles(&self) -> (usize, u64, u64, u64, u64) {
        if self.samples.is_empty() {
            return (0, 0, 0, 0, 0);
        }
        let mut v = self.samples.clone();
        v.sort_unstable();
        let pct = |p: f64| -> u64 {
            let idx = (((v.len() - 1) as f64) * p).round() as usize;
            v[idx.min(v.len() - 1)]
        };
        (
            self.total_seen as usize,
            pct(0.50),
            pct(0.95),
            pct(0.99),
            self.max_us,
        )
    }
}

/// Configuration for `OriginClient::connect`.
#[derive(Clone)]
pub struct OriginClientConfig {
    pub server_addr: String,
    pub base_dir: Option<String>,
    pub disk_cache_dir: Option<PathBuf>,
    pub max_ram_bytes: usize,
    pub max_disk_bytes: usize,
    pub read_ahead_blocks: usize,
    pub enable_bg_prefetch: bool,
    pub retry_policy: RetryPolicy,
    /// Optional custom HTTP/HTTPS Range transport (e.g. WinHTTP TLS 1.3 for `https://` R2).
    pub http_transport: Option<Arc<dyn HttpRangeTransport>>,
    /// Optional `ark-texwire` decoder hook for AV1/Hybrid-VL/BCn-RDO texture chunk envelopes.
    pub texwire_decoder: Option<Arc<dyn TexWireDecoder>>,
    /// In-process origin (e.g. `steam_origin::SteamOrigin`). When set it supplies the catalog
    /// and every byte; `server_addr` is then only a label.
    pub source: Option<Arc<dyn OriginSource>>,
}

/// An origin that lives inside the client: it owns its catalog and serves raw byte ranges.
/// `OriginClient` keeps its block cache, single-flight, read-ahead and prefetch on top.
pub trait OriginSource: Send + Sync {
    /// Catalog with `file_id == index`, sorted by `lower_path`.
    fn files(&self) -> Vec<OriginFileMeta>;
    /// Sources that already keep the parsed catalog can share its allocation.
    fn shared_files(&self) -> Arc<Vec<OriginFileMeta>> {
        Arc::new(self.files())
    }
    /// Persistent-cache fingerprint; must change whenever any served byte can change.
    fn fingerprint(&self) -> u64;
    /// Exactly `[offset, offset + len)` of `file_id` (callers clamp to the file size).
    fn read(&self, file_id: u32, offset: u64, len: u64) -> io::Result<Vec<u8>>;
    fn chunk_stats(&self) -> Option<ChunkOriginStats> {
        None
    }
    /// Bytes on the wire so far, cheap enough to poll from a UI thread (no latency sort).
    fn network_bytes(&self) -> Option<u64> {
        self.chunk_stats().map(|c| c.network_bytes)
    }
}

/// Live counters for UI polling: atomics plus one non-blocking cache peek.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LiveStreamCounters {
    /// Bytes handed to the game (cache hits and downloads alike).
    pub raw_bytes_served: u64,
    /// Decompressed bytes that came from the origin (demand + prefetch); `None` when the
    /// block cache was busy this instant (callers keep their previous value).
    pub raw_bytes_from_origin: Option<u64>,
    /// Bytes on the wire: Steam chunk bodies for a Steam origin, else cache wire bytes.
    pub network_bytes: Option<u64>,
    pub files_opened: u64,
    /// `.umap` opens so far; a change means a map (or sublevel) started loading.
    pub umap_opens: u64,
    /// Origin bytes fetched for background readers ([`OriginClient::open_read_background`]).
    pub background_from_origin: u64,
}

/// One contiguous block run from an [`OriginSource`], split into LZ4 64 KiB wire blocks.
fn fetch_source_run(
    src: &dyn OriginSource,
    meta: &OriginFileMeta,
    first_blk: u32,
    last_blk: u32,
) -> io::Result<Vec<WireBlock>> {
    let start = first_blk as u64 * ORIGIN_BLOCK_SIZE as u64;
    let end = ((last_blk as u64 + 1) * ORIGIN_BLOCK_SIZE as u64).min(meta.size);
    if start >= end {
        return Ok(Vec::new());
    }
    let raw = src.read(meta.file_id, start, end - start)?;
    if raw.len() as u64 != end - start {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            format!("origin source returned {} of {} B for {}", raw.len(), end - start, meta.rel_path),
        ));
    }
    raw_run_to_wire_blocks(meta.file_id, first_blk, last_blk, &raw)
}

/// Splits raw bytes starting at block `first_blk` into LZ4 wire blocks (what L2 stores).
fn raw_run_to_wire_blocks(file_id: u32, first_blk: u32, last_blk: u32, raw: &[u8]) -> io::Result<Vec<WireBlock>> {
    let mut out = Vec::with_capacity((last_blk - first_blk + 1) as usize);
    for (i, block) in raw.chunks(ORIGIN_BLOCK_SIZE).enumerate() {
        let (wire, codec) = compress_block_with(block, WireCodec::Lz4)?;
        out.push(WireBlock {
            file_id,
            block_idx: first_blk + i as u32,
            raw_len: block.len() as u32,
            codec,
            texwire: None,
            wire_bytes: wire,
        });
    }
    Ok(out)
}

/// Contiguous `(file_id, first_blk, last_blk)` runs of a claimed block list.
fn block_runs(blocks: &[(u32, u32)]) -> Vec<(u32, u32, u32)> {
    let mut runs: Vec<(u32, u32, u32)> = Vec::new();
    for &(fid, b) in blocks {
        match runs.last_mut() {
            Some(r) if r.0 == fid && r.2.checked_add(1) == Some(b) => r.2 = b,
            _ => runs.push((fid, b, b)),
        }
    }
    runs
}

impl std::fmt::Debug for OriginClientConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OriginClientConfig")
            .field("server_addr", &self.server_addr)
            .field("base_dir", &self.base_dir)
            .field("disk_cache_dir", &self.disk_cache_dir)
            .field("max_ram_bytes", &self.max_ram_bytes)
            .field("max_disk_bytes", &self.max_disk_bytes)
            .field("read_ahead_blocks", &self.read_ahead_blocks)
            .field("enable_bg_prefetch", &self.enable_bg_prefetch)
            .field("retry_policy", &self.retry_policy)
            .field("has_http_transport", &self.http_transport.is_some())
            .field("has_texwire_decoder", &self.texwire_decoder.is_some())
            .field("has_source", &self.source.is_some())
            .finish()
    }
}

impl Default for OriginClientConfig {
    fn default() -> Self {
        Self {
            server_addr: "127.0.0.1:17780".into(),
            base_dir: None,
            disk_cache_dir: None,
            max_ram_bytes: 256 * 1024 * 1024,
            max_disk_bytes: KEEP_DOWNLOADS_BYTES,
            read_ahead_blocks: 8,
            enable_bg_prefetch: true,
            retry_policy: RetryPolicy::default(),
            http_transport: None,
            texwire_decoder: None,
            source: None,
        }
    }
}

enum OriginTransport {
    Tcp(Mutex<OriginRpcConn>),
    Http {
        url: HttpOriginUrl,
        transport: Arc<dyn HttpRangeTransport>,
        blocks: Option<BlocksCaps>,
    },
    Source(Arc<dyn OriginSource>),
}

enum BgTransport {
    Source(Arc<dyn OriginSource>, Arc<Vec<OriginFileMeta>>),
    Tcp(OriginRpcConn),
    Http {
        url: HttpOriginUrl,
        transport: Arc<dyn HttpRangeTransport>,
        files: Arc<Vec<OriginFileMeta>>,
        blocks: Option<BlocksCaps>,
    },
}

/// Compressed-block capability of an `ark-stream serve --http-bind` origin (`/healthz` says
/// `"blocks":"v1"` and the same catalog fingerprint). Static mirrors such as R2 never advertise it,
/// so those keep using plain `206` Range GETs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlocksCaps {
    pub fp: u64,
    pub max_blocks: u32,
}

/// Reads `/healthz` once at connect; any failure, mismatch or non-JSON body means "no blocks".
pub fn probe_blocks_caps(url: &HttpOriginUrl, transport: &dyn HttpRangeTransport, fp: u64) -> Option<BlocksCaps> {
    let resp = transport.get(url, &url.request_path("healthz"), None).ok()?;
    if resp.status != 200 {
        return None;
    }
    let v: serde_json::Value = serde_json::from_slice(&resp.body).ok()?;
    if v.get("blocks")?.as_str()? != "v1" {
        return None;
    }
    let server_fp = u64::from_str_radix(v.get("catalog_fingerprint")?.as_str()?, 16).ok()?;
    if server_fp != fp {
        return None;
    }
    let max_blocks = v.get("max_blocks").and_then(|m| m.as_u64()).unwrap_or(16).clamp(1, 1024) as u32;
    Some(BlocksCaps { fp, max_blocks })
}

/// Fetches `[first_blk..=last_blk]` as Zstd `ChunkEnvelope`s from `/v1/blocks` (one per block).
fn fetch_http_blocks_v1(
    url: &HttpOriginUrl,
    transport: &dyn HttpRangeTransport,
    caps: BlocksCaps,
    meta: &OriginFileMeta,
    first_blk: u32,
    last_blk: u32,
    http_reqs: &AtomicU64,
) -> io::Result<Vec<WireBlock>> {
    let total = meta.size.div_ceil(ORIGIN_BLOCK_SIZE as u64);
    if first_blk as u64 >= total {
        return Ok(Vec::new());
    }
    let last_blk = (last_blk as u64).min(total - 1) as u32;
    let rel = format!("v1/blocks/{:016x}/{}/{first_blk}-{last_blk}", caps.fp, meta.file_id);
    http_reqs.fetch_add(1, Ordering::Relaxed);
    let resp = transport.get(url, &url.request_path(&rel), None)?;
    if resp.status != 200 {
        return Err(io::Error::new(
            io::ErrorKind::Other,
            format!("HTTP {} for /v1/blocks {} {first_blk}-{last_blk}", resp.status, meta.rel_path),
        ));
    }
    if resp.is_chunk_envelope {
        let env = ChunkEnvelope::decode(&resp.body)?;
        let start_bidx = if env.raw_len as u64 == meta.size { 0 } else { first_blk };
        return Ok(vec![WireBlock {
            file_id: meta.file_id,
            block_idx: start_bidx,
            raw_len: env.raw_len,
            codec: env.codec,
            texwire: env.texwire.or(resp.texwire_header),
            wire_bytes: env.wire_bytes,
        }]);
    }
    let want = (last_blk - first_blk + 1) as usize;
    let mut out = Vec::with_capacity(want);
    let mut pos = 0usize;
    while pos < resp.body.len() {
        let (env, used) = ChunkEnvelope::decode_prefix(&resp.body[pos..])?;
        pos += used;
        let bidx = first_blk + out.len() as u32;
        let expect = (meta.size - bidx as u64 * ORIGIN_BLOCK_SIZE as u64).min(ORIGIN_BLOCK_SIZE as u64) as u32;
        if env.raw_len != expect {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "block raw_len mismatch"));
        }
        out.push(WireBlock {
            file_id: meta.file_id,
            block_idx: bidx,
            raw_len: env.raw_len,
            codec: env.codec,
            texwire: env.texwire,
            wire_bytes: env.wire_bytes,
        });
    }
    if out.len() != want {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            format!("/v1/blocks returned {} of {want} blocks", out.len()),
        ));
    }
    Ok(out)
}

/// One contiguous block run over HTTP: compressed `/v1/blocks` chunks when the origin supports
/// them (falling back to `206` Range per chunk on any error), plain Range otherwise.
fn fetch_http_run(
    url: &HttpOriginUrl,
    transport: &dyn HttpRangeTransport,
    blocks: Option<BlocksCaps>,
    meta: &OriginFileMeta,
    first_blk: u32,
    last_blk: u32,
    http_reqs: &AtomicU64,
) -> io::Result<Vec<WireBlock>> {
    let Some(caps) = blocks else {
        return fetch_http_block_run(url, transport, meta, first_blk, last_blk, http_reqs);
    };
    let mut out = Vec::with_capacity((last_blk - first_blk + 1) as usize);
    let mut a = first_blk;
    loop {
        let b = a.saturating_add(caps.max_blocks - 1).min(last_blk);
        match fetch_http_blocks_v1(url, transport, caps, meta, a, b, http_reqs) {
            Ok(v) => out.extend(v),
            Err(_) => out.extend(fetch_http_block_run(url, transport, meta, a, b, http_reqs)?),
        }
        if b >= last_blk {
            return Ok(out);
        }
        a = b + 1;
    }
}

/// Fetches a contiguous block run `[first_blk..=last_blk]` of one file over HTTP `206` Range
/// (or unpacks a `ChunkEnvelope` when the origin serves pre-packed / `ark-texwire` objects).
fn fetch_http_block_run(
    url: &HttpOriginUrl,
    transport: &dyn HttpRangeTransport,
    meta: &OriginFileMeta,
    first_blk: u32,
    last_blk: u32,
    http_reqs: &AtomicU64,
) -> io::Result<Vec<WireBlock>> {
    let start_off = (first_blk as u64).saturating_mul(ORIGIN_BLOCK_SIZE as u64);
    if start_off >= meta.size {
        return Ok(Vec::new());
    }
    let end_off = ((last_blk as u64 + 1).saturating_mul(ORIGIN_BLOCK_SIZE as u64))
        .min(meta.size)
        .saturating_sub(1);
    let req_path = url.request_path(&meta.rel_path);
    http_reqs.fetch_add(1, Ordering::Relaxed);
    let resp = transport.get(url, &req_path, Some((start_off, end_off)))?;
    if resp.status != 206 && resp.status != 200 {
        return Err(io::Error::new(
            io::ErrorKind::Other,
            format!("HTTP {} for {} range {start_off}-{end_off}", resp.status, meta.rel_path),
        ));
    }

    // Handle self-describing ChunkEnvelope objects (e.g. Cloudflare R2 `ark-texwire` textures).
    if resp.is_chunk_envelope
        || (resp.body.len() >= ChunkEnvelope::FIXED_HEADER_LEN
            && &resp.body[0..4] == crate::texwire_meta::CHUNK_ENVELOPE_MAGIC
            && resp.codec_header.is_some())
    {
        let env = ChunkEnvelope::decode(&resp.body)?;
        let start_bidx = if env.raw_len as u64 == meta.size { 0 } else { first_blk };
        return Ok(vec![WireBlock {
            file_id: meta.file_id,
            block_idx: start_bidx,
            raw_len: env.raw_len,
            codec: env.codec,
            texwire: env.texwire.or(resp.texwire_header),
            wire_bytes: env.wire_bytes,
        }]);
    }

    // Standard static HTTP Range object: slice body if origin responded 200 instead of 206.
    let expected_len = (end_off - start_off + 1) as usize;
    let slice: &[u8] = if resp.status == 206 {
        if resp.body.len() < expected_len {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!(
                    "short HTTP 206 range body for {}: got {} expected {expected_len}",
                    meta.rel_path,
                    resp.body.len()
                ),
            ));
        }
        &resp.body[..expected_len]
    } else {
        let s = start_off as usize;
        let e = s.saturating_add(expected_len);
        if resp.body.len() < e {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("short HTTP 200 body for {}", meta.rel_path),
            ));
        }
        &resp.body[s..e]
    };
    raw_run_to_wire_blocks(meta.file_id, first_blk, last_blk, slice)
}

mod flights;
mod read_handle;
pub use read_handle::OriginFileHandle;
mod handoff;
pub use handoff::HANDOFF_RAM_BYTES;

#[cfg(test)]
mod flight_tests;

/// Thread-safe streaming client shared across `FWindowsPlatformFile` hooks and all live
/// `FStreamFileHandle` instances.
pub struct OriginClient {
    base_dir: Option<String>,
    files: Arc<Vec<OriginFileMeta>>,
    by_lower: CatalogIndex,
    dirs: HashSet<String>,
    dir_children: HashMap<String, Vec<DirChild>>,
    map_sublevels: HashMap<String, Vec<u32>>,
    catalog_wire_bytes: usize,
    read_ahead_blocks: usize,

    transport: OriginTransport,
    texwire_decoder: Option<Arc<dyn TexWireDecoder>>,
    shutdown_flag: Arc<AtomicBool>,
    flights: Arc<flights::FlightRegistry>,
    cache: Arc<Mutex<BlockLruCache>>,
    latencies: Mutex<LatencyReservoir>,
    opened_unique: Mutex<HashSet<u32>>,
    prefetched_maps: Mutex<HashSet<String>>,
    prefetched_dirs: Mutex<HashSet<String>>,
    dir_tiny_files: HashMap<String, Vec<u32>>,

    files_opened: AtomicU64,
    read_calls: AtomicU64,
    raw_bytes_served: AtomicU64,
    /// Cumulative read-path stage nanoseconds (summed across reader threads).
    read_lock_ns: AtomicU64,
    read_disk_ns: AtomicU64,
    read_decode_ns: AtomicU64,
    read_copy_ns: AtomicU64,
    read_net_ns: AtomicU64,
    rpc_round_trips: AtomicU64,
    http_range_requests: Arc<AtomicU64>,
    texwire_decoded_blocks: Arc<AtomicU64>,
    bg_tcp_reconnects: Arc<AtomicU64>,
    /// `file_id` of the newest `open_read` / newest opened `.umap` (`NO_FILE` = none yet).
    last_opened: AtomicU32,
    last_opened_umap: AtomicU32,
    umap_opens: AtomicU64,
    background_from_origin: AtomicU64,

    prefetch_q: Arc<(Mutex<(VecDeque<PrefetchTask>, bool)>, Condvar)>,
    prefetch_worker: Mutex<Option<JoinHandle<()>>>,
    #[cfg(windows)]
    workshop: Arc<crate::workshop_origin::WorkshopOverlay>,
}

impl OriginClient {
    pub fn connect(cfg: OriginClientConfig) -> io::Result<Arc<Self>> {
        let shutdown_flag = Arc::new(AtomicBool::new(false));
        let http_range_requests = Arc::new(AtomicU64::new(0));
        let texwire_decoded_blocks = Arc::new(AtomicU64::new(0));
        let bg_tcp_reconnects = Arc::new(AtomicU64::new(0));

        let (transport, files_vec, catalog_wire_bytes, bg_kind): (
            OriginTransport,
            Arc<Vec<OriginFileMeta>>,
            usize,
            Option<SocketAddr>,
        ) = if let Some(src) = cfg.source.clone() {
            (OriginTransport::Source(Arc::clone(&src)), src.shared_files(), 0, None)
        } else if let Some(http_url) = HttpOriginUrl::parse(&cfg.server_addr) {
            let http_t: Arc<dyn HttpRangeTransport> = cfg.http_transport.clone().unwrap_or_else(|| {
                Arc::new(Http1KeepAliveTransport::new(
                    cfg.retry_policy,
                    Arc::clone(&shutdown_flag),
                ))
            });
            let cat_path = http_url.request_path("catalog.bin.zst");
            let resp = http_t.get(&http_url, &cat_path, None)?;
            if resp.status != 200 {
                return Err(io::Error::new(
                    io::ErrorKind::Other,
                    format!("HTTP {} fetching {cat_path}", resp.status),
                ));
            }
            let wire_len = resp.body.len();
            let raw = zstd_decompress_bytes(&resp.body)?;
            let files_vec = decode_file_table(&raw)?;
            let blocks = probe_blocks_caps(&http_url, http_t.as_ref(), catalog_fingerprint(&files_vec));
            (
                OriginTransport::Http {
                    url: http_url,
                    transport: http_t,
                    blocks,
                },
                Arc::new(files_vec),
                wire_len,
                None,
            )
        } else {
            let addr_str = cfg
                .server_addr
                .trim()
                .trim_start_matches("tcp://")
                .trim_end_matches('/');
            let addr = addr_str
                .to_socket_addrs()?
                .next()
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, format!("cannot resolve {addr_str}")))?;
            let mut fg_rpc = OriginRpcConn::connect(addr, cfg.retry_policy, Arc::clone(&shutdown_flag))?;
            let (files_vec, catalog_wire_bytes) = fg_rpc.fetch_file_table()?;
            (
                OriginTransport::Tcp(Mutex::new(fg_rpc)),
                Arc::new(files_vec),
                catalog_wire_bytes,
                Some(addr),
            )
        };

        let fp = match &cfg.source {
            Some(src) => src.fingerprint(),
            None => catalog_fingerprint(&files_vec),
        };
        let by_lower = CatalogIndex::new(&files_vec)?;
        let mut dirs: HashSet<String> = HashSet::with_capacity(16_384);
        let mut dir_sets: HashMap<String, HashMap<String, DirChild>> = HashMap::with_capacity(16_384);
        let mut map_sublevels: HashMap<String, Vec<u32>> = HashMap::new();
        let mut dir_tiny_files: HashMap<String, Vec<u32>> = HashMap::with_capacity(8192);

        for f in files_vec.iter() {
            if let Some(group) = map_group_from_path(&f.lower_path) {
                map_sublevels.entry(group).or_default().push(f.file_id);
            }
            if f.size > 0 && f.size <= ORIGIN_BLOCK_SIZE as u64 && f.lower_path.ends_with(".uasset") {
                if let Some(slash) = f.lower_path.rfind('/') {
                    let parent = &f.lower_path[..slash];
                    let list = dir_tiny_files.entry(parent.to_string()).or_default();
                    if list.len() < 16 {
                        list.push(f.file_id);
                    }
                }
            }
            // Populate parent directory chain + direct children with original casing.
            let mut cur_orig = f.rel_path.as_str();
            let mut cur_lower = f.lower_path.as_str();
            let mut child_is_dir = false;
            while let Some(slash) = cur_lower.rfind('/') {
                let parent_lower = &cur_lower[..slash];
                let leaf_orig = &cur_orig[slash + 1..];
                let leaf_lower = &cur_lower[slash + 1..];
                if !parent_lower.is_empty() && !leaf_lower.is_empty() {
                    dirs.insert(parent_lower.to_string());
                    dir_sets
                        .entry(parent_lower.to_string())
                        .or_default()
                        .entry(leaf_lower.to_string())
                        .or_insert_with(|| DirChild {
                            name: leaf_orig.to_string(),
                            lower_name: leaf_lower.to_string(),
                            is_dir: child_is_dir,
                        });
                }
                cur_orig = &cur_orig[..slash];
                cur_lower = parent_lower;
                child_is_dir = true;
            }
            if !cur_lower.is_empty() {
                dirs.insert(cur_lower.to_string());
            }
        }

        let dir_children: HashMap<String, Vec<DirChild>> = dir_sets
            .into_iter()
            .map(|(k, map)| {
                let mut v: Vec<DirChild> = map.into_values().collect();
                v.sort_by(|a, b| a.lower_name.cmp(&b.lower_name));
                (k, v)
            })
            .collect();

        let files = files_vec;
        let cache = Arc::new(Mutex::new(BlockLruCache::open_with_fingerprint(
            cfg.disk_cache_dir,
            cfg.max_ram_bytes,
            cfg.max_disk_bytes,
            fp,
        )?));

        let flights = Arc::new(flights::FlightRegistry::new());
        let prefetch_q = Arc::new((Mutex::new((VecDeque::with_capacity(64), false)), Condvar::new()));
        let mut worker_handle = None;
        let effective_decoder: Option<Arc<dyn TexWireDecoder>> = Some(
            cfg.texwire_decoder
                .clone()
                .unwrap_or_else(|| Arc::new(crate::texwire_codec::BuiltinTexWireDecoder)),
        );
        if cfg.enable_bg_prefetch {
            let bg_t = if let OriginTransport::Source(ref src) = transport {
                Some(BgTransport::Source(Arc::clone(src), Arc::clone(&files)))
            } else if let Some(addr) = bg_kind {
                OriginRpcConn::connect(addr, cfg.retry_policy, Arc::clone(&shutdown_flag))
                    .ok()
                    .map(BgTransport::Tcp)
            } else if let OriginTransport::Http { ref url, blocks, .. } = transport {
                let t: Arc<dyn HttpRangeTransport> = cfg.http_transport.clone().unwrap_or_else(|| {
                    Arc::new(Http1KeepAliveTransport::new(
                        cfg.retry_policy,
                        Arc::clone(&shutdown_flag),
                    ))
                });
                Some(BgTransport::Http {
                    url: url.clone(),
                    transport: t,
                    files: Arc::clone(&files),
                    blocks,
                })
            } else {
                None
            };
            if let Some(bg_transport) = bg_t {
                let q = Arc::clone(&prefetch_q);
                let c = Arc::clone(&cache);
                let dec = effective_decoder.clone();
                let http_cnt = Arc::clone(&http_range_requests);
                let tw_cnt = Arc::clone(&texwire_decoded_blocks);
                let bg_rc = Arc::clone(&bg_tcp_reconnects);
                let bg_files = Arc::clone(&files);
                let bg_flights = Arc::clone(&flights);
                if let Ok(h) = thread::Builder::new()
                    .name("ark-stream-prefetch".into())
                    .spawn(move || {
                        bg_prefetch_loop(bg_transport, q, c, dec, http_cnt, tw_cnt, bg_rc, bg_files, bg_flights)
                    })
                {
                    worker_handle = Some(h);
                }
            }
        }

        Ok(Arc::new(Self {
            base_dir: cfg.base_dir,
            files,
            by_lower,
            dirs,
            dir_children,
            map_sublevels,
            catalog_wire_bytes,
            read_ahead_blocks: cfg.read_ahead_blocks,
            transport,
            texwire_decoder: effective_decoder,
            shutdown_flag,
            flights,
            cache,
            latencies: Mutex::new(LatencyReservoir::new(16_384)),
            opened_unique: Mutex::new(HashSet::with_capacity(4096)),
            prefetched_maps: Mutex::new(HashSet::new()),
            prefetched_dirs: Mutex::new(HashSet::with_capacity(4096)),
            dir_tiny_files,
            files_opened: AtomicU64::new(0),
            read_calls: AtomicU64::new(0),
            raw_bytes_served: AtomicU64::new(0),
            read_lock_ns: AtomicU64::new(0),
            read_disk_ns: AtomicU64::new(0),
            read_decode_ns: AtomicU64::new(0),
            read_copy_ns: AtomicU64::new(0),
            read_net_ns: AtomicU64::new(0),
            rpc_round_trips: AtomicU64::new(1), // catalog fetch
            http_range_requests,
            texwire_decoded_blocks,
            bg_tcp_reconnects,
            last_opened: AtomicU32::new(NO_FILE),
            last_opened_umap: AtomicU32::new(NO_FILE),
            umap_opens: AtomicU64::new(0),
            background_from_origin: AtomicU64::new(0),
            prefetch_q,
            prefetch_worker: Mutex::new(worker_handle),
            #[cfg(windows)]
            workshop: Arc::new(crate::workshop_origin::WorkshopOverlay::new()),
        }))
    }

    /// Explicitly persists the L2 ring cache index (`ark-stream-l2.idx`) to disk.
    pub fn flush_cache_index(&self) -> io::Result<()> {
        if let Ok(mut c) = self.cache.lock() {
            c.flush_index()?;
        }
        Ok(())
    }

    pub fn shutdown(&self) {
        self.shutdown_flag.store(true, Ordering::Release);
        self.flights.close();
        self.stop_prefetch();
        let _ = self.flush_cache_index();
    }

    fn resolve_meta(&self, raw_path: &str) -> Option<&OriginFileMeta> {
        let norm = normalize_virtual_path(raw_path, self.base_dir.as_deref())?;
        let fid = self.by_lower.get(&self.files, &norm)?;
        self.files.get(fid as usize)
    }

    #[cfg(windows)]
    pub fn mount_workshop_mod(&self, m: Arc<crate::workshop_origin::WorkshopMod>) {
        self.workshop.mount(m);
    }

    #[cfg(windows)]
    pub fn unmount_workshop_mod(&self, mod_id: u64) {
        self.workshop.unmount(mod_id);
    }

    #[cfg(windows)]
    pub fn workshop_mod_mounted(&self, mod_id: u64) -> bool {
        self.workshop.is_mounted(mod_id)
    }

    #[cfg(windows)]
    pub fn workshop_stats(&self) -> crate::workshop_origin::WorkshopOverlayStats {
        self.workshop.stats()
    }

    pub fn file_exists(&self, raw_path: &str) -> bool {
        if self.resolve_meta(raw_path).is_some() {
            return true;
        }
        #[cfg(windows)]
        if let Some(norm) = normalize_virtual_path(raw_path, self.base_dir.as_deref()) {
            return self.workshop.file_exists(&norm);
        }
        false
    }

    pub fn dir_exists(&self, raw_path: &str) -> bool {
        let Some(norm) = normalize_virtual_path(raw_path, self.base_dir.as_deref()) else {
            return false;
        };
        let norm = norm.trim_end_matches('/');
        if self.dirs.contains(norm) {
            return true;
        }
        #[cfg(windows)]
        if self.workshop.dir_exists(norm) {
            return true;
        }
        false
    }

    pub fn file_size(&self, raw_path: &str) -> i64 {
        if let Some(m) = self.resolve_meta(raw_path) {
            return m.size as i64;
        }
        #[cfg(windows)]
        if let Some(norm) = normalize_virtual_path(raw_path, self.base_dir.as_deref()) {
            if let Some(sz) = self.workshop.file_size(&norm) {
                return sz;
            }
        }
        -1
    }

    pub fn get_timestamp(&self, raw_path: &str) -> Option<i64> {
        if let Some(m) = self.resolve_meta(raw_path) {
            return Some(m.mtime_ticks);
        }
        #[cfg(windows)]
        if let Some(norm) = normalize_virtual_path(raw_path, self.base_dir.as_deref()) {
            return self.workshop.get_timestamp(&norm);
        }
        None
    }

    /// Returns direct children (original casing + `is_dir`) of a virtual directory, if present.
    pub fn list_dir(&self, raw_dir: &str) -> Option<&[DirChild]> {
        let norm = normalize_virtual_path(raw_dir, self.base_dir.as_deref())?;
        let norm = norm.trim_end_matches('/');
        self.dir_children.get(norm).map(Vec::as_slice)
    }

    /// Returns merged direct children from both the base catalog and dynamically mounted Workshop mods.
    pub fn list_dir_merged(&self, raw_dir: &str) -> Option<Vec<DirChild>> {
        let norm = normalize_virtual_path(raw_dir, self.base_dir.as_deref())?;
        let norm = norm.trim_end_matches('/');
        let base = self.dir_children.get(norm);
        #[cfg(windows)]
        let ws = self.workshop.list_dir(norm);
        #[cfg(not(windows))]
        let ws: Option<Vec<DirChild>> = None;
        match (base, ws) {
            (None, None) => None,
            (Some(b), None) => Some(b.clone()),
            (None, Some(w)) => Some(w),
            (Some(b), Some(w)) => {
                let mut map: HashMap<String, DirChild> = HashMap::with_capacity(b.len() + w.len());
                for c in b {
                    map.entry(c.lower_name.clone()).or_insert_with(|| c.clone());
                }
                for c in w {
                    map.entry(c.lower_name.clone()).or_insert(c);
                }
                let mut out: Vec<DirChild> = map.into_values().collect();
                out.sort_by(|a, b| a.lower_name.cmp(&b.lower_name));
                Some(out)
            }
        }
    }

    /// Opens a virtual file handle with zero network I/O until `read()` touches a byte range.
    /// When a `.umap` is opened, automatically queues background header prefetch of sibling
    /// sublevels for that map!
    pub fn open_read(self: &Arc<Self>, raw_path: &str) -> Option<OriginFileHandle> {
        let Some(meta) = self.resolve_meta(raw_path) else {
            #[cfg(windows)]
            {
                let norm = normalize_virtual_path(raw_path, self.base_dir.as_deref())?;
                let wh = self.workshop.open_read(&norm)?;
                self.files_opened.fetch_add(1, Ordering::Relaxed);
                return Some(OriginFileHandle::from_workshop(wh));
            }
            #[cfg(not(windows))]
            return None;
        };
        self.files_opened.fetch_add(1, Ordering::Relaxed);
        self.last_opened.store(meta.file_id, Ordering::Relaxed);
        if meta.lower_path.ends_with(".umap") {
            self.last_opened_umap.store(meta.file_id, Ordering::Relaxed);
            self.umap_opens.fetch_add(1, Ordering::Release);
        }
        if let Ok(mut u) = self.opened_unique.lock() {
            u.insert(meta.file_id);
        }
        // Predictive map prefetch: opening a map triggers non-blocking header prefetch of sibling sublevels.
        if let Some(group) = map_group_from_path(&meta.lower_path) {
            let should_trigger = self
                .prefetched_maps
                .lock()
                .map(|mut s| s.insert(group.clone()))
                .unwrap_or(false);
            if should_trigger {
                if let Some(fids) = self.map_sublevels.get(&group) {
                    self.enqueue_prefetch_blocks(fids.iter().take(32).map(|&fid| (fid, 0u32)).collect());
                }
            }
        } else if meta.size > 0
            && meta.size <= ORIGIN_BLOCK_SIZE as u64
            && meta.lower_path.ends_with(".uasset")
        {
            // Sibling tiny-asset prefetch: when UE4 loads one small Blueprint/Material `.uasset`,
            // batch-fetch up to 16 tiny (<= 64 KiB) siblings in the same directory on the background
            // thread in 1 parallel RTT instead of 16 serial foreground RTTs!
            if let Some(slash) = meta.lower_path.rfind('/') {
                let parent = &meta.lower_path[..slash];
                let should_trigger = self
                    .prefetched_dirs
                    .lock()
                    .map(|mut s| s.len() < 16_384 && s.insert(parent.to_string()))
                    .unwrap_or(false);
                if should_trigger {
                    if let Some(fids) = self.dir_tiny_files.get(parent) {
                        let blocks: Vec<(u32, u32)> = fids
                            .iter()
                            .filter(|&&fid| fid != meta.file_id)
                            .map(|&fid| (fid, 0u32))
                            .collect();
                        self.enqueue_prefetch_blocks(blocks);
                    }
                }
            }
        }
        Some(OriginFileHandle::new(self, meta, false))
    }

    /// Enqueues a non-blocking spatial prefetch hint (called periodically from Game Thread
    /// using `vis_oracle` camera position/velocity so visible & upcoming sublevels warm first).
    pub fn enqueue_spatial_hint(
        &self,
        x_cm: i32,
        y_cm: i32,
        vx_cm_s: i32,
        vy_cm_s: i32,
        radius_cm: i32,
        max_blocks: u32,
        map_filter: String,
    ) {
        let (lock, cvar) = &*self.prefetch_q;
        if let Ok(mut g) = lock.lock() {
            if !g.1 && g.0.len() < 32 {
                g.0.push_back(PrefetchTask::SpatialHint {
                    x_cm,
                    y_cm,
                    vx_cm_s,
                    vy_cm_s,
                    radius_cm,
                    max_blocks,
                    map_filter,
                });
                cvar.notify_one();
            }
        }
    }

    /// Enqueues specific `(file_id, block_idx)` pairs onto the background prefetch thread.
    pub fn enqueue_prefetch_blocks(&self, blocks: Vec<(u32, u32)>) {
        if blocks.is_empty() {
            return;
        }
        let (lock, cvar) = &*self.prefetch_q;
        if let Ok(mut g) = lock.lock() {
            if !g.1 && g.0.len() < 64 {
                g.0.push_back(PrefetchTask::Blocks(blocks));
                cvar.notify_one();
            }
        }
    }

    /// Returns `(file_id, world_xy, block_count)` for sublevels matching `map_filter`
    /// (resolving UE4 map package names like `Gen2`, `Aberration_P`, `ScorchedEarth_P`,
    /// `Valguero_P`, `Aquatica`, `Fjordur`, etc.) so the client's `vis_oracle` frustum
    /// can rank visible/ahead sublevels ahead of `[!CanSee]` zones across all 13 maps.
    pub fn sublevel_candidates(&self, map_filter: &str) -> Vec<(u32, (i32, i32), u32)> {
        self.files
            .iter()
            .filter_map(|f| {
                let xy = f.world_xy?;
                if !crate::maps::path_matches_map_filter(&f.lower_path, map_filter) {
                    return None;
                }
                let n_blk = f.size.div_ceil(ORIGIN_BLOCK_SIZE as u64).min(2) as u32;
                (n_blk > 0).then_some((f.file_id, xy, n_blk))
            })
            .collect()
    }

    /// Pre-warms descriptor (`.mod`, `mod.info`, `modmeta.info`) and initial tiny `.uasset`
    /// blocks for active Workshop mods on the background prefetch channel.
    pub fn prefetch_mod_ids(&self, mod_ids: &[u64]) -> usize {
        if mod_ids.is_empty() {
            return 0;
        }
        let mut blocks: Vec<(u32, u32)> = Vec::new();
        for &id in mod_ids {
            for rel in [
                format!("shootergame/content/mods/{id}.mod"),
                format!("shootergame/content/mods/{id}/mod.info"),
                format!("shootergame/content/mods/{id}/modmeta.info"),
            ] {
                if let Some(fid) = self.by_lower.get(&self.files, &rel) {
                    blocks.push((fid, 0));
                }
            }
            let mod_root = format!("shootergame/content/mods/{id}");
            if let Some(fids) = self.dir_tiny_files.get(&mod_root) {
                for &fid in fids.iter().take(16) {
                    blocks.push((fid, 0));
                }
            }
            if blocks.len() >= 64 {
                blocks.truncate(64);
                break;
            }
        }
        let n = blocks.len();
        self.enqueue_prefetch_blocks(blocks);
        n
    }

    /// Fetches missing blocks `[first_blk .. end_blk + adaptive_ra]` in ONE batched RPC or
    /// coalesced HTTP `206` Range GET, decompresses/decodes outside the cache lock, and queues
    /// background lookahead ONLY on proven sequential streams.
    ///
    /// Overlapping demand reads and background prefetch share one per-block
    /// single-flight (`flights`): this caller leads only the blocks nobody
    /// else has claimed, fetches/decodes/inserts those, frees their claims,
    /// and only then waits on the remaining leaders — so reversed overlapping
    /// batches cannot circular-wait. A leader failure frees its claims and a
    /// woken follower retries as the next leader.
    fn fetch_blocks_batched(
        &self,
        file_id: u32,
        file_size: u64,
        first_blk: u32,
        end_blk: u32,
        seq_streak: u32,
    ) -> io::Result<()> {
        let total_blks = file_size.div_ceil(ORIGIN_BLOCK_SIZE as u64) as u32;
        let adaptive_ra = match seq_streak {
            0 => 0,
            1 => 2,
            2 => 4,
            _ => 8,
        }
        .min(self.read_ahead_blocks as u32);
        let ra_end = end_blk.saturating_add(adaptive_ra).min(total_blks);

        let mut delivered: HashSet<u64> = HashSet::new();
        loop {
            if self.shutdown_flag.load(Ordering::Acquire) {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "origin client is shut down"));
            }
            // Keep the cache check and claim atomic. Otherwise another reader
            // can insert and retire its claim between the two steps.
            let mut claim = {
                let cache = self.cache.lock().unwrap();
                let keys: Vec<_> = (first_blk..ra_end)
                    .map(|b| block_key(file_id, b))
                    .filter(|k| !delivered.contains(k) && !cache.contains_any(*k))
                    .collect();
                if keys.is_empty() {
                    break;
                }
                self.flights.claim(&keys)?
            };
            if !claim.has_owned() {
                claim.wait_for_waiting(&self.shutdown_flag)?;
                continue;
            }
            let owned: Vec<(u32, u32)> = claim.owned_keys().iter().map(|&k| split_block_key(k)).collect();
            let (inserted, res) = self.fetch_owned_blocks(&owned, end_blk);
            claim.complete_success(&inserted);
            claim.fail_remaining();
            res?;
            let fresh = inserted.iter().filter(|k| !delivered.contains(k)).count();
            delivered.extend(inserted);
            if fresh == 0 {
                // The origin answered with nothing new (or the cache evicted
                // what was just inserted): keep the old fetch-once outcome
                // instead of refetching forever — the handle's per-block
                // fallback reports any block still missing.
                break;
            }
        }

        // Pipeline next sequential window on the dedicated background prefetch connection
        // ONLY when the handle has proven a sequential read pattern (`seq_streak >= 2`).
        if seq_streak >= 2 && self.read_ahead_blocks > 0 && ra_end < total_blks {
            let bg_end = (ra_end + 8).min(total_blks);
            let bg_reqs: Vec<(u32, u32)> = (ra_end..bg_end).map(|b| (file_id, b)).collect();
            self.enqueue_prefetch_blocks(bg_reqs);
        }
        Ok(())
    }

    /// Fetches, decodes, and inserts exactly the claimed `missing` blocks for
    /// one file. Returns the cache keys actually inserted alongside the
    /// outcome, so the caller can complete/fail single-flight claims per
    /// block even when insertion fails partway through.
    fn fetch_owned_blocks(&self, missing: &[(u32, u32)], end_blk: u32) -> (Vec<u64>, io::Result<()>) {
        let wire_blocks = match (|| -> io::Result<Vec<WireBlock>> {
            match &self.transport {
                OriginTransport::Tcp(rpc_mutex) => {
                    let mut rpc = rpc_mutex.lock().unwrap();
                    self.rpc_round_trips.fetch_add(1, Ordering::Relaxed);
                    Ok(rpc.read_blocks(missing)?)
                }
                OriginTransport::Http { .. } | OriginTransport::Source(_) => {
                    // Coalesce contiguous missing block indices into one request per run.
                    let mut all = Vec::with_capacity(missing.len());
                    for (fid, run_start, run_end) in block_runs(missing) {
                        let meta = self
                            .files
                            .get(fid as usize)
                            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "invalid file_id"))?;
                        self.rpc_round_trips.fetch_add(1, Ordering::Relaxed);
                        all.extend(match &self.transport {
                            OriginTransport::Source(src) => fetch_source_run(src.as_ref(), meta, run_start, run_end)?,
                            OriginTransport::Http { url, transport, blocks } => fetch_http_run(
                                url,
                                transport.as_ref(),
                                *blocks,
                                meta,
                                run_start,
                                run_end,
                                &self.http_range_requests,
                            )?,
                            OriginTransport::Tcp(_) => unreachable!(),
                        });
                    }
                    Ok(all)
                }
            }
        })() {
            Ok(v) => v,
            Err(e) => return (Vec::new(), Err(e)),
        };

        // Decompress / decode outside cache lock so background prefetch & other readers don't block.
        let dec_ref = self.texwire_decoder.as_deref();
        let mut decoded = Vec::with_capacity(wire_blocks.len());
        for wb in wire_blocks {
            let raw = match decompress_or_decode_block(
                &wb.wire_bytes,
                wb.raw_len as usize,
                wb.codec,
                wb.texwire.as_ref(),
                dec_ref,
            ) {
                Ok(raw) => raw,
                Err(e) => return (Vec::new(), Err(e)),
            };
            if wb.codec.is_texwire() {
                self.texwire_decoded_blocks.fetch_add(1, Ordering::Relaxed);
            }
            // If an `ark-texwire` envelope decoded a multi-block texture, split into aligned 64 KiB blocks.
            if wb.codec.is_texwire() && raw.len() > ORIGIN_BLOCK_SIZE {
                let mut off = 0usize;
                let mut bidx = wb.block_idx;
                let mut first_wire = Some(wb.wire_bytes);
                while off < raw.len() {
                    let take = ORIGIN_BLOCK_SIZE.min(raw.len() - off);
                    let slice = raw[off..off + take].to_vec();
                    let is_ra = bidx >= end_blk;
                    let wire_attr = first_wire.take().unwrap_or_default();
                    decoded.push((wb.file_id, bidx, Arc::new(slice), wire_attr, wb.codec, is_ra));
                    off += take;
                    bidx += 1;
                }
            } else {
                let is_ra = wb.block_idx >= end_blk;
                decoded.push((wb.file_id, wb.block_idx, Arc::new(raw), wb.wire_bytes, wb.codec, is_ra));
            }
        }

        let mut inserted = Vec::with_capacity(decoded.len());
        {
            let mut cache = self.cache.lock().unwrap();
            for (fid, bidx, raw, wire, codec, is_ra) in decoded {
                let key = block_key(fid, bidx);
                if let Err(e) = cache.put_decompressed(key, raw, &wire, codec, is_ra) {
                    return (inserted, Err(e));
                }
                inserted.push(key);
            }
        }
        (inserted, Ok(()))
    }

    /// Cache net-miss counter only: one lock, no latency-reservoir sort. Hot paths that
    /// just need fetch pressure must use this, never `metrics()` (which clones and sorts
    /// up to 16k latency samples on every call).
    pub fn net_misses_count(&self) -> u64 {
        self.cache.lock().map(|c| c.net_misses).unwrap_or(0)
    }

    fn add_stage_ns(counter: &AtomicU64, t: Instant) {
        counter.fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
    }

    pub fn metrics(&self) -> OriginClientMetrics {
        let c = self.cache.lock().unwrap();
        let (samples, p50, p95, p99, max) = self.latencies.lock().unwrap().percentiles();
        let unique_opened = self.opened_unique.lock().map(|u| u.len() as u64).unwrap_or(0);
        let fg_reconnects = match &self.transport {
            OriginTransport::Tcp(rpc) => rpc.lock().map(|r| r.reconnects).unwrap_or(0),
            OriginTransport::Http { transport, .. } => transport.reconnect_count(),
            OriginTransport::Source(_) => 0,
        };
        let chunk = match &self.transport {
            OriginTransport::Source(src) => src.chunk_stats(),
            _ => None,
        };
        OriginClientMetrics {
            catalog_files: self.files.len(),
            catalog_wire_bytes: self.catalog_wire_bytes,
            files_opened: self.files_opened.load(Ordering::Relaxed),
            unique_files_opened: unique_opened,
            read_calls: self.read_calls.load(Ordering::Relaxed),
            raw_bytes_served: self.raw_bytes_served.load(Ordering::Relaxed),
            raw_bytes_fetched: c.raw_bytes_fetched,
            wire_bytes_fetched: c.wire_bytes_fetched,
            l1_ram_hits: c.l1_ram_hits,
            l2_disk_hits: c.l2_disk_hits,
            net_misses: c.net_misses,
            prefetch_blocks: c.prefetch_blocks,
            prefetch_hits: c.prefetch_hits,
            l1_evictions: c.l1_evictions,
            l2_evictions: c.l2_evictions,
            l1_bytes: c.ram_bytes,
            l2_bytes: c.disk_bytes,
            l2_peak_bytes: c.l2_peak_bytes,
            l2_restored_blocks: c.l2_restored_blocks,
            l2_corrupt_recoveries: c.l2_corrupt_recoveries,
            tcp_reconnects: fg_reconnects + self.bg_tcp_reconnects.load(Ordering::Relaxed),
            http_range_requests: self.http_range_requests.load(Ordering::Relaxed),
            texwire_decoded_blocks: self.texwire_decoded_blocks.load(Ordering::Relaxed),
            rpc_round_trips: self.rpc_round_trips.load(Ordering::Relaxed),
            latency_samples: samples,
            p50_us: p50,
            p95_us: p95,
            p99_us: p99,
            max_us: max,
            chunk,
            read_lock_ms: self.read_lock_ns.load(Ordering::Relaxed) as f64 / 1e6,
            read_disk_ms: self.read_disk_ns.load(Ordering::Relaxed) as f64 / 1e6,
            read_decode_ms: self.read_decode_ns.load(Ordering::Relaxed) as f64 / 1e6,
            read_copy_ms: self.read_copy_ns.load(Ordering::Relaxed) as f64 / 1e6,
            read_net_ms: self.read_net_ns.load(Ordering::Relaxed) as f64 / 1e6,
        }
    }

    pub fn measure_disk_bytes_on_fs(&self) -> u64 {
        self.cache.lock().unwrap().measure_disk_bytes_on_fs()
    }

    /// Cheap counters for a UI polling at ~20 Hz: never blocks on the block cache.
    pub fn live_counters(&self) -> LiveStreamCounters {
        let cache = self.cache.try_lock().ok().map(|c| (c.raw_bytes_fetched, c.wire_bytes_fetched));
        #[cfg(windows)]
        let ws = self.workshop.stats();
        #[cfg(not(windows))]
        let (ws_served, ws_net, ws_bg) = (0u64, 0u64, 0u64);
        #[cfg(windows)]
        let (ws_served, ws_net, ws_bg) = (ws.raw_bytes_served, ws.network_bytes, ws.background_bytes);
        let network_bytes = match &self.transport {
            OriginTransport::Source(src) => src.network_bytes().map(|b| b.saturating_add(ws_net)),
            _ => cache.map(|c| c.1.saturating_add(ws_net)),
        };
        LiveStreamCounters {
            raw_bytes_served: self.raw_bytes_served.load(Ordering::Relaxed).saturating_add(ws_served),
            raw_bytes_from_origin: cache.map(|c| c.0.saturating_add(ws_served)),
            network_bytes,
            files_opened: self.files_opened.load(Ordering::Relaxed),
            umap_opens: self.umap_opens.load(Ordering::Acquire),
            background_from_origin: self.background_from_origin.load(Ordering::Relaxed).saturating_add(ws_bg),
        }
    }

    /// Catalog path (original case) of the newest file the game opened (including Workshop mods).
    pub fn live_last_opened_path(&self) -> Option<String> {
        #[cfg(windows)]
        if let Some(p) = self.workshop.last_opened_path() {
            if self.last_opened.load(Ordering::Relaxed) == NO_FILE {
                return Some(p);
            }
        }
        self.last_opened_path().map(str::to_string)
    }

    /// Catalog path (original case) of the newest file the game opened.
    pub fn last_opened_path(&self) -> Option<&str> {
        self.path_of(self.last_opened.load(Ordering::Relaxed))
    }

    /// Lowercase catalog path of the newest `.umap` the game opened (map loads start here).
    pub fn last_opened_umap(&self) -> Option<&str> {
        let fid = self.last_opened_umap.load(Ordering::Relaxed);
        self.files.get(fid as usize).map(|m| m.lower_path.as_str())
    }

    fn path_of(&self, fid: u32) -> Option<&str> {
        self.files.get(fid as usize).map(|m| m.rel_path.as_str())
    }
}

const NO_FILE: u32 = u32::MAX;

impl Drop for OriginClient {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn bg_prefetch_loop(
    mut transport: BgTransport,
    queue: Arc<(Mutex<(VecDeque<PrefetchTask>, bool)>, Condvar)>,
    cache: Arc<Mutex<BlockLruCache>>,
    texwire_decoder: Option<Arc<dyn TexWireDecoder>>,
    http_range_requests: Arc<AtomicU64>,
    texwire_decoded_blocks: Arc<AtomicU64>,
    bg_tcp_reconnects: Arc<AtomicU64>,
    files: Arc<Vec<OriginFileMeta>>,
    flights: Arc<flights::FlightRegistry>,
) {
    let (lock, cvar) = &*queue;
    let dec_ref = texwire_decoder.as_deref();
    loop {
        let task = {
            let Ok(mut g) = lock.lock() else { return };
            while g.0.is_empty() && !g.1 {
                let Ok(ng) = cvar.wait(g) else { return };
                g = ng;
            }
            if g.1 {
                return;
            }
            g.0.pop_front()
        };
        let Some(task) = task else { continue };
        // Single-flight with demand reads: prefetch claims only blocks nobody
        // else is fetching and never waits on a demand leader (skipped blocks
        // arrive via that leader's cache insert), so the lone background
        // thread can neither duplicate a demand fetch nor deadlock with one.
        // Its claim travels with the fetched blocks and is completed below,
        // after the decoded blocks reach the cache.
        let (wire_blocks, mut claim) = match (&mut transport, task) {
            (BgTransport::Tcp(rpc), PrefetchTask::Blocks(reqs)) => {
                let mut claim = {
                    let Ok(c) = cache.lock() else { return };
                    let keys: Vec<_> = reqs.into_iter()
                        .filter(|&(fid, bidx)| !c.contains_any(block_key(fid, bidx)))
                        .take(16)
                        .map(|(fid, b)| block_key(fid, b))
                        .collect();
                    let Ok(claim) = flights.claim(&keys) else { continue };
                    claim
                };
                if !claim.has_owned() {
                    continue;
                }
                let owned: Vec<(u32, u32)> = claim.owned_keys().iter().map(|&k| split_block_key(k)).collect();
                let prev_rc = rpc.reconnects;
                let res = rpc.read_blocks(&owned);
                if rpc.reconnects > prev_rc {
                    bg_tcp_reconnects.fetch_add(rpc.reconnects - prev_rc, Ordering::Relaxed);
                }
                match res {
                    Ok(v) => (v, claim),
                    Err(_) => {
                        claim.fail_remaining();
                        continue; // stay alive so later prefetch tasks recover after transient drop
                    }
                }
            }
            (
                BgTransport::Tcp(rpc),
                PrefetchTask::SpatialHint {
                    x_cm,
                    y_cm,
                    vx_cm_s,
                    vy_cm_s,
                    radius_cm,
                    max_blocks,
                    map_filter,
                },
            ) => {
                // Rank locally with the server's scoring, drop blocks already in L1/L2, and
                // fetch only the missing subset via READ_BLOCKS. The old OP12 round-trip
                // re-sent every ranked block on each ~2 s tick; the client then discarded
                // them as already-cached after paying wire+decompress. No RPC at all when
                // the ranked set is fully cached. Server OP12 handler unchanged (compat).
                let ranked = spatial_prefetch_blocks(
                    &files,
                    x_cm,
                    y_cm,
                    vx_cm_s,
                    vy_cm_s,
                    radius_cm,
                    (max_blocks as usize).min(64),
                    &map_filter,
                );
                let mut claim = {
                    let Ok(c) = cache.lock() else { return };
                    let keys: Vec<_> = ranked
                        .into_iter()
                        .filter(|&(fid, bidx)| !c.contains_any(block_key(fid, bidx)))
                        .map(|(fid, b)| block_key(fid, b))
                        .collect();
                    let Ok(claim) = flights.claim(&keys) else { continue };
                    claim
                };
                if !claim.has_owned() {
                    continue;
                }
                let owned: Vec<(u32, u32)> = claim.owned_keys().iter().map(|&k| split_block_key(k)).collect();
                let prev_rc = rpc.reconnects;
                let res = rpc.read_blocks(&owned);
                if rpc.reconnects > prev_rc {
                    bg_tcp_reconnects.fetch_add(rpc.reconnects - prev_rc, Ordering::Relaxed);
                }
                match res {
                    Ok(v) => (v, claim),
                    Err(_) => {
                        claim.fail_remaining();
                        continue;
                    }
                }
            }
            (bg @ (BgTransport::Http { .. } | BgTransport::Source(..)), PrefetchTask::Blocks(reqs)) => {
                let claim = {
                    let Ok(c) = cache.lock() else { return };
                    let keys: Vec<_> = reqs.into_iter()
                        .filter(|&(fid, bidx)| !c.contains_any(block_key(fid, bidx)))
                        .take(16)
                        .map(|(fid, b)| block_key(fid, b))
                        .collect();
                    let Ok(claim) = flights.claim(&keys) else { continue };
                    claim
                };
                if !claim.has_owned() {
                    continue;
                }
                let owned: Vec<(u32, u32)> = claim.owned_keys().iter().map(|&k| split_block_key(k)).collect();
                // Coalesce contiguous same-file blocks into one request per run.
                let mut out = Vec::new();
                for (fid, start, end) in block_runs(&owned) {
                    let fetched = match &*bg {
                        BgTransport::Http { url, transport: ht, files, blocks } => files
                            .get(fid as usize)
                            .map(|meta| fetch_http_run(url, ht.as_ref(), *blocks, meta, start, end, &http_range_requests)),
                        BgTransport::Source(src, files) => files
                            .get(fid as usize)
                            .map(|meta| fetch_source_run(src.as_ref(), meta, start, end)),
                        BgTransport::Tcp(_) => None,
                    };
                    if let Some(Ok(v)) = fetched {
                        out.extend(v);
                    }
                }
                (out, claim)
            }
            (BgTransport::Http { .. } | BgTransport::Source(..), PrefetchTask::SpatialHint { .. }) => {
                // HTTP/source origins rank sublevels client-side via `sublevel_candidates` -> `Blocks`.
                continue;
            }
        };

        let mut decoded = Vec::with_capacity(wire_blocks.len());
        for wb in wire_blocks {
            let key = block_key(wb.file_id, wb.block_idx);
            let already = cache.lock().map(|c| c.contains_any(key)).unwrap_or(true);
            if already {
                continue;
            }
            if let Ok(raw) = decompress_or_decode_block(
                &wb.wire_bytes,
                wb.raw_len as usize,
                wb.codec,
                wb.texwire.as_ref(),
                dec_ref,
            ) {
                if wb.codec.is_texwire() {
                    texwire_decoded_blocks.fetch_add(1, Ordering::Relaxed);
                }
                if wb.codec.is_texwire() && raw.len() > ORIGIN_BLOCK_SIZE {
                    let mut off = 0usize;
                    let mut bidx = wb.block_idx;
                    let mut first_wire = Some(wb.wire_bytes);
                    while off < raw.len() {
                        let take = ORIGIN_BLOCK_SIZE.min(raw.len() - off);
                        let slice = raw[off..off + take].to_vec();
                        let wire_attr = first_wire.take().unwrap_or_default();
                        decoded.push((block_key(wb.file_id, bidx), Arc::new(slice), wire_attr, wb.codec));
                        off += take;
                        bidx += 1;
                    }
                } else {
                    decoded.push((key, Arc::new(raw), wb.wire_bytes, wb.codec));
                }
            }
        }
        let mut inserted: Vec<u64> = Vec::new();
        if !decoded.is_empty() {
            if let Ok(mut c) = cache.lock() {
                for (key, raw, wire, codec) in decoded {
                    if !c.contains_any(key) && c.put_decompressed(key, raw, &wire, codec, true).is_ok() {
                        inserted.push(key);
                    }
                }
            }
        }
        claim.complete_success(&inserted);
        claim.fail_remaining();
    }
}


#[cfg(test)]
mod tests;
