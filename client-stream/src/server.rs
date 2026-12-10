//! Live UE 5.8.3 IoStore HTTP/1.1 Block-Streaming Server & Keep-Alive Client.
//! Serves raw `.ucas` blocks via HTTP/1.1 keep-alive (single block, HTTP Range, and multi-block batch)
//! matching UE 5.8.3 `FOnDemandHttpIoDispatcher` semantics, with optional Zstd wire compression
//! and optional calibrated WAN RTT simulation for real-network latency benchmarks.

use crate::cache::{PersistentDiskLru, PersistentLruMetrics};
use crate::origin::{coalesce_block_ranges, HttpOriginClient};
use crate::readahead::{ContainerLayout, ReadaheadConfig, ReadaheadState};
use crate::utoc::IoStoreContainer;
use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// One origin fetch of one block that other readers can wait on instead of fetching it again.
pub struct Flight {
    result: Mutex<Option<Result<Arc<Vec<u8>>, String>>>,
    cv: Condvar,
    pub prefetch: bool,
}

impl Flight {
    fn new(prefetch: bool) -> Self {
        Self {
            result: Mutex::new(None),
            cv: Condvar::new(),
            prefetch,
        }
    }

    fn complete(&self, r: Result<Arc<Vec<u8>>, String>) {
        let mut g = self.result.lock().unwrap();
        *g = Some(r);
        self.cv.notify_all();
    }

    fn wait(&self) -> Result<Arc<Vec<u8>>, String> {
        let mut g = self.result.lock().unwrap();
        loop {
            if let Some(r) = g.as_ref() {
                return r.clone();
            }
            g = self.cv.wait(g).unwrap();
        }
    }
}

/// Foreground/background split of origin traffic plus demand-read stall samples for `/stats`.
#[derive(Debug, Default)]
pub struct ProxyCounters {
    pub demand_origin_requests: AtomicU64,
    pub demand_origin_bytes: AtomicU64,
    pub demand_joined_prefetch: AtomicU64,
    pub demand_joined_demand: AtomicU64,
    pub prefetch_origin_requests: AtomicU64,
    pub prefetch_origin_bytes: AtomicU64,
    pub prefetch_fetched_blocks: AtomicU64,
    pub prefetch_failures: AtomicU64,
    stall_us: Mutex<VecDeque<u32>>,
}

const STALL_SAMPLES: usize = 8192;

impl ProxyCounters {
    fn record_stall(&self, us: u64) {
        if let Ok(mut q) = self.stall_us.lock() {
            if q.len() == STALL_SAMPLES {
                q.pop_front();
            }
            q.push_back(us.min(u32::MAX as u64) as u32);
        }
    }

    /// `(samples, p50_us, p95_us, p99_us)` over the most recent demand reads.
    pub fn stall_percentiles(&self) -> (usize, u32, u32, u32) {
        let Ok(q) = self.stall_us.lock() else {
            return (0, 0, 0, 0);
        };
        let mut v: Vec<u32> = q.iter().copied().collect();
        drop(q);
        if v.is_empty() {
            return (0, 0, 0, 0);
        }
        v.sort_unstable();
        let at = |p: f64| v[((v.len() - 1) as f64 * p).round() as usize];
        (v.len(), at(0.50), at(0.95), at(0.99))
    }
}

/// Background prefetch queue shared by the proxy's demand path and its worker threads.
pub struct ReadaheadShared {
    pub state: Mutex<ReadaheadState>,
    layouts: Vec<Option<Arc<ContainerLayout>>>,
    containers: Arc<Vec<IoStoreContainer>>,
    queue: Mutex<VecDeque<(usize, Vec<u32>)>>,
    queued_blocks: AtomicUsize,
    cv: Condvar,
    stop: AtomicBool,
    max_queued_blocks: usize,
    /// Prefetch origin ranges are split at this size so the demand-priority gate can act between them.
    pub prefetch_max_range_bytes: u64,
    /// `(prefetch requests on the wire, demand fetches on the wire)`.
    gate: Mutex<(usize, usize)>,
    gate_cv: Condvar,
    /// Prefetch requests allowed on the wire while no demand fetch is / while one is.
    pub prefetch_parallel_idle: usize,
    pub prefetch_parallel_under_demand: usize,
}

/// Holds one slot of the demand-priority gate for the duration of an origin request.
struct GateSlot<'a> {
    sh: &'a ReadaheadShared,
    prefetch: bool,
}

impl ReadaheadShared {
    /// Demand never waits; prefetch waits while the wire already carries its share.
    fn enter(&self, prefetch: bool) -> GateSlot<'_> {
        let mut g = self.gate.lock().unwrap();
        if prefetch {
            loop {
                let limit = if g.1 > 0 {
                    self.prefetch_parallel_under_demand
                } else {
                    self.prefetch_parallel_idle
                };
                if g.0 < limit.max(1) || self.stop.load(Ordering::Relaxed) {
                    break;
                }
                g = self.gate_cv.wait(g).unwrap();
            }
            g.0 += 1;
        } else {
            g.1 += 1;
        }
        GateSlot { sh: self, prefetch }
    }
}

impl Drop for GateSlot<'_> {
    fn drop(&mut self) {
        let mut g = self.sh.gate.lock().unwrap();
        if self.prefetch {
            g.0 -= 1;
        } else {
            g.1 -= 1;
        }
        self.sh.gate_cv.notify_all();
    }
}

const PREFETCH_JOB_MAX_BLOCKS: usize = 32;
/// Learned readahead run-length hazard, persisted in the cache dir across sessions.
pub const HAZARD_FILENAME: &str = "readahead_hazard.json";

impl ReadaheadShared {
    fn enqueue(&self, ci: usize, blocks: Vec<u32>) {
        if blocks.is_empty() {
            return;
        }
        let mut runs: Vec<Vec<u32>> = Vec::new();
        for bi in blocks {
            match runs.last_mut() {
                Some(r) if *r.last().unwrap() + 1 == bi && r.len() < PREFETCH_JOB_MAX_BLOCKS => r.push(bi),
                _ => runs.push(vec![bi]),
            }
        }
        let mut dropped: Vec<(usize, Vec<u32>)> = Vec::new();
        {
            let mut q = self.queue.lock().unwrap();
            for r in runs {
                self.queued_blocks.fetch_add(r.len(), Ordering::Relaxed);
                q.push_back((ci, r));
            }
            while self.queued_blocks.load(Ordering::Relaxed) > self.max_queued_blocks {
                let Some(old) = q.pop_front() else { break };
                self.queued_blocks.fetch_sub(old.1.len(), Ordering::Relaxed);
                dropped.push(old);
            }
        }
        if !dropped.is_empty() {
            let mut st = self.state.lock().unwrap();
            for (dci, bs) in dropped {
                for bi in bs {
                    st.drop_stale(dci, bi);
                }
            }
        }
        self.cv.notify_all();
    }

    fn next_job(&self) -> Option<(usize, Vec<u32>)> {
        let mut q = self.queue.lock().unwrap();
        loop {
            if self.stop.load(Ordering::Relaxed) {
                return None;
            }
            if let Some(job) = q.pop_front() {
                self.queued_blocks.fetch_sub(job.1.len(), Ordering::Relaxed);
                return Some(job);
            }
            q = self.cv.wait(q).unwrap();
        }
    }
}

pub struct ProxyBackend {
    pub origin: HttpOriginClient,
    pub cache: Mutex<PersistentDiskLru>,
    pub force_origin: bool,
    pub max_range_bytes: u64,
    pub counters: ProxyCounters,
    /// Single-flight registry: `(container_idx, block_idx)` -> the one fetch in progress for it.
    inflight: Mutex<HashMap<(usize, u32), Arc<Flight>>>,
    pub readahead: Option<Arc<ReadaheadShared>>,
}

impl ProxyBackend {
    pub fn new(origin: HttpOriginClient, cache: PersistentDiskLru, force_origin: bool) -> Self {
        Self {
            origin,
            cache: Mutex::new(cache),
            force_origin,
            max_range_bytes: 8 * 1024 * 1024,
            counters: ProxyCounters::default(),
            inflight: Mutex::new(HashMap::new()),
            readahead: None,
        }
    }

    /// Proxy with predictive readahead: `cfg.workers` background threads pull predicted blocks from the
    /// origin into the persistent LRU while foreground reads wait on their own round trip.
    pub fn with_readahead(
        origin: HttpOriginClient,
        cache: PersistentDiskLru,
        force_origin: bool,
        containers: Arc<Vec<IoStoreContainer>>,
        cfg: ReadaheadConfig,
    ) -> Arc<Self> {
        let layouts = containers
            .iter()
            .map(|c| {
                (force_origin || c.ucas_size == 0).then(|| Arc::new(ContainerLayout::build(c)))
            })
            .collect();
        let workers = cfg.workers.max(1);
        let mut state = ReadaheadState::new(cfg.clone());
        // A previous session's learned run-length hazard (same game files, same odds) beats the prior.
        let hazard_path = cache.dir().join(HAZARD_FILENAME);
        if let Some(seed) = cfg.hazard_seed.as_deref() {
            state.seed_hazard(seed);
        } else if let Ok(raw) = std::fs::read(&hazard_path) {
            if let Ok(table) = serde_json::from_slice::<Vec<(u32, u32)>>(&raw) {
                state.seed_hazard(&table);
            }
        }
        let shared = Arc::new(ReadaheadShared {
            max_queued_blocks: cfg.max_queued_blocks.max(PREFETCH_JOB_MAX_BLOCKS),
            state: Mutex::new(state),
            layouts,
            containers,
            queue: Mutex::new(VecDeque::new()),
            queued_blocks: AtomicUsize::new(0),
            cv: Condvar::new(),
            stop: AtomicBool::new(false),
            prefetch_max_range_bytes: 512 * 1024,
            gate: Mutex::new((0, 0)),
            gate_cv: Condvar::new(),
            // Measured link 70.4 MB/s, one CDN connection 18.17 MB/s: a demand read that lands next to 3
            // prefetch transfers still gets ~17.6 MB/s, and while it is on the wire only 2 more may start
            // (3 flows x 18.17 fit the link), so speculation never meaningfully slows a foreground read.
            prefetch_parallel_idle: workers.min(3),
            prefetch_parallel_under_demand: 2,
        });
        Arc::new_cyclic(|weak: &Weak<ProxyBackend>| {
            for i in 0..workers {
                let w = weak.clone();
                let sh = shared.clone();
                let _ = thread::Builder::new()
                    .name(format!("readahead-{i}"))
                    .spawn(move || {
                        while let Some((ci, blocks)) = sh.next_job() {
                            let Some(px) = w.upgrade() else { return };
                            px.run_prefetch_job(&sh, ci, &blocks);
                        }
                    });
            }
            let mut px = ProxyBackend::new(origin, cache, force_origin);
            px.readahead = Some(shared);
            px
        })
    }

    pub fn flush_cache(&self) -> io::Result<()> {
        let dir = if let Ok(mut guard) = self.cache.lock() {
            guard.flush_index()?;
            Some(guard.dir().to_path_buf())
        } else {
            None
        };
        if let Some(dir) = dir {
            self.save_hazard(&dir)?;
        }
        Ok(())
    }

    /// Persist the learned readahead hazard next to the LRU so the next session starts calibrated.
    pub fn save_hazard(&self, dir: &std::path::Path) -> io::Result<()> {
        let Some(sh) = &self.readahead else { return Ok(()) };
        let table = sh.state.lock().unwrap().hazard_table();
        let tmp = dir.join(format!("{HAZARD_FILENAME}.tmp"));
        std::fs::write(&tmp, serde_json::to_vec(&table).unwrap_or_default())?;
        std::fs::rename(&tmp, dir.join(HAZARD_FILENAME))
    }

    pub fn cache_metrics(&self) -> Option<PersistentLruMetrics> {
        self.cache.lock().ok().map(|g| g.metrics.clone())
    }

    /// `/stats` view of readahead usefulness, origin traffic split and demand stall percentiles.
    pub fn readahead_stats(&self) -> serde_json::Value {
        let c = &self.counters;
        let (samples, p50, p95, p99) = c.stall_percentiles();
        let ra = self.readahead.as_ref().map(|sh| {
            let m = sh.state.lock().unwrap().snapshot();
            serde_json::json!({
                "metrics": m,
                "usefulness_pct": (m.usefulness_pct() * 100.0).round() / 100.0,
                "queued_blocks": sh.queued_blocks.load(Ordering::Relaxed),
            })
        });
        serde_json::json!({
            "enabled": self.readahead.is_some(),
            "readahead": ra,
            "demand_origin_requests": c.demand_origin_requests.load(Ordering::Relaxed),
            "demand_origin_bytes": c.demand_origin_bytes.load(Ordering::Relaxed),
            "demand_joined_prefetch": c.demand_joined_prefetch.load(Ordering::Relaxed),
            "demand_joined_demand": c.demand_joined_demand.load(Ordering::Relaxed),
            "prefetch_origin_requests": c.prefetch_origin_requests.load(Ordering::Relaxed),
            "prefetch_origin_bytes": c.prefetch_origin_bytes.load(Ordering::Relaxed),
            "prefetch_fetched_blocks": c.prefetch_fetched_blocks.load(Ordering::Relaxed),
            "prefetch_failures": c.prefetch_failures.load(Ordering::Relaxed),
            "demand_stall_samples": samples,
            "demand_stall_p50_us": p50,
            "demand_stall_p95_us": p95,
            "demand_stall_p99_us": p99,
        })
    }

    /// Fetch `items` (blocks this caller registered flights for) from the origin, insert them into the
    /// LRU, then publish each result to its flight. Every flight is completed, even on error.
    fn fetch_fill(
        &self,
        container: &IoStoreContainer,
        ci: usize,
        items: &[(u32, Arc<Flight>)],
        demand: Option<&ServerCounters>,
        max_range_bytes: u64,
    ) -> io::Result<HashMap<u32, Arc<Vec<u8>>>> {
        let prefetch = demand.is_none();
        let mut flights: HashMap<u32, Arc<Flight>> = HashMap::with_capacity(items.len());
        let mut missing: Vec<(usize, u64, u32)> = Vec::with_capacity(items.len());
        for (bi, f) in items {
            let b = *bi as usize;
            missing.push((b, container.compression_blocks[b].offset, container.block_slot_len(b)));
            flights.insert(*bi, f.clone());
        }
        // Block slots tile the .ucas with no gaps, so gap 0 still merges every contiguous run and never
        // re-downloads a neighbouring block that is cached or already in flight for another reader.
        let groups = coalesce_block_ranges(&missing, 0, max_range_bytes);
        let mut out = HashMap::with_capacity(items.len());
        let mut first_err: Option<io::Error> = None;
        for g in groups {
            let fetched = if first_err.is_none() {
                let _slot = self.readahead.as_ref().map(|sh| sh.enter(prefetch));
                self.origin.fetch_ucas_range(&container.name, g.start, g.end)
            } else {
                Err(io::Error::new(io::ErrorKind::Other, "earlier origin range failed"))
            };
            match fetched {
                Ok(bytes) => {
                    let (req, by) = if prefetch {
                        (&self.counters.prefetch_origin_requests, &self.counters.prefetch_origin_bytes)
                    } else {
                        (&self.counters.demand_origin_requests, &self.counters.demand_origin_bytes)
                    };
                    req.fetch_add(1, Ordering::Relaxed);
                    by.fetch_add(bytes.len() as u64, Ordering::Relaxed);
                    if let Some(sc) = demand {
                        sc.origin_fetches.fetch_add(1, Ordering::Relaxed);
                        sc.origin_bytes_fetched.fetch_add(bytes.len() as u64, Ordering::Relaxed);
                    }
                    let mut landed = Vec::with_capacity(g.blocks.len());
                    {
                        let mut cache = self.cache.lock().unwrap();
                        for &(bi, off, sz) in &g.blocks {
                            let rel = (off - g.start) as usize;
                            let slot = Arc::new(bytes[rel..rel + sz as usize].to_vec());
                            let _ = cache.insert(&container.name, bi as u32, &slot);
                            landed.push((bi as u32, slot));
                        }
                    }
                    // Cache first, then retire flights: a newcomer sees either the flight or the bytes.
                    let mut infl = self.inflight.lock().unwrap();
                    for (bi, slot) in landed {
                        infl.remove(&(ci, bi));
                        if let Some(f) = flights.get(&bi) {
                            f.complete(Ok(slot.clone()));
                        }
                        out.insert(bi, slot);
                    }
                }
                Err(e) => {
                    let msg = e.to_string();
                    let mut infl = self.inflight.lock().unwrap();
                    for &(bi, _, _) in &g.blocks {
                        infl.remove(&(ci, bi as u32));
                        if let Some(f) = flights.get(&(bi as u32)) {
                            f.complete(Err(msg.clone()));
                        }
                    }
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
            }
        }
        match first_err {
            Some(e) => Err(e),
            None => Ok(out),
        }
    }

    fn run_prefetch_job(&self, sh: &ReadaheadShared, ci: usize, blocks: &[u32]) {
        let Some(container) = sh.containers.get(ci) else { return };
        let mut mine: Vec<(u32, Arc<Flight>)> = Vec::with_capacity(blocks.len());
        {
            let mut infl = self.inflight.lock().unwrap();
            let cache = self.cache.lock().unwrap();
            let mut st = sh.state.lock().unwrap();
            for &bi in blocks {
                if (bi as usize) >= container.compression_blocks.len() || !st.claim(ci, bi) {
                    continue;
                }
                if infl.contains_key(&(ci, bi)) || cache.contains(&container.name, bi) {
                    st.release(ci, bi);
                    continue;
                }
                let f = Arc::new(Flight::new(true));
                infl.insert((ci, bi), f.clone());
                mine.push((bi, f));
            }
        }
        if mine.is_empty() {
            return;
        }
        let res = self.fetch_fill(container, ci, &mine, None, sh.prefetch_max_range_bytes);
        let mut st = sh.state.lock().unwrap();
        match res {
            Ok(got) => {
                self.counters
                    .prefetch_fetched_blocks
                    .fetch_add(got.len() as u64, Ordering::Relaxed);
                for (bi, _) in &mine {
                    if got.contains_key(bi) {
                        st.mark_landed(ci, *bi);
                    } else {
                        st.mark_failed(ci, *bi);
                    }
                }
            }
            Err(_) => {
                self.counters.prefetch_failures.fetch_add(1, Ordering::Relaxed);
                for (bi, _) in &mine {
                    st.mark_failed(ci, *bi);
                }
            }
        }
    }

    /// Foreground demand read of a contiguous ascending block run: cache, then join any in-flight fetch
    /// (prefetch or another reader), then fetch the rest from the origin itself. Predicted neighbours are
    /// queued before the origin round trip starts, so they travel in parallel with it.
    pub fn resolve_blocks(
        &self,
        container: &IoStoreContainer,
        ci: usize,
        blocks: &[usize],
        server: &ServerCounters,
    ) -> io::Result<Vec<Arc<Vec<u8>>>> {
        let t0 = Instant::now();
        let r = self.resolve_blocks_inner(container, ci, blocks, server, true);
        if r.is_ok() && !blocks.is_empty() {
            self.counters.record_stall(t0.elapsed().as_micros() as u64);
        }
        r
    }

    fn resolve_blocks_inner(
        &self,
        container: &IoStoreContainer,
        ci: usize,
        blocks: &[usize],
        server: &ServerCounters,
        notify_readahead: bool,
    ) -> io::Result<Vec<Arc<Vec<u8>>>> {
        if blocks.is_empty() {
            return Ok(Vec::new());
        }
        if notify_readahead {
            if let Some(sh) = &self.readahead {
                if let Some(Some(layout)) = sh.layouts.get(ci) {
                    let pred = sh.state.lock().unwrap().on_access(
                        layout,
                        ci,
                        blocks[0] as u32,
                        *blocks.last().unwrap() as u32,
                    );
                    sh.enqueue(ci, pred);
                }
            }
        }

        let mut out: Vec<Option<Arc<Vec<u8>>>> = vec![None; blocks.len()];
        {
            let mut cache = self.cache.lock().unwrap();
            for (i, &bi) in blocks.iter().enumerate() {
                if let Some(b) = cache.get(&container.name, bi as u32) {
                    server.cache_hits.fetch_add(1, Ordering::Relaxed);
                    out[i] = Some(Arc::new(b));
                }
            }
        }

        let mut joins: Vec<(usize, Arc<Flight>)> = Vec::new();
        let mut mine: Vec<(u32, Arc<Flight>)> = Vec::new();
        let mut mine_idx: Vec<usize> = Vec::new();
        {
            let mut infl = self.inflight.lock().unwrap();
            let mut cache = self.cache.lock().unwrap();
            for (i, &bi) in blocks.iter().enumerate() {
                if out[i].is_some() {
                    continue;
                }
                let key = (ci, bi as u32);
                if let Some(f) = infl.get(&key) {
                    if f.prefetch {
                        self.counters.demand_joined_prefetch.fetch_add(1, Ordering::Relaxed);
                    } else {
                        self.counters.demand_joined_demand.fetch_add(1, Ordering::Relaxed);
                    }
                    joins.push((i, f.clone()));
                } else if let Some(b) = cache.get(&container.name, bi as u32) {
                    server.cache_hits.fetch_add(1, Ordering::Relaxed);
                    out[i] = Some(Arc::new(b));
                } else {
                    let f = Arc::new(Flight::new(false));
                    infl.insert(key, f.clone());
                    mine.push((bi as u32, f));
                    mine_idx.push(i);
                }
            }
        }

        if !mine.is_empty() {
            let got = self.fetch_fill(container, ci, &mine, Some(server), self.max_range_bytes)?;
            for (k, (bi, _)) in mine.iter().enumerate() {
                out[mine_idx[k]] = got.get(bi).cloned();
            }
        }

        for (i, f) in joins {
            match f.wait() {
                Ok(b) => out[i] = Some(b),
                Err(_) => {
                    // The flight we joined failed (e.g. prefetch origin error): fetch it ourselves.
                    let mut again =
                        self.resolve_blocks_inner(container, ci, &blocks[i..=i], server, false)?;
                    out[i] = again.pop();
                }
            }
        }

        out.into_iter()
            .map(|o| o.ok_or_else(|| io::Error::new(io::ErrorKind::Other, "block unresolved")))
            .collect()
    }
}

impl Drop for ProxyBackend {
    fn drop(&mut self) {
        if let Some(sh) = &self.readahead {
            sh.stop.store(true, Ordering::Relaxed);
            let _q = sh.queue.lock().unwrap();
            sh.cv.notify_all();
            drop(_q);
            let _g = sh.gate.lock().unwrap();
            sh.gate_cv.notify_all();
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireCompression {
    /// Serve raw `.ucas` bytes verbatim (zero CPU; optimal for already-Oodle-compressed blocks).
    Passthrough,
    /// Compress every block on the wire with Zstd (level 3) to benchmark wire ratio & CPU cost.
    ForceZstd,
    /// Smart mode: Zstd-compress only uncompressed blocks (`method == 0`); passthrough Oodle (`method != 0`).
    AdaptiveZstd,
}

#[derive(Debug, Default)]
pub struct ServerCounters {
    pub requests: AtomicU64,
    pub blocks_served: AtomicU64,
    pub raw_bytes_read: AtomicU64,
    pub wire_bytes_sent: AtomicU64,
    pub cache_hits: AtomicU64,
    pub origin_fetches: AtomicU64,
    pub origin_bytes_fetched: AtomicU64,
    pub hot_ranges: Mutex<HashMap<(u64, u32), u32>>,
}

const MAX_TRACKED_HOT_RANGES: usize = 16_384;

impl ServerCounters {
    pub fn record_ucas_range(&self, start: u64, len: usize) {
        if let Ok(mut map) = self.hot_ranges.lock() {
            let key = (start, len.min(u32::MAX as usize) as u32);
            if let Some(c) = map.get_mut(&key) {
                *c = c.saturating_add(1);
            } else if map.len() < MAX_TRACKED_HOT_RANGES {
                map.insert(key, 1);
            }
        }
    }

    pub fn snapshot_top_hot_ranges(&self, max_top: usize) -> (usize, Vec<serde_json::Value>) {
        let Ok(map) = self.hot_ranges.lock() else {
            return (0, Vec::new());
        };
        let unique = map.len();
        let mut items: Vec<((u64, u32), u32)> = map.iter().map(|(&k, &v)| (k, v)).collect();
        drop(map);
        items.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.0.cmp(&b.0.0)));
        items.truncate(max_top);
        let json = items
            .into_iter()
            .map(|((off, len), n)| {
                serde_json::json!({
                    "off": format!("0x{:x}", off),
                    "len": len,
                    "n": n,
                })
            })
            .collect();
        (unique, json)
    }
}

#[derive(Debug, Clone, Default)]
pub struct HealthMetadata {
    pub origin_url: Option<String>,
    pub watch_pid: Option<u32>,
}

pub struct LiveIoStoreServer {
    pub addr: SocketAddr,
    pub counters: Arc<ServerCounters>,
    pub proxy: Option<Arc<ProxyBackend>>,
    stop: Arc<AtomicBool>,
    flushed: AtomicBool,
    handle: Option<JoinHandle<()>>,
}

impl LiveIoStoreServer {
    /// Start a live multi-threaded HTTP/1.1 keep-alive IoStore block server bound to `bind_addr`.
    pub fn start(
        containers: Arc<Vec<IoStoreContainer>>,
        bind_addr: &str,
        wire_compression: WireCompression,
        simulated_rtt_ms: u64,
    ) -> io::Result<Self> {
        Self::start_with_health(
            containers,
            bind_addr,
            wire_compression,
            simulated_rtt_ms,
            None,
            HealthMetadata::default(),
        )
    }

    /// Start a live IoStore server with an optional upstream HTTP origin + persistent bounded disk LRU cache.
    pub fn start_with_proxy(
        containers: Arc<Vec<IoStoreContainer>>,
        bind_addr: &str,
        wire_compression: WireCompression,
        simulated_rtt_ms: u64,
        proxy: Option<Arc<ProxyBackend>>,
    ) -> io::Result<Self> {
        Self::start_with_health(
            containers,
            bind_addr,
            wire_compression,
            simulated_rtt_ms,
            proxy,
            HealthMetadata::default(),
        )
    }

    /// Start a live IoStore server with explicit `/health` readiness metadata (`origin_url`, `watch_pid`).
    pub fn start_with_health(
        containers: Arc<Vec<IoStoreContainer>>,
        bind_addr: &str,
        wire_compression: WireCompression,
        simulated_rtt_ms: u64,
        proxy: Option<Arc<ProxyBackend>>,
        health: HealthMetadata,
    ) -> io::Result<Self> {
        let listener = TcpListener::bind(bind_addr)?;
        let addr = listener.local_addr()?;

        let effective_origin = health
            .origin_url
            .or_else(|| proxy.as_ref().map(|p| p.origin.origin_url().to_string()));
        let health_json = Arc::new(
            serde_json::json!({
                "ok": true,
                "service": crate::daemon::SERVICE_NAME,
                "pid": std::process::id(),
                "listen_addr": addr.to_string(),
                "origin_url": effective_origin,
                "containers": containers.len(),
                "watch_pid": health.watch_pid,
            })
            .to_string()
            .into_bytes(),
        );

        let mut name_map = HashMap::new();
        for (i, c) in containers.iter().enumerate() {
            name_map.insert(c.name.clone(), i);
        }
        let name_map = Arc::new(name_map);
        let counters = Arc::new(ServerCounters::default());
        let stop = Arc::new(AtomicBool::new(false));

        let stop_bg = stop.clone();
        let counters_bg = counters.clone();
        let proxy_bg = proxy.clone();
        let health_bg = health_json.clone();
        let handle = thread::spawn(move || {
            while !stop_bg.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((stream, _peer)) => {
                        if stop_bg.load(Ordering::Acquire) {
                            break;
                        }
                        let _ = stream.set_nodelay(true);
                        let _ = stream.set_nonblocking(false);
                        let c = containers.clone();
                        let nm = name_map.clone();
                        let cnt = counters_bg.clone();
                        let st = stop_bg.clone();
                        let px = proxy_bg.clone();
                        let hb = health_bg.clone();
                        thread::spawn(move || {
                            let _ = handle_connection(
                                stream,
                                c,
                                nm,
                                cnt,
                                st,
                                wire_compression,
                                simulated_rtt_ms,
                                px,
                                hb,
                            );
                        });
                    }
                    Err(ref e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
        });

        Ok(Self {
            addr,
            counters,
            proxy,
            stop,
            flushed: AtomicBool::new(false),
            handle: Some(handle),
        })
    }

    fn stop_and_flush(&mut self) {
        self.stop.store(true, Ordering::Release);
        // Wake up accept loop immediately (normalizing wildcard bind addresses for Windows loopback).
        let wake_addr = match self.addr {
            SocketAddr::V4(v4) if v4.ip().is_unspecified() => {
                SocketAddr::from(([127, 0, 0, 1], v4.port()))
            }
            SocketAddr::V6(v6) if v6.ip().is_unspecified() => {
                SocketAddr::from(([0, 0, 0, 0, 0, 0, 0, 1], v6.port()))
            }
            other => other,
        };
        let _ = TcpStream::connect_timeout(&wake_addr, Duration::from_millis(50));
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        if !self.flushed.swap(true, Ordering::AcqRel) {
            if let Some(ref p) = self.proxy {
                let _ = p.flush_cache();
            }
        }
    }

    pub fn shutdown(mut self) {
        self.stop_and_flush();
    }
}

impl Drop for LiveIoStoreServer {
    fn drop(&mut self) {
        self.stop_and_flush();
    }
}

fn parse_hex_bytes<const N: usize>(hex: &str) -> Option<[u8; N]> {
    if hex.len() != N * 2 {
        return None;
    }
    let mut out = [0u8; N];
    for i in 0..N {
        out[i] = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

fn read_block_resolved(
    container: &IoStoreContainer,
    ci: usize,
    bi: usize,
    open_files: &mut HashMap<usize, File>,
    proxy: &Option<Arc<ProxyBackend>>,
    counters: &ServerCounters,
) -> io::Result<Vec<u8>> {
    let use_proxy = proxy
        .as_ref()
        .is_some_and(|p| p.force_origin || container.ucas_size == 0);
    if use_proxy {
        let px = proxy.as_ref().unwrap();
        let comp_len = container.compression_blocks[bi].compressed_size as usize;
        let slot = px
            .resolve_blocks(container, ci, &[bi], counters)?
            .pop()
            .unwrap_or_default();
        return Ok(slot[..comp_len.min(slot.len())].to_vec());
    }

    let f = open_files
        .entry(ci)
        .or_insert_with(|| File::open(&container.ucas_path).expect("open ucas"));
    container.read_raw_block(f, bi)
}

fn read_ucas_range_resolved(
    container: &IoStoreContainer,
    ci: usize,
    start: u64,
    end: u64,
    open_files: &mut HashMap<usize, File>,
    proxy: &Option<Arc<ProxyBackend>>,
    counters: &ServerCounters,
) -> io::Result<Vec<u8>> {
    let len = (end - start + 1) as usize;
    let use_proxy = proxy
        .as_ref()
        .is_some_and(|p| p.force_origin || container.ucas_size == 0);

    if !use_proxy {
        let f = open_files
            .entry(ci)
            .or_insert_with(|| File::open(&container.ucas_path).expect("open ucas"));
        f.seek(SeekFrom::Start(start))?;
        let mut raw = vec![0u8; len];
        f.read_exact(&mut raw)?;
        return Ok(raw);
    }

    let px = proxy.as_ref().unwrap();
    let overlapping = container.blocks_overlapping_ucas_range(start, end);
    let mut out = vec![0u8; len]; // zero-filled for exact 16-byte alignment padding
    let slots = px.resolve_blocks(container, ci, &overlapping, counters)?;
    for (&bi, slot) in overlapping.iter().zip(slots.iter()) {
        copy_block_overlap(&mut out, start, end, container.compression_blocks[bi].offset, slot);
    }
    Ok(out)
}

fn copy_block_overlap(out: &mut [u8], req_start: u64, req_end: u64, blk_off: u64, blk_bytes: &[u8]) {
    let blk_end_excl = blk_off + blk_bytes.len() as u64;
    let ov_start = req_start.max(blk_off);
    let ov_end = (req_end + 1).min(blk_end_excl);
    if ov_end > ov_start {
        let copy_len = (ov_end - ov_start) as usize;
        let dst_off = (ov_start - req_start) as usize;
        let src_off = (ov_start - blk_off) as usize;
        out[dst_off..dst_off + copy_len].copy_from_slice(&blk_bytes[src_off..src_off + copy_len]);
    }
}

fn handle_connection(
    stream: TcpStream,
    containers: Arc<Vec<IoStoreContainer>>,
    name_map: Arc<HashMap<String, usize>>,
    counters: Arc<ServerCounters>,
    stop: Arc<AtomicBool>,
    wire_compression: WireCompression,
    simulated_rtt_ms: u64,
    proxy: Option<Arc<ProxyBackend>>,
    health_json: Arc<Vec<u8>>,
) -> io::Result<()> {
    let mut writer = stream.try_clone()?;
    let mut reader = BufReader::with_capacity(64 * 1024, stream);
    // Keep open `.ucas` file handles per connection to eliminate OpenFile syscall overhead.
    let mut open_files: HashMap<usize, File> = HashMap::new();

    let mut line = String::new();
    while !stop.load(Ordering::Relaxed) {
        line.clear();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            break;
        }
        let req_line = line.trim();
        if req_line.is_empty() {
            continue;
        }
        let mut parts = req_line.split_whitespace();
        let method = parts.next().unwrap_or("").to_string();
        let path = parts.next().unwrap_or("").to_string();

        let mut content_length: usize = 0;
        let mut range_header: Option<(u64, u64)> = None;
        loop {
            line.clear();
            let hn = reader.read_line(&mut line)?;
            if hn == 0 || line == "\r\n" || line == "\n" {
                break;
            }
            if let Some((k, v)) = line.split_once(':') {
                let kl = k.trim().to_ascii_lowercase();
                let vt = v.trim();
                if kl == "content-length" {
                    content_length = vt.parse().unwrap_or(0);
                } else if kl == "range" {
                    if let Some(spec) = vt.strip_prefix("bytes=") {
                        if let Some((s, e)) = spec.split_once('-') {
                            if let (Ok(start), Ok(end)) = (s.parse::<u64>(), e.parse::<u64>()) {
                                range_header = Some((start, end));
                            }
                        }
                    }
                }
            }
        }

        let mut req_body = Vec::new();
        if content_length > 0 {
            req_body.resize(content_length, 0);
            reader.read_exact(&mut req_body)?;
        }

        // Simulate calibrated one-way+return WAN RTT when benchmarking real-network latency profiles.
        if simulated_rtt_ms > 0 {
            thread::sleep(Duration::from_millis(simulated_rtt_ms));
        }

        counters.requests.fetch_add(1, Ordering::Relaxed);

        if method == "GET" && path == "/health" {
            write_response(&mut writer, "200 OK", "application/json", "identity", &health_json)?;
            continue;
        }

        if method == "GET" && path == "/stats" {
            let (unique_ranges, top_hot_ranges) = counters.snapshot_top_hot_ranges(8);
            let body = serde_json::json!({
                "requests": counters.requests.load(Ordering::Relaxed),
                "blocks_served": counters.blocks_served.load(Ordering::Relaxed),
                "raw_bytes_read": counters.raw_bytes_read.load(Ordering::Relaxed),
                "wire_bytes_sent": counters.wire_bytes_sent.load(Ordering::Relaxed),
                "cache_hits": counters.cache_hits.load(Ordering::Relaxed),
                "origin_fetches": counters.origin_fetches.load(Ordering::Relaxed),
                "origin_bytes_fetched": counters.origin_bytes_fetched.load(Ordering::Relaxed),
                "unique_ranges": unique_ranges,
                "top_hot_ranges": top_hot_ranges,
                "cache": proxy.as_ref().and_then(|p| p.cache_metrics()),
                "prefetch": proxy.as_ref().map(|p| p.readahead_stats()),
            })
            .to_string();
            write_response(&mut writer, "200 OK", "application/json", "identity", body.as_bytes())?;
            continue;
        }

        // GET /block/<container_idx|name>/<block_idx>
        if method == "GET" && path.starts_with("/block/") {
            let rest = &path["/block/".len()..];
            if let Some((c_str, b_str)) = rest.split_once('/') {
                let c_idx = c_str
                    .parse::<usize>()
                    .ok()
                    .or_else(|| name_map.get(c_str).copied());
                let b_idx = b_str.parse::<usize>().ok();
                if let (Some(ci), Some(bi)) = (c_idx, b_idx) {
                    if let Some(container) = containers.get(ci) {
                        if let Some(blk) = container.compression_blocks.get(bi) {
                            let raw = read_block_resolved(
                                container,
                                ci,
                                bi,
                                &mut open_files,
                                &proxy,
                                &counters,
                            )?;
                            counters.blocks_served.fetch_add(1, Ordering::Relaxed);
                            counters.raw_bytes_read.fetch_add(raw.len() as u64, Ordering::Relaxed);

                            let (encoding, payload) = maybe_compress(&raw, blk.compression_method_index, wire_compression)?;
                            counters.wire_bytes_sent.fetch_add(payload.len() as u64, Ordering::Relaxed);
                            write_response(&mut writer, "200 OK", "application/octet-stream", encoding, &payload)?;
                            continue;
                        }
                    }
                }
            }
            write_response(&mut writer, "404 Not Found", "text/plain", "identity", b"not found")?;
            continue;
        }

        // GET /ucas/<container_idx|name> with Range: bytes=start-end (matches UE5 FOnDemandHttpIoDispatcher!)
        if method == "GET" && path.starts_with("/ucas/") {
            let c_str = &path["/ucas/".len()..];
            let c_idx = c_str
                .parse::<usize>()
                .ok()
                .or_else(|| name_map.get(c_str).copied());
            if let (Some(ci), Some((start, end))) = (c_idx, range_header) {
                if let Some(container) = containers.get(ci) {
                    let eff_size = container.effective_ucas_size();
                    if end >= start && end < eff_size {
                        let len = (end - start + 1) as usize;
                        let raw = read_ucas_range_resolved(
                            container,
                            ci,
                            start,
                            end,
                            &mut open_files,
                            &proxy,
                            &counters,
                        )?;
                        counters.blocks_served.fetch_add(1, Ordering::Relaxed);
                        counters.raw_bytes_read.fetch_add(len as u64, Ordering::Relaxed);
                        counters.wire_bytes_sent.fetch_add(len as u64, Ordering::Relaxed);
                        counters.record_ucas_range(start, len);
                        let hdr = format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Type: application/octet-stream\r\nContent-Range: bytes {}-{}/{}\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n",
                            start, end, eff_size, len
                        );
                        writer.write_all(hdr.as_bytes())?;
                        writer.write_all(&raw)?;
                        writer.flush()?;
                        continue;
                    }
                }
            }
            write_response(&mut writer, "416 Range Not Satisfiable", "text/plain", "identity", b"bad range")?;
            continue;
        }

        // GET /chunk/<container>/<chunk_id_hex> or GET /ias/<container>/<io_hash_hex>.iochunk
        if method == "GET" && (path.starts_with("/chunk/") || path.starts_with("/ias/")) {
            let is_ias = path.starts_with("/ias/");
            let rest = &path[if is_ias { "/ias/".len() } else { "/chunk/".len() }..];
            if let Some((c_str, raw_key)) = rest.split_once('/') {
                let c_idx = c_str
                    .parse::<usize>()
                    .ok()
                    .or_else(|| name_map.get(c_str).copied());
                let key = raw_key.strip_suffix(".iochunk").unwrap_or(raw_key);
                if let Some(ci) = c_idx {
                    if let Some(container) = containers.get(ci) {
                        let entry_idx = if is_ias {
                            parse_hex_bytes::<20>(key).and_then(|h| container.find_entry_by_io_hash(h))
                        } else {
                            parse_hex_bytes::<12>(key).and_then(|id| container.find_entry_by_chunk_id(id))
                        };
                        if let Some(ei) = entry_idx {
                            if let Some(blk_range) = container.blocks_for_entry(ei) {
                                if blk_range.start < blk_range.end {
                                    let first = container.compression_blocks[blk_range.start];
                                    let last = container.compression_blocks[blk_range.end - 1];
                                    let base = first.offset;
                                    let span = last.offset + last.compressed_size as u64 - base;
                                    let (sub_s, sub_e) = range_header
                                        .map(|(s, e)| (s, e.min(span - 1)))
                                        .unwrap_or((0, span - 1));
                                    if sub_s <= sub_e && sub_e < span {
                                        let raw = read_ucas_range_resolved(
                                            container,
                                            ci,
                                            base + sub_s,
                                            base + sub_e,
                                            &mut open_files,
                                            &proxy,
                                            &counters,
                                        )?;
                                        counters.blocks_served.fetch_add(1, Ordering::Relaxed);
                                        counters.raw_bytes_read.fetch_add(raw.len() as u64, Ordering::Relaxed);
                                        counters.wire_bytes_sent.fetch_add(raw.len() as u64, Ordering::Relaxed);
                                        if range_header.is_some() {
                                            let hdr = format!(
                                                "HTTP/1.1 206 Partial Content\r\nContent-Type: application/octet-stream\r\nContent-Range: bytes {}-{}/{}\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n",
                                                sub_s, sub_e, span, raw.len()
                                            );
                                            writer.write_all(hdr.as_bytes())?;
                                            writer.write_all(&raw)?;
                                            writer.flush()?;
                                        } else {
                                            write_response(&mut writer, "200 OK", "application/octet-stream", "identity", &raw)?;
                                        }
                                        continue;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            write_response(&mut writer, "404 Not Found", "text/plain", "identity", b"chunk not found")?;
            continue;
        }

        // POST /batch — body is N * 6 bytes: [u16 LE container_idx, u32 LE block_idx]
        // Response is N * (u32 LE len + raw/compressed block bytes) — coalesces RTTs into 1 round trip!
        if method == "POST" && path == "/batch" && req_body.len() % 6 == 0 {
            let count = req_body.len() / 6;
            let mut out = Vec::with_capacity(count * 32 * 1024);
            let mut raw_total = 0u64;
            for chunk in req_body.chunks_exact(6) {
                let ci = u16::from_le_bytes([chunk[0], chunk[1]]) as usize;
                let bi = u32::from_le_bytes([chunk[2], chunk[3], chunk[4], chunk[5]]) as usize;
                if let Some(container) = containers.get(ci) {
                    if bi < container.compression_blocks.len() {
                        let raw = read_block_resolved(
                            container,
                            ci,
                            bi,
                            &mut open_files,
                            &proxy,
                            &counters,
                        )?;
                        raw_total += raw.len() as u64;
                        out.extend_from_slice(&(raw.len() as u32).to_le_bytes());
                        out.extend_from_slice(&raw);
                        continue;
                    }
                }
                out.extend_from_slice(&0u32.to_le_bytes());
            }
            counters.blocks_served.fetch_add(count as u64, Ordering::Relaxed);
            counters.raw_bytes_read.fetch_add(raw_total, Ordering::Relaxed);
            let (encoding, payload) = match wire_compression {
                WireCompression::ForceZstd => ("zstd", zenzstd::compress(&out, zenzstd::CompressionLevel::Default)),
                _ => ("identity", out),
            };
            counters.wire_bytes_sent.fetch_add(payload.len() as u64, Ordering::Relaxed);
            write_response(&mut writer, "200 OK", "application/octet-stream", encoding, &payload)?;
            continue;
        }

        write_response(&mut writer, "404 Not Found", "text/plain", "identity", b"unknown route")?;
    }
    Ok(())
}

fn maybe_compress(
    raw: &[u8],
    method_idx: u8,
    mode: WireCompression,
) -> io::Result<(&'static str, Vec<u8>)> {
    match mode {
        WireCompression::Passthrough => Ok(("identity", raw.to_vec())),
        WireCompression::ForceZstd => Ok(("zstd", zenzstd::compress(raw, zenzstd::CompressionLevel::Default))),
        WireCompression::AdaptiveZstd => {
            if method_idx == 0 {
                Ok(("zstd", zenzstd::compress(raw, zenzstd::CompressionLevel::Default)))
            } else {
                Ok(("identity", raw.to_vec()))
            }
        }
    }
}

fn write_response(
    w: &mut TcpStream,
    status: &str,
    content_type: &str,
    content_encoding: &str,
    body: &[u8],
) -> io::Result<()> {
    let hdr = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Encoding: {content_encoding}\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n",
        body.len()
    );
    w.write_all(hdr.as_bytes())?;
    w.write_all(body)?;
    w.flush()
}

/// Persistent HTTP/1.1 keep-alive client for fetching blocks and batches with zero TCP handshake churn.
pub struct StreamHttpClient {
    writer: TcpStream,
    reader: BufReader<TcpStream>,
}

#[derive(Debug, Clone, Copy)]
pub struct FetchStat {
    pub latency_us: u64,
    pub wire_bytes: usize,
    pub raw_bytes: usize,
}

impl StreamHttpClient {
    pub fn connect(addr: SocketAddr) -> io::Result<Self> {
        let stream = TcpStream::connect(addr)?;
        stream.set_nodelay(true)?;
        let writer = stream.try_clone()?;
        let reader = BufReader::with_capacity(256 * 1024, stream);
        Ok(Self { writer, reader })
    }

    pub fn fetch_block(&mut self, container_idx: usize, block_idx: usize) -> io::Result<(Vec<u8>, FetchStat)> {
        let t0 = Instant::now();
        let req = format!(
            "GET /block/{container_idx}/{block_idx} HTTP/1.1\r\nHost: localhost\r\nConnection: keep-alive\r\n\r\n"
        );
        self.writer.write_all(req.as_bytes())?;
        self.writer.flush()?;

        let (encoding, body) = self.read_response()?;
        let wire_bytes = body.len();
        let data = if encoding == "zstd" {
            zenzstd::decompress(&body, 64 * 1024 * 1024)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?
        } else {
            body
        };
        let latency_us = t0.elapsed().as_micros() as u64;
        let raw_bytes = data.len();
        Ok((
            data,
            FetchStat {
                latency_us,
                wire_bytes,
                raw_bytes,
            },
        ))
    }

    pub fn fetch_ucas_range(
        &mut self,
        container_idx: usize,
        start: u64,
        end: u64,
    ) -> io::Result<(Vec<u8>, FetchStat)> {
        let t0 = Instant::now();
        let req = format!(
            "GET /ucas/{container_idx} HTTP/1.1\r\nHost: localhost\r\nRange: bytes={start}-{end}\r\nConnection: keep-alive\r\n\r\n"
        );
        self.writer.write_all(req.as_bytes())?;
        self.writer.flush()?;

        let (_enc, body) = self.read_response()?;
        let latency_us = t0.elapsed().as_micros() as u64;
        let len = body.len();
        Ok((
            body,
            FetchStat {
                latency_us,
                wire_bytes: len,
                raw_bytes: len,
            },
        ))
    }

    pub fn fetch_batch(&mut self, keys: &[(u16, u32)]) -> io::Result<(Vec<Vec<u8>>, FetchStat)> {
        let t0 = Instant::now();
        let mut req_body = Vec::with_capacity(keys.len() * 6);
        for &(ci, bi) in keys {
            req_body.extend_from_slice(&ci.to_le_bytes());
            req_body.extend_from_slice(&bi.to_le_bytes());
        }
        let hdr = format!(
            "POST /batch HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n",
            req_body.len()
        );
        self.writer.write_all(hdr.as_bytes())?;
        self.writer.write_all(&req_body)?;
        self.writer.flush()?;

        let (encoding, wire) = self.read_response()?;
        let wire_bytes = wire.len();
        let raw_buf = if encoding == "zstd" {
            zenzstd::decompress(&wire, 64 * 1024 * 1024)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?
        } else {
            wire
        };

        let mut blocks = Vec::with_capacity(keys.len());
        let mut pos = 0usize;
        let mut raw_bytes = 0usize;
        for _ in 0..keys.len() {
            let len = u32::from_le_bytes(raw_buf[pos..pos + 4].try_into().unwrap()) as usize;
            pos += 4;
            let slice = raw_buf[pos..pos + len].to_vec();
            pos += len;
            raw_bytes += len;
            blocks.push(slice);
        }
        let latency_us = t0.elapsed().as_micros() as u64;
        Ok((
            blocks,
            FetchStat {
                latency_us,
                wire_bytes,
                raw_bytes,
            },
        ))
    }

    fn read_response(&mut self) -> io::Result<(String, Vec<u8>)> {
        let mut line = String::new();
        self.reader.read_line(&mut line)?;
        if line.is_empty() {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "empty http status"));
        }
        let mut content_len = 0usize;
        let mut encoding = String::from("identity");
        loop {
            line.clear();
            self.reader.read_line(&mut line)?;
            if line == "\r\n" || line == "\n" || line.is_empty() {
                break;
            }
            if let Some((k, v)) = line.split_once(':') {
                let kl = k.trim().to_ascii_lowercase();
                if kl == "content-length" {
                    content_len = v.trim().parse().unwrap_or(0);
                } else if kl == "content-encoding" {
                    encoding = v.trim().to_ascii_lowercase();
                }
            }
        }
        let mut body = vec![0u8; content_len];
        self.reader.read_exact(&mut body)?;
        Ok((encoding, body))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_counters_track_and_rank_top_hot_ucas_ranges() {
        let counters = ServerCounters::default();
        for _ in 0..4 {
            counters.record_ucas_range(0x5135c0000, 262_144);
        }
        for _ in 0..2 {
            counters.record_ucas_range(0x4c680000, 262_144);
        }
        counters.record_ucas_range(0x59040000, 262_144);

        let (unique, top) = counters.snapshot_top_hot_ranges(2);
        assert_eq!(unique, 3);
        assert_eq!(top.len(), 2);
        assert_eq!(top[0]["off"], "0x5135c0000");
        assert_eq!(top[0]["len"], 262_144);
        assert_eq!(top[0]["n"], 4);
        assert_eq!(top[1]["off"], "0x4c680000");
        assert_eq!(top[1]["n"], 2);
    }
}
