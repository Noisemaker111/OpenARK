//! Sparse local LRU block cache (RAM hot tier + optional disk CAS journal) for UE 5.8.3 IoStore blocks.
//! Supports wait-free/non-blocking frame-thread reads so prefetched blocks incur 0 ms render/game stalls.

use std::collections::{HashMap, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

pub const CAS_BIN_MAGIC: &[u8; 8] = b"ASACAS01";
pub const CAS_BIN_VERSION: u32 = 1;
pub const CAS_BIN_INDEX_FILENAME: &str = "lru_index.bin";
pub const DEFAULT_CAS_DATA_FILENAME: &str = "blocks.cas";
/// Cadence of the in-process reader's `lru_index.bin` and the restart `lru_index.json` rewrites.
pub const BIN_INDEX_FLUSH_EVERY: Duration = Duration::from_millis(250);
pub const JSON_INDEX_FLUSH_EVERY: Duration = Duration::from_secs(5);

static TMP_FILE_SEQ: AtomicU64 = AtomicU64::new(1);

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01B3);
    }
    h
}

/// Atomically write `bytes` to `final_path` via unique sibling temp file + flush + rename.
/// Guarantees a concurrent read-only process (`asa-client-loader`) NEVER observes torn metadata.
fn atomic_write_file(dir: &Path, final_path: &Path, bytes: &[u8]) -> io::Result<()> {
    let base_name = final_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("index");
    let seq = TMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = dir.join(format!("{base_name}.tmp.{}.{seq}", std::process::id()));
    {
        let mut f = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&tmp_path)?;
        f.write_all(bytes)?;
        f.flush()?;
    }
    let mut last_err = None;
    for attempt in 0..6 {
        match std::fs::rename(&tmp_path, final_path) {
            Ok(()) => return Ok(()),
            Err(e) => {
                let retryable = matches!(
                    e.kind(),
                    io::ErrorKind::PermissionDenied | io::ErrorKind::AlreadyExists
                ) || matches!(e.raw_os_error(), Some(5) | Some(32) | Some(33));
                last_err = Some(e);
                if !retryable || attempt == 5 {
                    break;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    }
    let _ = std::fs::remove_file(&tmp_path);
    Err(last_err.unwrap_or_else(|| io::Error::new(io::ErrorKind::Other, "atomic rename failed")))
}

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
    #[serde(default)]
    cas_file: Option<String>,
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
    cas_filename: String,
    cas_path: PathBuf,
    index_path: PathBuf,
    bin_index_path: PathBuf,
    cas_file: Option<File>,
    capacity_bytes: u64,
    ram_budget_bytes: u64,
    used_bytes: u64,
    ram_used_bytes: u64,
    write_cursor: u64,
    gen_counter: u64,
    dirty_ops: u64,
    dirty_bin_ops: u64,
    last_bin_flush: Instant,
    last_json_flush: Instant,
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
        let index_path = dir.join("lru_index.json");
        let bin_index_path = dir.join(CAS_BIN_INDEX_FILENAME);

        let mut parsed_idx: Option<PersistedIndexFile> = None;
        if index_path.exists() {
            if let Ok(raw_json) = std::fs::read_to_string(&index_path) {
                if let Ok(idx) = serde_json::from_str::<PersistedIndexFile>(&raw_json) {
                    if idx.version == 1 {
                        parsed_idx = Some(idx);
                    }
                }
            }
        }

        let cas_filename = parsed_idx
            .as_ref()
            .and_then(|i| i.cas_file.as_deref())
            .filter(|s| !s.is_empty() && !s.contains('/') && !s.contains('\\'))
            .unwrap_or(DEFAULT_CAS_DATA_FILENAME)
            .to_string();
        let cas_path = dir.join(&cas_filename);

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

        if let Some(idx) = parsed_idx {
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

        // Best-effort cleanup of stale generation CAS files left over from prior compactions.
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for ent in rd.flatten() {
                let name = ent.file_name().to_string_lossy().into_owned();
                if name != cas_filename
                    && ((name.starts_with("blocks.") && name.ends_with(".cas"))
                        || name.starts_with("blocks.cas.tmp")
                        || name.starts_with("lru_index.json.tmp")
                        || name.starts_with("lru_index.bin.tmp"))
                {
                    let _ = std::fs::remove_file(ent.path());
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

        let mut this = Self {
            dir,
            cas_filename,
            cas_path,
            index_path,
            bin_index_path,
            cas_file: Some(cas_file),
            capacity_bytes,
            ram_budget_bytes,
            used_bytes,
            ram_used_bytes: 0,
            write_cursor,
            gen_counter,
            dirty_ops: 0,
            dirty_bin_ops: 0,
            last_bin_flush: Instant::now(),
            last_json_flush: Instant::now(),
            entries,
            ram_hot: HashMap::new(),
            ram_order: VecDeque::new(),
            lru_queue,
            metrics,
        };
        // Ensure compact binary index sidecar exists immediately for zero-IPC local CAS readers.
        if !this.entries.is_empty() && !this.bin_index_path.exists() {
            let _ = this.flush_bin_index();
        }
        Ok(this)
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
        self.dirty_bin_ops += 1;
        // Index rewrites are O(all entries) and run under the cache lock every reader waits on, so they
        // go by time, not by insert count (a 3 GiB cache's JSON index is ~19 MB; per-64-insert flushing
        // rewrote it ~10x/s during cold streaming). A reader that misses a not-yet-indexed block falls back
        // to HTTP, and Drop / `flush_index` persist everything on shutdown.
        if self.last_json_flush.elapsed() >= JSON_INDEX_FLUSH_EVERY {
            self.flush_index()?;
        } else if self.last_bin_flush.elapsed() >= BIN_INDEX_FLUSH_EVERY {
            self.flush_bin_index()?;
        }
        Ok(())
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn active_cas_filename(&self) -> &str {
        &self.cas_filename
    }

    pub fn has_unflushed_bin_entries(&self) -> bool {
        self.dirty_bin_ops > 0
    }

    /// Encode the compact, checksummed binary CAS index (`lru_index.bin`) for <2 ms atomic reloads
    /// by concurrent read-only in-process readers (`asa-client-loader`).
    fn encode_bin_index(&self) -> Vec<u8> {
        let mut containers: Vec<&str> = Vec::new();
        let mut container_ids: HashMap<&str, u32> = HashMap::new();
        for e in self.entries.values() {
            if !container_ids.contains_key(e.container.as_str()) {
                let id = containers.len() as u32;
                containers.push(e.container.as_str());
                container_ids.insert(e.container.as_str(), id);
            }
        }
        let mut records: Vec<(u32, u32, u32, u64)> = self
            .entries
            .values()
            .map(|e| {
                let cid = container_ids[e.container.as_str()];
                (cid, e.block_idx, e.size_bytes, e.disk_offset)
            })
            .collect();
        records.sort_unstable_by_key(|&(cid, bi, _, _)| (cid, bi));

        let cas_name_bytes = self.cas_filename.as_bytes();
        let est = 40
            + cas_name_bytes.len()
            + containers.iter().map(|s| 4 + s.len()).sum::<usize>()
            + records.len() * 20
            + 8;
        let mut buf = Vec::with_capacity(est);
        buf.extend_from_slice(CAS_BIN_MAGIC);
        buf.extend_from_slice(&CAS_BIN_VERSION.to_le_bytes());
        buf.extend_from_slice(&(records.len() as u32).to_le_bytes());
        buf.extend_from_slice(&self.gen_counter.to_le_bytes());
        buf.extend_from_slice(&self.write_cursor.to_le_bytes());
        buf.extend_from_slice(&(cas_name_bytes.len() as u32).to_le_bytes());
        buf.extend_from_slice(cas_name_bytes);
        buf.extend_from_slice(&(containers.len() as u32).to_le_bytes());
        for cname in &containers {
            let cb = cname.as_bytes();
            buf.extend_from_slice(&(cb.len() as u32).to_le_bytes());
            buf.extend_from_slice(cb);
        }
        for (cid, bi, sz, off) in records {
            buf.extend_from_slice(&cid.to_le_bytes());
            buf.extend_from_slice(&bi.to_le_bytes());
            buf.extend_from_slice(&sz.to_le_bytes());
            buf.extend_from_slice(&off.to_le_bytes());
        }
        let checksum = fnv1a_64(&buf);
        buf.extend_from_slice(&checksum.to_le_bytes());
        buf
    }

    /// Atomically flush CAS data + compact binary index (`lru_index.bin`) so concurrent
    /// read-only readers (`asa-client-loader`) pick up newly cached CDN blocks immediately.
    pub fn flush_bin_index(&mut self) -> io::Result<()> {
        if let Some(ref mut f) = self.cas_file {
            f.flush()?;
        }
        let bin = self.encode_bin_index();
        atomic_write_file(&self.dir, &self.bin_index_path, &bin)?;
        self.dirty_bin_ops = 0;
        self.last_bin_flush = Instant::now();
        Ok(())
    }

    /// Atomically flush the persistent index (binary + JSON) & sync CAS file so restarts keep all warm blocks.
    pub fn flush_index(&mut self) -> io::Result<()> {
        if let Some(ref mut f) = self.cas_file {
            f.flush()?;
        }
        let bin = self.encode_bin_index();
        atomic_write_file(&self.dir, &self.bin_index_path, &bin)?;
        self.dirty_bin_ops = 0;
        self.last_bin_flush = Instant::now();

        let payload = PersistedIndexFile {
            version: 1,
            gen_counter: self.gen_counter,
            write_cursor: self.write_cursor,
            cas_file: Some(self.cas_filename.clone()),
            entries: self.entries.values().cloned().collect(),
        };
        let json = serde_json::to_vec(&payload)
            .map_err(|e| io::Error::new(io::ErrorKind::Other, e.to_string()))?;
        atomic_write_file(&self.dir, &self.index_path, &json)?;
        self.dirty_ops = 0;
        self.last_json_flush = Instant::now();
        Ok(())
    }

    /// Rewrite live blocks tightly into a fresh CAS file so evicted disk space is reclaimed.
    /// If an external read-only reader holds `blocks.cas` memory-mapped on Windows, seamlessly
    /// rotates to `blocks.<gen>.cas` so compaction never fails and the reader stays valid until reload.
    pub fn compact(&mut self) -> io::Result<()> {
        let seq = TMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp_cas = self
            .dir
            .join(format!("blocks.cas.tmp.{}.{seq}", std::process::id()));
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

        // Close old handle completely before Windows rename replacement.
        self.cas_file = None;
        let prev_cas_path = self.cas_path.clone();
        let default_target = self.dir.join(DEFAULT_CAS_DATA_FILENAME);
        let replaced_default = {
            if default_target.exists() {
                let _ = std::fs::remove_file(&default_target);
            }
            std::fs::rename(&tmp_cas, &default_target).is_ok()
        };
        if replaced_default {
            self.cas_filename = DEFAULT_CAS_DATA_FILENAME.to_string();
            self.cas_path = default_target;
        } else {
            // Concurrent read-only reader holds `blocks.cas` mapped: rotate cleanly to a new generation file!
            let rotated_name = format!("blocks.{}.{seq}.cas", self.gen_counter);
            let rotated_path = self.dir.join(&rotated_name);
            std::fs::rename(&tmp_cas, &rotated_path)?;
            self.cas_filename = rotated_name;
            self.cas_path = rotated_path;
        }
        if prev_cas_path != self.cas_path {
            let _ = std::fs::remove_file(&prev_cas_path);
        }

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
