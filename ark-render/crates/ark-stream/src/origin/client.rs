use super::*;

/// Thread-safe streaming client shared across `FWindowsPlatformFile` hooks and all live
/// `FStreamFileHandle` instances.
pub struct OriginClient {
    pub(super) base_dir: Option<String>,
    pub(super) files: Arc<Vec<OriginFileMeta>>,
    pub(super) by_lower: HashMap<String, u32>,
    pub(super) dirs: HashSet<String>,
    pub(super) dir_children: HashMap<String, Vec<DirChild>>,
    pub(super) map_sublevels: HashMap<String, Vec<u32>>,
    pub(super) catalog_wire_bytes: usize,
    pub(super) read_ahead_blocks: usize,

    pub(super) transport: OriginTransport,
    pub(super) texwire_decoder: Option<Arc<dyn TexWireDecoder>>,
    pub(super) shutdown_flag: Arc<AtomicBool>,
    pub(super) flights: Arc<flights::FlightRegistry>,
    pub(super) cache: Arc<Mutex<BlockLruCache>>,
    pub(super) latencies: Mutex<LatencyReservoir>,
    pub(super) opened_unique: Mutex<HashSet<u32>>,
    pub(super) prefetched_maps: Mutex<HashSet<String>>,
    pub(super) prefetched_dirs: Mutex<HashSet<String>>,
    pub(super) dir_tiny_files: HashMap<String, Vec<u32>>,

    pub(super) files_opened: AtomicU64,
    pub(super) read_calls: AtomicU64,
    pub(super) raw_bytes_served: AtomicU64,
    /// Cumulative read-path stage nanoseconds (summed across reader threads).
    pub(super) read_lock_ns: AtomicU64,
    pub(super) read_disk_ns: AtomicU64,
    pub(super) read_decode_ns: AtomicU64,
    pub(super) read_copy_ns: AtomicU64,
    pub(super) read_net_ns: AtomicU64,
    pub(super) rpc_round_trips: AtomicU64,
    pub(super) http_range_requests: Arc<AtomicU64>,
    pub(super) texwire_decoded_blocks: Arc<AtomicU64>,
    pub(super) bg_tcp_reconnects: Arc<AtomicU64>,
    /// `file_id` of the newest `open_read` / newest opened `.umap` (`NO_FILE` = none yet).
    pub(super) last_opened: AtomicU32,
    pub(super) last_opened_umap: AtomicU32,
    pub(super) umap_opens: AtomicU64,
    pub(super) background_from_origin: AtomicU64,

    pub(super) prefetch_q: Arc<(Mutex<(VecDeque<PrefetchTask>, bool)>, Condvar)>,
    pub(super) prefetch_worker: Mutex<Option<JoinHandle<()>>>,
    #[cfg(windows)]
    pub(super) workshop: Arc<crate::workshop_origin::WorkshopOverlay>,
}

impl OriginClient {
    pub fn connect(cfg: OriginClientConfig) -> io::Result<Arc<Self>> {
        let shutdown_flag = Arc::new(AtomicBool::new(false));
        let http_range_requests = Arc::new(AtomicU64::new(0));
        let texwire_decoded_blocks = Arc::new(AtomicU64::new(0));
        let bg_tcp_reconnects = Arc::new(AtomicU64::new(0));

        let (transport, files_vec, catalog_wire_bytes, bg_kind): (
            OriginTransport,
            Vec<OriginFileMeta>,
            usize,
            Option<SocketAddr>,
        ) = if let Some(src) = cfg.source.clone() {
            (OriginTransport::Source(Arc::clone(&src)), src.files(), 0, None)
        } else if let Some(http_url) = HttpOriginUrl::parse(&cfg.server_addr) {
            let http_t: Arc<dyn HttpRangeTransport> = cfg.http_transport.clone().unwrap_or_else(|| {
                Arc::new(Http1KeepAliveTransport::new(
                    cfg.retry_policy,
                    Arc::clone(&shutdown_flag),
                ))
            });
            let cat_path = http_url.request_path("catalog.bin.zst");
            let resp = http_t.get(&http_url, &cat_path, None)?;
            if resp.status != 200 {
                return Err(io::Error::new(
                    io::ErrorKind::Other,
                    format!("HTTP {} fetching {cat_path}", resp.status),
                ));
            }
            let wire_len = resp.body.len();
            let raw = zstd_decompress_bytes(&resp.body)?;
            let files_vec = decode_file_table(&raw)?;
            let blocks = probe_blocks_caps(&http_url, http_t.as_ref(), catalog_fingerprint(&files_vec));
            (
                OriginTransport::Http {
                    url: http_url,
                    transport: http_t,
                    blocks,
                },
                files_vec,
                wire_len,
                None,
            )
        } else {
            let addr_str = cfg
                .server_addr
                .trim()
                .trim_start_matches("tcp://")
                .trim_end_matches('/');
            let addr = addr_str
                .to_socket_addrs()?
                .next()
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, format!("cannot resolve {addr_str}")))?;
            let mut fg_rpc = OriginRpcConn::connect(addr, cfg.retry_policy, Arc::clone(&shutdown_flag))?;
            let (files_vec, catalog_wire_bytes) = fg_rpc.fetch_file_table()?;
            (
                OriginTransport::Tcp(Mutex::new(fg_rpc)),
                files_vec,
                catalog_wire_bytes,
                Some(addr),
            )
        };

        let fp = match &cfg.source {
            Some(src) => src.fingerprint(),
            None => catalog_fingerprint(&files_vec),
        };
        let mut by_lower = HashMap::with_capacity(files_vec.len());
        let mut dirs: HashSet<String> = HashSet::with_capacity(16_384);
        let mut dir_sets: HashMap<String, HashMap<String, DirChild>> = HashMap::with_capacity(16_384);
        let mut map_sublevels: HashMap<String, Vec<u32>> = HashMap::new();
        let mut dir_tiny_files: HashMap<String, Vec<u32>> = HashMap::with_capacity(8192);

        for f in &files_vec {
            by_lower.insert(f.lower_path.clone(), f.file_id);
            if let Some(group) = map_group_from_path(&f.lower_path) {
                map_sublevels.entry(group).or_default().push(f.file_id);
            }
            if f.size > 0 && f.size <= ORIGIN_BLOCK_SIZE as u64 && f.lower_path.ends_with(".uasset") {
                if let Some(slash) = f.lower_path.rfind('/') {
                    let parent = &f.lower_path[..slash];
                    let list = dir_tiny_files.entry(parent.to_string()).or_default();
                    if list.len() < 16 {
                        list.push(f.file_id);
                    }
                }
            }
            // Populate parent directory chain + direct children with original casing.
            let mut cur_orig = f.rel_path.as_str();
            let mut cur_lower = f.lower_path.as_str();
            let mut child_is_dir = false;
            while let Some(slash) = cur_lower.rfind('/') {
                let parent_lower = &cur_lower[..slash];
                let leaf_orig = &cur_orig[slash + 1..];
                let leaf_lower = &cur_lower[slash + 1..];
                if !parent_lower.is_empty() && !leaf_lower.is_empty() {
                    dirs.insert(parent_lower.to_string());
                    dir_sets
                        .entry(parent_lower.to_string())
                        .or_default()
                        .entry(leaf_lower.to_string())
                        .or_insert_with(|| DirChild {
                            name: leaf_orig.to_string(),
                            lower_name: leaf_lower.to_string(),
                            is_dir: child_is_dir,
                        });
                }
                cur_orig = &cur_orig[..slash];
                cur_lower = parent_lower;
                child_is_dir = true;
            }
            if !cur_lower.is_empty() {
                dirs.insert(cur_lower.to_string());
            }
        }

        let dir_children: HashMap<String, Vec<DirChild>> = dir_sets
            .into_iter()
            .map(|(k, map)| {
                let mut v: Vec<DirChild> = map.into_values().collect();
                v.sort_by(|a, b| a.lower_name.cmp(&b.lower_name));
                (k, v)
            })
            .collect();

        let files = Arc::new(files_vec);
        let cache = Arc::new(Mutex::new(BlockLruCache::open_with_fingerprint(
            cfg.disk_cache_dir,
            cfg.max_ram_bytes,
            cfg.max_disk_bytes,
            fp,
        )?));

        let flights = Arc::new(flights::FlightRegistry::new());
        let prefetch_q = Arc::new((Mutex::new((VecDeque::with_capacity(64), false)), Condvar::new()));
        let mut worker_handle = None;
        let effective_decoder: Option<Arc<dyn TexWireDecoder>> = Some(
            cfg.texwire_decoder
                .clone()
                .unwrap_or_else(|| Arc::new(crate::texwire_codec::BuiltinTexWireDecoder)),
        );
        if cfg.enable_bg_prefetch {
            let bg_t = if let OriginTransport::Source(ref src) = transport {
                Some(BgTransport::Source(Arc::clone(src), Arc::clone(&files)))
            } else if let Some(addr) = bg_kind {
                OriginRpcConn::connect(addr, cfg.retry_policy, Arc::clone(&shutdown_flag))
                    .ok()
                    .map(BgTransport::Tcp)
            } else if let OriginTransport::Http { ref url, blocks, .. } = transport {
                let t: Arc<dyn HttpRangeTransport> = cfg.http_transport.clone().unwrap_or_else(|| {
                    Arc::new(Http1KeepAliveTransport::new(
                        cfg.retry_policy,
                        Arc::clone(&shutdown_flag),
                    ))
                });
                Some(BgTransport::Http {
                    url: url.clone(),
                    transport: t,
                    files: Arc::clone(&files),
                    blocks,
                })
            } else {
                None
            };
            if let Some(bg_transport) = bg_t {
                let q = Arc::clone(&prefetch_q);
                let c = Arc::clone(&cache);
                let dec = effective_decoder.clone();
                let http_cnt = Arc::clone(&http_range_requests);
                let tw_cnt = Arc::clone(&texwire_decoded_blocks);
                let bg_rc = Arc::clone(&bg_tcp_reconnects);
                let bg_files = Arc::clone(&files);
                let bg_flights = Arc::clone(&flights);
                if let Ok(h) = thread::Builder::new()
                    .name("ark-stream-prefetch".into())
                    .spawn(move || {
                        bg_prefetch_loop(bg_transport, q, c, dec, http_cnt, tw_cnt, bg_rc, bg_files, bg_flights)
                    })
                {
                    worker_handle = Some(h);
                }
            }
        }

        Ok(Arc::new(Self {
            base_dir: cfg.base_dir,
            files,
            by_lower,
            dirs,
            dir_children,
            map_sublevels,
            catalog_wire_bytes,
            read_ahead_blocks: cfg.read_ahead_blocks,
            transport,
            texwire_decoder: effective_decoder,
            shutdown_flag,
            flights,
            cache,
            latencies: Mutex::new(LatencyReservoir::new(16_384)),
            opened_unique: Mutex::new(HashSet::with_capacity(4096)),
            prefetched_maps: Mutex::new(HashSet::new()),
            prefetched_dirs: Mutex::new(HashSet::with_capacity(4096)),
            dir_tiny_files,
            files_opened: AtomicU64::new(0),
            read_calls: AtomicU64::new(0),
            raw_bytes_served: AtomicU64::new(0),
            read_lock_ns: AtomicU64::new(0),
            read_disk_ns: AtomicU64::new(0),
            read_decode_ns: AtomicU64::new(0),
            read_copy_ns: AtomicU64::new(0),
            read_net_ns: AtomicU64::new(0),
            rpc_round_trips: AtomicU64::new(1), // catalog fetch
            http_range_requests,
            texwire_decoded_blocks,
            bg_tcp_reconnects,
            last_opened: AtomicU32::new(NO_FILE),
            last_opened_umap: AtomicU32::new(NO_FILE),
            umap_opens: AtomicU64::new(0),
            background_from_origin: AtomicU64::new(0),
            prefetch_q,
            prefetch_worker: Mutex::new(worker_handle),
            #[cfg(windows)]
            workshop: Arc::new(crate::workshop_origin::WorkshopOverlay::new()),
        }))
    }

    /// Explicitly persists the L2 ring cache index (`ark-stream-l2.idx`) to disk.
    pub fn flush_cache_index(&self) -> io::Result<()> {
        if let Ok(mut c) = self.cache.lock() {
            c.flush_index()?;
        }
        Ok(())
    }

    pub fn shutdown(&self) {
        self.shutdown_flag.store(true, Ordering::Release);
        self.flights.close();
        self.stop_prefetch();
        let _ = self.flush_cache_index();
    }

    pub(super) fn resolve_meta(&self, raw_path: &str) -> Option<&OriginFileMeta> {
        let norm = normalize_virtual_path(raw_path, self.base_dir.as_deref())?;
        let &fid = self.by_lower.get(&norm)?;
        self.files.get(fid as usize)
    }

    #[cfg(windows)]
    pub fn mount_workshop_mod(&self, m: Arc<crate::workshop_origin::WorkshopMod>) {
        self.workshop.mount(m);
    }

    #[cfg(windows)]
    pub fn unmount_workshop_mod(&self, mod_id: u64) {
        self.workshop.unmount(mod_id);
    }

    #[cfg(windows)]
    pub fn workshop_mod_mounted(&self, mod_id: u64) -> bool {
        self.workshop.is_mounted(mod_id)
    }

    #[cfg(windows)]
    pub fn workshop_stats(&self) -> crate::workshop_origin::WorkshopOverlayStats {
        self.workshop.stats()
    }

    pub fn file_exists(&self, raw_path: &str) -> bool {
        if self.resolve_meta(raw_path).is_some() {
            return true;
        }
        #[cfg(windows)]
        if let Some(norm) = normalize_virtual_path(raw_path, self.base_dir.as_deref()) {
            return self.workshop.file_exists(&norm);
        }
        false
    }

    pub fn dir_exists(&self, raw_path: &str) -> bool {
        let Some(norm) = normalize_virtual_path(raw_path, self.base_dir.as_deref()) else {
            return false;
        };
        let norm = norm.trim_end_matches('/');
        if self.dirs.contains(norm) {
            return true;
        }
        #[cfg(windows)]
        if self.workshop.dir_exists(norm) {
            return true;
        }
        false
    }

    pub fn file_size(&self, raw_path: &str) -> i64 {
        if let Some(m) = self.resolve_meta(raw_path) {
            return m.size as i64;
        }
        #[cfg(windows)]
        if let Some(norm) = normalize_virtual_path(raw_path, self.base_dir.as_deref()) {
            if let Some(sz) = self.workshop.file_size(&norm) {
                return sz;
            }
        }
        -1
    }

    pub fn get_timestamp(&self, raw_path: &str) -> Option<i64> {
        if let Some(m) = self.resolve_meta(raw_path) {
            return Some(m.mtime_ticks);
        }
        #[cfg(windows)]
        if let Some(norm) = normalize_virtual_path(raw_path, self.base_dir.as_deref()) {
            return self.workshop.get_timestamp(&norm);
        }
        None
    }

    /// Returns direct children (original casing + `is_dir`) of a virtual directory, if present.
    pub fn list_dir(&self, raw_dir: &str) -> Option<&[DirChild]> {
        let norm = normalize_virtual_path(raw_dir, self.base_dir.as_deref())?;
        let norm = norm.trim_end_matches('/');
        self.dir_children.get(norm).map(Vec::as_slice)
    }

    /// Returns merged direct children from both the base catalog and dynamically mounted Workshop mods.
    pub fn list_dir_merged(&self, raw_dir: &str) -> Option<Vec<DirChild>> {
        let norm = normalize_virtual_path(raw_dir, self.base_dir.as_deref())?;
        let norm = norm.trim_end_matches('/');
        let base = self.dir_children.get(norm);
        #[cfg(windows)]
        let ws = self.workshop.list_dir(norm);
        #[cfg(not(windows))]
        let ws: Option<Vec<DirChild>> = None;
        match (base, ws) {
            (None, None) => None,
            (Some(b), None) => Some(b.clone()),
            (None, Some(w)) => Some(w),
            (Some(b), Some(w)) => {
                let mut map: HashMap<String, DirChild> = HashMap::with_capacity(b.len() + w.len());
                for c in b {
                    map.entry(c.lower_name.clone()).or_insert_with(|| c.clone());
                }
                for c in w {
                    map.entry(c.lower_name.clone()).or_insert(c);
                }
                let mut out: Vec<DirChild> = map.into_values().collect();
                out.sort_by(|a, b| a.lower_name.cmp(&b.lower_name));
                Some(out)
            }
        }
    }

    /// Opens a virtual file handle with zero network I/O until `read()` touches a byte range.
    /// When a `.umap` is opened, automatically queues background header prefetch of sibling
    /// sublevels for that map!
    pub fn open_read(self: &Arc<Self>, raw_path: &str) -> Option<OriginFileHandle> {
        let Some(meta) = self.resolve_meta(raw_path) else {
            #[cfg(windows)]
            {
                let norm = normalize_virtual_path(raw_path, self.base_dir.as_deref())?;
                let wh = self.workshop.open_read(&norm)?;
                self.files_opened.fetch_add(1, Ordering::Relaxed);
                return Some(OriginFileHandle::from_workshop(wh));
            }
            #[cfg(not(windows))]
            return None;
        };
        self.files_opened.fetch_add(1, Ordering::Relaxed);
        self.last_opened.store(meta.file_id, Ordering::Relaxed);
        if meta.lower_path.ends_with(".umap") {
            self.last_opened_umap.store(meta.file_id, Ordering::Relaxed);
            self.umap_opens.fetch_add(1, Ordering::Release);
        }
        if let Ok(mut u) = self.opened_unique.lock() {
            u.insert(meta.file_id);
        }
        // Predictive map prefetch: opening a map triggers non-blocking header prefetch of sibling sublevels.
        if let Some(group) = map_group_from_path(&meta.lower_path) {
            let should_trigger = self
                .prefetched_maps
                .lock()
                .map(|mut s| s.insert(group.clone()))
                .unwrap_or(false);
            if should_trigger {
                if let Some(fids) = self.map_sublevels.get(&group) {
                    self.enqueue_prefetch_blocks(fids.iter().take(32).map(|&fid| (fid, 0u32)).collect());
                }
            }
        } else if meta.size > 0
            && meta.size <= ORIGIN_BLOCK_SIZE as u64
            && meta.lower_path.ends_with(".uasset")
        {
            // Sibling tiny-asset prefetch: when UE4 loads one small Blueprint/Material `.uasset`,
            // batch-fetch up to 16 tiny (<= 64 KiB) siblings in the same directory on the background
            // thread in 1 parallel RTT instead of 16 serial foreground RTTs!
            if let Some(slash) = meta.lower_path.rfind('/') {
                let parent = &meta.lower_path[..slash];
                let should_trigger = self
                    .prefetched_dirs
                    .lock()
                    .map(|mut s| s.len() < 16_384 && s.insert(parent.to_string()))
                    .unwrap_or(false);
                if should_trigger {
                    if let Some(fids) = self.dir_tiny_files.get(parent) {
                        let blocks: Vec<(u32, u32)> = fids
                            .iter()
                            .filter(|&&fid| fid != meta.file_id)
                            .map(|&fid| (fid, 0u32))
                            .collect();
                        self.enqueue_prefetch_blocks(blocks);
                    }
                }
            }
        }
        Some(OriginFileHandle::new(self, meta, false))
    }

    /// Enqueues a non-blocking spatial prefetch hint (called periodically from Game Thread
    /// using `vis_oracle` camera position/velocity so visible & upcoming sublevels warm first).
    pub fn enqueue_spatial_hint(
        &self,
        x_cm: i32,
        y_cm: i32,
        vx_cm_s: i32,
        vy_cm_s: i32,
        radius_cm: i32,
        max_blocks: u32,
        map_filter: String,
    ) {
        let (lock, cvar) = &*self.prefetch_q;
        if let Ok(mut g) = lock.lock() {
            if !g.1 && g.0.len() < 32 {
                g.0.push_back(PrefetchTask::SpatialHint {
                    x_cm,
                    y_cm,
                    vx_cm_s,
                    vy_cm_s,
                    radius_cm,
                    max_blocks,
                    map_filter,
                });
                cvar.notify_one();
            }
        }
    }

    /// Enqueues specific `(file_id, block_idx)` pairs onto the background prefetch thread.
    pub fn enqueue_prefetch_blocks(&self, blocks: Vec<(u32, u32)>) {
        if blocks.is_empty() {
            return;
        }
        let (lock, cvar) = &*self.prefetch_q;
        if let Ok(mut g) = lock.lock() {
            if !g.1 && g.0.len() < 64 {
                g.0.push_back(PrefetchTask::Blocks(blocks));
                cvar.notify_one();
            }
        }
    }

    /// Returns `(file_id, world_xy, block_count)` for sublevels matching `map_filter`
    /// (resolving UE4 map package names like `Gen2`, `Aberration_P`, `ScorchedEarth_P`,
    /// `Valguero_P`, `Aquatica`, `Fjordur`, etc.) so the client's `vis_oracle` frustum
    /// can rank visible/ahead sublevels ahead of `[!CanSee]` zones across all 13 maps.
    pub fn sublevel_candidates(&self, map_filter: &str) -> Vec<(u32, (i32, i32), u32)> {
        self.files
            .iter()
            .filter_map(|f| {
                let xy = f.world_xy?;
                if !crate::maps::path_matches_map_filter(&f.lower_path, map_filter) {
                    return None;
                }
                let n_blk = f.size.div_ceil(ORIGIN_BLOCK_SIZE as u64).min(2) as u32;
                (n_blk > 0).then_some((f.file_id, xy, n_blk))
            })
            .collect()
    }

    /// Pre-warms descriptor (`.mod`, `mod.info`, `modmeta.info`) and initial tiny `.uasset`
    /// blocks for active Workshop mods on the background prefetch channel.
    pub fn prefetch_mod_ids(&self, mod_ids: &[u64]) -> usize {
        if mod_ids.is_empty() {
            return 0;
        }
        let mut blocks: Vec<(u32, u32)> = Vec::new();
        for &id in mod_ids {
            for rel in [
                format!("shootergame/content/mods/{id}.mod"),
                format!("shootergame/content/mods/{id}/mod.info"),
                format!("shootergame/content/mods/{id}/modmeta.info"),
            ] {
                if let Some(&fid) = self.by_lower.get(&rel) {
                    blocks.push((fid, 0));
                }
            }
            let mod_root = format!("shootergame/content/mods/{id}");
            if let Some(fids) = self.dir_tiny_files.get(&mod_root) {
                for &fid in fids.iter().take(16) {
                    blocks.push((fid, 0));
                }
            }
            if blocks.len() >= 64 {
                blocks.truncate(64);
                break;
            }
        }
        let n = blocks.len();
        self.enqueue_prefetch_blocks(blocks);
        n
    }

    /// Fetches missing blocks `[first_blk .. end_blk + adaptive_ra]` in ONE batched RPC or
    /// coalesced HTTP `206` Range GET, decompresses/decodes outside the cache lock, and queues
    /// background lookahead ONLY on proven sequential streams.
    ///
    /// Overlapping demand reads and background prefetch share one per-block
    /// single-flight (`flights`): this caller leads only the blocks nobody
    /// else has claimed, fetches/decodes/inserts those, frees their claims,
    /// and only then waits on the remaining leaders — so reversed overlapping
    /// batches cannot circular-wait. A leader failure frees its claims and a
    /// woken follower retries as the next leader.
    pub(super) fn fetch_blocks_batched(
        &self,
        file_id: u32,
        file_size: u64,
        first_blk: u32,
        end_blk: u32,
        seq_streak: u32,
    ) -> io::Result<()> {
        let total_blks = file_size.div_ceil(ORIGIN_BLOCK_SIZE as u64) as u32;
        let adaptive_ra = match seq_streak {
            0 => 0,
            1 => 2,
            2 => 4,
            _ => 8,
        }
        .min(self.read_ahead_blocks as u32);
        let ra_end = end_blk.saturating_add(adaptive_ra).min(total_blks);

        let mut delivered: HashSet<u64> = HashSet::new();
        loop {
            if self.shutdown_flag.load(Ordering::Acquire) {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "origin client is shut down"));
            }
            // Keep the cache check and claim atomic. Otherwise another reader
            // can insert and retire its claim between the two steps.
            let mut claim = {
                let cache = self.cache.lock().unwrap();
                let keys: Vec<_> = (first_blk..ra_end)
                    .map(|b| block_key(file_id, b))
                    .filter(|k| !delivered.contains(k) && !cache.contains_any(*k))
                    .collect();
                if keys.is_empty() {
                    break;
                }
                self.flights.claim(&keys)?
            };
            if !claim.has_owned() {
                claim.wait_for_waiting(&self.shutdown_flag)?;
                continue;
            }
            let owned: Vec<(u32, u32)> = claim.owned_keys().iter().map(|&k| split_block_key(k)).collect();
            let (inserted, res) = self.fetch_owned_blocks(&owned, end_blk);
            claim.complete_success(&inserted);
            claim.fail_remaining();
            res?;
            let fresh = inserted.iter().filter(|k| !delivered.contains(k)).count();
            delivered.extend(inserted);
            if fresh == 0 {
                // The origin answered with nothing new (or the cache evicted
                // what was just inserted): keep the old fetch-once outcome
                // instead of refetching forever — the handle's per-block
                // fallback reports any block still missing.
                break;
            }
        }

        // Pipeline next sequential window on the dedicated background prefetch connection
        // ONLY when the handle has proven a sequential read pattern (`seq_streak >= 2`).
        if seq_streak >= 2 && self.read_ahead_blocks > 0 && ra_end < total_blks {
            let bg_end = (ra_end + 8).min(total_blks);
            let bg_reqs: Vec<(u32, u32)> = (ra_end..bg_end).map(|b| (file_id, b)).collect();
            self.enqueue_prefetch_blocks(bg_reqs);
        }
        Ok(())
    }

    /// Fetches, decodes, and inserts exactly the claimed `missing` blocks for
    /// one file. Returns the cache keys actually inserted alongside the
    /// outcome, so the caller can complete/fail single-flight claims per
    /// block even when insertion fails partway through.
    pub(super) fn fetch_owned_blocks(&self, missing: &[(u32, u32)], end_blk: u32) -> (Vec<u64>, io::Result<()>) {
        let wire_blocks = match (|| -> io::Result<Vec<WireBlock>> {
            match &self.transport {
                OriginTransport::Tcp(rpc_mutex) => {
                    let mut rpc = rpc_mutex.lock().unwrap();
                    self.rpc_round_trips.fetch_add(1, Ordering::Relaxed);
                    Ok(rpc.read_blocks(missing)?)
                }
                OriginTransport::Http { .. } | OriginTransport::Source(_) => {
                    // Coalesce contiguous missing block indices into one request per run.
                    let mut all = Vec::with_capacity(missing.len());
                    for (fid, run_start, run_end) in block_runs(missing) {
                        let meta = self
                            .files
                            .get(fid as usize)
                            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "invalid file_id"))?;
                        self.rpc_round_trips.fetch_add(1, Ordering::Relaxed);
                        all.extend(match &self.transport {
                            OriginTransport::Source(src) => fetch_source_run(src.as_ref(), meta, run_start, run_end)?,
                            OriginTransport::Http { url, transport, blocks } => fetch_http_run(
                                url,
                                transport.as_ref(),
                                *blocks,
                                meta,
                                run_start,
                                run_end,
                                &self.http_range_requests,
                            )?,
                            OriginTransport::Tcp(_) => unreachable!(),
                        });
                    }
                    Ok(all)
                }
            }
        })() {
            Ok(v) => v,
            Err(e) => return (Vec::new(), Err(e)),
        };

        // Decompress / decode outside cache lock so background prefetch & other readers don't block.
        let dec_ref = self.texwire_decoder.as_deref();
        let mut decoded = Vec::with_capacity(wire_blocks.len());
        for wb in wire_blocks {
            let raw = match decompress_or_decode_block(
                &wb.wire_bytes,
                wb.raw_len as usize,
                wb.codec,
                wb.texwire.as_ref(),
                dec_ref,
            ) {
                Ok(raw) => raw,
                Err(e) => return (Vec::new(), Err(e)),
            };
            if wb.codec.is_texwire() {
                self.texwire_decoded_blocks.fetch_add(1, Ordering::Relaxed);
            }
            // If an `ark-texwire` envelope decoded a multi-block texture, split into aligned 64 KiB blocks.
            if wb.codec.is_texwire() && raw.len() > ORIGIN_BLOCK_SIZE {
                let mut off = 0usize;
                let mut bidx = wb.block_idx;
                let mut first_wire = Some(wb.wire_bytes);
                while off < raw.len() {
                    let take = ORIGIN_BLOCK_SIZE.min(raw.len() - off);
                    let slice = raw[off..off + take].to_vec();
                    let is_ra = bidx >= end_blk;
                    let wire_attr = first_wire.take().unwrap_or_default();
                    decoded.push((wb.file_id, bidx, Arc::new(slice), wire_attr, wb.codec, is_ra));
                    off += take;
                    bidx += 1;
                }
            } else {
                let is_ra = wb.block_idx >= end_blk;
                decoded.push((wb.file_id, wb.block_idx, Arc::new(raw), wb.wire_bytes, wb.codec, is_ra));
            }
        }

        let mut inserted = Vec::with_capacity(decoded.len());
        {
            let mut cache = self.cache.lock().unwrap();
            for (fid, bidx, raw, wire, codec, is_ra) in decoded {
                let key = block_key(fid, bidx);
                if let Err(e) = cache.put_decompressed(key, raw, &wire, codec, is_ra) {
                    return (inserted, Err(e));
                }
                inserted.push(key);
            }
        }
        (inserted, Ok(()))
    }

    /// Cache net-miss counter only: one lock, no latency-reservoir sort. Hot paths that
    /// just need fetch pressure must use this, never `metrics()` (which clones and sorts
    /// up to 16k latency samples on every call).
    pub fn net_misses_count(&self) -> u64 {
        self.cache.lock().map(|c| c.net_misses).unwrap_or(0)
    }

    pub(super) fn add_stage_ns(counter: &AtomicU64, t: Instant) {
        counter.fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
    }

    pub fn metrics(&self) -> OriginClientMetrics {
        let c = self.cache.lock().unwrap();
        let (samples, p50, p95, p99, max) = self.latencies.lock().unwrap().percentiles();
        let unique_opened = self.opened_unique.lock().map(|u| u.len() as u64).unwrap_or(0);
        let fg_reconnects = match &self.transport {
            OriginTransport::Tcp(rpc) => rpc.lock().map(|r| r.reconnects).unwrap_or(0),
            OriginTransport::Http { transport, .. } => transport.reconnect_count(),
            OriginTransport::Source(_) => 0,
        };
        let chunk = match &self.transport {
            OriginTransport::Source(src) => src.chunk_stats(),
            _ => None,
        };
        OriginClientMetrics {
            catalog_files: self.files.len(),
            catalog_wire_bytes: self.catalog_wire_bytes,
            files_opened: self.files_opened.load(Ordering::Relaxed),
            unique_files_opened: unique_opened,
            read_calls: self.read_calls.load(Ordering::Relaxed),
            raw_bytes_served: self.raw_bytes_served.load(Ordering::Relaxed),
            raw_bytes_fetched: c.raw_bytes_fetched,
            wire_bytes_fetched: c.wire_bytes_fetched,
            l1_ram_hits: c.l1_ram_hits,
            l2_disk_hits: c.l2_disk_hits,
            net_misses: c.net_misses,
            prefetch_blocks: c.prefetch_blocks,
            prefetch_hits: c.prefetch_hits,
            l1_evictions: c.l1_evictions,
            l2_evictions: c.l2_evictions,
            l1_bytes: c.ram_bytes,
            l2_bytes: c.disk_bytes,
            l2_peak_bytes: c.l2_peak_bytes,
            l2_restored_blocks: c.l2_restored_blocks,
            l2_corrupt_recoveries: c.l2_corrupt_recoveries,
            tcp_reconnects: fg_reconnects + self.bg_tcp_reconnects.load(Ordering::Relaxed),
            http_range_requests: self.http_range_requests.load(Ordering::Relaxed),
            texwire_decoded_blocks: self.texwire_decoded_blocks.load(Ordering::Relaxed),
            rpc_round_trips: self.rpc_round_trips.load(Ordering::Relaxed),
            latency_samples: samples,
            p50_us: p50,
            p95_us: p95,
            p99_us: p99,
            max_us: max,
            chunk,
            read_lock_ms: self.read_lock_ns.load(Ordering::Relaxed) as f64 / 1e6,
            read_disk_ms: self.read_disk_ns.load(Ordering::Relaxed) as f64 / 1e6,
            read_decode_ms: self.read_decode_ns.load(Ordering::Relaxed) as f64 / 1e6,
            read_copy_ms: self.read_copy_ns.load(Ordering::Relaxed) as f64 / 1e6,
            read_net_ms: self.read_net_ns.load(Ordering::Relaxed) as f64 / 1e6,
        }
    }

    pub fn measure_disk_bytes_on_fs(&self) -> u64 {
        self.cache.lock().unwrap().measure_disk_bytes_on_fs()
    }

    /// Cheap counters for a UI polling at ~20 Hz: never blocks on the block cache.
    pub fn live_counters(&self) -> LiveStreamCounters {
        let cache = self.cache.try_lock().ok().map(|c| (c.raw_bytes_fetched, c.wire_bytes_fetched));
        #[cfg(windows)]
        let ws = self.workshop.stats();
        #[cfg(not(windows))]
        let (ws_served, ws_net, ws_bg) = (0u64, 0u64, 0u64);
        #[cfg(windows)]
        let (ws_served, ws_net, ws_bg) = (ws.raw_bytes_served, ws.network_bytes, ws.background_bytes);
        let network_bytes = match &self.transport {
            OriginTransport::Source(src) => src.network_bytes().map(|b| b.saturating_add(ws_net)),
            _ => cache.map(|c| c.1.saturating_add(ws_net)),
        };
        LiveStreamCounters {
            raw_bytes_served: self.raw_bytes_served.load(Ordering::Relaxed).saturating_add(ws_served),
            raw_bytes_from_origin: cache.map(|c| c.0.saturating_add(ws_served)),
            network_bytes,
            files_opened: self.files_opened.load(Ordering::Relaxed),
            umap_opens: self.umap_opens.load(Ordering::Acquire),
            background_from_origin: self.background_from_origin.load(Ordering::Relaxed).saturating_add(ws_bg),
        }
    }

    /// Catalog path (original case) of the newest file the game opened (including Workshop mods).
    pub fn live_last_opened_path(&self) -> Option<String> {
        #[cfg(windows)]
        if let Some(p) = self.workshop.last_opened_path() {
            if self.last_opened.load(Ordering::Relaxed) == NO_FILE {
                return Some(p);
            }
        }
        self.last_opened_path().map(str::to_string)
    }

    /// Catalog path (original case) of the newest file the game opened.
    pub fn last_opened_path(&self) -> Option<&str> {
        self.path_of(self.last_opened.load(Ordering::Relaxed))
    }

    /// Lowercase catalog path of the newest `.umap` the game opened (map loads start here).
    pub fn last_opened_umap(&self) -> Option<&str> {
        let fid = self.last_opened_umap.load(Ordering::Relaxed);
        self.files.get(fid as usize).map(|m| m.lower_path.as_str())
    }

    pub(super) fn path_of(&self, fid: u32) -> Option<&str> {
        self.files.get(fid as usize).map(|m| m.rel_path.as_str())
    }
}

pub(super) const NO_FILE: u32 = u32::MAX;

impl Drop for OriginClient {
    fn drop(&mut self) {
        self.shutdown();
    }
}

pub(super) fn bg_prefetch_loop(
    mut transport: BgTransport,
    queue: Arc<(Mutex<(VecDeque<PrefetchTask>, bool)>, Condvar)>,
    cache: Arc<Mutex<BlockLruCache>>,
    texwire_decoder: Option<Arc<dyn TexWireDecoder>>,
    http_range_requests: Arc<AtomicU64>,
    texwire_decoded_blocks: Arc<AtomicU64>,
    bg_tcp_reconnects: Arc<AtomicU64>,
    files: Arc<Vec<OriginFileMeta>>,
    flights: Arc<flights::FlightRegistry>,
) {
    let (lock, cvar) = &*queue;
    let dec_ref = texwire_decoder.as_deref();
    loop {
        let task = {
            let Ok(mut g) = lock.lock() else { return };
            while g.0.is_empty() && !g.1 {
                let Ok(ng) = cvar.wait(g) else { return };
                g = ng;
            }
            if g.1 {
                return;
            }
            g.0.pop_front()
        };
        let Some(task) = task else { continue };
        // Single-flight with demand reads: prefetch claims only blocks nobody
        // else is fetching and never waits on a demand leader (skipped blocks
        // arrive via that leader's cache insert), so the lone background
        // thread can neither duplicate a demand fetch nor deadlock with one.
        // Its claim travels with the fetched blocks and is completed below,
        // after the decoded blocks reach the cache.
        let (wire_blocks, mut claim) = match (&mut transport, task) {
            (BgTransport::Tcp(rpc), PrefetchTask::Blocks(reqs)) => {
                let mut claim = {
                    let Ok(c) = cache.lock() else { return };
                    let keys: Vec<_> = reqs.into_iter()
                        .filter(|&(fid, bidx)| !c.contains_any(block_key(fid, bidx)))
                        .take(16)
                        .map(|(fid, b)| block_key(fid, b))
                        .collect();
                    let Ok(claim) = flights.claim(&keys) else { continue };
                    claim
                };
                if !claim.has_owned() {
                    continue;
                }
                let owned: Vec<(u32, u32)> = claim.owned_keys().iter().map(|&k| split_block_key(k)).collect();
                let prev_rc = rpc.reconnects;
                let res = rpc.read_blocks(&owned);
                if rpc.reconnects > prev_rc {
                    bg_tcp_reconnects.fetch_add(rpc.reconnects - prev_rc, Ordering::Relaxed);
                }
                match res {
                    Ok(v) => (v, claim),
                    Err(_) => {
                        claim.fail_remaining();
                        continue; // stay alive so later prefetch tasks recover after transient drop
                    }
                }
            }
            (
                BgTransport::Tcp(rpc),
                PrefetchTask::SpatialHint {
                    x_cm,
                    y_cm,
                    vx_cm_s,
                    vy_cm_s,
                    radius_cm,
                    max_blocks,
                    map_filter,
                },
            ) => {
                // Rank locally with the server's scoring, drop blocks already in L1/L2, and
                // fetch only the missing subset via READ_BLOCKS. The old OP12 round-trip
                // re-sent every ranked block on each ~2 s tick; the client then discarded
                // them as already-cached after paying wire+decompress. No RPC at all when
                // the ranked set is fully cached. Server OP12 handler unchanged (compat).
                let ranked = spatial_prefetch_blocks(
                    &files,
                    x_cm,
                    y_cm,
                    vx_cm_s,
                    vy_cm_s,
                    radius_cm,
                    (max_blocks as usize).min(64),
                    &map_filter,
                );
                let mut claim = {
                    let Ok(c) = cache.lock() else { return };
                    let keys: Vec<_> = ranked
                        .into_iter()
                        .filter(|&(fid, bidx)| !c.contains_any(block_key(fid, bidx)))
                        .map(|(fid, b)| block_key(fid, b))
                        .collect();
                    let Ok(claim) = flights.claim(&keys) else { continue };
                    claim
                };
                if !claim.has_owned() {
                    continue;
                }
                let owned: Vec<(u32, u32)> = claim.owned_keys().iter().map(|&k| split_block_key(k)).collect();
                let prev_rc = rpc.reconnects;
                let res = rpc.read_blocks(&owned);
                if rpc.reconnects > prev_rc {
                    bg_tcp_reconnects.fetch_add(rpc.reconnects - prev_rc, Ordering::Relaxed);
                }
                match res {
                    Ok(v) => (v, claim),
                    Err(_) => {
                        claim.fail_remaining();
                        continue;
                    }
                }
            }
            (bg @ (BgTransport::Http { .. } | BgTransport::Source(..)), PrefetchTask::Blocks(reqs)) => {
                let claim = {
                    let Ok(c) = cache.lock() else { return };
                    let keys: Vec<_> = reqs.into_iter()
                        .filter(|&(fid, bidx)| !c.contains_any(block_key(fid, bidx)))
                        .take(16)
                        .map(|(fid, b)| block_key(fid, b))
                        .collect();
                    let Ok(claim) = flights.claim(&keys) else { continue };
                    claim
                };
                if !claim.has_owned() {
                    continue;
                }
                let owned: Vec<(u32, u32)> = claim.owned_keys().iter().map(|&k| split_block_key(k)).collect();
                // Coalesce contiguous same-file blocks into one request per run.
                let mut out = Vec::new();
                for (fid, start, end) in block_runs(&owned) {
                    let fetched = match &*bg {
                        BgTransport::Http { url, transport: ht, files, blocks } => files
                            .get(fid as usize)
                            .map(|meta| fetch_http_run(url, ht.as_ref(), *blocks, meta, start, end, &http_range_requests)),
                        BgTransport::Source(src, files) => files
                            .get(fid as usize)
                            .map(|meta| fetch_source_run(src.as_ref(), meta, start, end)),
                        BgTransport::Tcp(_) => None,
                    };
                    if let Some(Ok(v)) = fetched {
                        out.extend(v);
                    }
                }
                (out, claim)
            }
            (BgTransport::Http { .. } | BgTransport::Source(..), PrefetchTask::SpatialHint { .. }) => {
                // HTTP/source origins rank sublevels client-side via `sublevel_candidates` -> `Blocks`.
                continue;
            }
        };

        let mut decoded = Vec::with_capacity(wire_blocks.len());
        for wb in wire_blocks {
            let key = block_key(wb.file_id, wb.block_idx);
            let already = cache.lock().map(|c| c.contains_any(key)).unwrap_or(true);
            if already {
                continue;
            }
            if let Ok(raw) = decompress_or_decode_block(
                &wb.wire_bytes,
                wb.raw_len as usize,
                wb.codec,
                wb.texwire.as_ref(),
                dec_ref,
            ) {
                if wb.codec.is_texwire() {
                    texwire_decoded_blocks.fetch_add(1, Ordering::Relaxed);
                }
                if wb.codec.is_texwire() && raw.len() > ORIGIN_BLOCK_SIZE {
                    let mut off = 0usize;
                    let mut bidx = wb.block_idx;
                    let mut first_wire = Some(wb.wire_bytes);
                    while off < raw.len() {
                        let take = ORIGIN_BLOCK_SIZE.min(raw.len() - off);
                        let slice = raw[off..off + take].to_vec();
                        let wire_attr = first_wire.take().unwrap_or_default();
                        decoded.push((block_key(wb.file_id, bidx), Arc::new(slice), wire_attr, wb.codec));
                        off += take;
                        bidx += 1;
                    }
                } else {
                    decoded.push((key, Arc::new(raw), wb.wire_bytes, wb.codec));
                }
            }
        }
        let mut inserted: Vec<u64> = Vec::new();
        if !decoded.is_empty() {
            if let Ok(mut c) = cache.lock() {
                for (key, raw, wire, codec) in decoded {
                    if !c.contains_any(key) && c.put_decompressed(key, raw, &wire, codec, true).is_ok() {
                        inserted.push(key);
                    }
                }
            }
        }
        claim.complete_success(&inserted);
        claim.fail_remaining();
    }
}
