use super::*;

/// Block resolved under the lock: L1 hit, or disk slice to `pread`+decode after release.
pub enum BlockSnapshot {
    Ram(Arc<Vec<u8>>),
    Disk {
        file: Arc<File>,
        offset: u64,
        wire_len: usize,
        raw_len: usize,
        codec: WireCodec,
        was_prefetch: bool,
    },
}

pub struct BlockLruCache {
    pub(super) disk_dir: Option<PathBuf>,
    pub(super) ring_file: Option<Arc<File>>,
    pub(super) ring_write_pos: u64,
    pub(super) max_ram_bytes: usize,
    pub(super) max_disk_bytes: usize,
    pub(super) catalog_fingerprint: u64,
    pub(super) remaining_write_budget: u64,
    pub(super) dirty_writes: u64,
    pub(super) last_index_flush: Instant,

    pub(super) ram: HashMap<u64, BlockRamEntry>,
    pub(super) ram_lru: VecDeque<(u64, u64)>,
    pub(super) ram_bytes: usize,

    pub(super) disk: HashMap<u64, BlockDiskEntry>,
    pub(super) ring_order: VecDeque<(u64, u64, usize)>,
    pub(super) disk_bytes: usize,

    pub(super) next_gen: u64,

    pub l1_ram_hits: u64,
    pub l2_disk_hits: u64,
    pub net_misses: u64,
    pub prefetch_blocks: u64,
    pub prefetch_hits: u64,
    pub l1_evictions: u64,
    pub l2_evictions: u64,
    pub raw_bytes_fetched: u64,
    pub wire_bytes_fetched: u64,
    pub l2_peak_bytes: usize,
    pub l2_restored_blocks: u64,
    pub l2_corrupt_recoveries: u64,
}

impl BlockLruCache {
    pub fn new(disk_dir: Option<PathBuf>, max_ram_bytes: usize, max_disk_bytes: usize) -> io::Result<Self> {
        Self::open_with_fingerprint(disk_dir, max_ram_bytes, max_disk_bytes, 0)
    }

    /// Opens the single-file L2 ring cache (`ark-stream-l2.bin`) and reloads persisted entries
    /// from `ark-stream-l2.idx` when valid & matching `catalog_fingerprint`. If the index is
    /// missing, corrupt, truncated, or exceeds the configured cap, cleanly resets the ring.
    pub fn open_with_fingerprint(
        disk_dir: Option<PathBuf>,
        max_ram_bytes: usize,
        max_disk_bytes: usize,
        catalog_fingerprint: u64,
    ) -> io::Result<Self> {
        let mut ring_file = None;
        let mut ring_write_pos = 0u64;
        let mut disk = HashMap::with_capacity(4096);
        let mut ring_order = VecDeque::with_capacity(4096);
        let mut disk_bytes = 0usize;
        let mut l2_restored_blocks = 0u64;
        let mut l2_corrupt_recoveries = 0u64;

        if let Some(ref d) = disk_dir {
            fs::create_dir_all(d)?;
            if max_disk_bytes > 0 {
                let bin_path = d.join(L2_RING_FILE_NAME);
                let idx_path = d.join(L2_INDEX_FILE_NAME);
                // A hot-swapped predecessor may still be writing its final index.
                super::handoff::wait_for_handoff_index(d);
                let idx_existed = idx_path.exists();

                if idx_existed {
                    if let Some(loaded) = try_load_ring_index(
                        &idx_path,
                        &bin_path,
                        max_disk_bytes,
                        catalog_fingerprint,
                    ) {
                        if let Ok(f) = OpenOptions::new().read(true).write(true).open(&bin_path) {
                            l2_restored_blocks = loaded.disk.len() as u64;
                            // An old bounded cache can have live data beyond its wrap cursor.
                            ring_write_pos = if max_disk_bytes == KEEP_DOWNLOADS_BYTES {
                                f.metadata()?.len()
                            } else {
                                loaded.ring_write_pos
                            };
                            disk = loaded.disk;
                            ring_order = loaded.ring_order;
                            disk_bytes = loaded.disk_bytes;
                            ring_file = Some(Arc::new(f));
                        }
                    }
                    if ring_file.is_none() {
                        l2_corrupt_recoveries = 1;
                        let _ = fs::remove_file(&idx_path);
                    }
                }

                if ring_file.is_none() {
                    ring_file = Some(Arc::new(
                        OpenOptions::new()
                            .create(true)
                            .read(true)
                            .write(true)
                            .truncate(true)
                            .open(&bin_path)?,
                    ));
                }
            }
        }

        Ok(Self {
            disk_dir,
            ring_file,
            ring_write_pos,
            max_ram_bytes: max_ram_bytes.max(4 * 1024 * 1024),
            max_disk_bytes,
            catalog_fingerprint,
            remaining_write_budget: 0,
            dirty_writes: 0,
            last_index_flush: Instant::now(),
            ram: HashMap::with_capacity(1024),
            ram_lru: VecDeque::with_capacity(2048),
            ram_bytes: 0,
            disk,
            ring_order,
            disk_bytes,
            next_gen: 1,
            l1_ram_hits: 0,
            l2_disk_hits: 0,
            net_misses: 0,
            prefetch_blocks: 0,
            prefetch_hits: 0,
            l1_evictions: 0,
            l2_evictions: 0,
            raw_bytes_fetched: 0,
            wire_bytes_fetched: 0,
            l2_peak_bytes: disk_bytes,
            l2_restored_blocks,
            l2_corrupt_recoveries,
        })
    }

    /// Atomically persists the live L2 ring index to `ark-stream-l2.idx` (temp file + rename)
    /// so subsequent launches hit >95–100% warm L2 cache with zero cold re-fetches.
    pub fn flush_index(&mut self) -> io::Result<()> {
        let Some(dir) = self.disk_dir.clone() else {
            return Ok(());
        };
        let Some(bytes) = self.index_bytes(self.max_disk_bytes)? else {
            return Ok(());
        };
        let tmp_path = dir.join("ark-stream-l2.idx.tmp");
        {
            let mut out = File::create(&tmp_path)?;
            out.write_all(&bytes)?;
            out.flush()?;
        }
        fs::rename(&tmp_path, dir.join(L2_INDEX_FILE_NAME))?;
        self.dirty_writes = 0;
        self.last_index_flush = Instant::now();
        Ok(())
    }

    /// The `ark-stream-l2.idx` bytes for the live entries (header records `cap`). None without
    /// a ring file.
    pub(super) fn index_bytes(&self, cap: usize) -> io::Result<Option<Vec<u8>>> {
        let Some(f) = &self.ring_file else {
            return Ok(None);
        };
        // Ring writes are positional `pwrite`s (unbuffered): nothing to flush.
        let bin_len = f.metadata()?.len();

        // Every live key has a queue entry. When lengths match there are no
        // stale entries, so serialize in FIFO order without building a second
        // index or staging a vector of references under the read-path lock.
        let mut seen = (self.ring_order.len() != self.disk.len())
            .then(|| HashSet::with_capacity(self.disk.len()));
        let mut body = Vec::with_capacity(self.disk.len() * L2_INDEX_ENTRY_LEN);
        for &(k, off, _) in &self.ring_order {
            let Some(e) = self.disk.get(&k) else { continue };
            if e.offset != off || seen.as_mut().is_some_and(|keys| !keys.insert(k)) {
                continue;
            }
            body.extend_from_slice(&k.to_le_bytes());
            body.extend_from_slice(&e.offset.to_le_bytes());
            body.extend_from_slice(&(e.wire_len as u32).to_le_bytes());
            body.extend_from_slice(&(e.raw_len as u32).to_le_bytes());
            body.push(e.codec as u8);
            body.push(u8::from(e.from_prefetch));
            body.extend_from_slice(&[0u8; 2]);
        }

        let mut header = Vec::with_capacity(L2_INDEX_HEADER_LEN + body.len());
        header.extend_from_slice(&L2_INDEX_MAGIC);
        header.extend_from_slice(&L2_INDEX_VERSION.to_le_bytes());
        header.extend_from_slice(&(ORIGIN_BLOCK_SIZE as u32).to_le_bytes());
        header.extend_from_slice(&(cap as u64).to_le_bytes());
        header.extend_from_slice(&self.ring_write_pos.to_le_bytes());
        header.extend_from_slice(&bin_len.to_le_bytes());
        header.extend_from_slice(&self.catalog_fingerprint.to_le_bytes());
        let count = body.len() / L2_INDEX_ENTRY_LEN;
        debug_assert_eq!(count, self.disk.len());
        header.extend_from_slice(&(count as u32).to_le_bytes());
        header.extend_from_slice(&0u32.to_le_bytes()); // reserved
        let mut hasher = Sha256::new();
        hasher.update(&header[8..56]);
        hasher.update(&body);
        let sha: [u8; 32] = hasher.finalize().into();
        header.extend_from_slice(&sha);
        debug_assert_eq!(header.len(), L2_INDEX_HEADER_LEN);
        header.extend_from_slice(&body);
        Ok(Some(header))
    }

    pub(super) fn alloc_gen(&mut self) -> u64 {
        let g = self.next_gen;
        self.next_gen = self.next_gen.wrapping_add(1).max(1);
        g
    }

    pub fn contains_any(&self, key: u64) -> bool {
        self.ram.contains_key(&key) || self.disk.contains_key(&key)
    }

    /// Looks up a block in L1 RAM.
    pub fn lookup_ram(&mut self, key: u64) -> Option<Arc<Vec<u8>>> {
        let gen_id = self.alloc_gen();
        if let Some(entry) = self.ram.get_mut(&key) {
            entry.gen_id = gen_id;
            if entry.from_prefetch && !entry.counted_prefetch_hit {
                entry.counted_prefetch_hit = true;
                self.prefetch_hits += 1;
            }
            let data = Arc::clone(&entry.data);
            self.ram_lru.push_back((key, gen_id));
            self.l1_ram_hits += 1;
            self.compact_ram_lru();
            return Some(data);
        }
        None
    }

    /// Resolves a block under the lock WITHOUT disk IO/decode: L1 clones, L2 becomes a
    /// `Disk` snapshot loaded via `pread` after the lock drops. Hit accounting unchanged.
    pub fn snapshot_block(&mut self, key: u64) -> Option<BlockSnapshot> {
        if let Some(hit) = self.lookup_ram(key) {
            return Some(BlockSnapshot::Ram(hit));
        }
        let d = self.disk.get_mut(&key)?;
        let was_prefetch = d.from_prefetch && !d.counted_prefetch_hit;
        if was_prefetch {
            d.counted_prefetch_hit = true;
        }
        Some(BlockSnapshot::Disk {
            file: Arc::clone(self.ring_file.as_ref()?),
            offset: d.offset,
            wire_len: d.wire_len,
            raw_len: d.raw_len,
            codec: d.codec,
            was_prefetch,
        })
    }

    /// Loads + decodes a `Disk` snapshot with NO lock held (`pread` + decompress).
    /// `Raw` blocks reuse the wire buffer instead of copying it again.
    pub fn load_disk_snapshot(
        file: &File,
        offset: u64,
        wire_len: usize,
        raw_len: usize,
        codec: WireCodec,
    ) -> io::Result<Vec<u8>> {
        let mut wire = vec![0u8; wire_len];
        read_at_exact(file, offset, &mut wire)?;
        match codec {
            WireCodec::Raw => {
                if wire.len() != raw_len {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, "raw len mismatch"));
                }
                Ok(wire)
            }
            other => decompress_block_with(&wire, raw_len, other),
        }
    }

    /// Promotes a lock-free-decoded block into L1 and books the L2 hit. Brief lock only.
    pub fn finish_disk_hit(&mut self, key: u64, raw: Arc<Vec<u8>>, was_prefetch: bool) {
        self.insert_ram(key, raw, false);
        self.l2_disk_hits += 1;
        if was_prefetch {
            self.prefetch_hits += 1;
        }
    }

    /// Drops a disk entry whose bytes failed to load/decode so the caller re-fetches it.
    pub fn evict_disk_block(&mut self, key: u64) {
        if let Some(removed) = self.disk.remove(&key) {
            self.disk_bytes = self.disk_bytes.saturating_sub(removed.wire_len);
            self.dirty_writes += 1;
        }
    }

    /// Reads from L1 RAM or single-file L2 ring cache (promoting to L1 on L2 hit).
    /// If a persisted L2 block fails read/decompression, evicts that entry and returns `Ok(None)`
    /// so the caller transparently re-fetches from the origin.
    pub fn get(&mut self, key: u64) -> io::Result<Option<Arc<Vec<u8>>>> {
        match self.snapshot_block(key) {
            Some(BlockSnapshot::Ram(hit)) => Ok(Some(hit)),
            Some(BlockSnapshot::Disk { file, offset, wire_len, raw_len, codec, was_prefetch }) => {
                match Self::load_disk_snapshot(&file, offset, wire_len, raw_len, codec) {
                    Ok(raw_vec) => {
                        let raw = Arc::new(raw_vec);
                        self.finish_disk_hit(key, Arc::clone(&raw), was_prefetch);
                        Ok(Some(raw))
                    }
                    Err(_) => {
                        self.evict_disk_block(key);
                        Ok(None)
                    }
                }
            }
            None => Ok(None),
        }
    }

    /// Inserts an already-decompressed block + its wire representation into L2 ring file and L1 RAM.
    pub fn put_decompressed(
        &mut self,
        key: u64,
        raw: Arc<Vec<u8>>,
        wire_bytes: &[u8],
        codec: WireCodec,
        from_prefetch: bool,
    ) -> io::Result<()> {
        if from_prefetch {
            self.prefetch_blocks += 1;
        } else {
            self.net_misses += 1;
        }
        self.raw_bytes_fetched += raw.len() as u64;
        self.wire_bytes_fetched += wire_bytes.len() as u64;
        // Store native raw/LZ4/Zstd representation in L2 so persisted warm reads require 0 ms
        // texture re-transcode (`docs/TEXTURE_WIRE_40X.md` Section 6).
        if codec.is_texwire() {
            let (l2_wire, l2_codec) = compress_block_with(&raw, WireCodec::Lz4)?;
            self.insert_disk(key, &l2_wire, raw.len(), l2_codec, from_prefetch)?;
        } else {
            self.insert_disk(key, wire_bytes, raw.len(), codec, from_prefetch)?;
        }
        self.insert_ram(key, raw, from_prefetch);
        Ok(())
    }

    pub(super) fn insert_ram(&mut self, key: u64, data: Arc<Vec<u8>>, from_prefetch: bool) {
        let len = data.len();
        if len > self.max_ram_bytes {
            return;
        }
        if let Some(prev) = self.ram.remove(&key) {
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
            key,
            BlockRamEntry {
                data,
                gen_id,
                from_prefetch,
                counted_prefetch_hit: false,
            },
        );
        self.ram_lru.push_back((key, gen_id));
    }

    pub(super) fn evict_ring_front(&mut self) {
        if let Some((old_k, old_off, _old_len)) = self.ring_order.pop_front() {
            if self.disk.get(&old_k).is_some_and(|e| e.offset == old_off) {
                if let Some(removed) = self.disk.remove(&old_k) {
                    self.disk_bytes = self.disk_bytes.saturating_sub(removed.wire_len);
                    self.l2_evictions += 1;
                }
            }
        }
    }

    pub(super) fn insert_disk(
        &mut self,
        key: u64,
        wire_bytes: &[u8],
        raw_len: usize,
        codec: WireCodec,
        from_prefetch: bool,
    ) -> io::Result<()> {
        let wlen = wire_bytes.len();
        if self.ring_file.is_none() || self.max_disk_bytes == 0 || wlen > self.max_disk_bytes {
            return Ok(());
        }
        if self.max_disk_bytes == KEEP_DOWNLOADS_BYTES {
            if self.disk.contains_key(&key) {
                return Ok(());
            }
            // Recheck free space every 16 MiB. Leave room for saves and index
            // checkpoints. If space runs low keep serving from RAM and never wrap.
            if self.remaining_write_budget < wlen as u64 {
                let dir = self.disk_dir.as_ref().expect("open data file has a directory");
                let free = fs2::available_space(dir).unwrap_or(0);
                self.remaining_write_budget = free.saturating_sub(1 << 30).min(16 << 20);
            }
            if self.remaining_write_budget < wlen as u64
                || self.ring_write_pos.saturating_add(wlen as u64) > self.max_disk_bytes as u64
            {
                return Ok(());
            }
            self.remaining_write_budget -= wlen as u64;
        }
        if let Some(prev) = self.disk.remove(&key) {
            self.disk_bytes = self.disk_bytes.saturating_sub(prev.wire_len);
        }

        let cap = self.max_disk_bytes as u64;
        // If this block doesn't fit before end-of-ring, evict remaining tail entries and wrap to 0.
        if self.ring_write_pos + (wlen as u64) > cap {
            let prev_pos = self.ring_write_pos;
            while let Some(&(old_k, old_off, _)) = self.ring_order.front() {
                let stale = !self.disk.get(&old_k).is_some_and(|e| e.offset == old_off);
                if stale || old_off >= prev_pos {
                    self.evict_ring_front();
                } else {
                    break;
                }
            }
            self.ring_write_pos = 0;
        }

        let start = self.ring_write_pos;
        let end = start + wlen as u64;
        // Evict any front entries overlapped by [start, end) or exceeding cap.
        while let Some(&(old_k, old_off, old_len)) = self.ring_order.front() {
            let stale = !self.disk.get(&old_k).is_some_and(|e| e.offset == old_off);
            let old_end = old_off + old_len as u64;
            let overlaps = old_off < end && old_end > start;
            if stale || overlaps || self.disk_bytes.saturating_add(wlen) > self.max_disk_bytes {
                self.evict_ring_front();
            } else {
                break;
            }
        }

        if let Some(ref f) = self.ring_file {
            write_at_exact(f, start, wire_bytes)?;
        }
        self.ring_write_pos = end;
        self.disk_bytes += wlen;
        if self.disk_bytes > self.l2_peak_bytes {
            self.l2_peak_bytes = self.disk_bytes;
        }
        self.disk.insert(
            key,
            BlockDiskEntry {
                offset: start,
                wire_len: wlen,
                raw_len,
                codec,
                from_prefetch,
                counted_prefetch_hit: false,
            },
        );
        self.ring_order.push_back((key, start, wlen));
        self.dirty_writes += 1;
        // Periodically checkpoint index so unexpected process termination retains warm L2 cache.
        if self.dirty_writes >= (self.disk.len() as u64 / 32).clamp(256, 8192)
            || (self.dirty_writes > 0 && self.last_index_flush.elapsed() >= Duration::from_secs(5))
        {
            let _ = self.flush_index();
        }
        Ok(())
    }

    pub(super) fn evict_ram_one(&mut self) -> bool {
        while let Some((k, g)) = self.ram_lru.pop_front() {
            if self.ram.get(&k).is_some_and(|e| e.gen_id == g) {
                if let Some(removed) = self.ram.remove(&k) {
                    self.ram_bytes = self.ram_bytes.saturating_sub(removed.data.len());
                    self.l1_evictions += 1;
                    return true;
                }
            }
        }
        false
    }

    pub(super) fn compact_ram_lru(&mut self) {
        if self.ram_lru.len() > self.ram.len().saturating_mul(4).max(2048) {
            let mut live: Vec<(u64, u64)> = self.ram.iter().map(|(k, v)| (*k, v.gen_id)).collect();
            live.sort_unstable_by_key(|(_, g)| *g);
            self.ram_lru = live.into();
        }
    }

    pub fn measure_disk_bytes_on_fs(&self) -> u64 {
        let Some(ref dir) = self.disk_dir else { return 0 };
        let p = dir.join(L2_RING_FILE_NAME);
        fs::metadata(p).map(|m| m.len()).unwrap_or(0)
    }
}

impl Drop for BlockLruCache {
    fn drop(&mut self) {
        if self.dirty_writes > 0 {
            let _ = self.flush_index();
        }
    }
}

