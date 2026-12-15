//! Direct Valve SteamPipe CDN streaming for ARK Workshop mods (Stage 114.1).
//!
//! Workshop mods live in SteamPipe depot `346110` with an anonymous decryption key and
//! unauthenticated CDN chunks. Instead of running SteamCMD or duplicating unpacked trees into
//! `%LOCALAPPDATA%\OpenARK\mod-cache`, Tiny mounts each mod into [`WorkshopOverlay`]:
//! - `file_exists`, `dir_exists`, `list_dir`, `get_timestamp` answer purely from the
//!   Windows-only manifest (0 network).
//! - `file_size` / `open_read` on a `.z` file lazily fetches SteamPipe chunk 0 of `<file>.z`
//!   once, parses the `.z` 128 KiB block table, and caches both the table and chunk 0 in RAM
//!   so the immediate read pays 0 extra GETs.
//! - Unopened files (and `LinuxNoEditor/`, `.uncompressed_size`, preview PNGs) cost 0 GETs.
//! - Every file UE4 opens is materialized unpacked once into `Content/Mods/<id>/...` by the
//!   existing background materializer; Workshop blocks are never duplicated into L2 ring cache.

pub mod cache;
pub mod zfile;

#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};

use steam_content::{Cdn, Chunk, DepotKey, ManifestFile, WORKSHOP_DEPOT_ID, chunks_for_range, inflate_zlib};

use crate::origin::{DEFAULT_MTIME_TICKS, DirChild};
use crate::steam_origin::{ChunkFetcher, MAX_PARALLEL_CHUNKS};

use self::cache::CachedWorkshopMod;
use self::zfile::{HeaderParse, Z_INITIAL_PROBE_BYTES, ZIndex, parse_z_header};

/// Default RAM memo budget for Workshop `.z` chunks (160 MiB covers all 8 live mods' ~118 MiB
/// compressed Windows `.z` trees so the background materializer pays 0 duplicate CDN GETs).
pub const DEFAULT_WORKSHOP_MEMO_BYTES: usize = 160 * 1024 * 1024;
/// Reduced RAM memo budget after a payload hot-swap drain.
pub const HANDOFF_WORKSHOP_MEMO_BYTES: usize = 16 * 1024 * 1024;
const MODS_PREFIX: &str = "shootergame/content/mods";

/// Live Valve CDN fetcher for Workshop depot `346110` whose anonymous key and CDN host list
/// can be supplied upfront OR initialized lazily on first chunk miss (so Join 2 from cached
/// manifests opens 0 network connections when all loaded files are already on local disk).
pub struct LazyWorkshopCdnFetcher {
    cdn: Mutex<Option<Arc<Cdn>>>,
    key: Mutex<Option<Arc<DepotKey>>>,
}

impl LazyWorkshopCdnFetcher {
    /// Creates a fetcher with an already-resolved CDN + anonymous depot `346110` key.
    pub fn with_ready(cdn: Arc<Cdn>, key: Arc<DepotKey>) -> Self {
        Self {
            cdn: Mutex::new(Some(cdn)),
            key: Mutex::new(Some(key)),
        }
    }

    /// Creates a lazy fetcher that touches zero network until a chunk miss actually occurs.
    pub fn lazy() -> Self {
        Self {
            cdn: Mutex::new(None),
            key: Mutex::new(None),
        }
    }

    fn ensure_cdn(&self) -> Result<Arc<Cdn>, String> {
        let mut g = self.cdn.lock().map_err(|_| "workshop cdn lock poisoned".to_string())?;
        if let Some(c) = g.as_ref() {
            return Ok(Arc::clone(c));
        }
        let c = Arc::new(Cdn::discover().map_err(|e| format!("Steam CDN discover: {e}"))?);
        *g = Some(Arc::clone(&c));
        Ok(c)
    }

    fn ensure_key(&self) -> Result<Arc<DepotKey>, String> {
        let mut g = self.key.lock().map_err(|_| "workshop depot key lock poisoned".to_string())?;
        if let Some(k) = g.as_ref() {
            return Ok(Arc::clone(k));
        }
        let k = Arc::new(
            steam_content::fetch_workshop_depot_key()
                .map_err(|e| format!("anonymous depot {WORKSHOP_DEPOT_ID} key: {e}"))?,
        );
        *g = Some(Arc::clone(&k));
        Ok(k)
    }
}

impl ChunkFetcher for LazyWorkshopCdnFetcher {
    fn fetch_plain(&self, depot: u32, chunk: &Chunk) -> Result<Vec<u8>, String> {
        let cdn = self.ensure_cdn()?;
        let key = self.ensure_key()?;
        cdn.fetch_plain_chunk(depot, &key, chunk)
            .map_err(|e| format!("depot {depot} chunk {}: {e}", chunk.id_hex()))
    }
}

// ---------------------------------------------------------------------------
// Byte-bounded RAM chunk memo with single-flight per chunk SHA-1
// ---------------------------------------------------------------------------

struct MemoInner {
    tick: u64,
    bytes: usize,
    max_bytes: usize,
    done: HashMap<[u8; 20], (Arc<Vec<u8>>, u64)>,
    inflight: HashSet<[u8; 20]>,
}

/// Shared single-flight RAM memo for depot `346110` chunks across all mounted Workshop mods.
pub struct WorkshopChunkMemo {
    fetcher: Arc<dyn ChunkFetcher>,
    inner: Mutex<MemoInner>,
    cv: Condvar,
    chunk_gets: AtomicU64,
    chunk_failures: AtomicU64,
    network_bytes: AtomicU64,
    memo_hits: AtomicU64,
    memo_misses: AtomicU64,
    single_flight_waits: AtomicU64,
}

impl WorkshopChunkMemo {
    pub fn new(fetcher: Arc<dyn ChunkFetcher>, max_bytes: usize) -> Self {
        Self {
            fetcher,
            inner: Mutex::new(MemoInner {
                tick: 0,
                bytes: 0,
                max_bytes: max_bytes.max(2 * 1024 * 1024),
                done: HashMap::new(),
                inflight: HashSet::new(),
            }),
            cv: Condvar::new(),
            chunk_gets: AtomicU64::new(0),
            chunk_failures: AtomicU64::new(0),
            network_bytes: AtomicU64::new(0),
            memo_hits: AtomicU64::new(0),
            memo_misses: AtomicU64::new(0),
            single_flight_waits: AtomicU64::new(0),
        }
    }

    pub fn shrink_to(&self, max_bytes: usize) {
        if let Ok(mut g) = self.inner.lock() {
            g.max_bytes = max_bytes.max(1024 * 1024);
            evict_to_cap(&mut g);
        }
    }

    /// Returns verified plaintext of one SteamPipe chunk, naming `mod_id`, `file`, and chunk id on failure.
    pub fn fetch_chunk(&self, mod_id: u64, file: &str, chunk: &Chunk) -> io::Result<Arc<Vec<u8>>> {
        let key = chunk.id;
        let mut waited = false;
        {
            let mut g = self.inner.lock().map_err(|_| io::Error::other("workshop memo poisoned"))?;
            loop {
                g.tick += 1;
                let tick = g.tick;
                if let Some((data, t)) = g.done.get_mut(&key) {
                    *t = tick;
                    let data = Arc::clone(data);
                    let ctr = if waited { &self.single_flight_waits } else { &self.memo_hits };
                    ctr.fetch_add(1, Ordering::Relaxed);
                    return Ok(data);
                }
                if !g.inflight.contains(&key) {
                    g.inflight.insert(key);
                    break;
                }
                waited = true;
                g = self.cv.wait(g).map_err(|_| io::Error::other("workshop memo poisoned"))?;
            }
        }
        self.memo_misses.fetch_add(1, Ordering::Relaxed);
        self.chunk_gets.fetch_add(1, Ordering::Relaxed);
        let res = self.fetcher.fetch_plain(WORKSHOP_DEPOT_ID, chunk).and_then(|plain| {
            if plain.len() == chunk.uncompressed_len as usize {
                Ok(Arc::new(plain))
            } else {
                Err(format!(
                    "plaintext {} B != manifest {} B",
                    plain.len(),
                    chunk.uncompressed_len
                ))
            }
        });
        match &res {
            Ok(_) => {
                self.network_bytes
                    .fetch_add(chunk.compressed_len as u64, Ordering::Relaxed);
            }
            Err(_) => {
                self.chunk_failures.fetch_add(1, Ordering::Relaxed);
            }
        }
        let mut g = self.inner.lock().map_err(|_| io::Error::other("workshop memo poisoned"))?;
        g.inflight.remove(&key);
        if let Ok(data) = &res {
            let len = data.len();
            if len <= g.max_bytes {
                g.tick += 1;
                let tick = g.tick;
                if let Some((prev, _)) = g.done.insert(key, (Arc::clone(data), tick)) {
                    g.bytes = g.bytes.saturating_sub(prev.len());
                }
                g.bytes += len;
                evict_to_cap(&mut g);
            }
        }
        drop(g);
        self.cv.notify_all();
        res.map_err(|e| {
            io::Error::other(format!(
                "workshop mod {mod_id} file {file} chunk {}: {e}",
                chunk.id_hex()
            ))
        })
    }
}

fn evict_to_cap(g: &mut MemoInner) {
    while g.bytes > g.max_bytes {
        let Some(old_k) = g.done.iter().min_by_key(|(_, (_, t))| *t).map(|(k, _)| *k) else {
            break;
        };
        if let Some((removed, _)) = g.done.remove(&old_k) {
            g.bytes = g.bytes.saturating_sub(removed.len());
        }
    }
}

// ---------------------------------------------------------------------------
// One mounted Workshop mod
// ---------------------------------------------------------------------------

struct WorkshopFileEntry {
    rel_path: String,
    lower_path: String,
    is_z: bool,
    manifest_file: ManifestFile,
    /// Cached `.z` block index (`None` until first `file_size`/`open_read` for `.z` files).
    z_index: Mutex<Option<Arc<ZIndex>>>,
}

/// One Workshop mod mounted at `ShooterGame/Content/Mods/<mod_id>/`.
pub struct WorkshopMod {
    pub mod_id: u64,
    pub gid: u64,
    pub guid: String,
    entries: Vec<WorkshopFileEntry>,
    dirs: HashSet<String>,
    dir_children: HashMap<String, Vec<DirChild>>,
    memo: Arc<WorkshopChunkMemo>,
}

impl WorkshopMod {
    pub fn from_cached(cached: CachedWorkshopMod, memo: Arc<WorkshopChunkMemo>) -> Self {
        let mod_id = cached.mod_id;
        let gid = cached.gid;
        let guid = cached.guid;
        let mut entries = Vec::with_capacity(cached.entries.len());
        let mut seen = HashSet::with_capacity(cached.entries.len());
        let mut dirs: HashSet<String> = HashSet::new();
        let mut dir_sets: HashMap<String, HashMap<String, DirChild>> = HashMap::new();

        for f in cached.entries {
            let rel_path = format!("ShooterGame/Content/Mods/{mod_id}/{}", f.rel_subpath);
            let lower_path = rel_path.to_ascii_lowercase();
            if !seen.insert(lower_path.clone()) {
                continue;
            }

            let mut cur_orig = rel_path.as_str();
            let mut cur_lower = lower_path.as_str();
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

            let mut chunks: Vec<Chunk> = f.chunks.iter().map(|c| c.to_chunk()).collect();
            chunks.sort_by_key(|c| c.offset);
            let manifest_file = ManifestFile {
                name: f.rel_subpath,
                size: f.manifest_size,
                flags: 0,
                sha_content: Vec::new(),
                chunks,
            };
            entries.push(WorkshopFileEntry {
                rel_path,
                lower_path,
                is_z: f.is_z,
                manifest_file,
                z_index: Mutex::new(None),
            });
        }

        let dir_children: HashMap<String, Vec<DirChild>> = dir_sets
            .into_iter()
            .map(|(k, map)| {
                let mut v: Vec<DirChild> = map.into_values().collect();
                v.sort_by(|a, b| a.lower_name.cmp(&b.lower_name));
                (k, v)
            })
            .collect();

        Self {
            mod_id,
            gid,
            guid,
            entries,
            dirs,
            dir_children,
            memo,
        }
    }

    pub fn file_count(&self) -> usize {
        self.entries.len()
    }

    /// Reads raw bytes `[offset, offset + len)` of the underlying manifest file (`.z` or plain),
    /// fetching overlapping SteamPipe chunks in parallel (up to [`MAX_PARALLEL_CHUNKS`]).
    fn read_raw_range(&self, entry: &WorkshopFileEntry, offset: u64, len: u64) -> io::Result<Vec<u8>> {
        let file = &entry.manifest_file;
        let end = offset.saturating_add(len).min(file.size);
        if offset >= end {
            return Ok(Vec::new());
        }
        let chunks = chunks_for_range(file, offset, end - offset);
        let plains: Vec<io::Result<Arc<Vec<u8>>>> = if chunks.len() <= 1 {
            chunks
                .iter()
                .map(|c| self.memo.fetch_chunk(self.mod_id, &entry.rel_path, c))
                .collect()
        } else {
            let slots: Vec<Mutex<Option<io::Result<Arc<Vec<u8>>>>>> =
                chunks.iter().map(|_| Mutex::new(None)).collect();
            let next = AtomicUsize::new(0);
            std::thread::scope(|s| {
                for _ in 0..chunks.len().min(MAX_PARALLEL_CHUNKS) {
                    s.spawn(|| loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some(c) = chunks.get(i) else { break };
                        let r = self.memo.fetch_chunk(self.mod_id, &entry.rel_path, c);
                        if let Ok(mut slot) = slots[i].lock() {
                            *slot = Some(r);
                        }
                    });
                }
            });
            slots
                .into_iter()
                .map(|m| {
                    m.into_inner()
                        .ok()
                        .flatten()
                        .unwrap_or_else(|| Err(io::Error::other("workshop chunk worker died")))
                })
                .collect()
        };

        let mut out = Vec::with_capacity((end - offset) as usize);
        for (c, plain) in chunks.iter().zip(plains) {
            let plain = plain?;
            if c.offset.max(offset) != offset + out.len() as u64 {
                break;
            }
            let lo = (offset.max(c.offset) - c.offset) as usize;
            let hi = (end.min(c.end()) - c.offset) as usize;
            out.extend_from_slice(&plain[lo..hi]);
        }
        if out.len() as u64 != end - offset {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "workshop mod {} {}: chunks cover {} of [{offset}, {end})",
                    self.mod_id,
                    entry.rel_path,
                    out.len()
                ),
            ));
        }
        Ok(out)
    }

    /// Lazily resolves and caches the `.z` block index for `entry` by reading SteamPipe chunk 0.
    fn ensure_z_index(&self, entry: &WorkshopFileEntry) -> io::Result<Arc<ZIndex>> {
        if let Ok(g) = entry.z_index.lock() {
            if let Some(idx) = g.as_ref() {
                return Ok(Arc::clone(idx));
            }
        }
        let z_size = entry.manifest_file.size;
        let label = format!("mod {} {}", self.mod_id, entry.rel_path);
        let mut want = Z_INITIAL_PROBE_BYTES.min(z_size);
        let idx = loop {
            let prefix = self.read_raw_range(entry, 0, want)?;
            match parse_z_header(&prefix, z_size, &label)? {
                HeaderParse::Complete(parsed) => break Arc::new(parsed),
                HeaderParse::NeedMore(next_need) => {
                    let next = next_need.min(z_size);
                    if next <= want {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!("{label}: .z header incomplete at {want}/{z_size} B"),
                        ));
                    }
                    want = next;
                }
            }
        };
        if let Ok(mut g) = entry.z_index.lock() {
            *g = Some(Arc::clone(&idx));
        }
        Ok(idx)
    }

    fn resolve_size(&self, entry: &WorkshopFileEntry) -> io::Result<u64> {
        if entry.is_z {
            Ok(self.ensure_z_index(entry)?.total_uncomp)
        } else {
            Ok(entry.manifest_file.size)
        }
    }
}

// ---------------------------------------------------------------------------
// Per-open-file handle (exact FFileHandleWindows semantics)
// ---------------------------------------------------------------------------

/// Live read handle for a Workshop mod file, wrapped inside [`crate::origin::OriginFileHandle`].
pub struct WorkshopFileHandle {
    mod_ref: Arc<WorkshopMod>,
    entry_idx: usize,
    z_index: Option<Arc<ZIndex>>,
    file_size: u64,
    pos: u64,
    /// Last inflated 128 KiB `.z` block `(block_idx, plaintext)` so UE4's small sequential reads
    /// inside one block pay 1 inflate instead of dozens.
    cached_z_block: Option<(usize, Vec<u8>)>,
    overlay_served: Arc<AtomicU64>,
    overlay_bg_bytes: Arc<AtomicU64>,
    background: bool,
}

impl WorkshopFileHandle {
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
        self.pos = new_pos as u64;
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
        self.pos = target as u64;
        true
    }

    #[inline]
    pub fn write(&mut self, _src: &[u8]) -> bool {
        false
    }

    /// Exact `FFileHandleWindows::Read` semantics: 0-byte read -> true; at/past EOF -> false;
    /// partial read copies available bytes, advances `pos`, returns false; full read returns true.
    pub fn read(&mut self, dst: &mut [u8]) -> bool {
        if dst.is_empty() {
            return true;
        }
        let available = self.file_size.saturating_sub(self.pos) as usize;
        if available == 0 {
            return false;
        }
        let copy_len = dst.len().min(available);
        let ok = if let Some(ref z_idx) = self.z_index {
            self.read_z_into(Arc::clone(z_idx), &mut dst[..copy_len]).is_ok()
        } else {
            let entry = &self.mod_ref.entries[self.entry_idx];
            match self.mod_ref.read_raw_range(entry, self.pos, copy_len as u64) {
                Ok(raw) if raw.len() == copy_len => {
                    dst[..copy_len].copy_from_slice(&raw);
                    true
                }
                _ => false,
            }
        };
        if !ok {
            return false;
        }
        self.pos += copy_len as u64;
        if self.background {
            self.overlay_bg_bytes.fetch_add(copy_len as u64, Ordering::Relaxed);
        } else {
            self.overlay_served.fetch_add(copy_len as u64, Ordering::Relaxed);
        }
        copy_len == dst.len()
    }

    fn read_z_into(&mut self, z_idx: Arc<ZIndex>, dst: &mut [u8]) -> io::Result<()> {
        let start = self.pos;
        let end = start + dst.len() as u64;
        let first_idx = z_idx.blocks.partition_point(|b| b.uncomp_end() <= start);
        let last_idx = z_idx.blocks.partition_point(|b| b.uncomp_offset < end);
        if first_idx >= last_idx {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "no .z blocks for range"));
        }

        // Fast path: entire read falls inside our handle's already-inflated 128 KiB block.
        if first_idx + 1 == last_idx {
            if let Some((cached_i, ref plain)) = self.cached_z_block {
                if cached_i == first_idx {
                    let b = &z_idx.blocks[first_idx];
                    let lo = (start - b.uncomp_offset) as usize;
                    dst.copy_from_slice(&plain[lo..lo + dst.len()]);
                    return Ok(());
                }
            }
        }

        // Fetch compressed bytes for all needed blocks in one parallel SteamPipe chunk span.
        let blocks = &z_idx.blocks[first_idx..last_idx];
        let comp_start = blocks.first().unwrap().comp_offset;
        let comp_end = blocks.last().unwrap().comp_end();
        let entry = &self.mod_ref.entries[self.entry_idx];
        let comp_buf = self
            .mod_ref
            .read_raw_range(entry, comp_start, comp_end - comp_start)?;

        let mut written = 0usize;
        for (rel_i, b) in blocks.iter().enumerate() {
            let abs_i = first_idx + rel_i;
            let plain = if self.cached_z_block.as_ref().is_some_and(|(ci, _)| *ci == abs_i) {
                self.cached_z_block.as_ref().unwrap().1.as_slice()
            } else {
                let c_lo = (b.comp_offset - comp_start) as usize;
                let c_hi = c_lo + b.comp_len as usize;
                let inflated = inflate_zlib(&comp_buf[c_lo..c_hi], b.uncomp_len as usize)
                    .map_err(|e| {
                        io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!(
                                "workshop mod {} {} .z block {abs_i}: {e}",
                                self.mod_ref.mod_id, entry.rel_path
                            ),
                        )
                    })?;
                self.cached_z_block = Some((abs_i, inflated));
                self.cached_z_block.as_ref().unwrap().1.as_slice()
            };
            let req_at = start + written as u64;
            let in_lo = (req_at - b.uncomp_offset) as usize;
            let take = (dst.len() - written).min(plain.len() - in_lo);
            dst[written..written + take].copy_from_slice(&plain[in_lo..in_lo + take]);
            written += take;
        }
        if written != dst.len() {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "short .z read"));
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Dynamic WorkshopOverlay mounted alongside OriginClient
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WorkshopOverlayStats {
    pub mounted_mods: usize,
    pub virtual_files: usize,
    pub files_opened: u64,
    pub raw_bytes_served: u64,
    pub background_bytes: u64,
    pub network_bytes: u64,
    pub chunk_gets: u64,
    pub chunk_failures: u64,
    pub memo_hits: u64,
    pub memo_misses: u64,
    pub single_flight_waits: u64,
}

#[derive(Default)]
struct OverlayState {
    mods: HashMap<u64, Arc<WorkshopMod>>,
    file_to_mod: HashMap<String, (u64, usize)>,
    dirs: HashSet<String>,
    dir_children: HashMap<String, Vec<DirChild>>,
}

impl OverlayState {
    fn rebuild_indexes(&mut self) {
        self.file_to_mod.clear();
        self.dirs.clear();
        self.dir_children.clear();
        let mut dir_sets: HashMap<String, HashMap<String, DirChild>> = HashMap::new();
        for (&mod_id, m) in &self.mods {
            for (idx, e) in m.entries.iter().enumerate() {
                self.file_to_mod.insert(e.lower_path.clone(), (mod_id, idx));
            }
            for d in &m.dirs {
                self.dirs.insert(d.clone());
            }
            for (d, children) in &m.dir_children {
                let slot = dir_sets.entry(d.clone()).or_default();
                for c in children {
                    slot.entry(c.lower_name.clone()).or_insert_with(|| c.clone());
                }
            }
        }
        self.dir_children = dir_sets
            .into_iter()
            .map(|(k, map)| {
                let mut v: Vec<DirChild> = map.into_values().collect();
                v.sort_by(|a, b| a.lower_name.cmp(&b.lower_name));
                (k, v)
            })
            .collect();
    }
}

/// Thread-safe dynamic Workshop mod overlay attached to [`crate::origin::OriginClient`].
pub struct WorkshopOverlay {
    has_mods: AtomicBool,
    state: RwLock<OverlayState>,
    files_opened: AtomicU64,
    raw_bytes_served: Arc<AtomicU64>,
    background_bytes: Arc<AtomicU64>,
    last_opened: Mutex<Option<String>>,
}

impl Default for WorkshopOverlay {
    fn default() -> Self {
        Self::new()
    }
}

impl WorkshopOverlay {
    pub fn new() -> Self {
        Self {
            has_mods: AtomicBool::new(false),
            state: RwLock::new(OverlayState::default()),
            files_opened: AtomicU64::new(0),
            raw_bytes_served: Arc::new(AtomicU64::new(0)),
            background_bytes: Arc::new(AtomicU64::new(0)),
            last_opened: Mutex::new(None),
        }
    }

    #[inline]
    fn maybe_workshop_path(&self, lower_norm: &str) -> bool {
        self.has_mods.load(Ordering::Relaxed)
            && (lower_norm.starts_with(MODS_PREFIX)
                || lower_norm == "shootergame"
                || lower_norm == "shootergame/content")
    }

    pub fn mount(&self, m: Arc<WorkshopMod>) {
        if let Ok(mut st) = self.state.write() {
            st.mods.insert(m.mod_id, m);
            st.rebuild_indexes();
            self.has_mods.store(!st.mods.is_empty(), Ordering::Release);
        }
    }

    pub fn unmount(&self, mod_id: u64) {
        if let Ok(mut st) = self.state.write() {
            if st.mods.remove(&mod_id).is_some() {
                st.rebuild_indexes();
                self.has_mods.store(!st.mods.is_empty(), Ordering::Release);
            }
        }
    }

    pub fn is_mounted(&self, mod_id: u64) -> bool {
        if !self.has_mods.load(Ordering::Relaxed) {
            return false;
        }
        self.state.read().is_ok_and(|st| st.mods.contains_key(&mod_id))
    }

    pub fn file_exists(&self, lower_norm: &str) -> bool {
        if !self.maybe_workshop_path(lower_norm) {
            return false;
        }
        self.state.read().is_ok_and(|st| st.file_to_mod.contains_key(lower_norm))
    }

    pub fn dir_exists(&self, lower_norm: &str) -> bool {
        if !self.maybe_workshop_path(lower_norm) {
            return false;
        }
        self.state.read().is_ok_and(|st| st.dirs.contains(lower_norm))
    }

    /// Returns unpacked file size, lazily reading `.z` chunk 0 on first touch of a `.z` file.
    pub fn file_size(&self, lower_norm: &str) -> Option<i64> {
        if !self.maybe_workshop_path(lower_norm) {
            return None;
        }
        let (mod_ref, idx) = {
            let st = self.state.read().ok()?;
            let &(mod_id, idx) = st.file_to_mod.get(lower_norm)?;
            (Arc::clone(st.mods.get(&mod_id)?), idx)
        };
        let entry = &mod_ref.entries[idx];
        mod_ref.resolve_size(entry).ok().map(|sz| sz as i64)
    }

    pub fn get_timestamp(&self, lower_norm: &str) -> Option<i64> {
        self.file_exists(lower_norm).then_some(DEFAULT_MTIME_TICKS)
    }

    pub fn list_dir(&self, lower_dir: &str) -> Option<Vec<DirChild>> {
        if !self.maybe_workshop_path(lower_dir) {
            return None;
        }
        self.state.read().ok()?.dir_children.get(lower_dir).cloned()
    }

    fn open_internal(&self, lower_norm: &str, background: bool) -> Option<WorkshopFileHandle> {
        if !self.maybe_workshop_path(lower_norm) {
            return None;
        }
        let (mod_ref, idx) = {
            let st = self.state.read().ok()?;
            let &(mod_id, idx) = st.file_to_mod.get(lower_norm)?;
            (Arc::clone(st.mods.get(&mod_id)?), idx)
        };
        let entry = &mod_ref.entries[idx];
        let (z_index, file_size) = if entry.is_z {
            let zi = mod_ref.ensure_z_index(entry).ok()?;
            let sz = zi.total_uncomp;
            (Some(zi), sz)
        } else {
            (None, entry.manifest_file.size)
        };
        if !background {
            self.files_opened.fetch_add(1, Ordering::Relaxed);
            if let Ok(mut last) = self.last_opened.try_lock() {
                *last = Some(entry.rel_path.clone());
            }
        }
        Some(WorkshopFileHandle {
            mod_ref,
            entry_idx: idx,
            z_index,
            file_size,
            pos: 0,
            cached_z_block: None,
            overlay_served: Arc::clone(&self.raw_bytes_served),
            overlay_bg_bytes: Arc::clone(&self.background_bytes),
            background,
        })
    }

    pub fn open_read(&self, lower_norm: &str) -> Option<WorkshopFileHandle> {
        self.open_internal(lower_norm, false)
    }

    pub fn open_read_background(&self, lower_norm: &str) -> Option<WorkshopFileHandle> {
        self.open_internal(lower_norm, true)
    }

    pub fn last_opened_path(&self) -> Option<String> {
        self.last_opened.try_lock().ok().and_then(|g| g.clone())
    }

    pub fn shrink_memos_for_handoff(&self) {
        if !self.has_mods.load(Ordering::Relaxed) {
            return;
        }
        if let Ok(st) = self.state.read() {
            let mut seen: HashSet<usize> = HashSet::new();
            for m in st.mods.values() {
                let ptr = Arc::as_ptr(&m.memo) as usize;
                if seen.insert(ptr) {
                    m.memo.shrink_to(HANDOFF_WORKSHOP_MEMO_BYTES);
                }
            }
        }
    }

    /// Aggregated telemetry across all mounted Workshop mods (deduplicating shared memos).
    pub fn stats(&self) -> WorkshopOverlayStats {
        let mut s = WorkshopOverlayStats {
            files_opened: self.files_opened.load(Ordering::Relaxed),
            raw_bytes_served: self.raw_bytes_served.load(Ordering::Relaxed),
            background_bytes: self.background_bytes.load(Ordering::Relaxed),
            ..Default::default()
        };
        if !self.has_mods.load(Ordering::Relaxed) {
            return s;
        }
        if let Ok(st) = self.state.read() {
            s.mounted_mods = st.mods.len();
            s.virtual_files = st.file_to_mod.len();
            let mut seen: HashSet<usize> = HashSet::new();
            for m in st.mods.values() {
                let ptr = Arc::as_ptr(&m.memo) as usize;
                if seen.insert(ptr) {
                    s.network_bytes += m.memo.network_bytes.load(Ordering::Relaxed);
                    s.chunk_gets += m.memo.chunk_gets.load(Ordering::Relaxed);
                    s.chunk_failures += m.memo.chunk_failures.load(Ordering::Relaxed);
                    s.memo_hits += m.memo.memo_hits.load(Ordering::Relaxed);
                    s.memo_misses += m.memo.memo_misses.load(Ordering::Relaxed);
                    s.single_flight_waits += m.memo.single_flight_waits.load(Ordering::Relaxed);
                }
            }
        }
        s
    }
}
