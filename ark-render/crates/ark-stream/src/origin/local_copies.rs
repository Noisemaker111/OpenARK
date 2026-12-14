//! One copy on disk (Stage 95, Jon Dec 14 2026). A loaded file lives either unpacked at its
//! real path in the Tiny folder or as blocks in the download cache (`ark-stream-l2.bin`),
//! never both.
//!
//! Jon's Tiny folder after one TheIsland session was 65 GiB: 38.4 GiB unpacked files plus a
//! 23.1 GiB cache that still held every block of those same files (nothing dropped them,
//! and the cache file only grows). Now:
//! - A file is unpacked only once the game has read every block of it (`on_file_complete`
//!   fires when the last handle on a fully cached file closes). The unpacker reads the cache
//!   with a no-fetch handle, so it never downloads a byte; a file the game read in part stays
//!   in the cache with only the blocks the game asked for.
//! - Once unpacked, `release_local_file` drops the file's blocks from the cache index. The
//!   next index flush writes the index first and then punches the freed byte ranges out of the
//!   cache file (NTFS sparse, `FSCTL_SET_ZERO_DATA`), so the disk space really comes back and a
//!   stale index can never point at zeroed bytes. A file with a stream handle still open waits
//!   until its last handle closes.
//! - `dedupe_local_copies` runs once per launch before the game reads anything: it drops the
//!   blocks of every file already unpacked and punches every gap between live cache entries.
//!   That is what cleans up an existing duplicate like Jon's, and any space a crash leaked.

use super::*;
use std::sync::OnceLock;

/// NTFS frees sparse space in 64 KiB units; smaller gaps are left alone.
const MIN_HOLE: u64 = 64 * 1024;
/// Runtime releases flush (and punch) once this much is queued, or on the next 5 s checkpoint.
const PUNCH_BATCH_BYTES: u64 = 256 * 1024 * 1024;

type CompleteHook = Box<dyn Fn(u32) + Send + Sync>;

/// Per-client bookkeeping: open handles per file, releases waiting on a close, the unpack hook.
#[derive(Default)]
pub(super) struct LocalCopies {
    open: Mutex<HashMap<u32, u32>>,
    pending: Mutex<HashSet<u32>>,
    on_complete: OnceLock<CompleteHook>,
}

/// What one dedupe pass or release freed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DedupeStats {
    /// Files whose cached blocks were dropped because they are unpacked on disk.
    pub files: u64,
    pub blocks: u64,
    /// Compressed bytes those blocks held in the cache file.
    pub wire_bytes: u64,
    /// Bytes handed back to the file system (holes punched).
    pub punched_bytes: u64,
    /// Cache file bytes on disk (allocated) before and after.
    pub allocated_before: u64,
    pub allocated_after: u64,
}

impl LocalCopies {
    fn opened(&self, fid: u32) {
        if let Ok(mut m) = self.open.lock() {
            *m.entry(fid).or_insert(0) += 1;
        }
    }

    /// Returns true when this was the last open handle on `fid`.
    fn closed(&self, fid: u32) -> bool {
        let Ok(mut m) = self.open.lock() else { return false };
        match m.get_mut(&fid) {
            Some(n) if *n > 1 => {
                *n -= 1;
                false
            }
            Some(_) => {
                m.remove(&fid);
                true
            }
            None => false,
        }
    }

    fn is_open(&self, fid: u32) -> bool {
        self.open.lock().map(|m| m.contains_key(&fid)).unwrap_or(true)
    }
}

impl OriginClient {
    /// Registers the hook called (on the closing thread, keep it cheap) when the game closes
    /// its last handle on a file whose every block is cached. The payload's unpacker queues
    /// the file there. First registration wins.
    pub fn on_file_complete(&self, hook: impl Fn(u32) + Send + Sync + 'static) {
        let _ = self.local.on_complete.set(Box::new(hook));
    }

    /// Catalog id of a path the client serves.
    pub fn file_id(&self, raw_path: &str) -> Option<u32> {
        self.resolve_meta(raw_path).map(|m| m.file_id)
    }

    /// Lowercase `/`-separated path relative to the ARK root (`shootergame/content/...`).
    pub fn lower_path(&self, fid: u32) -> Option<&str> {
        self.files.get(fid as usize).map(|m| m.lower_path.as_str())
    }

    /// Catalog size of `fid`.
    pub fn file_size_of(&self, fid: u32) -> Option<u64> {
        self.files.get(fid as usize).map(|m| m.size)
    }

    /// Every file with blocks in the disk cache: (file id, blocks, compressed bytes).
    pub fn cached_files(&self) -> Vec<(u32, u64, u64)> {
        let Ok(cache) = self.cache.lock() else { return Vec::new() };
        let mut per: HashMap<u32, (u64, u64)> = HashMap::new();
        for (&k, e) in &cache.disk {
            let s = per.entry(split_block_key(k).0).or_default();
            s.0 += 1;
            s.1 += e.wire_len as u64;
        }
        let mut v: Vec<(u32, u64, u64)> = per.into_iter().map(|(f, (b, w))| (f, b, w)).collect();
        v.sort_unstable();
        v
    }

    /// Whether every block of `fid` is in the cache (RAM or disk), so it can be assembled
    /// without a download. Empty files never count.
    pub fn is_fully_cached(&self, fid: u32) -> bool {
        let Some(meta) = self.files.get(fid as usize) else { return false };
        let blocks = meta.size.div_ceil(ORIGIN_BLOCK_SIZE as u64) as u32;
        let Ok(cache) = self.cache.lock() else { return false };
        blocks > 0 && (0..blocks).all(|b| cache.contains_any(block_key(fid, b)))
    }

    /// A background handle that only reads cached blocks: a read touching a block that is not
    /// cached fails instead of downloading it. The unpacker uses it.
    pub fn open_read_cached(self: &Arc<Self>, raw_path: &str) -> Option<OriginFileHandle> {
        let mut fh = self.open_read_background(raw_path)?;
        fh.no_fetch = true;
        Some(fh)
    }

    pub(super) fn handle_opened(&self, fid: u32) {
        self.local.opened(fid);
    }

    /// Last-close work: a release waiting on this file runs now; a game handle closing on a
    /// fully cached file tells the unpacker.
    pub(super) fn handle_closed(&self, fid: u32, background: bool) {
        if !self.local.closed(fid) {
            return;
        }
        let waiting = self.local.pending.lock().is_ok_and(|mut p| p.remove(&fid));
        if waiting {
            self.release_now(&[fid], false);
            return;
        }
        if background {
            return;
        }
        if let Some(hook) = self.local.on_complete.get() {
            if self.is_fully_cached(fid) {
                hook(fid);
            }
        }
    }

    /// `fid` now lives unpacked on disk: drop its cached blocks (or, while a stream handle on
    /// it is still open, as soon as the last one closes). Returns the blocks dropped now.
    pub fn release_local_file(&self, fid: u32) -> u64 {
        if self.local.is_open(fid) {
            if let Ok(mut p) = self.local.pending.lock() {
                p.insert(fid);
            }
            // Closed between the check and the insert: nobody else will run it.
            if self.local.is_open(fid) || !self.local.pending.lock().is_ok_and(|mut p| p.remove(&fid)) {
                return 0;
            }
        }
        self.release_now(&[fid], false).blocks
    }

    fn release_now(&self, fids: &[u32], flush_now: bool) -> DedupeStats {
        let Ok(mut cache) = self.cache.lock() else { return DedupeStats::default() };
        let mut stats = DedupeStats::default();
        for &fid in fids {
            let Some(meta) = self.files.get(fid as usize) else { continue };
            let blocks = meta.size.div_ceil(ORIGIN_BLOCK_SIZE as u64) as u32;
            let (n, bytes) = cache.forget_file(fid, blocks);
            if n > 0 {
                stats.files += 1;
                stats.blocks += n;
                stats.wire_bytes += bytes;
            }
        }
        if flush_now || cache.queued_hole_bytes() >= PUNCH_BATCH_BYTES {
            let _ = cache.flush_index();
        }
        stats
    }

    /// Once per launch, before the game reads: drops the cached blocks of every file that is
    /// already unpacked under `tiny_root` (same size as the catalog says), then punches every
    /// gap between live cache entries. Never call it while another process generation still
    /// reads this cache (hot-swap): its index would point at freed bytes.
    pub fn dedupe_local_copies(&self, tiny_root: &Path) -> DedupeStats {
        let (cached, before) = match self.cache.lock() {
            Ok(c) => (c.cached_file_ids(), c.measure_disk_bytes_on_fs()),
            Err(_) => return DedupeStats::default(),
        };
        let unpacked: Vec<u32> = cached
            .into_iter()
            .filter(|&fid| {
                let Some(meta) = self.files.get(fid as usize) else { return false };
                fs::metadata(tiny_root.join(&meta.rel_path)).is_ok_and(|m| m.is_file() && m.len() == meta.size)
            })
            .collect();
        let mut stats = self.release_now(&unpacked, true);
        if let Ok(mut c) = self.cache.lock() {
            stats.punched_bytes += c.punch_all_gaps();
            stats.allocated_after = c.measure_disk_bytes_on_fs();
        }
        stats.allocated_before = before;
        stats
    }
}

impl Drop for OriginFileHandle {
    fn drop(&mut self) {
        self.client.handle_closed(self.file_id, self.background);
    }
}

impl BlockLruCache {
    pub fn contains_any(&self, key: u64) -> bool {
        self.ram.contains_key(&key) || self.disk.contains_key(&key)
    }

    /// Bytes the cache file takes on disk (allocated; punched holes do not count).
    pub fn measure_disk_bytes_on_fs(&self) -> u64 {
        let Some(ref dir) = self.disk_dir else { return 0 };
        allocated_bytes(&dir.join(L2_RING_FILE_NAME))
    }

    /// Distinct file ids with at least one block in the disk cache.
    fn cached_file_ids(&self) -> Vec<u32> {
        let mut ids: Vec<u32> = self.disk.keys().map(|&k| split_block_key(k).0).collect();
        ids.sort_unstable();
        ids.dedup();
        ids
    }

    /// Drops every block of `fid` from RAM and the disk index; the disk ranges are queued to be
    /// punched after the next index flush. Returns (blocks, wire bytes) dropped from disk.
    fn forget_file(&mut self, fid: u32, blocks: u32) -> (u64, u64) {
        let (mut n, mut bytes) = (0u64, 0u64);
        for b in 0..blocks {
            let key = block_key(fid, b);
            if let Some(r) = self.ram.remove(&key) {
                self.ram_bytes = self.ram_bytes.saturating_sub(r.data.len());
            }
            if let Some(e) = self.disk.remove(&key) {
                self.disk_bytes = self.disk_bytes.saturating_sub(e.wire_len);
                self.dirty_writes += 1;
                if self.max_disk_bytes == KEEP_DOWNLOADS_BYTES {
                    self.holes.push((e.offset, e.wire_len as u64));
                }
                n += 1;
                bytes += e.wire_len as u64;
            }
        }
        (n, bytes)
    }

    fn queued_hole_bytes(&self) -> u64 {
        self.holes.iter().map(|&(_, len)| len).sum()
    }

    /// Called by `flush_index` right after the new index is in place: frees the queued ranges.
    /// Only a keep-downloads cache punches (a bounded ring reuses its space by wrapping).
    pub(super) fn punch_released(&mut self) -> u64 {
        let mut ranges = std::mem::take(&mut self.holes);
        if ranges.is_empty() || self.max_disk_bytes != KEEP_DOWNLOADS_BYTES {
            return 0;
        }
        let Some(file) = self.ring_file.clone() else { return 0 };
        ranges.sort_unstable();
        let mut merged: Vec<(u64, u64)> = Vec::with_capacity(ranges.len());
        for (off, len) in ranges {
            match merged.last_mut() {
                Some((s, l)) if *s + *l == off => *l += len,
                _ => merged.push((off, len)),
            }
        }
        // NTFS keeps clusters that still have dirty cached pages: write them out first, or a
        // freshly downloaded file's space only comes back at the next launch's gap pass.
        let _ = file.sync_data();
        merged.into_iter().filter(|&(_, len)| len >= MIN_HOLE).map(|(off, len)| punch_hole(&file, off, len)).sum()
    }

    /// Punches every gap of at least `MIN_HOLE` between live entries (and after the last one),
    /// so space a crash leaked or an older client left behind comes back. Index is flushed by
    /// the caller first; gaps hold no live block by construction.
    fn punch_all_gaps(&mut self) -> u64 {
        // Unflushed drops: the index on disk may still point into a gap.
        if self.max_disk_bytes != KEEP_DOWNLOADS_BYTES || self.dirty_writes != 0 {
            return 0;
        }
        let Some(file) = self.ring_file.clone() else { return 0 };
        let Ok(len) = file.metadata().map(|m| m.len()) else { return 0 };
        let mut live: Vec<(u64, u64)> = self.disk.values().map(|e| (e.offset, e.offset + e.wire_len as u64)).collect();
        live.sort_unstable();
        let mut punched = 0u64;
        let mut cursor = 0u64;
        for (start, end) in live.into_iter().chain(std::iter::once((len, len))) {
            if start > cursor && start - cursor >= MIN_HOLE {
                punched += punch_hole(&file, cursor, start - cursor);
            }
            cursor = cursor.max(end);
        }
        punched
    }
}

/// Bytes actually allocated on disk for `path` (a sparse file counts only its data).
pub(super) fn allocated_bytes(path: &Path) -> u64 {
    let logical = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetCompressedFileSizeW(name: *const u16, high: *mut u32) -> u32;
        }
        let w: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        let mut high = 0u32;
        let low = unsafe { GetCompressedFileSizeW(w.as_ptr(), &mut high) };
        if low != u32::MAX || high != 0 {
            return ((high as u64) << 32 | low as u64).min(logical);
        }
    }
    logical
}

/// Marks the file sparse and frees `[off, off + len)`. Returns the bytes asked to free (0 on
/// failure or on a platform without hole punching; the bytes then just stay allocated).
fn punch_hole(file: &File, off: u64, len: u64) -> u64 {
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        const FSCTL_SET_SPARSE: u32 = 0x0009_00c4;
        const FSCTL_SET_ZERO_DATA: u32 = 0x0009_80c8;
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
        let h = file.as_raw_handle();
        let mut ret = 0u32;
        let null = std::ptr::null_mut();
        let zero = [off as i64, (off + len) as i64];
        let ok = unsafe {
            DeviceIoControl(h, FSCTL_SET_SPARSE, null, 0, null, 0, &mut ret, null) != 0
                && DeviceIoControl(h, FSCTL_SET_ZERO_DATA, zero.as_ptr().cast(), 16, null, 0, &mut ret, null) != 0
        };
        if ok {
            return len;
        }
    }
    let _ = (file, off);
    0
}

#[cfg(test)]
mod tests;
