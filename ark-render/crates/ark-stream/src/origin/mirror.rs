//! What the game loads is the game (Jon, Dec 14 2026): every block the game reads is written
//! unpacked into the Tiny folder as it loads, never parked in a packed cache.
//!
//! A file the game has read in part lives as `<real path>.arkpart`: a sparse file of the real
//! size with each read 64 KiB block at its real offset, plus `<real path>.arkpart.ranges`, the
//! map of which blocks are there. A read checks the map first and only fetches the blocks that
//! are missing, then writes them into the same file. Once every block is there the part file
//! is renamed to the real path and the map deleted; from then on UE4 opens it as a plain local
//! file. The `.arkpart` name keeps a part file out of UE4's sight (it would read the holes as
//! zeros). Each range-map word is written in place right after the block it names, so a crash
//! can only forget a block (it is fetched again), never claim a missing one.
//!
//! The packed L2 ring (`ark-stream-l2.bin`) is not written in this mode; `move_cache_into_mirror`
//! moves an older client's blocks into part files once and deletes the ring.

use super::*;
use std::sync::OnceLock;

pub const PART_SUFFIX: &str = ".arkpart";
pub const RANGES_SUFFIX: &str = ".arkpart.ranges";
const RANGES_MAGIC: &[u8; 8] = b"ARKRNG01";
/// Never fill the drive: below this much free space blocks stay in RAM only.
const MIN_FREE_BYTES: u64 = 2 << 30;

type LocalHook = Box<dyn Fn(&str) + Send + Sync>;

enum Part {
    /// Not on disk yet.
    Absent,
    /// Complete at its real path; opened read-only the first time a stream handle reads it.
    Local(Option<Arc<File>>),
    Partial(PartFile),
}

struct PartFile {
    file: Arc<File>,
    /// The range map, open for in-place word writes.
    ranges: File,
    have: Vec<u64>,
    count: u32,
    total: u32,
}

impl PartFile {
    fn has(&self, blk: u32) -> bool {
        self.have.get(blk as usize / 64).is_some_and(|w| w & (1 << (blk % 64)) != 0)
    }
}

/// Counters for logs and proofs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MirrorStats {
    pub blocks_written: u64,
    pub bytes_written: u64,
    pub files_completed: u64,
    pub blocks_served: u64,
}

pub(super) struct MirrorStore {
    root: PathBuf,
    files: Arc<Vec<OriginFileMeta>>,
    parts: HashMap<u32, Part>,
    /// Complete part files whose rename waits for an in-flight read to drop its handle.
    ready: Vec<u32>,
    write_budget: u64,
    on_local: Arc<OnceLock<LocalHook>>,
    pub(super) stats: MirrorStats,
}

fn real_path(root: &Path, meta: &OriginFileMeta) -> PathBuf {
    root.join(&meta.rel_path)
}

fn with_suffix(p: &Path, suffix: &str) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

fn blocks_of(size: u64) -> u32 {
    size.div_ceil(ORIGIN_BLOCK_SIZE as u64) as u32
}

fn words_of(size: u64) -> usize {
    (blocks_of(size) as usize).div_ceil(64)
}

fn load_ranges(path: &Path, size: u64) -> Option<(Vec<u64>, u32)> {
    let b = fs::read(path).ok()?;
    if b.len() != 16 + words_of(size) * 8 || &b[..8] != RANGES_MAGIC || u64::from_le_bytes(b[8..16].try_into().ok()?) != size {
        return None;
    }
    let have: Vec<u64> = b[16..].chunks_exact(8).map(|c| u64::from_le_bytes(c.try_into().unwrap_or_default())).collect();
    let count = have.iter().map(|w| w.count_ones()).sum();
    Some((have, count))
}

impl MirrorStore {
    pub(super) fn new(root: PathBuf, files: Arc<Vec<OriginFileMeta>>) -> Self {
        Self { root, files, parts: HashMap::new(), ready: Vec::new(), write_budget: 0, on_local: Arc::default(), stats: MirrorStats::default() }
    }

    fn part(&mut self, fid: u32) -> Option<&mut Part> {
        if !self.parts.contains_key(&fid) {
            let meta = self.files.get(fid as usize)?;
            let real = real_path(&self.root, meta);
            let state = if fs::metadata(&real).is_ok_and(|m| m.is_file() && m.len() == meta.size) {
                Part::Local(None)
            } else {
                let ranges_path = with_suffix(&real, RANGES_SUFFIX);
                let rw = |p: &Path| OpenOptions::new().read(true).write(true).open(p).ok();
                let opened = (|| {
                    let (have, count) = load_ranges(&ranges_path, meta.size)?;
                    let f = rw(&with_suffix(&real, PART_SUFFIX))?;
                    if f.metadata().ok()?.len() != meta.size {
                        return None;
                    }
                    Some(PartFile { file: Arc::new(f), ranges: rw(&ranges_path)?, have, count, total: blocks_of(meta.size) })
                })();
                opened.map_or(Part::Absent, Part::Partial)
            };
            self.parts.insert(fid, state);
        }
        self.parts.get_mut(&fid)
    }

    /// Whether block `key` is on disk (complete file or part file).
    pub(super) fn has(&mut self, key: u64) -> bool {
        let (fid, blk) = split_block_key(key);
        match self.part(fid) {
            Some(Part::Local(_)) => true,
            Some(Part::Partial(p)) => p.has(blk),
            _ => false,
        }
    }

    /// Whether `key`'s file is complete at its real path (after `has` loaded it).
    pub(super) fn complete_on_disk(&self, key: u64) -> bool {
        matches!(self.parts.get(&split_block_key(key).0), Some(Part::Local(_)))
    }

    /// `has` without touching the disk: files not looked at yet count as absent.
    pub(super) fn has_loaded(&self, key: u64) -> bool {
        let (fid, blk) = split_block_key(key);
        match self.parts.get(&fid) {
            Some(Part::Local(_)) => true,
            Some(Part::Partial(p)) => p.has(blk),
            _ => false,
        }
    }

    /// Where block `key` sits on disk: a raw slice of the real or part file.
    pub(super) fn snapshot(&mut self, key: u64) -> Option<BlockSnapshot> {
        self.retry_ready();
        let (fid, blk) = split_block_key(key);
        let meta = self.files.get(fid as usize)?;
        let (size, real) = (meta.size, real_path(&self.root, meta));
        let file = match self.part(fid)? {
            Part::Local(Some(f)) => Arc::clone(f),
            Part::Local(slot) => Arc::clone(slot.insert(Arc::new(File::open(&real).ok()?))),
            Part::Partial(p) if p.has(blk) => Arc::clone(&p.file),
            _ => return None,
        };
        let offset = blk as u64 * ORIGIN_BLOCK_SIZE as u64;
        let len = (size - offset).min(ORIGIN_BLOCK_SIZE as u64) as usize;
        self.stats.blocks_served += 1;
        Some(BlockSnapshot::Disk { file, offset, wire_len: len, raw_len: len, codec: WireCodec::Raw, was_prefetch: false })
    }

    fn room_for(&mut self, len: u64) -> bool {
        if self.write_budget < len {
            let free = fs2::available_space(&self.root).unwrap_or(0);
            self.write_budget = free.saturating_sub(MIN_FREE_BYTES).min(64 << 20);
        }
        if self.write_budget < len {
            return false;
        }
        self.write_budget -= len;
        true
    }

    /// Writes one block the game read into its file, then its word of the range map (data
    /// first, so the map never names a block that is not there). Returns false when it could
    /// not (disk low, IO error): the caller then keeps the block in RAM only.
    pub(super) fn put(&mut self, key: u64, raw: &[u8]) -> bool {
        self.retry_ready();
        let (fid, blk) = split_block_key(key);
        let Some(meta) = self.files.get(fid as usize).cloned() else { return false };
        let offset = blk as u64 * ORIGIN_BLOCK_SIZE as u64;
        if blk >= blocks_of(meta.size) || offset + raw.len() as u64 > meta.size {
            return false;
        }
        match self.part(fid) {
            Some(Part::Local(_)) => return true,
            Some(Part::Partial(p)) if p.has(blk) => return true,
            None => return false,
            _ => {}
        }
        if !self.room_for(raw.len() as u64) {
            return false;
        }
        let real = real_path(&self.root, &meta);
        if matches!(self.parts.get(&fid), Some(Part::Absent)) {
            let Some(p) = create_part(&real, meta.size) else { return false };
            self.parts.insert(fid, Part::Partial(p));
        }
        let Some(Part::Partial(p)) = self.parts.get_mut(&fid) else { return false };
        if write_at_exact(&p.file, offset, raw).is_err() {
            return false;
        }
        let w = blk as usize / 64;
        p.have[w] |= 1 << (blk % 64);
        p.count += 1;
        let _ = write_at_exact(&p.ranges, 16 + w as u64 * 8, &p.have[w].to_le_bytes());
        self.stats.blocks_written += 1;
        self.stats.bytes_written += raw.len() as u64;
        if p.count == p.total {
            self.ready.push(fid);
            self.retry_ready();
        }
        true
    }

    /// Complete part files become real files. UE4 opens a package again by name (bulk data)
    /// with read-only sharing, which Windows refuses while any write handle to the file is
    /// open (`Ar != NULL` assert in BulkData.cpp, Dec 14 2026 rig): so the write handles close
    /// before the rename, and a file a read still holds waits for the next call.
    fn retry_ready(&mut self) {
        let mut i = 0;
        while i < self.ready.len() {
            let fid = self.ready[i];
            let held = matches!(self.parts.get(&fid), Some(Part::Partial(p)) if Arc::strong_count(&p.file) > 1);
            if held {
                i += 1;
                continue;
            }
            self.ready.swap_remove(i);
            let Some(Part::Partial(p)) = self.parts.remove(&fid) else { continue };
            let Some(meta) = self.files.get(fid as usize) else { continue };
            let real = real_path(&self.root, meta);
            drop(p);
            let renamed = fs::rename(with_suffix(&real, PART_SUFFIX), &real).is_ok() || fs::metadata(&real).is_ok_and(|m| m.len() == meta.size);
            if !renamed {
                continue; // stays absent: the next read fetches and writes it again
            }
            let _ = fs::remove_file(with_suffix(&real, RANGES_SUFFIX));
            self.parts.insert(fid, Part::Local(None));
            self.stats.files_completed += 1;
            if let Some(hook) = self.on_local.get() {
                hook(&meta.lower_path);
            }
        }
    }

    /// Flush, shutdown, hot-swap: renames that waited on a read happen now. Range maps are
    /// written block by block, so there is nothing else to save.
    pub(super) fn persist(&mut self) {
        self.retry_ready();
    }
}

fn create_part(real: &Path, size: u64) -> Option<PartFile> {
    fs::create_dir_all(real.parent()?).ok()?;
    let new = |p: &Path| OpenOptions::new().read(true).write(true).create(true).truncate(true).open(p).ok();
    let f = new(&with_suffix(real, PART_SUFFIX))?;
    set_sparse(&f);
    f.set_len(size).ok()?;
    let ranges = new(&with_suffix(real, RANGES_SUFFIX))?;
    let mut head = Vec::with_capacity(16 + words_of(size) * 8);
    head.extend_from_slice(RANGES_MAGIC);
    head.extend_from_slice(&size.to_le_bytes());
    head.resize(16 + words_of(size) * 8, 0);
    write_at_exact(&ranges, 0, &head).ok()?;
    let total = blocks_of(size);
    Some(PartFile { file: Arc::new(f), ranges, have: vec![0; words_of(size)], count: 0, total })
}

/// A part file only takes the space of the blocks written into it.
fn set_sparse(file: &File) {
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        const FSCTL_SET_SPARSE: u32 = 0x0009_00c4;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn DeviceIoControl(
                h: *mut std::ffi::c_void,
                code: u32,
                inb: *const std::ffi::c_void,
                inlen: u32,
                outb: *mut std::ffi::c_void,
                outlen: u32,
                ret: *mut u32,
                ov: *mut std::ffi::c_void,
            ) -> i32;
        }
        let null = std::ptr::null_mut();
        let mut ret = 0u32;
        unsafe { DeviceIoControl(file.as_raw_handle(), FSCTL_SET_SPARSE, null, 0, null, 0, &mut ret, null) };
    }
    let _ = file;
}

impl BlockLruCache {
    pub(super) fn attach_mirror(&mut self, root: PathBuf, files: Arc<Vec<OriginFileMeta>>) {
        self.mirror = Some(MirrorStore::new(root, files));
    }

    pub(super) fn mirror_snapshot(&mut self, key: u64) -> Option<BlockSnapshot> {
        self.mirror.as_mut()?.snapshot(key)
    }

    /// Mirror mode: the block goes to its file on disk (true), never to the ring.
    pub(super) fn mirror_put(&mut self, key: u64, raw: &[u8]) -> bool {
        self.mirror.as_mut().is_some_and(|m| m.put(key, raw))
    }

    pub(super) fn persist_mirror(&mut self) {
        if let Some(m) = self.mirror.as_mut() {
            m.persist();
        }
    }
}

/// What `move_cache_into_mirror` did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MoveStats {
    pub files: u64,
    pub blocks: u64,
    /// Blocks of files already complete on disk (the old duplicate), dropped.
    pub duplicate_blocks: u64,
    pub ring_bytes_freed: u64,
}

impl OriginClient {
    /// Mirror mode only. Called with the lowercase `/` path relative to the ARK root when a
    /// file becomes complete at its real path (the payload tells its directory index).
    pub fn on_file_local(&self, hook: impl Fn(&str) + Send + Sync + 'static) {
        if let Ok(c) = self.cache.lock() {
            if let Some(m) = &c.mirror {
                let _ = m.on_local.set(Box::new(hook));
            }
        }
    }

    pub fn mirror_stats(&self) -> Option<MirrorStats> {
        self.cache.lock().ok()?.mirror.as_ref().map(|m| m.stats)
    }

    /// Mirror mode, once per launch: every block an older client left in the packed ring moves
    /// into its file (part file, or nothing when the file is already complete on disk), then
    /// the ring and its index are deleted. It works file by file under short locks, so it can
    /// run beside the game: a block not moved yet is still served from the ring, never fetched.
    /// Never call it while another payload generation still reads the ring (hot-swap).
    pub fn move_cache_into_mirror(&self) -> MoveStats {
        let mut s = MoveStats::default();
        let (ring, mut entries) = {
            let Ok(c) = self.cache.lock() else { return s };
            let (Some(_), Some(ring)) = (c.mirror.as_ref(), c.ring_file.clone()) else { return s };
            let v: Vec<(u64, u64, usize, usize, WireCodec)> = c.disk.iter().map(|(&k, e)| (k, e.offset, e.wire_len, e.raw_len, e.codec)).collect();
            (ring, v)
        };
        entries.sort_unstable_by_key(|e| e.0);
        for group in entries.chunk_by(|a, b| split_block_key(a.0).0 == split_block_key(b.0).0) {
            let first = group[0].0;
            if self.cache.lock().map(|mut c| c.mirror.as_mut().is_some_and(|m| m.has(first) && m.complete_on_disk(first))).unwrap_or(false) {
                s.duplicate_blocks += group.len() as u64;
                continue;
            }
            // Read and decode outside the lock; write under a short one.
            let decoded: Vec<(u64, Vec<u8>)> = group
                .iter()
                .filter_map(|&(k, off, wl, rl, codec)| BlockLruCache::load_disk_snapshot(&ring, off, wl, rl, codec).ok().map(|raw| (k, raw)))
                .collect();
            let Ok(mut c) = self.cache.lock() else { break };
            let mut moved = 0;
            for (key, raw) in decoded {
                if c.mirror.as_mut().is_some_and(|m| m.has(key)) {
                    s.duplicate_blocks += 1;
                } else if c.mirror_put(key, &raw) {
                    moved += 1;
                }
            }
            s.blocks += moved;
            s.files += u64::from(moved > 0);
        }
        let Ok(mut c) = self.cache.lock() else { return s };
        c.persist_mirror();
        s.ring_bytes_freed = c.measure_disk_bytes_on_fs();
        c.disk.clear();
        c.ring_order.clear();
        c.disk_bytes = 0;
        c.ring_file = None;
        c.max_disk_bytes = 0;
        drop(ring);
        if let Some(dir) = c.disk_dir.clone() {
            let _ = fs::remove_file(dir.join(L2_INDEX_FILE_NAME));
            let _ = fs::remove_file(dir.join(L2_RING_FILE_NAME));
        }
        s
    }
}

#[cfg(test)]
mod tests;
