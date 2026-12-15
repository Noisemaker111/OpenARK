//! `OriginFileHandle`: the UE4-facing read handle. `read` snapshots every overlapping
//! block under one brief cache lock, then loads/decodes disk blocks lock-free (`pread`,
//! parallel across blocks for large reads) and copies into the caller's buffer.
//! Stage times land in the client's cumulative read-stage counters.

use super::*;
use std::sync::Arc;

/// Virtual read-only file handle matching exact UE4 `FFileHandleWindows` semantics.
pub struct OriginFileHandle {
    inner: HandleInner,
}

enum HandleInner {
    Base(BaseFileHandle),
    #[cfg(windows)]
    Workshop(crate::workshop_origin::WorkshopFileHandle),
}

struct BaseFileHandle {
    client: Arc<OriginClient>,
    file_id: u32,
    file_size: u64,
    pos: u64,
    last_end_blk: Option<u32>,
    seq_streak: u32,
    /// Opened by [`OriginClient::open_read_background`]: reads stay out of the game's counters.
    background: bool,
}

impl OriginClient {
    /// Opens a file for a background reader:
    /// same bytes as [`OriginClient::open_read`], but it is not the game opening a file, so it
    /// leaves the live counters the Tiny panel shows alone (opens, newest path, `.umap` opens,
    /// bytes served) and triggers no map or sibling prefetch. Origin bytes its reads fetch are
    /// counted apart in `background_from_origin`.
    pub fn open_read_background(self: &Arc<Self>, raw_path: &str) -> Option<OriginFileHandle> {
        if let Some(meta) = self.resolve_meta(raw_path) {
            return Some(OriginFileHandle::new(self, meta, true));
        }
        #[cfg(windows)]
        {
            let norm = normalize_virtual_path(raw_path, self.base_dir.as_deref())?;
            return self.workshop.open_read_background(&norm).map(OriginFileHandle::from_workshop);
        }
        #[cfg(not(windows))]
        None
    }
}

impl OriginFileHandle {
    pub(super) fn new(client: &Arc<OriginClient>, meta: &OriginFileMeta, background: bool) -> Self {
        Self {
            inner: HandleInner::Base(BaseFileHandle {
                client: Arc::clone(client),
                file_id: meta.file_id,
                file_size: meta.size,
                pos: 0,
                last_end_blk: None,
                seq_streak: 0,
                background,
            }),
        }
    }

    #[cfg(windows)]
    pub(super) fn from_workshop(handle: crate::workshop_origin::WorkshopFileHandle) -> Self {
        Self { inner: HandleInner::Workshop(handle) }
    }

    /// True when this handle is served from the dynamic Workshop CDN overlay rather than the base catalog.
    #[inline]
    pub fn is_workshop(&self) -> bool {
        #[cfg(windows)]
        {
            matches!(self.inner, HandleInner::Workshop(_))
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    #[inline]
    pub fn tell(&self) -> i64 {
        match &self.inner {
            HandleInner::Base(h) => h.pos as i64,
            #[cfg(windows)]
            HandleInner::Workshop(h) => h.tell(),
        }
    }

    #[inline]
    pub fn size(&self) -> i64 {
        match &self.inner {
            HandleInner::Base(h) => h.file_size as i64,
            #[cfg(windows)]
            HandleInner::Workshop(h) => h.size(),
        }
    }

    #[inline]
    pub fn seek(&mut self, new_pos: i64) -> bool {
        match &mut self.inner {
            HandleInner::Base(h) => h.seek(new_pos),
            #[cfg(windows)]
            HandleInner::Workshop(h) => h.seek(new_pos),
        }
    }

    #[inline]
    pub fn seek_from_end(&mut self, rel_end: i64) -> bool {
        match &mut self.inner {
            HandleInner::Base(h) => h.seek_from_end(rel_end),
            #[cfg(windows)]
            HandleInner::Workshop(h) => h.seek_from_end(rel_end),
        }
    }

    #[inline]
    pub fn write(&mut self, src: &[u8]) -> bool {
        match &mut self.inner {
            HandleInner::Base(_) => false,
            #[cfg(windows)]
            HandleInner::Workshop(h) => h.write(src),
        }
    }

    /// Exact `FFileHandleWindows::Read` semantics:
    /// - 0-byte read returns `true`.
    /// - At/past EOF returns `false`.
    /// - Partial read copies remaining bytes, advances `pos`, and returns `false`.
    /// - Full read copies all requested bytes, advances `pos`, and returns `true`.
    pub fn read(&mut self, dst: &mut [u8]) -> bool {
        match &mut self.inner {
            HandleInner::Base(h) => h.read(dst),
            #[cfg(windows)]
            HandleInner::Workshop(h) => h.read(dst),
        }
    }
}

impl BaseFileHandle {
    #[inline]
    fn seek(&mut self, new_pos: i64) -> bool {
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
    fn seek_from_end(&mut self, rel_end: i64) -> bool {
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

    fn read(&mut self, dst: &mut [u8]) -> bool {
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

        // One snapshot pass under a brief lock: classify every overlapping block as
        // L1-hit / L2-disk / missing. Disk IO and decompression then happen with NO
        // lock held (parallel across blocks for large reads), so concurrent readers
        // never serialize behind one thread's pread+decode.
        enum Snap {
            Ram(Arc<Vec<u8>>),
            Disk { key: u64, file: Arc<File>, offset: u64, wire_len: usize, raw_len: usize, codec: WireCodec, was_prefetch: bool },
        }
        let snap_start = Instant::now();
        let mut snaps: Vec<Option<Snap>> = {
            let mut cache = self.client.cache.lock().unwrap();
            (first_blk..end_blk)
                .map(|b| {
                    let key = block_key(self.file_id, b);
                    match cache.snapshot_block(key) {
                        Some(BlockSnapshot::Ram(data)) => Some(Snap::Ram(data)),
                        Some(BlockSnapshot::Disk { file, offset, wire_len, raw_len, codec, was_prefetch }) => {
                            Some(Snap::Disk { key, file, offset, wire_len, raw_len, codec, was_prefetch })
                        }
                        None => None,
                    }
                })
                .collect()
        };
        OriginClient::add_stage_ns(&self.client.read_lock_ns, snap_start);

        if snaps.iter().any(Option::is_none) {
            let net_start = Instant::now();
            let fetched = self
                .client
                .fetch_blocks_batched(self.file_id, self.file_size, first_blk, end_blk, self.seq_streak)
                .is_ok();
            OriginClient::add_stage_ns(&self.client.read_net_ns, net_start);
            if !fetched {
                return false;
            }
            if self.background {
                // Bytes of the blocks this read had to fetch (the last block may be short).
                let blk = ORIGIN_BLOCK_SIZE as u64;
                let missing: u64 = (first_blk..end_blk)
                    .zip(&snaps)
                    .filter(|(_, s)| s.is_none())
                    .map(|(b, _)| blk.min(self.file_size.saturating_sub(b as u64 * blk)))
                    .sum();
                self.client.background_from_origin.fetch_add(missing, Ordering::Relaxed);
            }
            // Re-snapshot the missing blocks after the batched fetch (brief lock).
            let snap_start = Instant::now();
            {
                let mut cache = self.client.cache.lock().unwrap();
                for (i, slot) in snaps.iter_mut().enumerate() {
                    if slot.is_none() {
                        let key = block_key(self.file_id, first_blk + i as u32);
                        *slot = match cache.snapshot_block(key) {
                            Some(BlockSnapshot::Ram(data)) => Some(Snap::Ram(data)),
                            Some(BlockSnapshot::Disk { file, offset, wire_len, raw_len, codec, was_prefetch }) => {
                                Some(Snap::Disk { key, file, offset, wire_len, raw_len, codec, was_prefetch })
                            }
                            None => None,
                        };
                    }
                }
            }
            OriginClient::add_stage_ns(&self.client.read_lock_ns, snap_start);
        }

        // All blocks present: decode disk blocks lock-free, then copy.
        let mut decoded: Vec<Option<Arc<Vec<u8>>>> = Vec::with_capacity(snaps.len());
        let mut disk_jobs: Vec<(usize, u64, Arc<File>, u64, usize, usize, WireCodec, bool)> = Vec::new();
        for (i, snap) in snaps.into_iter().enumerate() {
            match snap {
                Some(Snap::Ram(data)) => decoded.push(Some(data)),
                Some(Snap::Disk { key, file, offset, wire_len, raw_len, codec, was_prefetch }) => {
                    decoded.push(None);
                    disk_jobs.push((i, key, file, offset, wire_len, raw_len, codec, was_prefetch));
                }
                None => decoded.push(None),
            }
        }
        if !disk_jobs.is_empty() {
            let any_compressed = disk_jobs.iter().any(|j| !matches!(j.6, WireCodec::Raw));
            let results: Vec<(usize, u64, bool, Option<Arc<Vec<u8>>>)> = if any_compressed && disk_jobs.len() >= 4 {
                // Parallel decode for compressed L2 ring blocks, capped at 8 threads so a multi-MiB
                // read never spawns hundreds of OS threads.
                let client = Arc::clone(&self.client);
                let workers = disk_jobs.len().min(8);
                let chunk_sz = disk_jobs.len().div_ceil(workers);
                std::thread::scope(|scope| {
                    let handles: Vec<_> = disk_jobs
                        .chunks(chunk_sz)
                        .map(|chunk| {
                            let client = Arc::clone(&client);
                            scope.spawn(move || {
                                chunk
                                    .iter()
                                    .map(|(idx, key, file, offset, wire_len, raw_len, codec, was_prefetch)| {
                                        let d_start = Instant::now();
                                        let out = BlockLruCache::load_disk_snapshot(file, *offset, *wire_len, *raw_len, *codec)
                                            .ok()
                                            .map(Arc::new);
                                        OriginClient::add_stage_ns(&client.read_decode_ns, d_start);
                                        (*idx, *key, *was_prefetch, out)
                                    })
                                    .collect::<Vec<_>>()
                            })
                        })
                        .collect();
                    handles.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
                })
            } else {
                // Uncompressed mirror files (`WireCodec::Raw`) and tiny reads stay on the calling
                // thread (zero thread-spawn overhead), coalescing contiguous runs on the same file
                // into one `read_at_exact` syscall.
                let mut out = Vec::with_capacity(disk_jobs.len());
                let mut i = 0;
                while i < disk_jobs.len() {
                    let (idx, key, ref file, offset, wire_len, raw_len, codec, was_prefetch) = disk_jobs[i];
                    let d_start = Instant::now();
                    if matches!(codec, WireCodec::Raw) && wire_len == raw_len {
                        let mut end = i + 1;
                        let mut total_bytes = raw_len;
                        while end < disk_jobs.len() {
                            let next = &disk_jobs[end];
                            if matches!(next.6, WireCodec::Raw)
                                && next.4 == next.5
                                && Arc::ptr_eq(file, &next.2)
                                && next.3 == offset + total_bytes as u64
                                && total_bytes + next.5 <= 4 * 1024 * 1024
                            {
                                total_bytes += next.5;
                                end += 1;
                            } else {
                                break;
                            }
                        }
                        if end - i > 1 {
                            let mut buf = vec![0u8; total_bytes];
                            if super::read_at_exact(file, offset, &mut buf).is_ok() {
                                let mut pos = 0;
                                for j in &disk_jobs[i..end] {
                                    let slice = buf[pos..pos + j.5].to_vec();
                                    pos += j.5;
                                    out.push((j.0, j.1, j.7, Some(Arc::new(slice))));
                                }
                                OriginClient::add_stage_ns(&self.client.read_decode_ns, d_start);
                                i = end;
                                continue;
                            }
                        }
                    }
                    let data = BlockLruCache::load_disk_snapshot(file, offset, wire_len, raw_len, codec)
                        .ok()
                        .map(Arc::new);
                    OriginClient::add_stage_ns(&self.client.read_decode_ns, d_start);
                    out.push((idx, key, was_prefetch, data));
                    i += 1;
                }
                out
            };
            let lock_start = Instant::now();
            {
                let mut c = self.client.cache.lock().unwrap();
                for (idx, key, was_prefetch, data) in results {
                    match data {
                        Some(arc) => {
                            c.finish_disk_hit(key, Arc::clone(&arc), was_prefetch);
                            decoded[idx] = Some(arc);
                        }
                        None => {
                            c.evict_disk_block(key);
                        }
                    }
                }
            }
            OriginClient::add_stage_ns(&self.client.read_lock_ns, lock_start);
        }
        self.finish_read(dst, copy_len, first_blk, decoded, t0)
    }

    /// Copies decoded blocks into the caller's buffer and books the read:
    /// `FFileHandleWindows::Read` semantics (full -> true, short/at-EOF -> false),
    /// position advance, counters, and per-stage copy timing.
    fn finish_read(
        &mut self,
        dst: &mut [u8],
        copy_len: usize,
        first_blk: u32,
        blocks: Vec<Option<Arc<Vec<u8>>>>,
        t0: Instant,
    ) -> bool {
        let copy_start = Instant::now();
        let mut written = 0usize;
        for (i, block) in blocks.iter().enumerate() {
            let Some(blk_bytes) = block else { continue };
            let blk_start = (first_blk as u64 + i as u64) * (ORIGIN_BLOCK_SIZE as u64);
            let req_start = self.pos + written as u64;
            let in_blk_start = (req_start - blk_start) as usize;
            let in_blk_avail = blk_bytes.len().saturating_sub(in_blk_start);
            let take = (copy_len - written).min(in_blk_avail);
            dst[written..written + take]
                .copy_from_slice(&blk_bytes[in_blk_start..in_blk_start + take]);
            written += take;
        }
        OriginClient::add_stage_ns(&self.client.read_copy_ns, copy_start);
        self.pos += written as u64;
        self.client.read_calls.fetch_add(1, Ordering::Relaxed);
        if !self.background {
            self.client.raw_bytes_served.fetch_add(written as u64, Ordering::Relaxed);
        }
        let us = t0.elapsed().as_micros() as u64;
        if let Ok(mut lat) = self.client.latencies.lock() {
            lat.record(us);
        }
        written == dst.len()
    }
}
