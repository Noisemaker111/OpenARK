//! Hot-swap handoff: an `OriginClient` whose payload generation is going away while UE4 still
//! holds its `OriginFileHandle`s (linkers and the async IO thread keep package handles open
//! across a payload swap).
//!
//! `shutdown()` fails every later cache miss with `Interrupted`; UE4's async loader then
//! serializes a precache buffer that was never filled ("Bad name index", LinkerLoad.cpp:3921,
//! Tiny Dec 13 2026). `drain_for_handoff()` instead keeps demand reads working for as long as any
//! handle lives, and hands the shared disk cache to the next generation's client:
//! - background prefetch stops (no worker thread, queue closed);
//! - the L2 files (`ark-stream-l2.bin` / `.idx`) get one final index flush and are then never
//!   written again by this client, so the new client is their only writer;
//! - L2 reads stay on only when they cannot go stale: keep-downloads mode (the new client only
//!   appends past the end) and the final flush succeeded (so the new client reloads that index
//!   instead of truncating the file). Otherwise misses come from the origin;
//! - L1 RAM shrinks to [`HANDOFF_RAM_BYTES`] so each swap doesn't pin the full L1 budget.

use super::{BlockLruCache, KEEP_DOWNLOADS_BYTES, OriginClient};
use std::sync::atomic::Ordering;

/// L1 budget for a drained client (old handles still reading after a swap).
pub const HANDOFF_RAM_BYTES: usize = 32 * 1024 * 1024;

impl OriginClient {
    /// Stops the background prefetch worker and drops queued work (idempotent).
    pub(super) fn stop_prefetch(&self) {
        self.cancel_readset_prefetch();
        let (lock, cvar) = &*self.prefetch_q;
        if let Ok(mut g) = lock.lock() {
            g.1 = true;
            g.0.clear();
        }
        cvar.notify_all();
        if let Ok(mut w) = self.prefetch_worker.lock() {
            if let Some(h) = w.take() {
                let _ = h.join();
            }
        }
    }

    /// Hands this client's disk cache to a successor while live handles keep reading (see module
    /// docs). Returns whether L2 reads stay on. Never sets the shutdown flag.
    pub fn drain_for_handoff(&self) -> bool {
        self.stop_prefetch();
        #[cfg(windows)]
        self.workshop.shrink_memos_for_handoff();
        self.cache.lock().map(|mut c| c.freeze_for_handoff(HANDOFF_RAM_BYTES)).unwrap_or(false)
    }

    /// Whether `shutdown()` ran (reads that miss the cache fail).
    pub fn is_shut_down(&self) -> bool {
        self.shutdown_flag.load(Ordering::Acquire)
    }
}

impl BlockLruCache {
    /// Final index flush, then read-only L2 (or none) and a smaller L1. Returns whether L2 reads
    /// stay on.
    pub(super) fn freeze_for_handoff(&mut self, ram_cap: usize) -> bool {
        let keep_l2 = self.max_disk_bytes == KEEP_DOWNLOADS_BYTES
            && self.ring_file.is_some()
            && self.flush_index().is_ok();
        // `insert_disk` returns early on a zero cap; `flush_index` and `Drop` need `disk_dir`.
        self.max_disk_bytes = 0;
        self.disk_dir = None;
        self.dirty_writes = 0;
        if !keep_l2 {
            self.disk.clear();
            self.ring_order.clear();
            self.disk_bytes = 0;
            self.ring_file = None;
        }
        self.max_ram_bytes = ram_cap.max(4 * 1024 * 1024);
        while self.ram_bytes > self.max_ram_bytes && self.evict_ram_one() {}
        keep_l2
    }
}

#[cfg(test)]
mod tests {
    use super::super::*;
    use super::HANDOFF_RAM_BYTES;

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

    #[test]
    fn bounded_cache_drops_l2_and_ram_shrinks_on_drain() {
        let mut c = BlockLruCache::new(None, 256 * 1024 * 1024, 0).unwrap();
        for i in 0..1024u32 {
            c.insert_ram(block_key(1, i), Arc::new(vec![0u8; ORIGIN_BLOCK_SIZE]), false);
        }
        assert!(!c.freeze_for_handoff(HANDOFF_RAM_BYTES), "no L2 file: nothing to keep");
        assert!(c.ram_bytes <= HANDOFF_RAM_BYTES);
        assert!(c.disk.is_empty() && c.disk_dir.is_none() && c.max_disk_bytes == 0);
    }
}
