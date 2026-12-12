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
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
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

/// Default production L2 persistent ring cache cap (`3.0 GiB`, env-configurable via `ARK_STREAM_L2_MB`).
pub const DEFAULT_L2_DISK_MB: usize = 3072;
pub const L2_RING_FILE_NAME: &str = "ark-stream-l2.bin";
pub const L2_INDEX_FILE_NAME: &str = "ark-stream-l2.idx";
const L2_INDEX_MAGIC: [u8; 8] = *b"ARKL2IDX";
const L2_INDEX_VERSION: u32 = 1;
const L2_INDEX_HEADER_LEN: usize = 88;
const L2_INDEX_ENTRY_LEN: usize = 28;

/// Parses `ARK_STREAM_L2_MB` (falling back to `ARK_STREAM_CACHE_MB`, then `DEFAULT_L2_DISK_MB = 3072`).
pub fn resolve_l2_disk_mb_from(
    cli_mb: Option<&str>,
    l2_env: Option<&str>,
    legacy_cache_env: Option<&str>,
) -> usize {
    for cand in [cli_mb, l2_env, legacy_cache_env].into_iter().flatten() {
        if let Ok(n) = cand.trim().parse::<usize>() {
            return n;
        }
    }
    DEFAULT_L2_DISK_MB
}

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

#[derive(Clone, Debug)]
pub struct OriginIndex {
    pub ark_root: PathBuf,
    pub files: Vec<OriginFileMeta>,
    pub total_raw_bytes: u64,
    pub scan_ms: f64,
}

impl OriginIndex {
    /// Strictly read-only metadata scan of the ARK root directory.
    /// Indexes `ShooterGame/Content`, `ShooterGame/SeekFreeContent`, `Engine/Content`,
    /// `Engine/SeekFreeContent`, `ShooterGame/Plugins`, and `Engine/Plugins`.
    pub fn scan(ark_root: &Path, skip_sm4: bool) -> io::Result<Self> {
        let t0 = Instant::now();
        let subtrees = [
            "ShooterGame/Content",
            "ShooterGame/SeekFreeContent",
            "ShooterGame/Plugins",
            "Engine/Content",
            "Engine/SeekFreeContent",
            "Engine/Plugins",
        ];

        let mut files: Vec<OriginFileMeta> = Vec::with_capacity(140_000);
        let mut total_raw_bytes = 0u64;

        for sub in subtrees {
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
                            .unwrap_or(638_700_000_000_000_000);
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
        self.shutdown.store(true, Ordering::Release);
        let _ = TcpStream::connect(self.addr);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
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
            if !crate::maps::path_matches_map_filter(&mf.lower_path, &map_filter) {
                return None;
            }
            let (wx, wy) = mf.world_xy?;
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
                    &index.files, x_cm, y_cm, vx_cm_s, vy_cm_s, radius_cm, max_blocks, &map_filter,
                );

                let mut out: Vec<(u32, u32, ServerCachedBlock)> = Vec::new();
                let mut wire_sum = 0usize;
                let mut raw_sum = 0u64;
                for (fid, bidx) in ranked {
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

pub struct BlockLruCache {
    disk_dir: Option<PathBuf>,
    ring_file: Option<File>,
    ring_write_pos: u64,
    max_ram_bytes: usize,
    max_disk_bytes: usize,
    catalog_fingerprint: u64,
    dirty_writes: u64,
    last_index_flush: Instant,

    ram: HashMap<u64, BlockRamEntry>,
    ram_lru: VecDeque<(u64, u64)>,
    ram_bytes: usize,

    disk: HashMap<u64, BlockDiskEntry>,
    ring_order: VecDeque<(u64, u64, usize)>,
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
                            ring_write_pos = loaded.ring_write_pos;
                            disk = loaded.disk;
                            ring_order = loaded.ring_order;
                            disk_bytes = loaded.disk_bytes;
                            ring_file = Some(f);
                        }
                    }
                    if ring_file.is_none() {
                        l2_corrupt_recoveries = 1;
                        let _ = fs::remove_file(&idx_path);
                    }
                }

                if ring_file.is_none() {
                    ring_file = Some(
                        OpenOptions::new()
                            .create(true)
                            .read(true)
                            .write(true)
                            .truncate(true)
                            .open(&bin_path)?,
                    );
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
        let (Some(dir), Some(f)) = (&self.disk_dir, &mut self.ring_file) else {
            return Ok(());
        };
        f.flush()?;
        let bin_len = f.metadata()?.len();

        // Emit only live entries in exact FIFO ring order.
        let mut live: Vec<(u64, &BlockDiskEntry)> = Vec::with_capacity(self.disk.len());
        let mut seen = HashSet::with_capacity(self.disk.len());
        for &(k, off, _) in &self.ring_order {
            if let Some(e) = self.disk.get(&k) {
                if e.offset == off && seen.insert(k) {
                    live.push((k, e));
                }
            }
        }

        let mut body = Vec::with_capacity(live.len() * L2_INDEX_ENTRY_LEN);
        for (key, e) in &live {
            body.extend_from_slice(&key.to_le_bytes());
            body.extend_from_slice(&e.offset.to_le_bytes());
            body.extend_from_slice(&(e.wire_len as u32).to_le_bytes());
            body.extend_from_slice(&(e.raw_len as u32).to_le_bytes());
            body.push(e.codec as u8);
            body.push(u8::from(e.from_prefetch));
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
        header.extend_from_slice(&(live.len() as u32).to_le_bytes());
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

    /// Reads from L1 RAM or single-file L2 ring cache (promoting to L1 on L2 hit).
    /// If a persisted L2 block fails read/decompression, evicts that entry and returns `Ok(None)`
    /// so the caller transparently re-fetches from the origin.
    pub fn get(&mut self, key: u64) -> io::Result<Option<Arc<Vec<u8>>>> {
        if let Some(hit) = self.lookup_ram(key) {
            return Ok(Some(hit));
        }
        let disk_hit = self.disk.get_mut(&key).map(|d| {
            let was_prefetch = d.from_prefetch && !d.counted_prefetch_hit;
            if was_prefetch {
                d.counted_prefetch_hit = true;
            }
            (d.offset, d.wire_len, d.raw_len, d.codec, was_prefetch)
        });
        if let Some((offset, wire_len, raw_len, codec, was_prefetch)) = disk_hit {
            if let Some(ref mut f) = self.ring_file {
                let mut wire = vec![0u8; wire_len];
                let decoded = f
                    .seek(SeekFrom::Start(offset))
                    .and_then(|_| f.read_exact(&mut wire))
                    .and_then(|_| decompress_block_with(&wire, raw_len, codec));
                match decoded {
                    Ok(raw_vec) => {
                        let raw = Arc::new(raw_vec);
                        self.insert_ram(key, Arc::clone(&raw), false);
                        self.l2_disk_hits += 1;
                        if was_prefetch {
                            self.prefetch_hits += 1;
                        }
                        return Ok(Some(raw));
                    }
                    Err(_) => {
                        // Corrupt on-disk block: drop entry so caller transparently re-fetches.
                        if let Some(removed) = self.disk.remove(&key) {
                            self.disk_bytes = self.disk_bytes.saturating_sub(removed.wire_len);
                            self.dirty_writes += 1;
                        }
                        return Ok(None);
                    }
                }
            }
        }
        Ok(None)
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
        if let Some((old_k, old_off, _old_len)) = self.ring_order.pop_front() {
            if self.disk.get(&old_k).is_some_and(|e| e.offset == old_off) {
                if let Some(removed) = self.disk.remove(&old_k) {
                    self.disk_bytes = self.disk_bytes.saturating_sub(removed.wire_len);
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
        if let Some(prev) = self.disk.remove(&key) {
            self.disk_bytes = self.disk_bytes.saturating_sub(prev.wire_len);
        }

        let cap = self.max_disk_bytes as u64;
        // If this block doesn't fit before end-of-ring, evict remaining tail entries and wrap to 0.
        if self.ring_write_pos + (wlen as u64) > cap {
            let prev_pos = self.ring_write_pos;
            while let Some(&(old_k, old_off, _)) = self.ring_order.front() {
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
        while let Some(&(old_k, old_off, old_len)) = self.ring_order.front() {
            let stale = !self.disk.get(&old_k).is_some_and(|e| e.offset == old_off);
            let old_end = old_off + old_len as u64;
            let overlaps = old_off < end && old_end > start;
            if stale || overlaps || self.disk_bytes.saturating_add(wlen) > self.max_disk_bytes {
                self.evict_ring_front();
            } else {
                break;
            }
        }

        if let Some(ref mut f) = self.ring_file {
            f.seek(SeekFrom::Start(start))?;
            f.write_all(wire_bytes)?;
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
                wire_len: wlen,
                raw_len,
                codec,
                from_prefetch,
                counted_prefetch_hit: false,
            },
        );
        self.ring_order.push_back((key, start, wlen));
        self.dirty_writes += 1;
        // Periodically checkpoint index so unexpected process termination retains warm L2 cache.
        if self.dirty_writes >= 256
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

    // Retained wire-compat client for OP12; bg prefetch now ranks locally (see bg_prefetch_loop).
    #[allow(dead_code)]
    fn spatial_prefetch(
        &mut self,
        x_cm: i32,
        y_cm: i32,
        vx_cm_s: i32,
        vy_cm_s: i32,
        radius_cm: i32,
        max_blocks: u32,
        map_filter: &str,
    ) -> io::Result<Vec<WireBlock>> {
        self.execute_with_reconnect(|pair| {
            pair.writer.write_all(&[OP_ORIGIN_SPATIAL_PREFETCH])?;
            write_i32(&mut pair.writer, x_cm)?;
            write_i32(&mut pair.writer, y_cm)?;
            write_i32(&mut pair.writer, vx_cm_s)?;
            write_i32(&mut pair.writer, vy_cm_s)?;
            write_i32(&mut pair.writer, radius_cm)?;
            write_u32(&mut pair.writer, max_blocks)?;
            let mb = map_filter.as_bytes();
            write_u16(&mut pair.writer, mb.len().min(256) as u16)?;
            pair.writer.write_all(&mb[..mb.len().min(256)])?;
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
            max_disk_bytes: DEFAULT_L2_DISK_MB * 1024 * 1024, // 3.0 GiB production default cap
            read_ahead_blocks: 8,
            enable_bg_prefetch: true,
            retry_policy: RetryPolicy::default(),
            http_transport: None,
            texwire_decoder: None,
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
}

enum BgTransport {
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

    let mut out = Vec::with_capacity((last_blk - first_blk + 1) as usize);
    let mut off = 0usize;
    for bidx in first_blk..=last_blk {
        if off >= slice.len() {
            break;
        }
        let take = ORIGIN_BLOCK_SIZE.min(slice.len() - off);
        let raw_chunk = &slice[off..off + take];
        let (wire, codec) = compress_block_with(raw_chunk, WireCodec::Lz4)?;
        out.push(WireBlock {
            file_id: meta.file_id,
            block_idx: bidx,
            raw_len: take as u32,
            codec,
            texwire: None,
            wire_bytes: wire,
        });
        off += take;
    }
    Ok(out)
}

/// Thread-safe streaming client shared across `FWindowsPlatformFile` hooks and all live
/// `FStreamFileHandle` instances.
pub struct OriginClient {
    base_dir: Option<String>,
    files: Arc<Vec<OriginFileMeta>>,
    by_lower: HashMap<String, u32>,
    dirs: HashSet<String>,
    dir_children: HashMap<String, Vec<DirChild>>,
    map_sublevels: HashMap<String, Vec<u32>>,
    catalog_wire_bytes: usize,
    read_ahead_blocks: usize,

    transport: OriginTransport,
    texwire_decoder: Option<Arc<dyn TexWireDecoder>>,
    shutdown_flag: Arc<AtomicBool>,
    cache: Arc<Mutex<BlockLruCache>>,
    latencies: Mutex<LatencyReservoir>,
    opened_unique: Mutex<HashSet<u32>>,
    prefetched_maps: Mutex<HashSet<String>>,
    prefetched_dirs: Mutex<HashSet<String>>,
    dir_tiny_files: HashMap<String, Vec<u32>>,

    files_opened: AtomicU64,
    read_calls: AtomicU64,
    raw_bytes_served: AtomicU64,
    rpc_round_trips: AtomicU64,
    http_range_requests: Arc<AtomicU64>,
    texwire_decoded_blocks: Arc<AtomicU64>,
    bg_tcp_reconnects: Arc<AtomicU64>,

    prefetch_q: Arc<(Mutex<(VecDeque<PrefetchTask>, bool)>, Condvar)>,
    prefetch_worker: Mutex<Option<JoinHandle<()>>>,
}

impl OriginClient {
    pub fn connect(cfg: OriginClientConfig) -> io::Result<Arc<Self>> {
        let shutdown_flag = Arc::new(AtomicBool::new(false));
        let http_range_requests = Arc::new(AtomicU64::new(0));
        let texwire_decoded_blocks = Arc::new(AtomicU64::new(0));
        let bg_tcp_reconnects = Arc::new(AtomicU64::new(0));

        let (transport, files_vec, catalog_wire_bytes, bg_kind): (
            OriginTransport,
            Vec<OriginFileMeta>,
            usize,
            Option<SocketAddr>,
        ) = if let Some(http_url) = HttpOriginUrl::parse(&cfg.server_addr) {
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
                files_vec,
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
                files_vec,
                catalog_wire_bytes,
                Some(addr),
            )
        };

        let fp = catalog_fingerprint(&files_vec);
        let mut by_lower = HashMap::with_capacity(files_vec.len());
        let mut dirs: HashSet<String> = HashSet::with_capacity(16_384);
        let mut dir_sets: HashMap<String, HashMap<String, DirChild>> = HashMap::with_capacity(16_384);
        let mut map_sublevels: HashMap<String, Vec<u32>> = HashMap::new();
        let mut dir_tiny_files: HashMap<String, Vec<u32>> = HashMap::with_capacity(8192);

        for f in &files_vec {
            by_lower.insert(f.lower_path.clone(), f.file_id);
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

        let files = Arc::new(files_vec);
        let cache = Arc::new(Mutex::new(BlockLruCache::open_with_fingerprint(
            cfg.disk_cache_dir,
            cfg.max_ram_bytes,
            cfg.max_disk_bytes,
            fp,
        )?));

        let prefetch_q = Arc::new((Mutex::new((VecDeque::with_capacity(64), false)), Condvar::new()));
        let mut worker_handle = None;
        let effective_decoder: Option<Arc<dyn TexWireDecoder>> = Some(
            cfg.texwire_decoder
                .clone()
                .unwrap_or_else(|| Arc::new(crate::texwire_codec::BuiltinTexWireDecoder)),
        );
        if cfg.enable_bg_prefetch {
            let bg_t = if let Some(addr) = bg_kind {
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
                if let Ok(h) = thread::Builder::new()
                    .name("ark-stream-prefetch".into())
                    .spawn(move || bg_prefetch_loop(bg_transport, q, c, dec, http_cnt, tw_cnt, bg_rc, bg_files))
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
            cache,
            latencies: Mutex::new(LatencyReservoir::new(16_384)),
            opened_unique: Mutex::new(HashSet::with_capacity(4096)),
            prefetched_maps: Mutex::new(HashSet::new()),
            prefetched_dirs: Mutex::new(HashSet::with_capacity(4096)),
            dir_tiny_files,
            files_opened: AtomicU64::new(0),
            read_calls: AtomicU64::new(0),
            raw_bytes_served: AtomicU64::new(0),
            rpc_round_trips: AtomicU64::new(1), // catalog fetch
            http_range_requests,
            texwire_decoded_blocks,
            bg_tcp_reconnects,
            prefetch_q,
            prefetch_worker: Mutex::new(worker_handle),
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
        {
            let (lock, cvar) = &*self.prefetch_q;
            if let Ok(mut g) = lock.lock() {
                g.1 = true;
                g.0.clear();
            }
            cvar.notify_all();
        }
        if let Ok(mut w) = self.prefetch_worker.lock() {
            if let Some(h) = w.take() {
                let _ = h.join();
            }
        }
        let _ = self.flush_cache_index();
    }

    fn resolve_meta(&self, raw_path: &str) -> Option<&OriginFileMeta> {
        let norm = normalize_virtual_path(raw_path, self.base_dir.as_deref())?;
        let &fid = self.by_lower.get(&norm)?;
        self.files.get(fid as usize)
    }

    pub fn file_exists(&self, raw_path: &str) -> bool {
        self.resolve_meta(raw_path).is_some()
    }

    pub fn dir_exists(&self, raw_path: &str) -> bool {
        let Some(norm) = normalize_virtual_path(raw_path, self.base_dir.as_deref()) else {
            return false;
        };
        let norm = norm.trim_end_matches('/');
        self.dirs.contains(norm)
    }

    pub fn file_size(&self, raw_path: &str) -> i64 {
        self.resolve_meta(raw_path).map_or(-1, |m| m.size as i64)
    }

    pub fn get_timestamp(&self, raw_path: &str) -> Option<i64> {
        self.resolve_meta(raw_path).map(|m| m.mtime_ticks)
    }

    /// Returns direct children (original casing + `is_dir`) of a virtual directory, if present.
    pub fn list_dir(&self, raw_dir: &str) -> Option<&[DirChild]> {
        let norm = normalize_virtual_path(raw_dir, self.base_dir.as_deref())?;
        let norm = norm.trim_end_matches('/');
        self.dir_children.get(norm).map(Vec::as_slice)
    }

    /// Opens a virtual file handle with zero network I/O until `read()` touches a byte range.
    /// When a `.umap` is opened, automatically queues background header prefetch of sibling
    /// sublevels for that map!
    pub fn open_read(self: &Arc<Self>, raw_path: &str) -> Option<OriginFileHandle> {
        let meta = self.resolve_meta(raw_path)?;
        self.files_opened.fetch_add(1, Ordering::Relaxed);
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
                    let blocks: Vec<(u32, u32)> = fids
                        .iter()
                        .take(32)
                        .map(|&fid| (fid, 0u32))
                        .collect();
                    self.enqueue_prefetch_blocks(blocks);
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
        Some(OriginFileHandle {
            client: Arc::clone(self),
            file_id: meta.file_id,
            file_size: meta.size,
            pos: 0,
            last_end_blk: None,
            seq_streak: 0,
        })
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
                if let Some(&fid) = self.by_lower.get(&rel) {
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

        let mut missing = Vec::with_capacity((ra_end - first_blk) as usize);
        {
            let cache = self.cache.lock().unwrap();
            for b in first_blk..ra_end {
                if !cache.contains_any(block_key(file_id, b)) {
                    missing.push((file_id, b));
                }
            }
        }
        if missing.is_empty() {
            return Ok(());
        }

        let wire_blocks = match &self.transport {
            OriginTransport::Tcp(rpc_mutex) => {
                let mut rpc = rpc_mutex.lock().unwrap();
                self.rpc_round_trips.fetch_add(1, Ordering::Relaxed);
                rpc.read_blocks(&missing)?
            }
            OriginTransport::Http { url, transport, blocks } => {
                let meta = self
                    .files
                    .get(file_id as usize)
                    .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "invalid file_id"))?;
                // Coalesce contiguous missing block indices into minimal HTTP 206 Range GETs.
                let mut all = Vec::with_capacity(missing.len());
                let mut i = 0;
                while i < missing.len() {
                    let run_start = missing[i].1;
                    let mut run_end = run_start;
                    while i + 1 < missing.len() && missing[i + 1].1 == run_end + 1 {
                        i += 1;
                        run_end = missing[i].1;
                    }
                    self.rpc_round_trips.fetch_add(1, Ordering::Relaxed);
                    let fetched = fetch_http_run(
                        url,
                        transport.as_ref(),
                        *blocks,
                        meta,
                        run_start,
                        run_end,
                        &self.http_range_requests,
                    )?;
                    all.extend(fetched);
                    i += 1;
                }
                all
            }
        };

        // Decompress / decode outside cache lock so background prefetch & other readers don't block.
        let dec_ref = self.texwire_decoder.as_deref();
        let mut decoded = Vec::with_capacity(wire_blocks.len());
        for wb in wire_blocks {
            let raw = decompress_or_decode_block(
                &wb.wire_bytes,
                wb.raw_len as usize,
                wb.codec,
                wb.texwire.as_ref(),
                dec_ref,
            )?;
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

        {
            let mut cache = self.cache.lock().unwrap();
            for (fid, bidx, raw, wire, codec, is_ra) in decoded {
                cache.put_decompressed(block_key(fid, bidx), raw, &wire, codec, is_ra)?;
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

    pub fn metrics(&self) -> OriginClientMetrics {
        let c = self.cache.lock().unwrap();
        let (samples, p50, p95, p99, max) = self.latencies.lock().unwrap().percentiles();
        let unique_opened = self.opened_unique.lock().map(|u| u.len() as u64).unwrap_or(0);
        let fg_reconnects = match &self.transport {
            OriginTransport::Tcp(rpc) => rpc.lock().map(|r| r.reconnects).unwrap_or(0),
            OriginTransport::Http { transport, .. } => transport.reconnect_count(),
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
        }
    }

    pub fn measure_disk_bytes_on_fs(&self) -> u64 {
        self.cache.lock().unwrap().measure_disk_bytes_on_fs()
    }
}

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
        let wire_blocks = match (&mut transport, task) {
            (BgTransport::Tcp(rpc), PrefetchTask::Blocks(reqs)) => {
                let missing: Vec<(u32, u32)> = {
                    let Ok(c) = cache.lock() else { return };
                    reqs.into_iter()
                        .filter(|&(fid, bidx)| !c.contains_any(block_key(fid, bidx)))
                        .take(16)
                        .collect()
                };
                if missing.is_empty() {
                    continue;
                }
                let prev_rc = rpc.reconnects;
                let res = rpc.read_blocks(&missing);
                if rpc.reconnects > prev_rc {
                    bg_tcp_reconnects.fetch_add(rpc.reconnects - prev_rc, Ordering::Relaxed);
                }
                match res {
                    Ok(v) => v,
                    Err(_) => continue, // stay alive so later prefetch tasks recover after transient drop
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
                    &files, x_cm, y_cm, vx_cm_s, vy_cm_s, radius_cm,
                    (max_blocks as usize).min(64), &map_filter,
                );
                let missing: Vec<(u32, u32)> = {
                    let Ok(c) = cache.lock() else { return };
                    ranked.into_iter()
                        .filter(|&(fid, bidx)| !c.contains_any(block_key(fid, bidx)))
                        .collect()
                };
                if missing.is_empty() {
                    continue;
                }
                let prev_rc = rpc.reconnects;
                let res = rpc.read_blocks(&missing);
                if rpc.reconnects > prev_rc {
                    bg_tcp_reconnects.fetch_add(rpc.reconnects - prev_rc, Ordering::Relaxed);
                }
                match res {
                    Ok(v) => v,
                    Err(_) => continue,
                }
            }
            (BgTransport::Http { url, transport: ht, files, blocks }, PrefetchTask::Blocks(reqs)) => {
                let missing: Vec<(u32, u32)> = {
                    let Ok(c) = cache.lock() else { return };
                    reqs.into_iter()
                        .filter(|&(fid, bidx)| !c.contains_any(block_key(fid, bidx)))
                        .take(16)
                        .collect()
                };
                // Coalesce contiguous same-file blocks into one request per run.
                let mut out = Vec::new();
                let mut i = 0;
                while i < missing.len() {
                    let (fid, start) = missing[i];
                    let mut end = start;
                    while i + 1 < missing.len() && missing[i + 1] == (fid, end + 1) {
                        i += 1;
                        end += 1;
                    }
                    i += 1;
                    if let Some(meta) = files.get(fid as usize) {
                        if let Ok(v) = fetch_http_run(url, ht.as_ref(), *blocks, meta, start, end, &http_range_requests) {
                            out.extend(v);
                        }
                    }
                }
                out
            }
            (BgTransport::Http { .. }, PrefetchTask::SpatialHint { .. }) => {
                // HTTP origins rank sublevels client-side via `sublevel_candidates` -> `Blocks`.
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
        if !decoded.is_empty() {
            if let Ok(mut c) = cache.lock() {
                for (key, raw, wire, codec) in decoded {
                    if !c.contains_any(key) {
                        let _ = c.put_decompressed(key, raw, &wire, codec, true);
                    }
                }
            }
        }
    }
}

/// Virtual read-only file handle matching exact UE4 `FFileHandleWindows` semantics.
pub struct OriginFileHandle {
    client: Arc<OriginClient>,
    file_id: u32,
    file_size: u64,
    pos: u64,
    last_end_blk: Option<u32>,
    seq_streak: u32,
}

impl OriginFileHandle {
    #[inline]
    pub fn tell(&self) -> i64 {
        self.pos as i64
    }

    #[inline]
    pub fn size(&self) -> i64 {
        self.file_size as i64
    }

    #[inline]
    pub fn seek(&mut self, new_pos: i64) -> bool {
        if new_pos < 0 {
            return false;
        }
        let target = new_pos as u64;
        if target != self.pos {
            self.seq_streak = 0;
            self.last_end_blk = None;
        }
        self.pos = target;
        true
    }

    #[inline]
    pub fn seek_from_end(&mut self, rel_end: i64) -> bool {
        if rel_end > 0 {
            return false;
        }
        let Some(target) = (self.file_size as i64).checked_add(rel_end) else {
            return false;
        };
        if target < 0 {
            return false;
        }
        self.seq_streak = 0;
        self.last_end_blk = None;
        self.pos = target as u64;
        true
    }

    #[inline]
    pub fn write(&mut self, _src: &[u8]) -> bool {
        false
    }

    /// Exact `FFileHandleWindows::Read` semantics:
    /// - 0-byte read returns `true`.
    /// - At/past EOF returns `false`.
    /// - Partial read copies remaining bytes, advances `pos`, and returns `false`.
    /// - Full read copies all requested bytes, advances `pos`, and returns `true`.
    pub fn read(&mut self, dst: &mut [u8]) -> bool {
        if dst.is_empty() {
            return true;
        }
        let available = self.file_size.saturating_sub(self.pos) as usize;
        if available == 0 {
            return false;
        }
        let t0 = Instant::now();
        let copy_len = dst.len().min(available);
        let end_off = self.pos + copy_len as u64;

        let first_blk = (self.pos / ORIGIN_BLOCK_SIZE as u64) as u32;
        let end_blk = end_off.div_ceil(ORIGIN_BLOCK_SIZE as u64) as u32;

        // Track sequential block progression so random seeks pay 0 read-ahead amplification
        // while true sequential streams ramp smoothly to batched multi-block streaming.
        if let Some(prev) = self.last_end_blk {
            if first_blk == prev || first_blk + 1 == prev {
                if end_blk > prev {
                    self.seq_streak = self.seq_streak.saturating_add(1);
                }
            } else {
                self.seq_streak = 0;
            }
        }
        self.last_end_blk = Some(end_blk);

        // Fast check: are all overlapping blocks already in L1/L2?
        let need_net = {
            let cache = self.client.cache.lock().unwrap();
            (first_blk..end_blk).any(|b| !cache.contains_any(block_key(self.file_id, b)))
        };
        if need_net
            && self
                .client
                .fetch_blocks_batched(self.file_id, self.file_size, first_blk, end_blk, self.seq_streak)
                .is_err()
        {
            return false;
        }

        let mut written = 0usize;
        for b in first_blk..end_blk {
            let blk_bytes = {
                let mut cache = self.client.cache.lock().unwrap();
                match cache.get(block_key(self.file_id, b)) {
                    Ok(Some(data)) => data,
                    _ => {
                        drop(cache);
                        // Block may have been evicted under heavy pressure; re-fetch once.
                        if self
                            .client
                            .fetch_blocks_batched(self.file_id, self.file_size, b, b + 1, 0)
                            .is_err()
                        {
                            return false;
                        }
                        let mut c2 = self.client.cache.lock().unwrap();
                        match c2.get(block_key(self.file_id, b)) {
                            Ok(Some(data)) => data,
                            _ => return false,
                        }
                    }
                }
            };
            let blk_start = (b as u64) * (ORIGIN_BLOCK_SIZE as u64);
            let req_start = self.pos + written as u64;
            let in_blk_start = (req_start - blk_start) as usize;
            let in_blk_avail = blk_bytes.len().saturating_sub(in_blk_start);
            let take = (copy_len - written).min(in_blk_avail);
            dst[written..written + take]
                .copy_from_slice(&blk_bytes[in_blk_start..in_blk_start + take]);
            written += take;
        }

        self.pos += written as u64;
        self.client.read_calls.fetch_add(1, Ordering::Relaxed);
        self.client
            .raw_bytes_served
            .fetch_add(written as u64, Ordering::Relaxed);
        let us = t0.elapsed().as_micros() as u64;
        if let Ok(mut lat) = self.client.latencies.lock() {
            lat.record(us);
        }
        written == dst.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    #[test]
    fn origin_server_and_client_bit_exact_sha256_dir_listing_and_hard_lru_cap() {
        let base = std::env::temp_dir().join(format!("ark-origin-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("ARK");
        let cache_dir = base.join("Cache");
        let sub_dir = root.join("ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps");
        fs::create_dir_all(&sub_dir).unwrap();

        // Create 3 files: small header, medium multi-block asset (~650 KiB), and incompressible noise (~400 KiB)
        let small: Vec<u8> = b"UE4_PACKAGE_HEADER_TEST_DATA".repeat(128);
        let mut medium = vec![0u8; 650 * 1024 + 37];
        for (i, b) in medium.iter_mut().enumerate() {
            *b = ((i.wrapping_mul(13) ^ (i >> 4)) & 0xff) as u8;
        }
        let mut noisy = vec![0u8; 400 * 1024];
        let mut rng: u64 = 0xfeed_face_cafe_1234;
        for b in &mut noisy {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            *b = (rng & 0xff) as u8;
        }

        fs::write(sub_dir.join("A1_Far_WIP.umap"), &medium).unwrap();
        fs::write(sub_dir.join("B2_Near_WIP.umap"), &noisy).unwrap();
        fs::write(root.join("ShooterGame/Content/PrimalEarth/Small.uasset"), &small).ok();
        fs::create_dir_all(root.join("ShooterGame/Content/PrimalEarth")).unwrap();
        fs::write(root.join("ShooterGame/Content/PrimalEarth/Small.uasset"), &small).unwrap();

        let idx = Arc::new(OriginIndex::scan(&root, true).unwrap());
        assert_eq!(idx.files.len(), 3);
        let mut srv = OriginServerHandle::start(idx, "127.0.0.1:0", NetProfile::LAN, 8 * 1024 * 1024).unwrap();

        // Hard 300 KiB disk cache cap (< total ~1.05 MiB streamed -> forces real disk LRU evictions!)
        let cap_bytes = 300 * 1024;
        let client = OriginClient::connect(OriginClientConfig {
            server_addr: srv.addr.to_string(),
            base_dir: Some(format!(r"{}\ShooterGame\Binaries\Win64", root.display())),
            disk_cache_dir: Some(cache_dir.clone()),
            max_ram_bytes: 4 * 1024 * 1024,
            max_disk_bytes: cap_bytes,
            read_ahead_blocks: 2,
            enable_bg_prefetch: true,
            ..Default::default()
        })
        .unwrap();

        // Verify FileExists, DirExists, FileSize, GetTimeStamp, and original-case IterateDirectory
        let rel_a1 = "../../../ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/A1_Far_WIP.umap";
        assert!(client.file_exists(rel_a1));
        assert!(client.dir_exists("../../../ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps"));
        assert_eq!(client.file_size(rel_a1), medium.len() as i64);
        assert!(client.get_timestamp(rel_a1).unwrap() > UE4_UNIX_EPOCH_TICKS);

        let children = client
            .list_dir("../../../ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps")
            .unwrap();
        let names: Vec<&str> = children.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["A1_Far_WIP.umap", "B2_Near_WIP.umap"]);

        // Stream all 3 files in 4 KiB UE4 slices and verify exact SHA-256 parity
        for (path, expected) in [
            (rel_a1, &medium[..]),
            ("../../../ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/B2_Near_WIP.umap", &noisy[..]),
            ("../../../ShooterGame/Content/PrimalEarth/Small.uasset", &small[..]),
        ] {
            let mut fh = client.open_read(path).unwrap();
            assert_eq!(fh.size(), expected.len() as i64);
            let mut got = Vec::with_capacity(expected.len());
            let mut buf = [0u8; 4096];
            while (fh.tell() as usize) < expected.len() {
                let rem = expected.len() - fh.tell() as usize;
                let n = rem.min(buf.len());
                assert!(fh.read(&mut buf[..n]));
                got.extend_from_slice(&buf[..n]);
            }
            assert!(!fh.read(&mut [0u8; 1]));
            assert_eq!(Sha256::digest(&got), Sha256::digest(expected));
        }

        // Verify strict disk LRU hard cap on real filesystem
        let on_fs = client.measure_disk_bytes_on_fs();
        assert!(
            on_fs <= cap_bytes as u64,
            "L2 disk cache exceeded cap: {on_fs} > {cap_bytes}"
        );
        let m = client.metrics();
        assert!(m.l2_evictions > 0, "expected real L2 disk evictions under 300 KiB cap");

        client.shutdown();
        srv.stop();
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn infers_theisland_grid_coordinates_and_map_group() {
        assert_eq!(
            infer_world_xy("shootergame/seekfreecontent/maps/theislandsubmaps/a1_far_wip.umap"),
            Some((-300_000, -300_000))
        );
        assert_eq!(
            infer_world_xy("shootergame/seekfreecontent/maps/theislandsubmaps/d4_near_wip.umap"),
            Some((300_000, 300_000))
        );
        assert_eq!(
            map_group_from_path("shootergame/seekfreecontent/maps/theisland.umap").as_deref(),
            Some("theisland")
        );
        assert_eq!(
            map_group_from_path("shootergame/seekfreecontent/maps/theislandsubmaps/a1_far_wip.umap").as_deref(),
            Some("theisland")
        );
        assert_eq!(
            map_group_from_path("shootergame/seekfreecontent/maps/genesis2/gen2.umap").as_deref(),
            Some("gen2")
        );
        assert_eq!(
            map_group_from_path("shootergame/content/maps/mainmenu.umap"),
            None
        );
    }

    fn make_test_corpus(root: &Path) -> Vec<(String, Vec<u8>)> {
        let sub_dir = root.join("ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps");
        let content_dir = root.join("ShooterGame/Content/PrimalEarth");
        fs::create_dir_all(&sub_dir).unwrap();
        fs::create_dir_all(&content_dir).unwrap();

        let small: Vec<u8> = b"UE4_PACKAGE_HEADER_PERSIST_TEST".repeat(128);
        let mut medium = vec![0u8; 320 * 1024 + 91];
        for (i, b) in medium.iter_mut().enumerate() {
            *b = ((i.wrapping_mul(29) ^ (i >> 3)) & 0xff) as u8;
        }
        let mut noisy = vec![0u8; 256 * 1024 + 17];
        let mut rng: u64 = 0x1234_5678_9abc_def1;
        for b in &mut noisy {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            *b = (rng & 0xff) as u8;
        }

        fs::write(sub_dir.join("A1_Far_WIP.umap"), &medium).unwrap();
        fs::write(sub_dir.join("B2_Near_WIP.umap"), &noisy).unwrap();
        fs::write(content_dir.join("Small.uasset"), &small).unwrap();

        vec![
            ("ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/A1_Far_WIP.umap".into(), medium),
            ("ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/B2_Near_WIP.umap".into(), noisy),
            ("ShooterGame/Content/PrimalEarth/Small.uasset".into(), small),
        ]
    }

    fn read_all_4k(client: &Arc<OriginClient>, path: &str) -> Vec<u8> {
        let mut fh = client.open_read(path).expect("missing virtual file");
        let expected_len = fh.size() as usize;
        let mut out = Vec::with_capacity(expected_len);
        let mut buf = [0u8; 4096];
        while (fh.tell() as usize) < expected_len {
            let rem = expected_len - fh.tell() as usize;
            let n = rem.min(buf.len());
            assert!(fh.read(&mut buf[..n]), "read failed for {path} at {}", fh.tell());
            out.extend_from_slice(&buf[..n]);
        }
        assert!(!fh.read(&mut [0u8; 1]));
        out
    }

    #[test]
    fn persistent_l2_ring_index_reloads_100pct_warm_hit_zero_origin_fetches_and_enforces_cap() {
        let base = std::env::temp_dir().join(format!("ark-l2-persist-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("ARK");
        let cache_dir = base.join("L2Cache");
        let corpus = make_test_corpus(&root);

        let idx = Arc::new(OriginIndex::scan(&root, true).unwrap());
        let mut srv1 = OriginServerHandle::start(Arc::clone(&idx), "127.0.0.1:0", NetProfile::LAN, 4 * 1024 * 1024).unwrap();

        // Run 1 (cold): stream full corpus into a 2 MiB L2 cap, persist index on shutdown.
        let cap_full = 2 * 1024 * 1024;
        {
            let c1 = OriginClient::connect(OriginClientConfig {
                server_addr: srv1.addr.to_string(),
                disk_cache_dir: Some(cache_dir.clone()),
                max_ram_bytes: 4 * 1024 * 1024,
                max_disk_bytes: cap_full,
                read_ahead_blocks: 2,
                enable_bg_prefetch: false,
                ..Default::default()
            })
            .unwrap();
            for (path, expected) in &corpus {
                let got = read_all_4k(&c1, path);
                assert_eq!(Sha256::digest(&got), Sha256::digest(expected));
            }
            assert!(c1.measure_disk_bytes_on_fs() <= cap_full as u64);
            c1.shutdown();
        }
        assert!(cache_dir.join(L2_INDEX_FILE_NAME).exists(), "ark-stream-l2.idx must be persisted");
        assert!(cache_dir.join(L2_RING_FILE_NAME).exists(), "ark-stream-l2.bin must exist");
        srv1.stop();

        // Run 2 (simulated fresh process restart against a fresh OriginServer):
        // Expect 100% warm cache hit rate, ZERO origin block fetches, and bit-exact SHA-256!
        let idx2 = Arc::new(OriginIndex::scan(&root, true).unwrap());
        let mut srv2 = OriginServerHandle::start(idx2, "127.0.0.1:0", NetProfile::LAN, 4 * 1024 * 1024).unwrap();
        {
            let c2 = OriginClient::connect(OriginClientConfig {
                server_addr: srv2.addr.to_string(),
                disk_cache_dir: Some(cache_dir.clone()),
                max_ram_bytes: 4 * 1024 * 1024,
                max_disk_bytes: cap_full,
                read_ahead_blocks: 2,
                enable_bg_prefetch: false,
                ..Default::default()
            })
            .unwrap();
            let pre = c2.metrics();
            assert!(pre.l2_restored_blocks >= 10, "expected persisted L2 blocks, got {}", pre.l2_restored_blocks);
            assert_eq!(pre.l2_corrupt_recoveries, 0);

            for (path, expected) in &corpus {
                let got = read_all_4k(&c2, path);
                assert_eq!(Sha256::digest(&got), Sha256::digest(expected));
            }
            let m2 = c2.metrics();
            assert_eq!(m2.net_misses, 0, "warm restart must have 0 net misses");
            assert_eq!(m2.hit_rate_pct(), 100.0, "warm restart must hit 100% cache");
            assert!(m2.l2_disk_hits >= 10, "must serve persisted blocks from L2 disk");
            assert_eq!(
                srv2.stats.blocks_sent.load(Ordering::Relaxed),
                0,
                "warm restart must perform ZERO origin block fetches"
            );
            assert!(c2.measure_disk_bytes_on_fs() <= cap_full as u64);
            c2.shutdown();
        }

        // Run 3: Shrinking hard disk cap below existing ring size cleanly resets & enforces new cap.
        let small_cap = 160 * 1024;
        {
            let c3 = OriginClient::connect(OriginClientConfig {
                server_addr: srv2.addr.to_string(),
                disk_cache_dir: Some(cache_dir.clone()),
                max_ram_bytes: 4 * 1024 * 1024,
                max_disk_bytes: small_cap,
                read_ahead_blocks: 0,
                enable_bg_prefetch: false,
                ..Default::default()
            })
            .unwrap();
            for (path, expected) in &corpus {
                let got = read_all_4k(&c3, path);
                assert_eq!(Sha256::digest(&got), Sha256::digest(expected));
            }
            let on_fs = c3.measure_disk_bytes_on_fs();
            assert!(on_fs <= small_cap as u64, "hard cap violated: {on_fs} > {small_cap}");
            c3.shutdown();
        }

        srv2.stop();
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn corrupt_l2_index_recovers_cleanly_without_dropping_reads() {
        let base = std::env::temp_dir().join(format!("ark-l2-corrupt-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("ARK");
        let cache_dir = base.join("L2Cache");
        let corpus = make_test_corpus(&root);

        let idx = Arc::new(OriginIndex::scan(&root, true).unwrap());
        let mut srv = OriginServerHandle::start(idx, "127.0.0.1:0", NetProfile::LAN, 4 * 1024 * 1024).unwrap();

        let cap = 2 * 1024 * 1024;
        // Seed valid L2 index first.
        {
            let c = OriginClient::connect(OriginClientConfig {
                server_addr: srv.addr.to_string(),
                disk_cache_dir: Some(cache_dir.clone()),
                max_ram_bytes: 4 * 1024 * 1024,
                max_disk_bytes: cap,
                read_ahead_blocks: 0,
                enable_bg_prefetch: false,
                ..Default::default()
            })
            .unwrap();
            let got = read_all_4k(&c, &corpus[0].0);
            assert_eq!(Sha256::digest(&got), Sha256::digest(&corpus[0].1));
            c.shutdown();
        }

        let idx_path = cache_dir.join(L2_INDEX_FILE_NAME);

        // Corrupt mode A: single-bit flip in index body (SHA-256 mismatch)
        {
            let mut raw = fs::read(&idx_path).unwrap();
            let last = raw.len() - 1;
            raw[last] ^= 0x04;
            fs::write(&idx_path, &raw).unwrap();

            let c = OriginClient::connect(OriginClientConfig {
                server_addr: srv.addr.to_string(),
                disk_cache_dir: Some(cache_dir.clone()),
                max_ram_bytes: 4 * 1024 * 1024,
                max_disk_bytes: cap,
                read_ahead_blocks: 0,
                enable_bg_prefetch: false,
                ..Default::default()
            })
            .unwrap();
            assert_eq!(c.metrics().l2_corrupt_recoveries, 1);
            assert_eq!(c.metrics().l2_restored_blocks, 0);
            let got = read_all_4k(&c, &corpus[0].0);
            assert_eq!(Sha256::digest(&got), Sha256::digest(&corpus[0].1));
            c.shutdown();
        }

        // Corrupt mode B: truncated garbage index
        {
            fs::write(&idx_path, b"BADMAGIC_TRUNCATED").unwrap();
            let c = OriginClient::connect(OriginClientConfig {
                server_addr: srv.addr.to_string(),
                disk_cache_dir: Some(cache_dir.clone()),
                max_ram_bytes: 4 * 1024 * 1024,
                max_disk_bytes: cap,
                read_ahead_blocks: 0,
                enable_bg_prefetch: false,
                ..Default::default()
            })
            .unwrap();
            assert_eq!(c.metrics().l2_corrupt_recoveries, 1);
            let got = read_all_4k(&c, &corpus[1].0);
            assert_eq!(Sha256::digest(&got), Sha256::digest(&corpus[1].1));
            c.shutdown();
        }

        srv.stop();
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn tcp_auto_reconnects_after_mid_stream_server_restart_with_zero_dropped_reads() {
        let base = std::env::temp_dir().join(format!("ark-tcp-reconnect-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("ARK");
        let sub_dir = root.join("ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps");
        fs::create_dir_all(&sub_dir).unwrap();

        // 768 KiB multi-block payload (12 distinct 64 KiB blocks)
        let payload: Vec<u8> = (0usize..(768 * 1024 + 55))
            .map(|i| ((i.wrapping_mul(37) ^ (i >> 6)) & 0xff) as u8)
            .collect();
        fs::write(sub_dir.join("A1_Reconnect.umap"), &payload).unwrap();

        let idx = Arc::new(OriginIndex::scan(&root, true).unwrap());
        let mut srv1 = OriginServerHandle::start(Arc::clone(&idx), "127.0.0.1:0", NetProfile::LAN, 4 * 1024 * 1024).unwrap();
        let bound_addr = srv1.addr;

        let client = OriginClient::connect(OriginClientConfig {
            server_addr: bound_addr.to_string(),
            disk_cache_dir: None,
            max_ram_bytes: 4 * 1024 * 1024,
            max_disk_bytes: 0,
            read_ahead_blocks: 0, // force distinct RPCs across halves
            enable_bg_prefetch: false,
            retry_policy: RetryPolicy {
                max_retries: 6,
                initial_backoff_ms: 40,
                max_backoff_ms: 400,
                connect_timeout: Duration::from_secs(2),
                io_timeout: Duration::from_secs(5),
            },
            ..Default::default()
        })
        .unwrap();

        let path = "ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/A1_Reconnect.umap";
        let mut fh = client.open_read(path).unwrap();
        let first_half = 256 * 1024usize;
        let mut got = vec![0u8; payload.len()];
        assert!(fh.read(&mut got[..first_half]));

        // Kill the server completely mid-stream (breaks the persistent TCP socket!).
        srv1.stop();

        // Restart a brand-new server on the exact same port 90 ms later while the client is retrying!
        let idx_bg = Arc::clone(&idx);
        let restart_thread = thread::spawn(move || {
            thread::sleep(Duration::from_millis(90));
            OriginServerHandle::start(idx_bg, &bound_addr.to_string(), NetProfile::LAN, 4 * 1024 * 1024)
                .expect("failed to restart origin server on same port")
        });

        // Continue reading the rest of the file in 16 KiB slices -> MUST transparently reconnect with ZERO dropped reads!
        let mut pos = first_half;
        while pos < payload.len() {
            let n = (payload.len() - pos).min(16 * 1024);
            assert!(
                fh.read(&mut got[pos..pos + n]),
                "read dropped at offset {pos} during mid-stream server restart!"
            );
            pos += n;
        }
        assert_eq!(Sha256::digest(&got), Sha256::digest(&payload));

        let m = client.metrics();
        assert!(
            m.tcp_reconnects >= 1,
            "expected >=1 automatic TCP reconnect, got {}",
            m.tcp_reconnects
        );

        let mut srv2 = restart_thread.join().unwrap();
        client.shutdown();
        srv2.stop();
        let _ = fs::remove_dir_all(&base);
    }

    struct MockTexWireDecoder;
    impl TexWireDecoder for MockTexWireDecoder {
        fn decode_to_raw(
            &self,
            codec: WireCodec,
            wire_bytes: &[u8],
            raw_len: usize,
            meta: &TexWireMeta,
        ) -> io::Result<Vec<u8>> {
            assert_eq!(codec, WireCodec::TexWireHybridVl);
            assert_eq!(meta.pixel_format, TexWirePixelFormat::Bc5);
            assert_eq!(meta.role, TexWireRole::NormalBc5);
            let mut out = zstd_decompress_bytes(wire_bytes)?;
            for b in &mut out {
                *b ^= 0x5A;
            }
            if out.len() != raw_len {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "len mismatch"));
            }
            Ok(out)
        }
    }

    #[test]
    fn http_206_range_origin_client_bit_exact_parity_and_texwire_envelope() {
        use crate::http_origin::HttpOriginServerHandle;

        let base = std::env::temp_dir().join(format!("ark-http-range-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("ARK");
        let cache_dir = base.join("HttpL2Cache");
        let mut corpus = make_test_corpus(&root);

        // Add a real-sized Texture2D placeholder whose R2 object is served as an `ark-texwire` ChunkEnvelope!
        let tex_rel = "ShooterGame/Content/PrimalEarth/T_Rex_N.uasset";
        let tex_raw: Vec<u8> = (0usize..(128 * 1024))
            .map(|i| ((i.wrapping_mul(11) ^ (i >> 2)) & 0xff) as u8)
            .collect();
        fs::write(root.join(tex_rel), &tex_raw).unwrap();

        let tex_transformed: Vec<u8> = tex_raw.iter().map(|b| b ^ 0x5A).collect();
        let tex_wire = zstd_compress_bytes(&tex_transformed, DEFAULT_ZSTD_LEVEL).unwrap();
        let tex_env = ChunkEnvelope {
            codec: WireCodec::TexWireHybridVl,
            raw_len: tex_raw.len() as u32,
            texwire: Some(TexWireMeta {
                pixel_format: TexWirePixelFormat::Bc5,
                role: TexWireRole::NormalBc5,
                mip_index: 0,
                width: 512,
                height: 256,
                is_residual: false,
                has_active_alpha: false,
            }),
            wire_bytes: tex_wire,
        };
        let mut envelopes = HashMap::new();
        envelopes.insert(tex_rel.to_ascii_lowercase(), tex_env);

        let idx = Arc::new(OriginIndex::scan(&root, true).unwrap());
        let mut http_srv = HttpOriginServerHandle::start_with_envelopes(idx, "127.0.0.1:0", envelopes).unwrap();

        let cap = 2 * 1024 * 1024;
        {
            let client = OriginClient::connect(OriginClientConfig {
                server_addr: http_srv.url.clone(),
                disk_cache_dir: Some(cache_dir.clone()),
                max_ram_bytes: 4 * 1024 * 1024,
                max_disk_bytes: cap,
                read_ahead_blocks: 4,
                enable_bg_prefetch: false,
                texwire_decoder: Some(Arc::new(MockTexWireDecoder)),
                ..Default::default()
            })
            .unwrap();

            // 1) Bit-exact HTTP 206 Range parity for regular multi-block assets
            for (path, expected) in &corpus {
                let got = read_all_4k(&client, path);
                assert_eq!(Sha256::digest(&got), Sha256::digest(expected));
            }
            // Random Seek + SeekFromEnd on HTTP Range asset
            let mut fh = client.open_read(&corpus[0].0).unwrap();
            assert!(fh.seek_from_end(-2048));
            let mut tail = vec![0u8; 2048];
            assert!(fh.read(&mut tail));
            assert_eq!(tail, corpus[0].1[corpus[0].1.len() - 2048..]);

            // 2) `ark-texwire` ChunkEnvelope decode + bit-exact parity
            let got_tex = read_all_4k(&client, tex_rel);
            assert_eq!(Sha256::digest(&got_tex), Sha256::digest(&tex_raw));

            let m = client.metrics();
            assert!(http_srv.stats.range_206_requests.load(Ordering::Relaxed) >= 3);
            assert!(m.http_range_requests >= 4);
            assert_eq!(m.texwire_decoded_blocks, 1);
            client.shutdown();
        }

        // 3) Restart HTTP client against same cache dir -> 100% warm L2 hit, 0 new HTTP Range GETs!
        corpus.push((tex_rel.to_string(), tex_raw));
        let before_reqs = http_srv.stats.requests.load(Ordering::Relaxed);
        {
            let client2 = OriginClient::connect(OriginClientConfig {
                server_addr: http_srv.url.clone(),
                disk_cache_dir: Some(cache_dir.clone()),
                max_ram_bytes: 4 * 1024 * 1024,
                max_disk_bytes: cap,
                read_ahead_blocks: 4,
                enable_bg_prefetch: false,
                texwire_decoder: Some(Arc::new(MockTexWireDecoder)),
                ..Default::default()
            })
            .unwrap();
            for (path, expected) in &corpus {
                let got = read_all_4k(&client2, path);
                assert_eq!(Sha256::digest(&got), Sha256::digest(expected));
            }
            let m2 = client2.metrics();
            assert_eq!(m2.net_misses, 0);
            assert_eq!(m2.hit_rate_pct(), 100.0);
            assert_eq!(m2.http_range_requests, 0);
            // Only the catalog + one `/healthz` capability probe on connect, 0 block range requests!
            assert_eq!(http_srv.stats.requests.load(Ordering::Relaxed), before_reqs + 2);
            client2.shutdown();
        }

        http_srv.stop();
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn production_http_origin_serves_zstd_blocks_with_bit_exact_parity_and_range_fallback() {
        use crate::http_serve::{HttpServeConfig, HttpServeHandle};

        let base = std::env::temp_dir().join(format!("ark-http-blocks-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("ARK");
        let corpus = make_test_corpus(&root);
        let idx = Arc::new(OriginIndex::scan(&root, true).unwrap());
        let mut srv = HttpServeHandle::start(Arc::clone(&idx), "127.0.0.1:0", HttpServeConfig::default()).unwrap();

        let client = OriginClient::connect(OriginClientConfig {
            server_addr: srv.url.clone(),
            max_ram_bytes: 4 * 1024 * 1024,
            max_disk_bytes: 0,
            read_ahead_blocks: 4,
            enable_bg_prefetch: false,
            ..Default::default()
        })
        .unwrap();
        for (path, expected) in &corpus {
            let got = read_all_4k(&client, path);
            assert_eq!(Sha256::digest(&got), Sha256::digest(expected), "{path}");
        }
        let m = client.metrics();
        let blocks_reqs = srv.stats.blocks_requests.load(Ordering::Relaxed);
        assert!(blocks_reqs >= 3, "client must use /v1/blocks, got {blocks_reqs}");
        assert_eq!(srv.stats.range_206_requests.load(Ordering::Relaxed), 0, "no Range fallback needed");
        // The patterned 320 KiB umap compresses; Zstd blocks cut wire below raw.
        assert!(m.wire_bytes_fetched < m.raw_bytes_fetched, "wire {} raw {}", m.wire_bytes_fetched, m.raw_bytes_fetched);
        let raw = srv.stats.blocks_raw_bytes.load(Ordering::Relaxed);
        let wire = srv.stats.blocks_wire_bytes.load(Ordering::Relaxed);
        assert!(raw > 0 && wire < raw);
        client.shutdown();

        // A static mirror never advertises blocks: the same client falls back to pure 206 Range.
        let mut mirror = HttpServeHandle::start(Arc::clone(&idx), "127.0.0.1:0", HttpServeConfig::static_mirror()).unwrap();
        let fp = catalog_fingerprint(&idx.files);
        let url = HttpOriginUrl::parse(&mirror.url).unwrap();
        // One transport per origin: a keep-alive transport pins its socket to the first host it dials.
        let mirror_t = Http1KeepAliveTransport::new(RetryPolicy::default(), Arc::new(AtomicBool::new(false)));
        assert_eq!(probe_blocks_caps(&url, &mirror_t, fp), None);
        let t = Http1KeepAliveTransport::new(RetryPolicy::default(), Arc::new(AtomicBool::new(false)));
        let prod_url = HttpOriginUrl::parse(&srv.url).unwrap();
        assert_eq!(probe_blocks_caps(&prod_url, &t, fp), Some(BlocksCaps { fp, max_blocks: 64 }));
        assert_eq!(probe_blocks_caps(&prod_url, &t, fp ^ 1), None, "fingerprint mismatch disables blocks");

        // A stale fingerprint gets 409 and `fetch_http_run` silently falls back to Range.
        let reqs = AtomicU64::new(0);
        let meta = &idx.files[0];
        let stale = BlocksCaps { fp: fp ^ 1, max_blocks: 64 };
        let got = fetch_http_run(&prod_url, &t, Some(stale), meta, 0, 0, &reqs).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(reqs.load(Ordering::Relaxed), 2, "one 409 then one Range GET");
        assert_eq!(srv.stats.range_206_requests.load(Ordering::Relaxed), 1);

        mirror.stop();
        srv.stop();
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn default_l2_cap_is_3_gib_and_env_configurable() {
        assert_eq!(DEFAULT_L2_DISK_MB, 3072);
        assert_eq!(OriginClientConfig::default().max_disk_bytes, 3 * 1024 * 1024 * 1024);
        assert_eq!(resolve_l2_disk_mb_from(None, None, None), 3072);
        assert_eq!(resolve_l2_disk_mb_from(None, Some("4096"), Some("1024")), 4096);
        assert_eq!(resolve_l2_disk_mb_from(None, None, Some("2048")), 2048);
        assert_eq!(resolve_l2_disk_mb_from(Some("512"), Some("4096"), None), 512);
    }

    #[test]
    fn all_13_maps_and_workshop_mods_stream_discover_and_resolve_sublevels() {
        let base = std::env::temp_dir().join(format!("ark-origin-all13-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("ARK");

        // Build synthetic files representing every one of the 13 official maps + Workshop mod + .sm4 dead weight
        let map_entries: &[(&str, &str, &str)] = &[
            ("TheIsland", "ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/TheIsland.umap", "ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/A1_Near_WIP.umap"),
            ("TheCenter", "ShooterGame/Content/Mods/TheCenter/TheCenter.umap", "ShooterGame/Content/Mods/TheCenter/TheCenter_A2_Near.umap"),
            ("ScorchedEarth_P", "ShooterGame/Content/Maps/ScorchedEarth/ScorchedEarth_P.umap", "ShooterGame/Content/Maps/ScorchedEarth/SE_B2_Near.umap"),
            ("Ragnarok", "ShooterGame/SeekFreeContent/Mods/Ragnarok/Ragnarok.umap", "ShooterGame/SeekFreeContent/Mods/Ragnarok/Ragnarok_G5_UW_Near_1.umap"),
            ("Aberration_P", "ShooterGame/SeekFreeContent/Maps/Aberration/Aberration_P.umap", "ShooterGame/SeekFreeContent/Maps/Aberration/AB_A1_Near.umap"),
            ("Extinction", "ShooterGame/SeekFreeContent/Maps/Extinction/Extinction.umap", "ShooterGame/SeekFreeContent/Maps/Extinction/A3_Near.umap"),
            ("Valguero_P", "ShooterGame/Content/Mods/Valguero/Valguero_P.umap", "ShooterGame/Content/Mods/Valguero/Valguero_C2_Near.umap"),
            ("Genesis", "ShooterGame/SeekFreeContent/Maps/Genesis/Genesis.umap", "ShooterGame/SeekFreeContent/Maps/Genesis/A1_Near_Lunar.umap"),
            ("CrystalIsles", "ShooterGame/Content/Mods/CrystalIsles/CrystalIsles.umap", "ShooterGame/Content/Mods/CrystalIsles/CI_A4_Far.umap"),
            ("Gen2", "ShooterGame/SeekFreeContent/Maps/Genesis2/Gen2.umap", "ShooterGame/SeekFreeContent/Maps/Genesis2/A10_Near_Eden_2.umap"),
            ("LostIsland", "ShooterGame/Content/Mods/LostIsland/LostIsland.umap", "ShooterGame/Content/Mods/LostIsland/LI_B1_Near.umap"),
            ("Fjordur", "ShooterGame/SeekFreeContent/Mods/FjordurOfficial/Fjordur.umap", "ShooterGame/SeekFreeContent/Mods/FjordurOfficial/FJ_A2_Near.umap"),
            ("Aquatica", "ShooterGame/SeekFreeContent/Maps/Abyss/Aquatica.umap", "ShooterGame/SeekFreeContent/Maps/Abyss/AQ_A5_Near.umap"),
        ];

        for (idx, (_, main_p, sub_p)) in map_entries.iter().enumerate() {
            for p in [main_p, sub_p] {
                let full = root.join(p);
                fs::create_dir_all(full.parent().unwrap()).unwrap();
                fs::write(&full, vec![(idx as u8).wrapping_add(0x21); 8192]).unwrap();
            }
            // Add a dead DX10 .sm4 next to each map that must be excluded by skip_sm4=true.
            let sm4 = root.join(format!("{sub_p}.sm4"));
            fs::write(sm4, b"DEAD_SM4_DX10").unwrap();
        }
        // Add a Workshop mod descriptor + mod assets.
        let mod_dir = root.join("ShooterGame/Content/Mods/1404697612");
        fs::create_dir_all(&mod_dir).unwrap();
        fs::write(root.join("ShooterGame/Content/Mods/1404697612.mod"), b"MODDESC_1404697612").unwrap();
        fs::write(mod_dir.join("mod.info"), b"MODINFO").unwrap();
        fs::write(mod_dir.join("PrimalGameData_BP_Mod.uasset"), vec![0x55u8; 4096]).unwrap();

        let idx = Arc::new(OriginIndex::scan(&root, true).unwrap());
        let mut srv = OriginServerHandle::start(idx, "127.0.0.1:0", NetProfile::LAN, 4 * 1024 * 1024).unwrap();
        let base_dir = format!(r"{}\ShooterGame\Binaries\Win64", root.display());
        let client = OriginClient::connect(OriginClientConfig {
            server_addr: srv.addr.to_string(),
            base_dir: Some(base_dir),
            disk_cache_dir: None,
            max_ram_bytes: 8 * 1024 * 1024,
            max_disk_bytes: 0,
            read_ahead_blocks: 0,
            enable_bg_prefetch: false,
            ..Default::default()
        })
        .unwrap();

        // 1) Every single one of the 13 maps resolves via UE4 package name, relative path, extended \\?\C:\ path,
        //    has >=1 spatial sublevel candidate, excludes .sm4, and reads bit-exact!
        for &(pkg, main_p, sub_p) in map_entries {
            let rel = format!("../../../{main_p}");
            assert!(client.file_exists(&rel), "missing {pkg} via {rel}");
            let ext = format!("\\\\?\\C:\\ARK\\{}", sub_p.replace('/', "\\"));
            assert!(client.file_exists(&ext), "missing {pkg} via extended path {ext}");
            assert!(!client.file_exists(&format!("../../../{sub_p}.sm4")), ".sm4 must be excluded for {pkg}");

            let cands = client.sublevel_candidates(pkg);
            assert_eq!(cands.len(), 1, "expected 1 spatial sublevel candidate for {pkg}, got {}", cands.len());
            let got = read_all_4k(&client, &rel);
            assert_eq!(got.len(), 8192);
        }

        // 2) Directory listing on Content/Mods discovers both official DLC map dirs AND numeric Workshop .mod descriptors!
        let mods_children = client.list_dir("../../../ShooterGame/Content/Mods").unwrap();
        assert!(mods_children.iter().any(|c| c.name == "1404697612.mod" && !c.is_dir));
        assert!(mods_children.iter().any(|c| c.name == "1404697612" && c.is_dir));
        assert!(mods_children.iter().any(|c| c.name == "TheCenter" && c.is_dir));
        assert!(mods_children.iter().any(|c| c.name == "Valguero" && c.is_dir));
        assert!(mods_children.iter().any(|c| c.name == "CrystalIsles" && c.is_dir));
        assert!(mods_children.iter().any(|c| c.name == "LostIsland" && c.is_dir));

        // 3) Workshop mod prefetch queues descriptor + mod.info + tiny uassets cleanly
        assert!(client.prefetch_mod_ids(&[1_404_697_612]) >= 3);

        client.shutdown();
        srv.stop();
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn repeated_spatial_hint_does_not_redownload_cached_blocks() {
        let base = std::env::temp_dir().join(format!("ark-spatial-dedup-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("ARK");
        let sub_dir = root.join("ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps");
        fs::create_dir_all(&sub_dir).unwrap();
        // A1_Far_WIP -> world_xy (-300_000, -300_000); >2 blocks to prove 2-block/file cap.
        let payload: Vec<u8> = (0usize..(256 * 1024 + 7))
            .map(|i| ((i.wrapping_mul(17) ^ (i >> 5)) & 0xff) as u8)
            .collect();
        fs::write(sub_dir.join("A1_Far_WIP.umap"), &payload).unwrap();
        let idx = Arc::new(OriginIndex::scan(&root, true).unwrap());
        let fid = idx.files[0].file_id;
        assert_eq!(idx.files[0].world_xy, Some((-300_000, -300_000)));
        let mut srv = OriginServerHandle::start(Arc::clone(&idx), "127.0.0.1:0", NetProfile::LAN, 4 * 1024 * 1024).unwrap();
        let client = OriginClient::connect(OriginClientConfig {
            server_addr: srv.addr.to_string(),
            disk_cache_dir: None,
            max_ram_bytes: 4 * 1024 * 1024,
            max_disk_bytes: 0,
            read_ahead_blocks: 0,
            enable_bg_prefetch: true,
            ..Default::default()
        })
        .unwrap();
        let cached = |c: &Arc<OriginClient>| {
            let cache = c.cache.lock().unwrap();
            cache.contains_any(block_key(fid, 0)) && cache.contains_any(block_key(fid, 1))
        };
        let wait_cached = |c: &Arc<OriginClient>| {
            let t0 = Instant::now();
            while t0.elapsed() < Duration::from_secs(5) {
                if cached(c) { return true; }
                thread::sleep(Duration::from_millis(10));
            }
            cached(c)
        };

        // Hint 1: downloads nearest 2 blocks (server cap) in background.
        client.enqueue_spatial_hint(-300_000, -300_000, 0, 0, 1_000, 64, "theisland".into());
        assert!(wait_cached(&client), "first spatial hint must prefetch blocks 0-1");
        let sent1 = srv.stats.blocks_sent.load(Ordering::Relaxed);
        assert_eq!(sent1, 2, "first hint must send exactly 2 blocks, got {sent1}");

        // Hint 2 (same position, as tick_spatial_prefetch re-sends ~every 2s): must send 0.
        let wire1 = srv.stats.wire_bytes_sent.load(Ordering::Relaxed);
        client.enqueue_spatial_hint(-300_000, -300_000, 0, 0, 1_000, 64, "theisland".into());
        thread::sleep(Duration::from_millis(400));
        assert_eq!(srv.stats.blocks_sent.load(Ordering::Relaxed), sent1,
            "repeated spatial hint re-downloaded cached blocks");
        assert_eq!(srv.stats.wire_bytes_sent.load(Ordering::Relaxed), wire1);

        // Parity: prefetched blocks serve exact bytes.
        let mut fh = client.open_read("ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/A1_Far_WIP.umap").unwrap();
        let mut head = vec![0u8; 128 * 1024];
        assert!(fh.read(&mut head));
        assert_eq!(head, payload[..128 * 1024]);

        client.shutdown();
        srv.stop();
        let _ = fs::remove_dir_all(&base);
    }
}
