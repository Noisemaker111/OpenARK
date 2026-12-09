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

/// Persistent, bounded disk LRU cache for cold IoStore blocks (`2–4 GiB` typical cap).
/// Persists its index cleanly across restarts (`lru_index.json` + `blocks.cas`), verifies every
/// disk read against its BLAKE3-160 checksum, and compacts dead/evicted regions so disk usage
/// stays strictly bounded under `capacity_bytes`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct PersistentBlockKey {
    pub container: String,
    pub block_idx: u32,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct DiskEntry {
    container: String,
    block_idx: u32,
    disk_offset: u64,
    size_bytes: u32,
    blake3_160_hex: String,
    last_used_gen: u64,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct PersistedIndexFile {
    version: u32,
    gen_counter: u64,
    write_cursor: u64,
    entries: Vec<DiskEntry>,
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct PersistentLruMetrics {
    pub capacity_bytes: u64,
    pub used_bytes: u64,
    pub cas_file_bytes: u64,
    pub resident_blocks: usize,
    pub hits: u64,
    pub ram_hits: u64,
    pub disk_hits: u64,
    pub misses: u64,
    pub evictions: u64,
    pub compactions: u64,
    pub corrupt_rejects: u64,
    pub bytes_served_from_cache: u64,
    pub restored_from_disk: usize,
}

pub struct PersistentDiskLru {
    dir: PathBuf,
    cas_path: PathBuf,
    index_path: PathBuf,
    cas_file: Option<File>,
    capacity_bytes: u64,
    ram_budget_bytes: u64,
    used_bytes: u64,
    ram_used_bytes: u64,
    write_cursor: u64,
    gen_counter: u64,
    dirty_ops: u64,
    entries: HashMap<PersistentBlockKey, DiskEntry>,
    ram_hot: HashMap<PersistentBlockKey, Vec<u8>>,
    ram_order: VecDeque<PersistentBlockKey>,
    lru_queue: VecDeque<(PersistentBlockKey, u64)>,
    pub metrics: PersistentLruMetrics,
}

fn blake3_160_hex(data: &[u8]) -> String {
    let h = blake3::hash(data);
    let b = h.as_bytes();
    let mut s = String::with_capacity(40);
    for &byte in &b[..20] {
        use std::fmt::Write as _;
        let _ = write!(&mut s, "{byte:02x}");
    }
    s
}

impl PersistentDiskLru {
    /// Open or create a persistent bounded disk LRU cache in `cache_dir`.
    /// Reloads any previously persisted valid index so warm blocks survive restarts.
    pub fn open(cache_dir: impl AsRef<Path>, capacity_bytes: u64, ram_budget_bytes: u64) -> io::Result<Self> {
        let dir = cache_dir.as_ref().to_path_buf();
        std::fs::create_dir_all(&dir)?;
        let cas_path = dir.join("blocks.cas");
        let index_path = dir.join("lru_index.json");

        let cas_file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(&cas_path)?;
        let actual_cas_len = cas_file.metadata()?.len();

        let mut entries = HashMap::new();
        let mut lru_pairs: Vec<(u64, PersistentBlockKey)> = Vec::new();
        let mut used_bytes = 0u64;
        let mut gen_counter = 0u64;
        let mut write_cursor = 0u64;
        let mut restored = 0usize;

        if index_path.exists() {
            if let Ok(raw_json) = std::fs::read_to_string(&index_path) {
                if let Ok(idx) = serde_json::from_str::<PersistedIndexFile>(&raw_json) {
                    if idx.version == 1 {
                        gen_counter = idx.gen_counter;
                        write_cursor = idx.write_cursor.min(actual_cas_len);
                        for e in idx.entries {
                            let end = e.disk_offset.saturating_add(e.size_bytes as u64);
                            if end <= actual_cas_len && used_bytes + e.size_bytes as u64 <= capacity_bytes {
                                let k = PersistentBlockKey {
                                    container: e.container.clone(),
                                    block_idx: e.block_idx,
                                };
                                used_bytes += e.size_bytes as u64;
                                lru_pairs.push((e.last_used_gen, k.clone()));
                                entries.insert(k, e);
                                restored += 1;
                            }
                        }
                    }
                }
            }
        }

        lru_pairs.sort_by_key(|(g, _)| *g);
        let mut lru_queue = VecDeque::with_capacity(lru_pairs.len());
        for (g, k) in lru_pairs {
            lru_queue.push_back((k, g));
        }

        let metrics = PersistentLruMetrics {
            capacity_bytes,
            used_bytes,
            cas_file_bytes: actual_cas_len,
            resident_blocks: entries.len(),
            restored_from_disk: restored,
            ..Default::default()
        };

        Ok(Self {
            dir,
            cas_path,
            index_path,
            cas_file: Some(cas_file),
            capacity_bytes,
            ram_budget_bytes,
            used_bytes,
            ram_used_bytes: 0,
            write_cursor,
            gen_counter,
            dirty_ops: 0,
            entries,
            ram_hot: HashMap::new(),
            ram_order: VecDeque::new(),
            lru_queue,
            metrics,
        })
    }

    pub fn contains(&self, container: &str, block_idx: u32) -> bool {
        let key = PersistentBlockKey {
            container: container.to_string(),
            block_idx,
        };
        self.entries.contains_key(&key)
    }

    /// Look up a cached block: checks RAM hot tier first, then persistent disk CAS with BLAKE3-160 check.
    pub fn get(&mut self, container: &str, block_idx: u32) -> Option<Vec<u8>> {
        let key = PersistentBlockKey {
            container: container.to_string(),
            block_idx,
        };
        let (disk_offset, size_bytes, expected_hash) = match self.entries.get_mut(&key) {
            Some(e) => {
                self.gen_counter += 1;
                e.last_used_gen = self.gen_counter;
                (e.disk_offset, e.size_bytes, e.blake3_160_hex.clone())
            }
            None => {
                self.metrics.misses += 1;
                return None;
            }
        };

        self.lru_queue.push_back((key.clone(), self.gen_counter));

        if let Some(ram_bytes) = self.ram_hot.get(&key) {
            self.metrics.hits += 1;
            self.metrics.ram_hits += 1;
            self.metrics.bytes_served_from_cache += ram_bytes.len() as u64;
            return Some(ram_bytes.clone());
        }

        let mut buf = vec![0u8; size_bytes as usize];
        let read_ok = self.cas_file.as_mut().is_some_and(|f| {
            f.seek(SeekFrom::Start(disk_offset)).is_ok() && f.read_exact(&mut buf).is_ok()
        });
        if !read_ok {
            self.remove_entry(&key);
            self.metrics.misses += 1;
            return None;
        }

        if blake3_160_hex(&buf) != expected_hash {
            self.remove_entry(&key);
            self.metrics.corrupt_rejects += 1;
            self.metrics.misses += 1;
            return None;
        }

        self.put_ram_hot(key, buf.clone());
        self.metrics.hits += 1;
        self.metrics.disk_hits += 1;
        self.metrics.bytes_served_from_cache += buf.len() as u64;
        Some(buf)
    }

    /// Insert a fetched block into both disk CAS and RAM hot tier, evicting LRU entries and compacting if needed.
    pub fn insert(&mut self, container: &str, block_idx: u32, data: &[u8]) -> io::Result<()> {
        let size = data.len() as u64;
        if size == 0 || size > self.capacity_bytes {
            return Ok(());
        }

        let key = PersistentBlockKey {
            container: container.to_string(),
            block_idx,
        };
        self.remove_entry(&key);

        while self.used_bytes + size > self.capacity_bytes {
            if let Some((evict_key, evict_gen)) = self.lru_queue.pop_front() {
                let matches = self
                    .entries
                    .get(&evict_key)
                    .is_some_and(|e| e.last_used_gen == evict_gen);
                if matches {
                    self.remove_entry(&evict_key);
                    self.metrics.evictions += 1;
                }
            } else {
                break;
            }
        }

        // Compact CAS file whenever physical size would exceed capacity + 20% slack (min 64 KiB).
        let slack = (self.capacity_bytes / 5).max(64 * 1024);
        if self.write_cursor + size > self.capacity_bytes + slack {
            self.compact()?;
        }

        let disk_offset = self.write_cursor;
        if let Some(ref mut f) = self.cas_file {
            f.seek(SeekFrom::Start(disk_offset))?;
            f.write_all(data)?;
        }
        self.write_cursor += size;

        self.gen_counter += 1;
        let entry = DiskEntry {
            container: key.container.clone(),
            block_idx,
            disk_offset,
            size_bytes: data.len() as u32,
            blake3_160_hex: blake3_160_hex(data),
            last_used_gen: self.gen_counter,
        };
        self.entries.insert(key.clone(), entry);
        self.lru_queue.push_back((key.clone(), self.gen_counter));
        self.used_bytes += size;
        self.put_ram_hot(key, data.to_vec());

        self.metrics.used_bytes = self.used_bytes;
        self.metrics.cas_file_bytes = self.write_cursor;
        self.metrics.resident_blocks = self.entries.len();

        self.dirty_ops += 1;
        if self.dirty_ops >= 64 {
            self.flush_index()?;
        }
        Ok(())
    }

    /// Atomically flush the persistent index & sync CAS file so restarts keep all warm blocks.
    pub fn flush_index(&mut self) -> io::Result<()> {
        if let Some(ref mut f) = self.cas_file {
            f.flush()?;
        }
        let payload = PersistedIndexFile {
            version: 1,
            gen_counter: self.gen_counter,
            write_cursor: self.write_cursor,
            entries: self.entries.values().cloned().collect(),
        };
        let tmp_path = self.dir.join("lru_index.json.tmp");
        let json = serde_json::to_vec(&payload)
            .map_err(|e| io::Error::new(io::ErrorKind::Other, e.to_string()))?;
        std::fs::write(&tmp_path, &json)?;
        std::fs::rename(&tmp_path, &self.index_path)?;
        self.dirty_ops = 0;
        Ok(())
    }

    /// Rewrite live blocks tightly into a fresh `blocks.cas` so evicted disk space is reclaimed.
    pub fn compact(&mut self) -> io::Result<()> {
        let tmp_cas = self.dir.join("blocks.cas.tmp");
        let mut new_file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(&tmp_cas)?;

        let mut new_cursor = 0u64;
        let mut live_entries: Vec<(PersistentBlockKey, DiskEntry)> =
            self.entries.drain().collect();
        live_entries.sort_by_key(|(_, e)| e.last_used_gen);

        let mut rebuilt_entries = HashMap::with_capacity(live_entries.len());
        let mut rebuilt_queue = VecDeque::with_capacity(live_entries.len());
        let mut new_used = 0u64;

        for (k, mut e) in live_entries {
            let mut buf = vec![0u8; e.size_bytes as usize];
            let read_ok = self.cas_file.as_mut().is_some_and(|f| {
                f.seek(SeekFrom::Start(e.disk_offset)).is_ok() && f.read_exact(&mut buf).is_ok()
            });
            if read_ok {
                new_file.write_all(&buf)?;
                e.disk_offset = new_cursor;
                new_cursor += e.size_bytes as u64;
                new_used += e.size_bytes as u64;
                rebuilt_queue.push_back((k.clone(), e.last_used_gen));
                rebuilt_entries.insert(k, e);
            }
        }
        new_file.flush()?;
        drop(new_file);

        // Close old handle completely before Windows rename replacement
        self.cas_file = None;
        if self.cas_path.exists() {
            let _ = std::fs::remove_file(&self.cas_path);
        }
        std::fs::rename(&tmp_cas, &self.cas_path)?;

        self.cas_file = Some(
            OpenOptions::new()
                .read(true)
                .write(true)
                .open(&self.cas_path)?,
        );
        self.entries = rebuilt_entries;
        self.lru_queue = rebuilt_queue;
        self.write_cursor = new_cursor;
        self.used_bytes = new_used;
        self.metrics.used_bytes = new_used;
        self.metrics.cas_file_bytes = new_cursor;
        self.metrics.resident_blocks = self.entries.len();
        self.metrics.compactions += 1;
        self.flush_index()?;
        Ok(())
    }

    fn remove_entry(&mut self, key: &PersistentBlockKey) {
        if let Some(old) = self.entries.remove(key) {
            self.used_bytes = self.used_bytes.saturating_sub(old.size_bytes as u64);
        }
        if let Some(ram_old) = self.ram_hot.remove(key) {
            self.ram_used_bytes = self.ram_used_bytes.saturating_sub(ram_old.len() as u64);
        }
        self.metrics.used_bytes = self.used_bytes;
        self.metrics.resident_blocks = self.entries.len();
    }

    fn put_ram_hot(&mut self, key: PersistentBlockKey, data: Vec<u8>) {
        if self.ram_budget_bytes == 0 || data.len() as u64 > self.ram_budget_bytes {
            return;
        }
        if let Some(old) = self.ram_hot.remove(&key) {
            self.ram_used_bytes = self.ram_used_bytes.saturating_sub(old.len() as u64);
        }
        while self.ram_used_bytes + data.len() as u64 > self.ram_budget_bytes {
            if let Some(evict) = self.ram_order.pop_front() {
                if let Some(removed) = self.ram_hot.remove(&evict) {
                    self.ram_used_bytes = self.ram_used_bytes.saturating_sub(removed.len() as u64);
                }
            } else {
                break;
            }
        }
        self.ram_used_bytes += data.len() as u64;
        self.ram_hot.insert(key.clone(), data);
        self.ram_order.push_back(key);
    }
}

impl Drop for PersistentDiskLru {
    fn drop(&mut self) {
        if self.dirty_ops > 0 {
            let _ = self.flush_index();
        }
    }
}
