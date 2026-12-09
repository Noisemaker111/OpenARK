//! Two-tier bounded sparse local cache:
//! - L1 RAM LRU (decompressed hot chunks for zero-syscall nanosecond `IFileHandle::Read`)
//! - L2 Sparse Disk LRU (Zstd-compressed chunks on NVMe with a strict configurable byte cap,
//!   e.g. `3-5 GiB` in production so total local client footprint stays `~70-100x` smaller than 338 GB).

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::chunker::decompress_chunk;

#[derive(Clone, Debug, Default)]
pub struct CacheMetrics {
    pub l1_ram_hits: u64,
    pub l2_disk_hits: u64,
    pub net_misses: u64,
    pub prefetch_inserted: u64,
    pub prefetch_hits: u64,
    pub l1_evictions: u64,
    pub l2_evictions: u64,
    pub wire_bytes_fetched: u64,
    pub raw_bytes_served: u64,
    pub l1_bytes: usize,
    pub l2_bytes: usize,
    pub l2_peak_bytes: usize,
}

impl CacheMetrics {
    pub fn total_lookups(&self) -> u64 {
        self.l1_ram_hits + self.l2_disk_hits + self.net_misses
    }

    pub fn hit_rate_pct(&self) -> f64 {
        let tot = self.total_lookups();
        if tot == 0 {
            0.0
        } else {
            ((self.l1_ram_hits + self.l2_disk_hits) as f64 / tot as f64) * 100.0
        }
    }
}

struct RamEntry {
    data: Arc<Vec<u8>>,
    gen_id: u64,
    from_prefetch: bool,
    counted_prefetch_hit: bool,
}

struct DiskEntry {
    wire_len: usize,
    raw_len: usize,
    is_zstd: bool,
    gen_id: u64,
    from_prefetch: bool,
    counted_prefetch_hit: bool,
}

pub struct SparseLruCache {
    disk_dir: Option<PathBuf>,
    max_ram_bytes: usize,
    max_disk_bytes: usize,

    ram: HashMap<[u8; 32], RamEntry>,
    ram_lru: VecDeque<([u8; 32], u64)>,
    ram_bytes: usize,

    disk: HashMap<[u8; 32], DiskEntry>,
    disk_lru: VecDeque<([u8; 32], u64)>,
    disk_bytes: usize,

    next_gen: u64,
    pub metrics: CacheMetrics,
}

impl SparseLruCache {
    pub fn new(disk_dir: Option<PathBuf>, max_ram_bytes: usize, max_disk_bytes: usize) -> io::Result<Self> {
        if let Some(ref d) = disk_dir {
            fs::create_dir_all(d)?;
        }
        Ok(Self {
            disk_dir,
            max_ram_bytes: max_ram_bytes.max(1024 * 1024),
            max_disk_bytes,
            ram: HashMap::with_capacity(1024),
            ram_lru: VecDeque::with_capacity(2048),
            ram_bytes: 0,
            disk: HashMap::with_capacity(2048),
            disk_lru: VecDeque::with_capacity(4096),
            disk_bytes: 0,
            next_gen: 1,
            metrics: CacheMetrics::default(),
        })
    }

    fn alloc_gen(&mut self) -> u64 {
        let g = self.next_gen;
        self.next_gen = self.next_gen.wrapping_add(1).max(1);
        g
    }

    fn disk_path(dir: &Path, hash: &[u8; 32]) -> PathBuf {
        let h = crate::hex_hash(hash);
        dir.join(&h[..2]).join(&h)
    }

    pub fn contains_any(&self, hash: &[u8; 32]) -> bool {
        self.ram.contains_key(hash) || self.disk.contains_key(hash)
    }

    /// Looks up a chunk in L1 RAM, then L2 sparse disk cache (promoting to L1 on disk hit).
    pub fn get(&mut self, hash: &[u8; 32]) -> io::Result<Option<Arc<Vec<u8>>>> {
        let gen_id = self.alloc_gen();
        if let Some(entry) = self.ram.get_mut(hash) {
            entry.gen_id = gen_id;
            if entry.from_prefetch && !entry.counted_prefetch_hit {
                entry.counted_prefetch_hit = true;
                self.metrics.prefetch_hits += 1;
            }
            let data = Arc::clone(&entry.data);
            self.ram_lru.push_back((*hash, gen_id));
            self.metrics.l1_ram_hits += 1;
            self.compact_ram_lru();
            return Ok(Some(data));
        }

        if let Some(d_entry) = self.disk.get_mut(hash) {
            d_entry.gen_id = gen_id;
            let raw_len = d_entry.raw_len;
            let is_zstd = d_entry.is_zstd;
            let was_prefetch = d_entry.from_prefetch && !d_entry.counted_prefetch_hit;
            if was_prefetch {
                d_entry.counted_prefetch_hit = true;
            }
            self.disk_lru.push_back((*hash, gen_id));
            self.compact_disk_lru();

            if let Some(ref dir) = self.disk_dir {
                let p = Self::disk_path(dir, hash);
                let wire = fs::read(p)?;
                let raw = Arc::new(decompress_chunk(&wire, raw_len, is_zstd)?);
                self.insert_ram(*hash, Arc::clone(&raw), false);
                self.metrics.l2_disk_hits += 1;
                if was_prefetch {
                    self.metrics.prefetch_hits += 1;
                }
                return Ok(Some(raw));
            }
        }

        Ok(None)
    }

    /// Inserts a newly fetched (compressed) wire chunk into L2 sparse disk cache and L1 RAM cache.
    pub fn put_wire_chunk(
        &mut self,
        hash: [u8; 32],
        wire_bytes: &[u8],
        raw_len: usize,
        is_zstd: bool,
        from_prefetch: bool,
    ) -> io::Result<Arc<Vec<u8>>> {
        if !from_prefetch {
            self.metrics.net_misses += 1;
        } else {
            self.metrics.prefetch_inserted += 1;
        }
        self.metrics.wire_bytes_fetched += wire_bytes.len() as u64;

        let raw = Arc::new(decompress_chunk(wire_bytes, raw_len, is_zstd)?);
        self.insert_disk(hash, wire_bytes, raw_len, is_zstd, from_prefetch)?;
        self.insert_ram(hash, Arc::clone(&raw), from_prefetch);
        Ok(raw)
    }

    fn insert_ram(&mut self, hash: [u8; 32], data: Arc<Vec<u8>>, from_prefetch: bool) {
        let len = data.len();
        if len > self.max_ram_bytes {
            return;
        }
        if let Some(prev) = self.ram.remove(&hash) {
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
            hash,
            RamEntry {
                data,
                gen_id,
                from_prefetch,
                counted_prefetch_hit: false,
            },
        );
        self.ram_lru.push_back((hash, gen_id));
        self.metrics.l1_bytes = self.ram_bytes;
    }

    fn insert_disk(
        &mut self,
        hash: [u8; 32],
        wire_bytes: &[u8],
        raw_len: usize,
        is_zstd: bool,
        from_prefetch: bool,
    ) -> io::Result<()> {
        let Some(dir) = self.disk_dir.clone() else {
            return Ok(());
        };
        let wlen = wire_bytes.len();
        if self.max_disk_bytes == 0 || wlen > self.max_disk_bytes {
            return Ok(());
        }
        if let Some(prev) = self.disk.remove(&hash) {
            self.disk_bytes = self.disk_bytes.saturating_sub(prev.wire_len);
        }
        while self.disk_bytes.saturating_add(wlen) > self.max_disk_bytes {
            if !self.evict_disk_one() {
                break;
            }
        }
        let p = Self::disk_path(&dir, &hash);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(p, wire_bytes)?;
        let gen_id = self.alloc_gen();
        self.disk_bytes += wlen;
        self.disk.insert(
            hash,
            DiskEntry {
                wire_len: wlen,
                raw_len,
                is_zstd,
                gen_id,
                from_prefetch,
                counted_prefetch_hit: false,
            },
        );
        self.disk_lru.push_back((hash, gen_id));
        self.metrics.l2_bytes = self.disk_bytes;
        if self.disk_bytes > self.metrics.l2_peak_bytes {
            self.metrics.l2_peak_bytes = self.disk_bytes;
        }
        Ok(())
    }

    fn evict_ram_one(&mut self) -> bool {
        while let Some((h, g)) = self.ram_lru.pop_front() {
            let matches = self.ram.get(&h).is_some_and(|e| e.gen_id == g);
            if matches {
                if let Some(removed) = self.ram.remove(&h) {
                    self.ram_bytes = self.ram_bytes.saturating_sub(removed.data.len());
                    self.metrics.l1_evictions += 1;
                    self.metrics.l1_bytes = self.ram_bytes;
                    return true;
                }
            }
        }
        false
    }

    fn evict_disk_one(&mut self) -> bool {
        while let Some((h, g)) = self.disk_lru.pop_front() {
            let matches = self.disk.get(&h).is_some_and(|e| e.gen_id == g);
            if matches {
                if let Some(removed) = self.disk.remove(&h) {
                    self.disk_bytes = self.disk_bytes.saturating_sub(removed.wire_len);
                    if let Some(ref dir) = self.disk_dir {
                        let _ = fs::remove_file(Self::disk_path(dir, &h));
                    }
                    self.metrics.l2_evictions += 1;
                    self.metrics.l2_bytes = self.disk_bytes;
                    return true;
                }
            }
        }
        false
    }

    fn compact_ram_lru(&mut self) {
        if self.ram_lru.len() > self.ram.len().saturating_mul(4).max(2048) {
            let mut live: Vec<([u8; 32], u64)> =
                self.ram.iter().map(|(k, v)| (*k, v.gen_id)).collect();
            live.sort_unstable_by_key(|(_, g)| *g);
            self.ram_lru = live.into();
        }
    }

    fn compact_disk_lru(&mut self) {
        if self.disk_lru.len() > self.disk.len().saturating_mul(4).max(2048) {
            let mut live: Vec<([u8; 32], u64)> =
                self.disk.iter().map(|(k, v)| (*k, v.gen_id)).collect();
            live.sort_unstable_by_key(|(_, g)| *g);
            self.disk_lru = live.into();
        }
    }

    pub fn clear_ram_only(&mut self) {
        self.ram.clear();
        self.ram_lru.clear();
        self.ram_bytes = 0;
        self.metrics.l1_bytes = 0;
    }

    pub fn reset_metrics(&mut self) {
        let l1 = self.ram_bytes;
        let l2 = self.disk_bytes;
        self.metrics = CacheMetrics {
            l1_bytes: l1,
            l2_bytes: l2,
            l2_peak_bytes: l2,
            ..Default::default()
        };
    }

    /// Computes actual byte usage on disk under `disk_dir` to independently verify the cap.
    pub fn measure_disk_bytes_on_fs(&self) -> u64 {
        let Some(ref dir) = self.disk_dir else {
            return 0;
        };
        fn walk(p: &Path) -> u64 {
            let Ok(rd) = fs::read_dir(p) else { return 0 };
            let mut sum = 0;
            for entry in rd.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    sum += walk(&path);
                } else if let Ok(m) = entry.metadata() {
                    sum += m.len();
                }
            }
            sum
        }
        walk(dir)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chunker::compress_chunk;

    #[test]
    fn sparse_lru_disk_cache_enforces_hard_byte_cap() {
        let tmp = std::env::temp_dir().join(format!(
            "ark-stream-lru-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);
        // Cap disk at 128 KiB, RAM at 1 MiB, insert 20 distinct high-entropy 32 KiB chunks.
        let mut cache = SparseLruCache::new(Some(tmp.clone()), 1024 * 1024, 128 * 1024).unwrap();
        let mut rng: u64 = 0xdead_beef_cafe_babe;
        for i in 0u32..20 {
            let mut raw = vec![0u8; 32 * 1024];
            for b in &mut raw {
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                *b = (rng & 0xff) as u8;
            }
            let (wire, is_zstd) = compress_chunk(&raw, 3).unwrap();
            let mut h = [0u8; 32];
            h[..4].copy_from_slice(&i.to_le_bytes());
            cache.put_wire_chunk(h, &wire, raw.len(), is_zstd, false).unwrap();
            assert!(
                cache.metrics.l2_bytes <= 128 * 1024,
                "disk cache exceeded cap: {}",
                cache.metrics.l2_bytes
            );
        }
        let actual_fs = cache.measure_disk_bytes_on_fs();
        assert!(
            actual_fs <= 128 * 1024,
            "real filesystem bytes ({actual_fs}) exceeded 128 KiB cap!"
        );
        assert!(cache.metrics.l2_evictions > 0);
        let _ = fs::remove_dir_all(&tmp);
    }
}
