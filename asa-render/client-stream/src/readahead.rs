//! Predictive block readahead for the client-stream CDN proxy (`ProxyBackend`).
//!
//! UE 5.8 `FIoDispatcher` reads the virtual `pakchunk99-Windows.ucas` in 256 KiB aligned windows
//! (`virtual_ucas.rs`). What a real session actually does (`stream-cache/lru_index.json`, 107,520 blocks,
//! 15,683 window reads ordered by last-touch generation; `docs/STREAMING_PREFETCH_AND_ARKLIVE.md`):
//!
//! - 63% of window-to-window transitions are `+1`, but the odds depend sharply on how long the current run
//!   already is: P(next window | run of 1) = 73%, | 2 = 25%, | 3 = 35%, | 4 = 64%, | 5+ = 94%. Most assets
//!   are two windows long; bulk data streams for hundreds.
//! - Where a read ends inside its TOC entry carries no signal (63.2% vs 62.5%), same-package companions
//!   (`.uasset` -> `.ubulk`) are never read back to back (0 of 15,000 transitions), and package imports in the
//!   container header explain 0.2% of jumps. None of these are used.
//!
//! So the predictor learns that run-length hazard online: every stream remembers how many sequential reads
//! it has made, every read settles whether the previous stream continued, and the lookahead after a read is
//! the largest number of windows whose survival probability stays above `continue_threshold`. A fresh run
//! speculates one window, a finished asset speculates nothing, a bulk stream ramps to megabytes ahead.
//!
//! Every predicted block is tracked until demand consumes it (useful), demand arrives while it is still
//! queued (late) or it ages out / its stream dies (wasted). Accuracy over a sliding window also steers a
//! global lookahead cap, so a trace that stops being predictable stops costing bandwidth.
//!
//! The state here is pure (no I/O): `ReadaheadState::on_access` is driven by the proxy and by the offline
//! replay in tests, so predictor quality is provable in milliseconds without a network.

use crate::utoc::IoStoreContainer;
use std::collections::{HashMap, HashSet, VecDeque};

/// `.ucas` byte offsets of every block of one container, so predictions cover exactly the blocks the
/// next read windows will overlap (a window's last block usually straddles into the following window).
#[derive(Debug, Clone)]
pub struct ContainerLayout {
    pub block_count: u32,
    pub offset: Vec<u64>,
    /// End (exclusive) of the last block's slot.
    pub end: u64,
}

impl ContainerLayout {
    pub fn build(c: &IoStoreContainer) -> Self {
        let n = c.compression_blocks.len();
        let end = if n == 0 {
            0
        } else {
            c.compression_blocks[n - 1].offset + c.block_slot_len(n - 1) as u64
        };
        Self {
            block_count: n as u32,
            offset: c.compression_blocks.iter().map(|b| b.offset).collect(),
            end,
        }
    }

    /// Uniform layout for tests: `n` blocks of `size` bytes each.
    pub fn uniform(n: u32, size: u64) -> Self {
        Self {
            block_count: n,
            offset: (0..n as u64).map(|i| i * size).collect(),
            end: n as u64 * size,
        }
    }

    /// Last block overlapping the `n`-th read window after the one that ended at block `last`
    /// (a read's last block starts inside that read's window, even when it straddles into the next).
    fn windows_after(&self, last: u32, n: u64, window: u64) -> u32 {
        if n == 0 || window == 0 || last >= self.block_count {
            return last;
        }
        let cur = self.offset[last as usize] / window;
        let limit = (cur + n + 1).saturating_mul(window);
        let first_beyond = self.offset.partition_point(|&o| o < limit) as u32;
        first_beyond.saturating_sub(1).max(last)
    }
}

/// Run-length buckets of the hazard table; the last bucket holds every run at least this long.
pub const HAZARD_BUCKETS: usize = 8;

#[derive(Debug, Clone, serde::Serialize)]
pub struct ReadaheadConfig {
    /// Background origin workers (each holds its own keep-alive connection).
    pub workers: usize,
    /// One lookahead step: a `FIoDispatcher` read window.
    pub window_bytes: u64,
    /// Speculate only as deep as P(run survives that far) stays at or above this.
    pub continue_threshold: f64,
    /// Global lookahead cap bounds; the cap itself adapts to prediction accuracy.
    pub min_cap_bytes: u64,
    pub max_cap_bytes: u64,
    pub initial_cap_bytes: u64,
    /// Reads within this many blocks past a stream's frontier still continue it.
    pub stream_gap_blocks: u32,
    pub max_streams: usize,
    /// Queued-but-unstarted prefetch blocks beyond this drop the oldest (stale) predictions.
    pub max_queued_blocks: usize,
    /// A landed prefetch not consumed within this many later predicted blocks counts as wasted.
    pub waste_horizon_blocks: u64,
    /// Accuracy window (outcomes) and thresholds for halving / doubling the lookahead cap.
    pub accuracy_window: u32,
    pub throttle_below: f64,
    pub grow_above: f64,
    /// Explicit starting hazard table (else the proxy loads `readahead_hazard.json`, else the prior).
    pub hazard_seed: Option<Vec<(u32, u32)>>,
}

impl Default for ReadaheadConfig {
    fn default() -> Self {
        Self {
            workers: 4,
            window_bytes: 256 * 1024,
            // Real-session sweep (offline replay, 15.7k reads): 0.5 -> 65.8% reads covered / 69.0% of
            // prefetched blocks used, 0.55 -> 62.5% / 70.9%, 0.6 -> 55.5% / 74.6%, 0.7 -> 46.0% / 75.1%.
            continue_threshold: 0.6,
            min_cap_bytes: 256 * 1024,
            max_cap_bytes: 16 * 1024 * 1024,
            initial_cap_bytes: 4 * 1024 * 1024,
            stream_gap_blocks: 16,
            max_streams: 16,
            max_queued_blocks: 4096,
            waste_horizon_blocks: 8192,
            // Safety net only: the hazard already sizes depth by measured odds; the cap halves when
            // block-level accuracy collapses (e.g. the LRU evicts prefetches before use).
            accuracy_window: 256,
            throttle_below: 0.4,
            grow_above: 0.6,
            hazard_seed: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingState {
    Queued,
    InFlight,
    Landed,
}

#[derive(Debug, Clone, Copy)]
struct PendingBlock {
    seq: u64,
    state: PendingState,
}

#[derive(Debug, Clone)]
struct Stream {
    id: u64,
    ci: usize,
    last_end: u32,
    frontier: u32,
    /// Sequential reads so far in this run (1 = just started after a jump).
    run: u32,
    /// The next read settles whether this run continued (feeds the hazard table).
    outcome_pending: bool,
    tick: u64,
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct ReadaheadMetrics {
    pub cap_bytes: u64,
    pub streams_active: usize,
    pub demand_reads: u64,
    pub demand_blocks: u64,
    pub predicted_blocks: u64,
    /// Demand found the predicted block landed in cache or joined its in-flight prefetch.
    pub useful_blocks: u64,
    /// Demand arrived while the predicted block was still queued (prediction right, too late).
    pub late_blocks: u64,
    /// Landed / in-flight predictions that aged out or whose stream died before demand used them.
    pub wasted_blocks: u64,
    /// Queued predictions cancelled before any bytes moved (no bandwidth spent).
    pub cancelled_blocks: u64,
    pub dropped_stale_blocks: u64,
    pub pending_unconsumed: usize,
    pub throttle_downs: u64,
    pub throttle_ups: u64,
    /// Learned P(next read continues | run length 1..=8+), percent.
    pub continue_pct_by_run: Vec<f64>,
}

impl ReadaheadMetrics {
    /// Conservative usefulness: every landed prediction not yet consumed counts against it.
    pub fn usefulness_pct(&self) -> f64 {
        let denom = self.useful_blocks + self.wasted_blocks + self.pending_unconsumed as u64;
        if denom == 0 {
            0.0
        } else {
            self.useful_blocks as f64 * 100.0 / denom as f64
        }
    }

    /// Usefulness over predictions whose fate is known (consumed or wasted), excluding ones still ahead
    /// of an active stream.
    pub fn settled_usefulness_pct(&self) -> f64 {
        let denom = self.useful_blocks + self.wasted_blocks;
        if denom == 0 {
            0.0
        } else {
            self.useful_blocks as f64 * 100.0 / denom as f64
        }
    }
}

/// Pure predictor + outcome ledger. One instance per proxy, guarded by a mutex.
pub struct ReadaheadState {
    pub cfg: ReadaheadConfig,
    cap: u64,
    streams: Vec<Stream>,
    next_stream_id: u64,
    /// Last active stream per container (`ci`), so interleaved reads across `pakchunk0-Windows`
    /// and `pakchunk99-Windows` never cancel each other's sequential run hazard!
    last_stream_by_container: HashMap<usize, u64>,
    /// `(continued, seen)` per run-length bucket, with a weak optimistic prior and exponential forgetting.
    hazard: [(u32, u32); HAZARD_BUCKETS],
    tick: u64,
    seq: u64,
    pending: HashMap<(usize, u32), PendingBlock>,
    pending_fifo: VecDeque<(u64, (usize, u32))>,
    win_good: u32,
    win_bad: u32,
    pub metrics: ReadaheadMetrics,
}

const HAZARD_FORGET_AT: u32 = 4096;

impl ReadaheadState {
    pub fn new(cfg: ReadaheadConfig) -> Self {
        let cap = cfg.initial_cap_bytes.clamp(cfg.min_cap_bytes, cfg.max_cap_bytes);
        Self {
            cfg,
            cap,
            streams: Vec::new(),
            next_stream_id: 0,
            last_stream_by_container: HashMap::new(),
            hazard: [(3, 4); HAZARD_BUCKETS],
            tick: 0,
            seq: 0,
            pending: HashMap::new(),
            pending_fifo: VecDeque::new(),
            win_good: 0,
            win_bad: 0,
            metrics: ReadaheadMetrics::default(),
        }
    }

    pub fn cap_bytes(&self) -> u64 {
        self.cap
    }

    /// Learned `(continued, seen)` counts per run-length bucket (persisted next to the LRU, since they
    /// describe the game's file layout, not one session).
    pub fn hazard_table(&self) -> Vec<(u32, u32)> {
        self.hazard.to_vec()
    }

    /// Start from a previously learned hazard table instead of the optimistic prior.
    pub fn seed_hazard(&mut self, table: &[(u32, u32)]) {
        for (dst, &(c, n)) in self.hazard.iter_mut().zip(table) {
            if n > 0 && c <= n {
                *dst = (c, n);
            }
        }
    }

    /// Learned probability that a run of `run` sequential reads continues with one more.
    pub fn continue_prob(&self, run: u32) -> f64 {
        let (c, n) = self.hazard[(run.max(1) as usize - 1).min(HAZARD_BUCKETS - 1)];
        c as f64 / n.max(1) as f64
    }

    /// Windows to keep in flight after a read that brought its stream to `run` reads.
    pub fn windows_ahead(&self, run: u32) -> u64 {
        let max_windows = (self.cap / self.cfg.window_bytes.max(1)).max(1);
        let mut survive = 1.0;
        let mut n = 0u64;
        let mut k = run.max(1);
        while n < max_windows {
            survive *= self.continue_prob(k);
            if survive < self.cfg.continue_threshold {
                break;
            }
            n += 1;
            k += 1;
        }
        n
    }

    pub fn snapshot(&self) -> ReadaheadMetrics {
        let mut m = self.metrics.clone();
        m.cap_bytes = self.cap;
        m.streams_active = self.streams.len();
        m.pending_unconsumed = self
            .pending
            .values()
            .filter(|p| p.state != PendingState::Queued)
            .count();
        m.continue_pct_by_run = (1..=HAZARD_BUCKETS as u32)
            .map(|r| (self.continue_prob(r) * 1000.0).round() / 10.0)
            .collect();
        m
    }

    /// Worker claims a queued block; returns false if it was consumed/cancelled meanwhile.
    pub fn claim(&mut self, ci: usize, bi: u32) -> bool {
        match self.pending.get_mut(&(ci, bi)) {
            Some(p) if p.state == PendingState::Queued => {
                p.state = PendingState::InFlight;
                true
            }
            _ => false,
        }
    }

    /// Worker skipped a claimed block because the bytes were already cached / being fetched by demand.
    pub fn release(&mut self, ci: usize, bi: u32) {
        if self.pending.remove(&(ci, bi)).is_some() {
            self.metrics.cancelled_blocks += 1;
        }
    }

    pub fn mark_landed(&mut self, ci: usize, bi: u32) {
        if let Some(p) = self.pending.get_mut(&(ci, bi)) {
            p.state = PendingState::Landed;
        }
    }

    /// Prefetch fetch failed: forget the block so demand fetches it itself.
    pub fn mark_failed(&mut self, ci: usize, bi: u32) {
        self.pending.remove(&(ci, bi));
    }

    /// Queue overflow dropped this never-started prediction.
    pub fn drop_stale(&mut self, ci: usize, bi: u32) {
        if self
            .pending
            .get(&(ci, bi))
            .is_some_and(|p| p.state == PendingState::Queued)
        {
            self.pending.remove(&(ci, bi));
            self.metrics.dropped_stale_blocks += 1;
        }
    }

    fn record_hazard(&mut self, run: u32, continued: bool) {
        let b = &mut self.hazard[(run.max(1) as usize - 1).min(HAZARD_BUCKETS - 1)];
        b.0 += continued as u32;
        b.1 += 1;
        if b.1 >= HAZARD_FORGET_AT {
            b.0 /= 2;
            b.1 /= 2;
        }
    }

    fn record_outcome(&mut self, good: bool) {
        if good {
            self.win_good += 1;
        } else {
            self.win_bad += 1;
        }
        let n = self.win_good + self.win_bad;
        if n >= self.cfg.accuracy_window.max(1) {
            let acc = self.win_good as f64 / n as f64;
            if acc < self.cfg.throttle_below && self.cap > self.cfg.min_cap_bytes {
                self.cap = (self.cap / 2).max(self.cfg.min_cap_bytes);
                self.metrics.throttle_downs += 1;
            } else if acc >= self.cfg.grow_above && self.cap < self.cfg.max_cap_bytes {
                self.cap = (self.cap * 2).min(self.cfg.max_cap_bytes);
                self.metrics.throttle_ups += 1;
            }
            self.win_good = 0;
            self.win_bad = 0;
        }
    }

    fn retire(&mut self, key: (usize, u32)) {
        if let Some(p) = self.pending.remove(&key) {
            if p.state == PendingState::Queued {
                self.metrics.cancelled_blocks += 1;
            } else {
                self.metrics.wasted_blocks += 1;
                self.record_outcome(false);
            }
        }
    }

    fn age_out(&mut self) {
        while let Some(&(seq, key)) = self.pending_fifo.front() {
            if seq + self.cfg.waste_horizon_blocks > self.seq {
                break;
            }
            self.pending_fifo.pop_front();
            if self.pending.get(&key).is_some_and(|p| p.seq == seq) {
                self.retire(key);
            }
        }
    }

    /// Foreground demand read of blocks `[s, e]` in container `ci`. Accounts outcomes for any predicted
    /// blocks it consumes, updates the run-length hazard, and returns new blocks to prefetch (ascending,
    /// not yet pending).
    pub fn on_access(&mut self, layout: &ContainerLayout, ci: usize, s: u32, e: u32) -> Vec<u32> {
        if layout.block_count == 0 || s > e || e >= layout.block_count {
            return Vec::new();
        }
        self.tick += 1;
        self.metrics.demand_reads += 1;
        self.metrics.demand_blocks += (e - s + 1) as u64;
        for bi in s..=e {
            if let Some(p) = self.pending.remove(&(ci, bi)) {
                if p.state == PendingState::Queued {
                    self.metrics.late_blocks += 1;
                } else {
                    self.metrics.useful_blocks += 1;
                }
                self.record_outcome(true);
            }
        }

        let gap = self.cfg.stream_gap_blocks;
        let matched = self
            .streams
            .iter()
            .position(|st| st.ci == ci && s + gap > st.last_end && s <= st.frontier.max(st.last_end) + gap);
        let matched_id = matched.map(|i| self.streams[i].id);

        // The previous read's stream in THIS container did not get this read: its run stopped there.
        if let Some(prev) = self
            .last_stream_by_container
            .get(&ci)
            .copied()
            .filter(|&p| Some(p) != matched_id)
        {
            if let Some(i) = self.streams.iter().position(|st| st.id == prev) {
                if self.streams[i].outcome_pending {
                    self.streams[i].outcome_pending = false;
                    let run = self.streams[i].run;
                    self.record_hazard(run, false);
                }
            }
        }

        let idx = match matched {
            Some(i) => {
                if e > self.streams[i].last_end {
                    if self.streams[i].outcome_pending {
                        let run = self.streams[i].run;
                        self.record_hazard(run, true);
                    }
                    let st = &mut self.streams[i];
                    st.run += 1;
                    st.outcome_pending = true;
                    st.last_end = e;
                    st.frontier = st.frontier.max(e);
                }
                self.streams[i].tick = self.tick;
                i
            }
            None => {
                if self.streams.len() >= self.cfg.max_streams.max(1) {
                    let lru = self
                        .streams
                        .iter()
                        .enumerate()
                        .min_by_key(|(_, st)| st.tick)
                        .map(|(i, _)| i)
                        .unwrap();
                    let dead = self.streams.swap_remove(lru);
                    if dead.outcome_pending {
                        self.record_hazard(dead.run, false);
                    }
                    for bi in dead.last_end + 1..=dead.frontier {
                        self.retire((dead.ci, bi));
                    }
                }
                self.next_stream_id += 1;
                self.streams.push(Stream {
                    id: self.next_stream_id,
                    ci,
                    last_end: e,
                    frontier: e,
                    run: 1,
                    outcome_pending: true,
                    tick: self.tick,
                });
                self.streams.len() - 1
            }
        };
        self.last_stream_by_container.insert(ci, self.streams[idx].id);

        let (last_end, frontier, run) = {
            let st = &self.streams[idx];
            (st.last_end, st.frontier, st.run)
        };
        let ahead_windows = self.windows_ahead(run);
        let target = layout.windows_after(last_end, ahead_windows, self.cfg.window_bytes);
        // Top up to the full lookahead on every read so a bulk stream keeps its whole window in flight.
        let mut out: Vec<u32> = Vec::new();
        if target > frontier {
            out.extend(frontier + 1..=target);
            self.streams[idx].frontier = target;
        }

        out.retain(|&bi| !self.pending.contains_key(&(ci, bi)));
        for &bi in &out {
            self.seq += 1;
            self.pending.insert(
                (ci, bi),
                PendingBlock {
                    seq: self.seq,
                    state: PendingState::Queued,
                },
            );
            self.pending_fifo.push_back((self.seq, (ci, bi)));
        }
        self.metrics.predicted_blocks += out.len() as u64;
        self.age_out();
        out
    }
}

/// Offline replay of a demand trace through the predictor with an ideal (instant, unbounded) fetcher:
/// how many reads found every cold block predicted ahead of time, and how many predictions were used.
#[derive(Debug, Clone, serde::Serialize)]
pub struct OfflineReplayReport {
    pub reads: usize,
    /// Blocks not already fetched by an earlier demand read.
    pub cold_blocks: u64,
    pub covered_blocks: u64,
    pub coverage_pct: f64,
    /// Reads whose every cold block was predicted ahead of time (zero-stall reads with an ideal fetcher).
    pub covered_reads: usize,
    pub covered_reads_pct: f64,
    pub predicted_blocks: u64,
    pub usefulness_pct: f64,
    pub final_cap_bytes: u64,
    pub throttle_downs: u64,
    pub throttle_ups: u64,
    pub continue_pct_by_run: Vec<f64>,
    /// Hazard table learned over the replay (seed for a later session).
    pub hazard: Vec<(u32, u32)>,
}

pub fn replay_offline(layout: &ContainerLayout, reads: &[(u32, u32)], cfg: ReadaheadConfig) -> OfflineReplayReport {
    let mut st = ReadaheadState::new(cfg);
    let mut covered = 0u64;
    let mut cold = 0u64;
    let mut covered_reads = 0usize;
    let mut demanded: HashSet<u32> = HashSet::new();
    for &(s, e) in reads {
        let mut all = true;
        for bi in s..=e {
            if demanded.contains(&bi) {
                continue;
            }
            cold += 1;
            if st.pending.contains_key(&(0, bi)) {
                covered += 1;
            } else {
                all = false;
            }
        }
        if all {
            covered_reads += 1;
        }
        demanded.extend(s..=e);
        for bi in st.on_access(layout, 0, s, e) {
            st.claim(0, bi);
            st.mark_landed(0, bi);
        }
    }
    let m = st.snapshot();
    let pct = |a: f64, b: f64| {
        if b == 0.0 {
            0.0
        } else {
            (a * 10000.0 / b).round() / 100.0
        }
    };
    OfflineReplayReport {
        reads: reads.len(),
        cold_blocks: cold,
        covered_blocks: covered,
        coverage_pct: pct(covered as f64, cold as f64),
        covered_reads,
        covered_reads_pct: pct(covered_reads as f64, reads.len() as f64),
        predicted_blocks: m.predicted_blocks,
        usefulness_pct: (m.usefulness_pct() * 100.0).round() / 100.0,
        final_cap_bytes: m.cap_bytes,
        throttle_downs: m.throttle_downs,
        throttle_ups: m.throttle_ups,
        continue_pct_by_run: m.continue_pct_by_run,
        hazard: st.hazard_table(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 400 blocks of 32 KiB, so one 64 KiB "window" = 2 blocks.
    fn layout() -> ContainerLayout {
        ContainerLayout::uniform(400, 32 * 1024)
    }

    #[test]
    fn prediction_covers_the_straddling_tail_block_of_the_next_window() {
        // 40 KiB blocks, 64 KiB windows: block 1 spans [40K,80K) and straddles windows 0 and 1.
        let l = ContainerLayout::uniform(100, 40 * 1024);
        // Read of window 0 = blocks 0..=1; window 1 = [64K,128K) = blocks 1..=3 (block 3 starts at 120K).
        assert_eq!(l.windows_after(1, 1, 64 * 1024), 3);
        assert_eq!(l.windows_after(1, 0, 64 * 1024), 1);
    }

    fn cfg() -> ReadaheadConfig {
        ReadaheadConfig {
            window_bytes: 64 * 1024,
            continue_threshold: 0.6,
            min_cap_bytes: 64 * 1024,
            max_cap_bytes: 1024 * 1024,
            initial_cap_bytes: 512 * 1024,
            stream_gap_blocks: 2,
            max_streams: 2,
            accuracy_window: 4,
            throttle_below: 0.5,
            grow_above: 0.8,
            ..Default::default()
        }
    }

    /// Feed `n` runs of `len` window-aligned 2-block reads, each run starting far from the last.
    fn train(st: &mut ReadaheadState, l: &ContainerLayout, n: u32, len: u32) {
        for r in 0..n {
            let base = ((r * 37) % 150) * 2;
            for k in 0..len {
                let s = base + k * 2;
                for bi in st.on_access(l, 0, s, s + 1) {
                    st.claim(0, bi);
                    st.mark_landed(0, bi);
                }
            }
        }
    }

    #[test]
    fn fresh_run_speculates_one_window_with_optimistic_prior() {
        let l = layout();
        let mut st = ReadaheadState::new(cfg());
        // Prior P(continue) = 0.75 >= 0.6 for one window, 0.56 < 0.6 for two.
        assert_eq!(st.windows_ahead(1), 1);
        assert_eq!(st.on_access(&l, 0, 10, 11), vec![12, 13]);
    }

    #[test]
    fn hazard_learns_two_window_assets_and_stops_speculating_after_them() {
        let l = layout();
        let mut st = ReadaheadState::new(cfg());
        train(&mut st, &l, 200, 2);
        assert!(st.continue_prob(1) > 0.9, "{}", st.continue_prob(1));
        assert!(st.continue_prob(2) < 0.1, "{}", st.continue_prob(2));
        assert_eq!(
            st.windows_ahead(1),
            1,
            "after a jump: exactly the asset's second window"
        );
        assert_eq!(st.windows_ahead(2), 0, "after two windows: nothing");
        let m = st.snapshot();
        assert!(m.usefulness_pct() > 90.0, "{m:?}");
    }

    #[test]
    fn hazard_learns_long_streams_and_ramps_deep() {
        let l = layout();
        let mut st = ReadaheadState::new(cfg());
        train(&mut st, &l, 40, 40);
        assert!(st.continue_prob(8) > 0.9);
        assert!(st.windows_ahead(8) >= 4, "{}", st.windows_ahead(8));
    }

    #[test]
    fn useful_late_and_waste_ledger() {
        let l = layout();
        let mut st = ReadaheadState::new(cfg());
        let a = st.on_access(&l, 0, 10, 11); // 12,13
        assert!(st.claim(0, 12));
        st.mark_landed(0, 12);
        let _ = st.on_access(&l, 0, 12, 13); // 12 useful, 13 late (still queued)
        assert_eq!((st.metrics.useful_blocks, st.metrics.late_blocks), (1, 1));
        // Two unrelated streams evict the first (max_streams 2); its landed unconsumed blocks are waste.
        let b = st.on_access(&l, 0, 200, 201);
        for &bi in &b {
            st.claim(0, bi);
            st.mark_landed(0, bi);
        }
        st.on_access(&l, 0, 300, 301);
        st.on_access(&l, 0, 100, 101);
        assert!(st.metrics.wasted_blocks >= b.len() as u64, "{:?}", st.metrics);
        let _ = a;
    }

    #[test]
    fn accuracy_window_throttles_cap_down_and_back_up() {
        let mut st = ReadaheadState::new(cfg());
        let start = st.cap_bytes();
        for _ in 0..4 {
            st.record_outcome(false);
        }
        assert_eq!(st.cap_bytes(), start / 2);
        for _ in 0..4 {
            st.record_outcome(true);
        }
        assert_eq!(st.cap_bytes(), start);
        assert_eq!((st.metrics.throttle_downs, st.metrics.throttle_ups), (1, 1));
    }

    #[test]
    fn interleaved_multi_container_streams_preserve_independent_run_hazards() {
        let l0 = layout();
        let l1 = layout();
        let mut st = ReadaheadState::new(cfg());
        // Alternate sequential 2-block windows between container 0 (pakchunk0) and container 1 (pakchunk99).
        for step in 0..20u32 {
            let s = step * 2;
            let _ = st.on_access(&l0, 0, s, s + 1);
            let _ = st.on_access(&l1, 1, s, s + 1);
        }
        // Neither container's read should cancel the other's sequential run!
        // Prior is (3, 4); each of the 2 streams continues past run=1 -> (5, 6) = 0.8333 (vs 0.125 if cross-cancelled),
        // and the tail bucket (run >= 8) accumulates 26 continuations -> (29, 30) = 0.9667 -> ramps deep.
        assert!(st.continue_prob(1) > 0.80, "run=1 prob={}", st.continue_prob(1));
        assert!(st.continue_prob(8) > 0.90, "run=8 prob={}", st.continue_prob(8));
        assert!(st.windows_ahead(8) >= 4, "windows_ahead(8)={}", st.windows_ahead(8));
    }
}
