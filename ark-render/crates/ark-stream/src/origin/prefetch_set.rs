//! Parallel read-set prefetcher for Tiny mirror mode (Stage 95).
//!
//! Fetches ONLY the exact missing blocks listed in a map's [`ReadSet`] across many parallel
//! worker threads straight into the unpacked mirror files (`origin/mirror.rs`).
//! - Already-present files/blocks are skipped during planning (0 network bytes on warm re-join).
//! - Shares `SteamOrigin`'s chunk single-flight table with UE4 foreground reads, so neither
//!   side ever downloads the same SteamPipe chunk twice.
//! - Complete files `<= MAX_JOB_BYTES` write lock-free to `<real>.arktmp` and atomically rename
//!   under a microsecond lock (zero `.arkpart.ranges` syscalls).
//! - Large / partial files split into `<= MAX_JOB_BYTES` (4 MiB) block runs so giant `.umap`
//!   and `SeekFreeContent` files parallelize across all workers too.
//! - Leaves game counters (`raw_bytes_served`, `files_opened`) untouched.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Instant;

use super::mirror::{missing_blocks_on_disk, write_complete_tmp, MissingPlan};
use super::{OriginClient, OriginTransport, ORIGIN_BLOCK_SIZE};
use crate::readset::ReadSet;

/// Default parallel Steam CDN workers for a cold read-set prefetch.
/// Measured on real TheIsland read-set with adaptive EWMA CDN host selection:
/// 16w = 109 chunks/s, 32w = 228 chunks/s, 48w = 445 chunks/s (p50 69 ms, p95 215 ms).
pub const DEFAULT_PREFETCH_WORKERS: usize = 48;
/// Maximum raw bytes per work unit (64 blocks = 4 MiB) so giant files spread across workers.
const MAX_JOB_BLOCKS: u32 = 64;

/// Outcome of one read-set prefetch pass.
#[derive(Clone, Debug, Default)]
pub struct PrefetchSetStats {
    pub map_key: String,
    pub files_total: u64,
    pub files_skipped: u64,
    pub files_fetched: u64,
    pub blocks_fetched: u64,
    pub raw_bytes_fetched: u64,
    pub net_bytes_before: u64,
    pub net_bytes_after: u64,
    pub elapsed_ms: f64,
    pub cancelled: bool,
    pub errors: u64,
}

enum Job {
    CompleteFile { fid: u32 },
    BlockRun { fid: u32, start_blk: u32, end_blk: u32 },
}

impl OriginClient {
    /// Cancels any in-flight read-set prefetch (called on map switch, shutdown, and hot-swap).
    pub(super) fn cancel_readset_prefetch(&self) {
        if let Ok(mut g) = self.active_readset.lock() {
            if let Some(flag) = g.take() {
                flag.store(true, Ordering::Release);
            }
        }
    }

    fn current_net_bytes(&self) -> u64 {
        match &self.transport {
            OriginTransport::Source(src) => src.network_bytes().unwrap_or(0),
            _ => self.cache.lock().map(|c| c.wire_bytes_fetched).unwrap_or(0),
        }
    }

    /// Runs a read-set prefetch synchronously across `workers` threads. Used by CLI benchmarks,
    /// tests, and the background coordinator spawned by [`OriginClient::start_readset_prefetch`].
    pub fn prefetch_readset_sync(&self, set: &ReadSet, workers: usize, cancel: &AtomicBool) -> PrefetchSetStats {
        let t0 = Instant::now();
        let net_before = self.current_net_bytes();
        let mut stats = PrefetchSetStats {
            map_key: set.map_key.clone(),
            files_total: set.entries.len() as u64,
            net_bytes_before: net_before,
            net_bytes_after: net_before,
            ..Default::default()
        };
        let OriginTransport::Source(ref src) = self.transport else {
            stats.elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
            return stats;
        };
        let mirror_root = {
            let Ok(c) = self.cache.lock() else { return stats };
            c.mirror_root().map(std::path::Path::to_path_buf)
        };
        let Some(mirror_root) = mirror_root else {
            stats.elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
            return stats;
        };

        // Plan missing work in exact read-set order completely lock-free against disk, so
        // warm re-joins never contend with UE4's game thread on `self.cache.lock()`.
        let mut jobs: Vec<Job> = Vec::new();
        let mut files_to_fetch = 0u64;
        for entry in &set.entries {
            if cancel.load(Ordering::Acquire) || self.shutdown_flag.load(Ordering::Acquire) {
                stats.cancelled = true;
                break;
            }
            let Some(&fid) = self.by_lower.get(&entry.lower_path) else {
                stats.files_skipped += 1;
                continue;
            };
            let Some(meta) = self.files.get(fid as usize) else {
                stats.files_skipped += 1;
                continue;
            };
            match missing_blocks_on_disk(&mirror_root, meta, entry.blocks.as_deref()) {
                MissingPlan::None => {
                    stats.files_skipped += 1;
                }
                MissingPlan::CompleteFile => {
                    files_to_fetch += 1;
                    let total_blks = meta.size.div_ceil(ORIGIN_BLOCK_SIZE as u64) as u32;
                    if total_blks <= MAX_JOB_BLOCKS {
                        jobs.push(Job::CompleteFile { fid });
                    } else {
                        let mut b = 0;
                        while b < total_blks {
                            let end = (b + MAX_JOB_BLOCKS).min(total_blks);
                            jobs.push(Job::BlockRun { fid, start_blk: b, end_blk: end });
                            b = end;
                        }
                    }
                }
                MissingPlan::Runs(runs) => {
                    files_to_fetch += 1;
                    for (s, e) in runs {
                        let mut b = s;
                        while b < e {
                            let end = (b + MAX_JOB_BLOCKS).min(e);
                            jobs.push(Job::BlockRun { fid, start_blk: b, end_blk: end });
                            b = end;
                        }
                    }
                }
            }
        }

        if jobs.is_empty() || stats.cancelled {
            stats.net_bytes_after = self.current_net_bytes();
            stats.elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
            return stats;
        }

        let next = AtomicUsize::new(0);
        let blocks_done = AtomicU64::new(0);
        let raw_done = AtomicU64::new(0);
        let errors = AtomicU64::new(0);
        let n_workers = workers.clamp(1, 64).min(jobs.len());

        std::thread::scope(|s| {
            for _ in 0..n_workers {
                s.spawn(|| {
                    while !cancel.load(Ordering::Acquire) && !self.shutdown_flag.load(Ordering::Acquire) {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some(job) = jobs.get(i) else { break };
                        match *job {
                            Job::CompleteFile { fid } => {
                                let Some(meta) = self.files.get(fid as usize) else { continue };
                                // Re-check quickly in case foreground UE4 already completed it.
                                if self.cache.lock().ok().and_then(|c| c.mirror.as_ref().map(|m| m.complete_on_disk(super::block_key(fid, 0)))).unwrap_or(false) {
                                    continue;
                                }
                                match src.read(fid, 0, meta.size) {
                                    Ok(raw) if raw.len() as u64 == meta.size => {
                                        if let Some(tmp) = write_complete_tmp(&mirror_root, meta, &raw) {
                                            let ok = self.cache.lock().ok().and_then(|mut c| c.mirror.as_mut().map(|m| m.commit_complete_tmp(fid, &tmp, &raw))).unwrap_or(false);
                                            if ok {
                                                blocks_done.fetch_add(meta.size.div_ceil(ORIGIN_BLOCK_SIZE as u64), Ordering::Relaxed);
                                                raw_done.fetch_add(meta.size, Ordering::Relaxed);
                                            }
                                        } else {
                                            errors.fetch_add(1, Ordering::Relaxed);
                                        }
                                    }
                                    _ => {
                                        errors.fetch_add(1, Ordering::Relaxed);
                                    }
                                }
                            }
                            Job::BlockRun { fid, start_blk, end_blk } => {
                                let Some(meta) = self.files.get(fid as usize) else { continue };
                                let start_off = start_blk as u64 * ORIGIN_BLOCK_SIZE as u64;
                                let end_off = (end_blk as u64 * ORIGIN_BLOCK_SIZE as u64).min(meta.size);
                                if start_off >= end_off {
                                    continue;
                                }
                                let want_len = end_off - start_off;
                                match src.read(fid, start_off, want_len) {
                                    Ok(raw) if raw.len() as u64 == want_len => {
                                        let added = self
                                            .cache
                                            .lock()
                                            .ok()
                                            .and_then(|mut c| c.mirror.as_mut().map(|m| m.put_run(fid, start_blk, &raw)))
                                            .unwrap_or(0);
                                        if added > 0 {
                                            blocks_done.fetch_add(added, Ordering::Relaxed);
                                            raw_done.fetch_add(want_len, Ordering::Relaxed);
                                        }
                                    }
                                    _ => {
                                        errors.fetch_add(1, Ordering::Relaxed);
                                    }
                                }
                            }
                        }
                    }
                });
            }
        });

        stats.cancelled = cancel.load(Ordering::Acquire) || self.shutdown_flag.load(Ordering::Acquire);
        stats.files_fetched = files_to_fetch;
        stats.blocks_fetched = blocks_done.load(Ordering::Relaxed);
        stats.raw_bytes_fetched = raw_done.load(Ordering::Relaxed);
        stats.errors = errors.load(Ordering::Relaxed);
        stats.net_bytes_after = self.current_net_bytes();
        stats.elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        stats
    }

    /// Starts a non-blocking parallel prefetch for `set` in the background. Cancels any prior
    /// in-flight read-set prefetch first, and cancels automatically on `shutdown` / `drain_for_handoff`.
    pub fn start_readset_prefetch(
        self: &Arc<Self>,
        set: ReadSet,
        workers: usize,
        on_done: impl FnOnce(PrefetchSetStats) + Send + 'static,
    ) {
        let cancel = Arc::new(AtomicBool::new(false));
        if let Ok(mut g) = self.active_readset.lock() {
            if let Some(prev) = g.replace(Arc::clone(&cancel)) {
                prev.store(true, Ordering::Release);
            }
        }
        let client = Arc::clone(self);
        let _ = std::thread::Builder::new()
            .name(format!("ark-readset-{}", set.map_key))
            .spawn(move || {
                let stats = client.prefetch_readset_sync(&set, workers, &cancel);
                on_done(stats);
            });
    }
}

#[cfg(test)]
mod tests {
    use super::super::*;
    use crate::readset::{extract_from_tiny, ReadSet, ReadSetEntry};
    use std::sync::atomic::AtomicUsize;

    struct FakeSource {
        files: Vec<(OriginFileMeta, Vec<u8>)>,
        reads: AtomicU64,
        net_bytes: AtomicU64,
        in_flight: AtomicUsize,
        peak_in_flight: AtomicUsize,
        delay_ms: u64,
    }

    impl OriginSource for FakeSource {
        fn files(&self) -> Vec<OriginFileMeta> {
            self.files.iter().map(|(m, _)| m.clone()).collect()
        }
        fn fingerprint(&self) -> u64 {
            0x7157
        }
        fn read(&self, file_id: u32, offset: u64, len: u64) -> io::Result<Vec<u8>> {
            let cur = self.in_flight.fetch_add(1, Ordering::AcqRel) + 1;
            self.peak_in_flight.fetch_max(cur, Ordering::AcqRel);
            if self.delay_ms > 0 {
                std::thread::sleep(Duration::from_millis(self.delay_ms));
            }
            self.in_flight.fetch_sub(1, Ordering::AcqRel);
            self.reads.fetch_add(1, Ordering::Relaxed);
            self.net_bytes.fetch_add(len, Ordering::Relaxed);
            let data = &self.files[file_id as usize].1;
            Ok(data[offset as usize..(offset + len) as usize].to_vec())
        }
        fn network_bytes(&self) -> Option<u64> {
            Some(self.net_bytes.load(Ordering::Relaxed))
        }
    }

    #[test]
    fn parallel_readset_prefetch_writes_only_listed_ranges_and_rejoin_downloads_zero() {
        let base = std::env::temp_dir().join(format!("ark-readset-pf-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let tiny = base.join("Tiny");
        let cache = base.join("cache");
        fs::create_dir_all(&tiny).unwrap();

        let blk = ORIGIN_BLOCK_SIZE;
        let mut files = Vec::new();
        for i in 0..16u32 {
            let rel = format!("ShooterGame/Content/PrimalEarth/Small_{i:02}.uasset");
            let data: Vec<u8> = (0..(blk + 123)).map(|k| ((k + i as usize * 13) & 0xff) as u8).collect();
            files.push((
                OriginFileMeta {
                    file_id: i,
                    lower_path: rel.to_ascii_lowercase(),
                    rel_path: rel,
                    size: data.len() as u64,
                    mtime_ticks: DEFAULT_MTIME_TICKS,
                    world_xy: None,
                },
                data,
            ));
        }
        // One partial large file (10 blocks, only blocks 0..2 and 7..9 are in the readset).
        let big_rel = "ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/Tile.umap".to_string();
        let big_data: Vec<u8> = (0..(10 * blk + 77)).map(|k| ((k * 7) & 0xff) as u8).collect();
        files.push((
            OriginFileMeta {
                file_id: 16,
                lower_path: big_rel.to_ascii_lowercase(),
                rel_path: big_rel,
                size: big_data.len() as u64,
                mtime_ticks: DEFAULT_MTIME_TICKS,
                world_xy: None,
            },
            big_data.clone(),
        ));
        // One unread file that is NOT in the readset: must never be fetched.
        let unread_rel = "ShooterGame/Content/PrimalEarth/Unread.uasset".to_string();
        files.push((
            OriginFileMeta {
                file_id: 17,
                lower_path: unread_rel.to_ascii_lowercase(),
                rel_path: unread_rel,
                size: blk as u64,
                mtime_ticks: DEFAULT_MTIME_TICKS,
                world_xy: None,
            },
            vec![0x55; blk],
        ));

        let src = Arc::new(FakeSource {
            files,
            reads: AtomicU64::new(0),
            net_bytes: AtomicU64::new(0),
            in_flight: AtomicUsize::new(0),
            peak_in_flight: AtomicUsize::new(0),
            delay_ms: 15,
        });
        let cli = OriginClient::connect(OriginClientConfig {
            disk_cache_dir: Some(cache.clone()),
            max_ram_bytes: 8 * 1024 * 1024,
            read_ahead_blocks: 0,
            enable_bg_prefetch: false,
            source: Some(src.clone()),
            mirror_root: Some(tiny.clone()),
            ..Default::default()
        })
        .unwrap();

        let mut entries: Vec<ReadSetEntry> = (0..16)
            .map(|i| ReadSetEntry { lower_path: format!("shootergame/content/primalearth/small_{i:02}.uasset"), blocks: None })
            .collect();
        entries.push(ReadSetEntry {
            lower_path: "shootergame/seekfreecontent/maps/theislandsubmaps/tile.umap".into(),
            blocks: Some(vec![(0, 2), (7, 2)]),
        });
        let set = ReadSet { map_key: "theisland".into(), entries };

        let cancel = AtomicBool::new(false);
        let st = cli.prefetch_readset_sync(&set, 8, &cancel);
        assert_eq!(st.errors, 0);
        assert_eq!(st.files_fetched, 17);
        assert_eq!(st.files_skipped, 0);
        assert!(src.peak_in_flight.load(Ordering::Relaxed) >= 4, "must run GETs in parallel (peak={})", src.peak_in_flight.load(Ordering::Relaxed));
        assert!(!tiny.join("ShooterGame/Content/PrimalEarth/Unread.uasset").exists(), "unread file never downloaded");
        assert!(tiny.join("ShooterGame/Content/PrimalEarth/Small_00.uasset").is_file(), "complete file at real path");
        assert!(!tiny.join("ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/Tile.umap").exists(), "partial stays .arkpart");

        // Extract readset back from disk and verify it matches exactly.
        let extracted = extract_from_tiny(&cli, &tiny, "theisland").unwrap();
        assert_eq!(extracted.entries.len(), 17);
        let tile = extracted.entries.iter().find(|e| e.lower_path.ends_with("tile.umap")).unwrap();
        assert_eq!(tile.blocks.as_deref(), Some(&[(0, 2), (7, 2)][..]));

        // Second launch: prefetch skips everything (0 origin reads) and UE4 reads serve from disk!
        cli.shutdown();
        drop(cli);
        let reads_before = src.reads.load(Ordering::Relaxed);
        let cli2 = OriginClient::connect(OriginClientConfig {
            disk_cache_dir: Some(cache.clone()),
            max_ram_bytes: 8 * 1024 * 1024,
            read_ahead_blocks: 0,
            enable_bg_prefetch: false,
            source: Some(src.clone()),
            mirror_root: Some(tiny.clone()),
            ..Default::default()
        })
        .unwrap();
        let st2 = cli2.prefetch_readset_sync(&set, 8, &cancel);
        assert_eq!(st2.files_fetched, 0);
        assert_eq!(st2.files_skipped, 17);
        assert_eq!(src.reads.load(Ordering::Relaxed), reads_before, "warm prefetch downloads 0 bytes");

        // Reading the exact partial blocks of Tile.umap serves exact bytes with 0 origin reads.
        let mut fh = cli2.open_read("ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/Tile.umap").unwrap();
        let mut buf = vec![0u8; 2 * blk];
        assert!(fh.seek(7 * blk as i64) && fh.read(&mut buf));
        assert_eq!(buf, big_data[7 * blk..9 * blk]);
        assert_eq!(src.reads.load(Ordering::Relaxed), reads_before, "re-join reads serve from .arkpart with 0 downloads");

        cli2.shutdown();
        let _ = fs::remove_dir_all(&base);
    }
}
