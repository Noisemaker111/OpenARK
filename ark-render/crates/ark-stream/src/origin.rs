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

struct BlockDiskEntry {
    offset: u64,
    wire_len: usize,
    raw_len: usize,
    codec: WireCodec,
    from_prefetch: bool,
    counted_prefetch_hit: bool,
}

struct LoadedRingIndex {
    ring_write_pos: u64,
    disk: HashMap<u64, BlockDiskEntry>,
    ring_order: VecDeque<(u64, u64, usize)>,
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
    let mut ring_order = VecDeque::with_capacity(entry_count.max(64));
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
                wire_len,
                raw_len,
                codec,
                from_prefetch: (flags & 1) != 0,
                counted_prefetch_hit: true, // persisted blocks are already warm disk hits
            },
        );
        ring_order.push_back((key, offset, wire_len));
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

mod lru_cache;
mod client;
pub use lru_cache::{BlockLruCache, BlockSnapshot};
pub use client::OriginClient;

#[cfg(test)]
mod tests;
#[cfg(all(test, windows))]
mod swap_timing;
