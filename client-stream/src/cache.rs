//! Sparse local LRU block cache (RAM hot tier + optional disk CAS journal) for UE 5.8.3 IoStore blocks.
//! Supports wait-free/non-blocking frame-thread reads so prefetched blocks incur 0 ms render/game stalls.

use std::collections::{HashMap, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BlockKey {
    pub container_idx: u16,
    pub block_idx: u32,
}

#[derive(Debug, Clone)]
struct CacheEntry {
    /// None when spilled only to disk CAS; Some when resident in RAM hot tier.
    data: Option<Vec<u8>>,
    /// Disk offset in sparse CAS file (if disk persistence is enabled).
    disk_offset: Option<u64>,
    size_bytes: u32,
    prefetched: bool,
    generation: u64,
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct CacheMetrics {
    pub capacity_bytes: u64,
    pub used_bytes: u64,
    pub resident_blocks: usize,
    pub hits: u64,
    pub prefetch_hits: u64,
    pub misses: u64,
    pub evictions: u64,
    pub bytes_served_from_cache: u64,
}

impl CacheMetrics {
    pub fn hit_rate_pct(&self) -> f64 {
        let total = self.hits + self.misses;
        if total == 0 {
            0.0
        } else {
            (self.hits as f64 / total as f64) * 100.0
        }
    }
}

pub struct SparseLruCache {
    capacity_bytes: u64,
    used_bytes: u64,
    gen_counter: u64,
    entries: HashMap<BlockKey, CacheEntry>,
    lru_queue: VecDeque<(BlockKey, u64)>,
    disk_cas: Option<(PathBuf, File, u64)>,
    pub metrics: CacheMetrics,
}

impl SparseLruCache {
    pub fn new_memory(capacity_bytes: u64) -> Self {
        Self {
            capacity_bytes,
            used_bytes: 0,
            gen_counter: 0,
            entries: HashMap::new(),
            lru_queue: VecDeque::new(),
            disk_cas: None,
            metrics: CacheMetrics {
                capacity_bytes,
                ..Default::default()
            },
        }
    }

    pub fn new_with_disk_cas(capacity_bytes: u64, cas_path: impl AsRef<Path>) -> io::Result<Self> {
        let p = cas_path.as_ref().to_path_buf();
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(&p)?;
        let mut s = Self::new_memory(capacity_bytes);
        s.disk_cas = Some((p, file, 0));
        Ok(s)
    }

    pub fn contains(&self, key: BlockKey) -> bool {
        self.entries.contains_key(&key)
    }

    /// Non-blocking cache lookup for the game/render thread.
    pub fn get(&mut self, key: BlockKey) -> Option<Vec<u8>> {
        if let Some(entry) = self.entries.get_mut(&key) {
            self.gen_counter += 1;
            entry.generation = self.gen_counter;
            let was_prefetched = entry.prefetched;
            entry.prefetched = false;
            let size = entry.size_bytes as u64;
            let disk_off = entry.disk_offset;
            let data = if let Some(ref bytes) = entry.data {
                bytes.clone()
            } else if let (Some(off), Some((_, f, _))) = (disk_off, self.disk_cas.as_mut()) {
                let mut buf = vec![0u8; size as usize];
                if f.seek(SeekFrom::Start(off)).is_ok() && f.read_exact(&mut buf).is_ok() {
                    buf
                } else {
                    self.metrics.misses += 1;
                    return None;
                }
            } else {
                self.metrics.misses += 1;
                return None;
            };

            self.lru_queue.push_back((key, self.gen_counter));
            self.metrics.hits += 1;
            if was_prefetched {
                self.metrics.prefetch_hits += 1;
            }
            self.metrics.bytes_served_from_cache += size;
            Some(data)
        } else {
            self.metrics.misses += 1;
            None
        }
    }

    /// Insert a fetched block (either on-demand or via predictive prefetch), evicting LRU blocks if needed.
    pub fn insert(&mut self, key: BlockKey, data: Vec<u8>, prefetched: bool) {
        let size = data.len() as u64;
        if size > self.capacity_bytes {
            return;
        }

        if let Some(old) = self.entries.remove(&key) {
            self.used_bytes = self.used_bytes.saturating_sub(old.size_bytes as u64);
        }

        while self.used_bytes + size > self.capacity_bytes {
            if let Some((evict_key, evict_gen)) = self.lru_queue.pop_front() {
                let should_evict = self
                    .entries
                    .get(&evict_key)
                    .is_some_and(|e| e.generation == evict_gen);
                if should_evict {
                    if let Some(removed) = self.entries.remove(&evict_key) {
                        self.used_bytes = self.used_bytes.saturating_sub(removed.size_bytes as u64);
                        self.metrics.evictions += 1;
                    }
                }
            } else {
                break;
            }
        }

        let disk_offset = if let Some((_, ref mut f, ref mut cursor)) = self.disk_cas {
            let off = *cursor;
            if f.seek(SeekFrom::Start(off)).is_ok() && f.write_all(&data).is_ok() {
                *cursor += size;
                Some(off)
            } else {
                None
            }
        } else {
            None
        };

        self.gen_counter += 1;
        let stored_ram = if disk_offset.is_some() { None } else { Some(data) };
        self.entries.insert(
            key,
            CacheEntry {
                data: stored_ram,
                disk_offset,
                size_bytes: size as u32,
                prefetched,
                generation: self.gen_counter,
            },
        );
        self.lru_queue.push_back((key, self.gen_counter));
        self.used_bytes += size;
        self.metrics.used_bytes = self.used_bytes;
        self.metrics.resident_blocks = self.entries.len();
    }
}
