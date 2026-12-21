//! Hot-swap handoff: an `OriginClient` whose payload generation is going away while UE4 still
//! holds its `OriginFileHandle`s (linkers and the async IO thread keep package handles open
//! across a payload swap).
//!
//! `shutdown()` fails every later cache miss with `Interrupted`; UE4's async loader then
//! serializes a precache buffer that was never filled ("Bad name index", LinkerLoad.cpp:3921,
//! Tiny Dec 13 2026). `drain_for_handoff()` instead keeps demand reads working for as long as any
//! handle lives, and hands the shared disk cache to the next generation's client:
//! - background prefetch stops (queue closed; the worker exits after its current task);
//! - the L2 files (`ark-stream-l2.bin` / `.idx`) get one final index write and are then never
//!   written again by this client, so the new client is their only writer;
//! - L2 reads stay on only when they cannot go stale: keep-downloads mode (the new client only
//!   appends past the end) and the final index is on disk (so the new client reloads it instead
//!   of truncating the file). Otherwise misses come from the origin;
//! - L1 RAM shrinks to [`HANDOFF_RAM_BYTES`] so each swap doesn't pin the full L1 budget.
//!
//! The drain runs on the game thread between frames, so it does no slow work there:
//! - the prefetch worker is never joined (it can sit in a chunk GET for seconds);
//! - an index nothing changed since it was restored or flushed is not rewritten;
//! - a changed index (~20 MiB on Tiny, ~130 ms) is written by a background thread. The game
//!   thread only creates [`L2_HANDOFF_FILE_NAME`]; the thread fills it and renames it over the
//!   index. The successor's `BlockLruCache` open waits while that file exists
//!   ([`wait_for_handoff_index`]), so it always loads the final index. If the write fails, this
//!   client drops its L2 reads before removing the file: the successor may then start a new
//!   ring, which must never be read as the old one.

use super::{BlockLruCache, KEEP_DOWNLOADS_BYTES, L2_INDEX_FILE_NAME, OriginClient};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// L1 budget for a drained client (old handles still reading after a swap).
pub const HANDOFF_RAM_BYTES: usize = 32 * 1024 * 1024;
/// The final index of a drained client while a background thread writes it.
pub const L2_HANDOFF_FILE_NAME: &str = "ark-stream-l2.idx.handoff";
/// Longest a successor waits for the predecessor's final index.
const HANDOFF_INDEX_WAIT: Duration = Duration::from_secs(5);
/// A handoff file older than this is a leftover from a crash, not a write in progress.
const HANDOFF_FILE_STALE: Duration = Duration::from_secs(60);

impl OriginClient {
    /// Closes the prefetch queue and drops queued work; the worker exits after its current task.
    fn signal_prefetch_stop(&self) {
        let (lock, cvar) = &*self.prefetch_q;
        if let Ok(mut g) = lock.lock() {
            g.1 = true;
            g.0.clear();
        }
        cvar.notify_all();
    }

    /// Stops the background prefetch worker and waits for it to exit (idempotent).
    pub(super) fn stop_prefetch(&self) {
        self.signal_prefetch_stop();
        if let Ok(mut w) = self.prefetch_worker.lock() {
            if let Some(h) = w.take() {
                let _ = h.join();
            }
        }
    }

    /// Hands this client's disk cache to a successor while live handles keep reading (see module
    /// docs). Returns whether L2 reads stay on. Never sets the shutdown flag. Never blocks on the
    /// network or a full index write.
    pub fn drain_for_handoff(&self) -> bool {
        self.signal_prefetch_stop();
        if let Ok(mut w) = self.prefetch_worker.lock() {
            drop(w.take()); // detach: anything it fetches after the freeze stays in RAM
        }
        #[cfg(windows)]
        self.workshop.shrink_memos_for_handoff();
        let Ok((keep_l2, job)) = self.cache.lock().map(|mut c| c.freeze_for_handoff(HANDOFF_RAM_BYTES)) else {
            return false;
        };
        if let Some(job) = job {
            job.spawn(Arc::clone(&self.cache));
        }
        keep_l2
    }

    /// Whether `shutdown()` ran (reads that miss the cache fail).
    pub fn is_shut_down(&self) -> bool {
        self.shutdown_flag.load(Ordering::Acquire)
    }
}

/// The final index write of a drained cache, run off the game thread.
pub(super) struct HandoffIndexWrite {
    dir: PathBuf,
    file: File,
    cap: usize,
}

impl HandoffIndexWrite {
    pub(super) fn spawn(self, cache: Arc<Mutex<BlockLruCache>>) {
        let job = Arc::new(Mutex::new(Some((self, cache))));
        let job2 = Arc::clone(&job);
        let spawned = std::thread::Builder::new().name("ark-stream-l2-handoff".into()).spawn(move || {
            if let Some((w, c)) = job2.lock().ok().and_then(|mut g| g.take()) {
                w.run(&c);
            }
        });
        if spawned.is_err() {
            if let Some((w, c)) = job.lock().ok().and_then(|mut g| g.take()) {
                w.run(&c);
            }
        }
    }

    fn run(self, cache: &Mutex<BlockLruCache>) {
        let Self { dir, mut file, cap } = self;
        let handoff = dir.join(L2_HANDOFF_FILE_NAME);
        let bytes = cache.lock().ok().and_then(|c| c.index_bytes(cap).ok().flatten());
        let written = bytes.is_some_and(|b| file.write_all(&b).and_then(|()| file.flush()).is_ok());
        drop(file); // Windows renames only closed files
        if written && fs::rename(&handoff, dir.join(L2_INDEX_FILE_NAME)).is_ok() {
            return;
        }
        if let Ok(mut c) = cache.lock() {
            c.drop_l2_reads();
        }
        let _ = fs::remove_file(&handoff);
    }
}

/// Waits (bounded) while a hot-swapped predecessor's final index is being written in `dir`.
pub(super) fn wait_for_handoff_index(dir: &Path) {
    let p = dir.join(L2_HANDOFF_FILE_NAME);
    let t0 = Instant::now();
    while t0.elapsed() < HANDOFF_INDEX_WAIT {
        let in_progress = fs::metadata(&p)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age < HANDOFF_FILE_STALE);
        if !in_progress {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

impl BlockLruCache {
    /// Read-only L2 (or none) and a smaller L1, plus the final index write when one is needed
    /// (see module docs). Returns whether L2 reads stay on.
    pub(super) fn freeze_for_handoff(&mut self, ram_cap: usize) -> (bool, Option<HandoffIndexWrite>) {
        let mut job = None;
        let keep_l2 = self.max_disk_bytes == KEEP_DOWNLOADS_BYTES && self.ring_file.is_some() && {
            let dir = self.disk_dir.clone();
            let on_disk = dir.as_ref().is_some_and(|d| d.join(L2_INDEX_FILE_NAME).is_file());
            if self.dirty_writes == 0 && on_disk {
                true // the index on disk holds exactly these entries
            } else if let Some((dir, file)) =
                dir.and_then(|d| File::create(d.join(L2_HANDOFF_FILE_NAME)).ok().map(|f| (d, f)))
            {
                job = Some(HandoffIndexWrite { dir, file, cap: self.max_disk_bytes });
                true
            } else {
                self.flush_index().is_ok()
            }
        };
        // `insert_disk` returns early on a zero cap; `flush_index` and `Drop` need `disk_dir`.
        self.max_disk_bytes = 0;
        self.disk_dir = None;
        self.dirty_writes = 0;
        if !keep_l2 {
            self.drop_l2_reads();
        }
        self.max_ram_bytes = ram_cap.max(4 * 1024 * 1024);
        while self.ram_bytes > self.max_ram_bytes && self.evict_ram_one() {}
        (keep_l2, job)
    }

    /// Stops reading the shared ring file (misses then come from the origin).
    fn drop_l2_reads(&mut self) {
        self.disk.clear();
        self.ring_order.clear();
        self.disk_bytes = 0;
        self.ring_file = None;
    }
}

#[cfg(test)]
mod tests {
    use super::super::*;
    use super::{wait_for_handoff_index, HANDOFF_RAM_BYTES, L2_HANDOFF_FILE_NAME};

    /// In-memory origin: one file of deterministic bytes; counts reads.
    struct MemSource {
        data: Vec<u8>,
        reads: AtomicU64,
    }

    impl OriginSource for MemSource {
        fn files(&self) -> Vec<OriginFileMeta> {
            vec![OriginFileMeta {
                file_id: 0,
                rel_path: "ShooterGame/Content/Big.uasset".into(),
                lower_path: "shootergame/content/big.uasset".into(),
                size: self.data.len() as u64,
                mtime_ticks: UE4_UNIX_EPOCH_TICKS + 1,
                world_xy: None,
            }]
        }
        fn fingerprint(&self) -> u64 {
            0x5eed
        }
        fn read(&self, _file_id: u32, offset: u64, len: u64) -> io::Result<Vec<u8>> {
            self.reads.fetch_add(1, Ordering::Relaxed);
            let s = offset as usize;
            Ok(self.data[s..s + len as usize].to_vec())
        }
    }

    fn connect(src: &Arc<MemSource>, cache_dir: &Path) -> Arc<OriginClient> {
        OriginClient::connect(OriginClientConfig {
            disk_cache_dir: Some(cache_dir.to_path_buf()),
            max_ram_bytes: 64 * 1024 * 1024,
            read_ahead_blocks: 0,
            enable_bg_prefetch: false,
            source: Some(Arc::clone(src) as Arc<dyn OriginSource>),
            ..Default::default()
        })
        .unwrap()
    }

    fn fixture(tag: &str) -> (Arc<MemSource>, PathBuf) {
        let dir = std::env::temp_dir().join(format!("ark-handoff-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let data: Vec<u8> = (0..8 * ORIGIN_BLOCK_SIZE).map(|i| (i.wrapping_mul(31) ^ (i >> 9)) as u8).collect();
        (Arc::new(MemSource { data, reads: AtomicU64::new(0) }), dir)
    }

    fn read_at(h: &mut OriginFileHandle, off: usize, len: usize) -> Option<Vec<u8>> {
        let mut buf = vec![0xAAu8; len];
        (h.seek(off as i64) && h.read(&mut buf)).then_some(buf)
    }

    /// The Dec 13 crash: a handle UE4 opened before the swap reads an uncached block after the
    /// payload deactivated. `shutdown()` (old deactivate) fails that read; a drained client
    /// serves the exact bytes.
    #[test]
    fn handle_held_across_swap_reads_uncached_blocks_after_drain_not_after_shutdown() {
        let blk = ORIGIN_BLOCK_SIZE;
        {
            let (src, dir) = fixture("shut");
            let old = connect(&src, &dir);
            let mut h = old.open_read("ShooterGame/Content/Big.uasset").unwrap();
            assert_eq!(read_at(&mut h, 0, blk).as_deref(), Some(&src.data[..blk]));
            old.shutdown();
            assert!(old.is_shut_down());
            assert_eq!(read_at(&mut h, 5 * blk, 100), None, "old deactivate: uncached read fails");
            drop((h, old));
            let _ = fs::remove_dir_all(&dir);
        }

        let (src, dir) = fixture("drain");
        let old = connect(&src, &dir);
        let mut h = old.open_read("ShooterGame/Content/Big.uasset").unwrap();
        assert_eq!(read_at(&mut h, 0, blk).as_deref(), Some(&src.data[..blk]));
        assert!(old.drain_for_handoff(), "keep-downloads + clean flush keeps L2 reads");
        assert!(!old.is_shut_down());
        let off = 5 * blk + 17;
        assert_eq!(read_at(&mut h, off, 2 * blk).as_deref(), Some(&src.data[off..off + 2 * blk]));
        // Cached before the drain: still served without a new origin read.
        let before = src.reads.load(Ordering::Relaxed);
        assert_eq!(read_at(&mut h, 0, blk).as_deref(), Some(&src.data[..blk]));
        assert_eq!(src.reads.load(Ordering::Relaxed), before);
        drop((h, old));
        let _ = fs::remove_dir_all(&dir);
    }

    /// After the drain the next generation's client is the only writer of the shared L2 files:
    /// the drained client's new blocks stay in RAM, and the index on disk is the one it flushed.
    #[test]
    fn drained_client_never_writes_shared_l2_and_successor_reloads_its_index() {
        let (src, dir) = fixture("l2");
        let blk = ORIGIN_BLOCK_SIZE;
        let old = connect(&src, &dir);
        let mut h = old.open_read("ShooterGame/Content/Big.uasset").unwrap();
        assert!(read_at(&mut h, 0, 2 * blk).is_some());
        assert!(old.drain_for_handoff());
        wait_for_handoff_index(&dir);
        assert!(!dir.join(L2_HANDOFF_FILE_NAME).exists(), "final index written off the game thread");

        let bin = dir.join(L2_RING_FILE_NAME);
        let idx = dir.join(L2_INDEX_FILE_NAME);
        let (bin_len, idx_bytes) = (fs::metadata(&bin).unwrap().len(), fs::read(&idx).unwrap());

        let new = connect(&src, &dir);
        assert_eq!(new.metrics().l2_restored_blocks, 2, "successor reloads the drained index");
        let mut h2 = new.open_read("ShooterGame/Content/Big.uasset").unwrap();
        assert_eq!(read_at(&mut h2, 6 * blk, blk).as_deref(), Some(&src.data[6 * blk..7 * blk]));

        // Old handle reads more (new blocks) and its client drops: neither touches the L2 files.
        let new_len = fs::metadata(&bin).unwrap().len();
        assert!(new_len > bin_len, "successor appends");
        assert_eq!(read_at(&mut h, 3 * blk, blk).as_deref(), Some(&src.data[3 * blk..4 * blk]));
        // Old L2 entries (offsets below the successor's appends) still read back exactly.
        assert_eq!(read_at(&mut h, blk, blk).as_deref(), Some(&src.data[blk..2 * blk]));
        drop(h);
        old.shutdown();
        drop(old);
        assert_eq!(fs::metadata(&bin).unwrap().len(), new_len);
        assert_eq!(fs::read(&idx).unwrap(), idx_bytes, "only the successor may rewrite the index");
        drop((h2, new));
        let _ = fs::remove_dir_all(&dir);
    }

    /// Origin whose reads block until released: a prefetch worker stuck mid fetch.
    struct GatedSource {
        inner: MemSource,
        gate: Mutex<bool>,
        cv: Condvar,
        entered: AtomicU64,
    }

    impl OriginSource for GatedSource {
        fn files(&self) -> Vec<OriginFileMeta> {
            self.inner.files()
        }
        fn fingerprint(&self) -> u64 {
            self.inner.fingerprint()
        }
        fn read(&self, file_id: u32, offset: u64, len: u64) -> io::Result<Vec<u8>> {
            self.entered.fetch_add(1, Ordering::SeqCst);
            let mut open = self.gate.lock().unwrap();
            while !*open {
                open = self.cv.wait(open).unwrap();
            }
            drop(open);
            self.inner.read(file_id, offset, len)
        }
    }

    /// The game thread hands off between frames: a prefetch worker stuck in a network fetch
    /// must not hold it, and what the worker fetches after the freeze never reaches L2.
    #[test]
    fn drain_never_waits_for_a_busy_prefetch_worker_and_it_never_writes_l2_after() {
        let (mem, dir) = fixture("busy");
        let mem = Arc::try_unwrap(mem).ok().unwrap();
        let src = Arc::new(GatedSource { inner: mem, gate: Mutex::new(false), cv: Condvar::new(), entered: AtomicU64::new(0) });
        let old = OriginClient::connect(OriginClientConfig {
            disk_cache_dir: Some(dir.clone()),
            max_ram_bytes: 64 * 1024 * 1024,
            read_ahead_blocks: 0,
            enable_bg_prefetch: true,
            source: Some(Arc::clone(&src) as Arc<dyn OriginSource>),
            ..Default::default()
        })
        .unwrap();
        old.enqueue_prefetch_blocks(vec![(0, 3)]);
        let t = Instant::now();
        while src.entered.load(Ordering::SeqCst) == 0 {
            assert!(t.elapsed() < Duration::from_secs(10), "worker never started its fetch");
            thread::sleep(Duration::from_millis(2));
        }
        let bin = dir.join(L2_RING_FILE_NAME);
        let bin_len = fs::metadata(&bin).unwrap().len();

        let t = Instant::now();
        assert!(old.drain_for_handoff());
        assert!(t.elapsed() < Duration::from_millis(500), "drain waited on the worker: {:?}", t.elapsed());

        *src.gate.lock().unwrap() = true;
        src.cv.notify_all();
        let t = Instant::now();
        while !old.cache.lock().unwrap().contains_any(block_key(0, 3)) {
            assert!(t.elapsed() < Duration::from_secs(10), "worker's fetch never landed");
            thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(fs::metadata(&bin).unwrap().len(), bin_len, "post-freeze fetch stayed in RAM");
        drop(old);
        let _ = fs::remove_dir_all(&dir);
    }

    /// Nothing downloaded since the index was restored: the drain keeps the index file as is
    /// (no 20 MiB rewrite on the game thread), and the successor still restores every block.
    #[test]
    fn clean_drain_skips_the_index_rewrite_and_successor_restores_it() {
        let (src, dir) = fixture("clean");
        let blk = ORIGIN_BLOCK_SIZE;
        let first = connect(&src, &dir);
        let mut h = first.open_read("ShooterGame/Content/Big.uasset").unwrap();
        assert!(read_at(&mut h, 0, 3 * blk).is_some());
        drop(h);
        first.flush_cache_index().unwrap();
        assert!(first.drain_for_handoff());
        drop(first);

        let idx = dir.join(L2_INDEX_FILE_NAME);
        let clean = connect(&src, &dir);
        assert_eq!(clean.metrics().l2_restored_blocks, 3);
        let before = (fs::read(&idx).unwrap(), fs::metadata(&idx).unwrap().modified().unwrap());
        thread::sleep(Duration::from_millis(20));
        assert!(clean.drain_for_handoff(), "clean cache keeps L2 reads");
        let after = (fs::read(&idx).unwrap(), fs::metadata(&idx).unwrap().modified().unwrap());
        assert_eq!(before, after, "index file untouched");

        let next = connect(&src, &dir);
        assert_eq!(next.metrics().l2_restored_blocks, 3);

        // A dirty cache still flushes: the successor sees the new block.
        let mut h = next.open_read("ShooterGame/Content/Big.uasset").unwrap();
        assert!(read_at(&mut h, 5 * blk, blk).is_some());
        drop(h);
        assert!(next.drain_for_handoff());
        assert_eq!(connect(&src, &dir).metrics().l2_restored_blocks, 4);
        drop((clean, next));
        let _ = fs::remove_dir_all(&dir);
    }

    /// No index file on disk (e.g. the restore failed and removed it): flush even when clean,
    /// or the successor would truncate the ring file the drained client still reads.
    #[test]
    fn clean_drain_without_an_index_file_still_writes_one() {
        let (src, dir) = fixture("noidx");
        let c = connect(&src, &dir);
        let idx = dir.join(L2_INDEX_FILE_NAME);
        let _ = fs::remove_file(&idx);
        assert!(c.drain_for_handoff());
        wait_for_handoff_index(&dir);
        assert!(idx.is_file());
        drop(c);
        let _ = fs::remove_dir_all(&dir);
    }

    /// The successor opens L2 while the predecessor's final index is still being written: it
    /// waits for that index instead of loading the stale checkpoint (or truncating the ring).
    #[test]
    fn successor_waits_for_the_background_index_write() {
        let (src, dir) = fixture("wait");
        let blk = ORIGIN_BLOCK_SIZE;
        let old = connect(&src, &dir);
        let mut h = old.open_read("ShooterGame/Content/Big.uasset").unwrap();
        assert!(read_at(&mut h, 0, 3 * blk).is_some());
        old.flush_cache_index().unwrap();
        assert!(read_at(&mut h, 4 * blk, blk).is_some()); // dirty: 4 blocks, index on disk has 3
        drop(h);

        assert!(old.drain_for_handoff());
        wait_for_handoff_index(&dir);

        // Replay the moment before the background write's rename: the final index still sits
        // in the handoff file and no index file exists (a successor reading now would start a
        // new ring and truncate the one the drained client reads).
        let idx = dir.join(L2_INDEX_FILE_NAME);
        let handoff = dir.join(L2_HANDOFF_FILE_NAME);
        fs::rename(&idx, &handoff).unwrap();
        let writer = {
            let (handoff, idx) = (handoff.clone(), idx.clone());
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(150));
                fs::rename(handoff, idx).unwrap();
            })
        };
        let t = Instant::now();
        let new = connect(&src, &dir);
        let waited = t.elapsed();
        writer.join().unwrap();
        assert_eq!(new.metrics().l2_restored_blocks, 4, "loaded the final index, not a fresh ring");
        assert!(waited >= Duration::from_millis(100) && waited < Duration::from_secs(5), "{waited:?}");
        drop((old, new));
        let _ = fs::remove_dir_all(&dir);
    }

    /// The background index write fails (here: the index path is a directory): the drained
    /// client stops reading L2 before the successor can start a new ring over it.
    #[test]
    fn failed_background_index_write_drops_the_drained_clients_l2_reads() {
        let (src, dir) = fixture("fail");
        let blk = ORIGIN_BLOCK_SIZE;
        let old = connect(&src, &dir);
        let mut h = old.open_read("ShooterGame/Content/Big.uasset").unwrap();
        assert!(read_at(&mut h, 0, 2 * blk).is_some());
        let idx = dir.join(L2_INDEX_FILE_NAME);
        let _ = fs::remove_file(&idx);
        fs::create_dir_all(idx.join("blocker")).unwrap();
        assert!(old.drain_for_handoff(), "L2 reads stay on while the write runs");
        wait_for_handoff_index(&dir);
        let t = Instant::now();
        while !old.cache.lock().unwrap().disk.is_empty() {
            assert!(t.elapsed() < Duration::from_secs(10), "L2 reads never dropped");
            thread::sleep(Duration::from_millis(2));
        }
        assert!(!dir.join(L2_HANDOFF_FILE_NAME).exists());
        // Still serves every byte, from the origin.
        assert_eq!(read_at(&mut h, 0, blk).as_deref(), Some(&src.data[..blk]));
        drop((h, old));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn bounded_cache_drops_l2_and_ram_shrinks_on_drain() {
        let mut c = BlockLruCache::new(None, 256 * 1024 * 1024, 0).unwrap();
        for i in 0..1024u32 {
            c.insert_ram(block_key(1, i), Arc::new(vec![0u8; ORIGIN_BLOCK_SIZE]), false);
        }
        assert!(!c.freeze_for_handoff(HANDOFF_RAM_BYTES).0, "no L2 file: nothing to keep");
        assert!(c.ram_bytes <= HANDOFF_RAM_BYTES);
        assert!(c.disk.is_empty() && c.disk_dir.is_none() && c.max_disk_bytes == 0);
    }
}
