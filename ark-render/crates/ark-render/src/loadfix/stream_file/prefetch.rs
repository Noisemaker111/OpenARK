//! Predictive spatial prefetch scoring, thrash tracking, and milestone telemetry for the
//! opt-in streaming client. All state is process-global (see super); every entry point is
//! a no-op until the streaming client is active.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use ark_stream::origin::{OriginClientMetrics, ORIGIN_BLOCK_SIZE};
use crate::vis_oracle::VisibilitySnapshot;

use super::{client, is_active, LAST_MILESTONE_MAP, LOGGED_MENU, LOGGED_SPAWN};

struct SpatialTracker {
    last_pos: Option<[f32; 3]>,
    last_ms: u64,
}

static SPATIAL_TRACKER: OnceLock<Mutex<SpatialTracker>> = OnceLock::new();
static SPATIAL_HINTS_SENT: AtomicU64 = AtomicU64::new(0);
static FAILED_INDEXED_READS: AtomicU64 = AtomicU64::new(0);
pub(super) static EVICTION_GEN: AtomicU64 = AtomicU64::new(0);
pub(super) static THRASH_TRACKER: OnceLock<Mutex<StreamThrashTracker>> = OnceLock::new();

const THRASH_WINDOW_MS: u64 = 10_000;
const MAX_TRACKED_FETCHES: usize = 256;

/// Rolling 10-second window tracking per-chunk network refetches vs camera travel (meters)
/// for Layer-2 `STREAM_THRASH_OSCILLATION`. Only counts fetches backed by real `net_misses`
/// increments (L1/L2 cache hits never count as refetches).
#[derive(Debug, Default)]
pub struct StreamThrashTracker {
    window_start_ms: u64,
    anchor_pos: Option<[f32; 3]>,
    max_travel_m: f32,
    last_net_misses: u64,
    /// `(ts_ms, chunk_key, chunk_offset, chunk_len)`
    fetches: VecDeque<(u64, u64, u64, u32)>,
}

impl StreamThrashTracker {
    pub fn reset(&mut self) {
        self.window_start_ms = 0;
        self.anchor_pos = None;
        self.max_travel_m = 0.0;
        self.fetches.clear();
    }

    fn prune(&mut self, now_ms: u64) {
        let cutoff = now_ms.saturating_sub(THRASH_WINDOW_MS);
        while self.fetches.front().is_some_and(|&(ts, _, _, _)| ts < cutoff) {
            self.fetches.pop_front();
        }
    }

    pub fn on_camera_sample(&mut self, now_ms: u64, pos: [f32; 3]) {
        self.prune(now_ms);
        if self.anchor_pos.is_none() || now_ms.saturating_sub(self.window_start_ms) > THRASH_WINDOW_MS {
            self.window_start_ms = now_ms;
            self.anchor_pos = Some(pos);
            self.max_travel_m = 0.0;
            return;
        }
        if let Some(anchor) = self.anchor_pos {
            let dx = pos[0] - anchor[0];
            let dy = pos[1] - anchor[1];
            let dz = pos[2] - anchor[2];
            let dist_m = (dx * dx + dy * dy + dz * dz).sqrt() / 100.0;
            if dist_m.is_finite() {
                self.max_travel_m = self.max_travel_m.max(dist_m);
            }
        }
    }

    pub fn record_chunk_fetch(
        &mut self,
        now_ms: u64,
        file_hash: u64,
        block_idx: u32,
        block_len: u32,
        cur_net_misses: u64,
    ) {
        if cur_net_misses <= self.last_net_misses {
            return;
        }
        self.last_net_misses = cur_net_misses;
        self.prune(now_ms);
        if self.fetches.len() >= MAX_TRACKED_FETCHES {
            self.fetches.pop_front();
        }
        let key = file_hash ^ ((block_idx as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let offset = (block_idx as u64).saturating_mul(ORIGIN_BLOCK_SIZE as u64);
        self.fetches.push_back((now_ms, key, offset, block_len));
    }

    pub fn build_probe(&self, active: bool, now_ms: u64) -> crate::invariants::StreamThrashProbe {
        if !active {
            return crate::invariants::StreamThrashProbe::default();
        }
        let cutoff = now_ms.saturating_sub(THRASH_WINDOW_MS);
        let mut counts: HashMap<u64, (u64, u64, u64, u64, u32)> = HashMap::new();
        for &(ts, key, off, len) in &self.fetches {
            if ts < cutoff {
                continue;
            }
            let e = counts.entry(key).or_insert((0, ts, ts, off, len));
            e.0 += 1;
            e.1 = e.1.min(ts);
            e.2 = e.2.max(ts);
        }
        let mut best = (0u64, 0u64, 0u64, 0u64, 0u32);
        for &v in counts.values() {
            if v.0 > best.0 {
                best = v;
            }
        }
        let window_secs = if best.0 >= 2 {
            ((best.2.saturating_sub(best.1)) as f32 / 1000.0).max(0.001)
        } else {
            (now_ms.saturating_sub(self.window_start_ms) as f32 / 1000.0).max(0.0)
        };
        crate::invariants::StreamThrashProbe {
            active: true,
            window_secs,
            camera_travel_m: self.max_travel_m,
            max_chunk_refetches: best.0,
            hot_chunk_offset: best.3,
            hot_chunk_len: best.4,
        }
    }
}

/// Records an in-bounds `FStreamFileHandle::read` failure into Layer-2 `ASSET_FALLBACK_BOUND`
/// once in-world past `WORLD_MIN_FRAMES`. Returns `true` iff forwarded to `invariants`.
pub(crate) fn record_stream_read_outcome(
    in_bounds: bool,
    ok: bool,
    in_world: bool,
    world_frames: u64,
) -> bool {
    if !in_bounds || ok {
        return false;
    }
    FAILED_INDEXED_READS.fetch_add(1, Ordering::Relaxed);
    if in_world && world_frames >= crate::invariants::WORLD_MIN_FRAMES {
        crate::invariants::add_asset_fallbacks(in_world, world_frames, 0, 0, 0, 1);
        return true;
    }
    false
}

fn format_metrics_json(tag: &str, map: &str, m: &OriginClientMetrics, disk_fs_bytes: u64) -> String {
    format!(
        "\"milestone\":\"{}\",\"map\":\"{}\",\"files_opened\":{},\"unique_files\":{},\"read_calls\":{},\"raw_served_bytes\":{},\"raw_fetched_bytes\":{},\"wire_fetched_bytes\":{},\"compression_ratio\":{:.2},\"hit_rate_pct\":{:.2},\"l1_hits\":{},\"l2_hits\":{},\"net_misses\":{},\"prefetch_blocks\":{},\"prefetch_hits\":{},\"l1_bytes\":{},\"l2_bytes\":{},\"l2_peak_bytes\":{},\"l2_fs_bytes\":{},\"l2_evictions\":{},\"l2_restored_blocks\":{},\"l2_corrupt_recoveries\":{},\"tcp_reconnects\":{},\"http_range_requests\":{},\"texwire_decoded_blocks\":{},\"rpc_rtts\":{},\"p50_us\":{},\"p95_us\":{},\"p99_us\":{},\"max_us\":{},\"read_lock_ms\":{:.1},\"read_disk_ms\":{:.1},\"read_decode_ms\":{:.1},\"read_copy_ms\":{:.1},\"read_net_ms\":{:.1},\"spatial_hints\":{}",
        tag,
        map,
        m.files_opened,
        m.unique_files_opened,
        m.read_calls,
        m.raw_bytes_served,
        m.raw_bytes_fetched,
        m.wire_bytes_fetched,
        m.compression_ratio(),
        m.hit_rate_pct(),
        m.l1_ram_hits,
        m.l2_disk_hits,
        m.net_misses,
        m.prefetch_blocks,
        m.prefetch_hits,
        m.l1_bytes,
        m.l2_bytes,
        m.l2_peak_bytes,
        disk_fs_bytes,
        m.l2_evictions,
        m.l2_restored_blocks,
        m.l2_corrupt_recoveries,
        m.tcp_reconnects,
        m.http_range_requests,
        m.texwire_decoded_blocks,
        m.rpc_round_trips,
        m.p50_us,
        m.p95_us,
        m.p99_us,
        m.max_us,
        m.read_lock_ms,
        m.read_disk_ms,
        m.read_decode_ms,
        m.read_copy_ms,
        m.read_net_ms,
        SPATIAL_HINTS_SENT.load(Ordering::Relaxed),
    ) + &chunk_metrics_json(m)
}

/// Steam-CDN chunk telemetry (empty for HTTP/TCP origins).
fn chunk_metrics_json(m: &OriginClientMetrics) -> String {
    let Some(c) = m.chunk else { return String::new() };
    format!(
        ",\"chunk_gets\":{},\"chunk_get_failures\":{},\"chunk_net_bytes\":{},\"chunk_requested_bytes\":{},\"chunk_amplification\":{:.2},\"chunk_memo_hits\":{},\"chunk_memo_misses\":{},\"chunk_memo_hit_pct\":{:.1},\"chunk_flight_waits\":{},\"chunk_p50_ms\":{:.1},\"chunk_p95_ms\":{:.1}",
        c.chunk_gets,
        c.chunk_get_failures,
        c.network_bytes,
        c.requested_bytes,
        c.amplification(),
        c.memo_hits,
        c.memo_misses,
        c.memo_hit_rate_pct(),
        c.single_flight_waits,
        c.fetch_p50_ms,
        c.fetch_p95_ms,
    )
}

pub(super) fn log_milestone(tag: &str, map: &str) {
    let Some(c) = client() else { return };
    let m = c.metrics();
    let fs_bytes = c.measure_disk_bytes_on_fs();
    crate::log(&format!(
        "ark-stream [{tag} map={map}]: opened={} ({} uniq) | served={:.2} MiB | fetched={:.2} MiB raw -> {:.2} MiB wire ({:.2}x) | hit={:.1}% (L1={}, L2={}, Net={}, Prefetch={}/{}) | L2={:.2} MiB (peak {:.2}, fs {:.2}, evict={}) | RTTs={} | lat p50={}us p95={}us p99={}us max={}us | stages lock={:.0}ms disk={:.0}ms decode={:.0}ms copy={:.0}ms net={:.0}ms (summed across readers)",
        m.files_opened,
        m.unique_files_opened,
        m.raw_bytes_served as f64 / 1_048_576.0,
        m.raw_bytes_fetched as f64 / 1_048_576.0,
        m.wire_bytes_fetched as f64 / 1_048_576.0,
        m.compression_ratio(),
        m.hit_rate_pct(),
        m.l1_ram_hits,
        m.l2_disk_hits,
        m.net_misses,
        m.prefetch_hits,
        m.prefetch_blocks,
        m.l2_bytes as f64 / 1_048_576.0,
        m.l2_peak_bytes as f64 / 1_048_576.0,
        fs_bytes as f64 / 1_048_576.0,
        m.l2_evictions,
        m.rpc_round_trips,
        m.p50_us,
        m.p95_us,
        m.p99_us,
        m.max_us,
        m.read_lock_ms,
        m.read_disk_ms,
        m.read_decode_ms,
        m.read_copy_ms,
        m.read_net_ms,
    ));
    if let Some(c) = m.chunk {
        crate::log(&format!(
            "ark-stream [{tag} map={map}] steam: chunk GETs={} (fail {}) | net {:.2} MiB / requested {:.2} MiB = {:.2}x | memo hit={:.1}% ({} hit, {} miss, {} waited) | GET p50={:.0} ms p95={:.0} ms",
            c.chunk_gets,
            c.chunk_get_failures,
            c.network_bytes as f64 / 1_048_576.0,
            c.requested_bytes as f64 / 1_048_576.0,
            c.amplification(),
            c.memo_hit_rate_pct(),
            c.memo_hits,
            c.memo_misses,
            c.single_flight_waits,
            c.fetch_p50_ms,
            c.fetch_p95_ms,
        ));
    }
    let ws = c.workshop_stats();
    log_workshop_line(tag, map, &ws);
    let mut extra = format_metrics_json(tag, map, &m, fs_bytes);
    append_workshop_json(&mut extra, &ws);
    // Mirror (Tiny): blocks written into files, files completed, blocks served from them.
    if let Some(ms) = c.mirror_stats() {
        extra += &format!(
            ",\"mirror_blocks_written\":{},\"mirror_bytes_written\":{},\"mirror_files_completed\":{},\"mirror_blocks_served\":{}",
            ms.blocks_written, ms.bytes_written, ms.files_completed, ms.blocks_served
        );
    }
    crate::diag::event("stream_stats", &format!("stream milestone {tag}"), &extra);
}

fn log_workshop_line(tag: &str, map: &str, ws: &ark_stream::workshop_origin::WorkshopOverlayStats) {
    if ws.mounted_mods == 0 {
        return;
    }
    crate::log(&format!(
        "ark-stream [{tag} map={map}] workshop: mods={} ({} vfiles) | opened={} | served={:.2} MiB (bg {:.2} MiB) | net={:.2} MiB ({} chunk GETs, {} fail, memo {} hit/{} miss/{} wait)",
        ws.mounted_mods,
        ws.virtual_files,
        ws.files_opened,
        ws.raw_bytes_served as f64 / 1_048_576.0,
        ws.background_bytes as f64 / 1_048_576.0,
        ws.network_bytes as f64 / 1_048_576.0,
        ws.chunk_gets,
        ws.chunk_failures,
        ws.memo_hits,
        ws.memo_misses,
        ws.single_flight_waits,
    ));
}

fn append_workshop_json(extra: &mut String, ws: &ark_stream::workshop_origin::WorkshopOverlayStats) {
    if ws.mounted_mods == 0 {
        return;
    }
    extra.push_str(&format!(
        ",\"workshop_mounted_mods\":{},\"workshop_virtual_files\":{},\"workshop_files_opened\":{},\"workshop_raw_bytes_served\":{},\"workshop_bg_bytes\":{},\"workshop_net_bytes\":{},\"workshop_chunk_gets\":{},\"workshop_chunk_failures\":{}",
        ws.mounted_mods,
        ws.virtual_files,
        ws.files_opened,
        ws.raw_bytes_served,
        ws.background_bytes,
        ws.network_bytes,
        ws.chunk_gets,
        ws.chunk_failures,
    ));
}

/// Fast per-stage `stream_stats` snapshot (no filesystem walk; uses in-memory `l2_bytes`),
/// safe to call on join-stage transitions.
pub(crate) fn log_stage_snapshot(tag: &str, map: &str) {
    if !is_active() {
        return;
    }
    let Some(c) = client() else { return };
    let m = c.metrics();
    let ws = c.workshop_stats();
    if matches!(tag, "loading_map" | "spawning" | "world_spawn") {
        log_workshop_line(tag, map, &ws);
    }
    let mut extra = format_metrics_json(tag, map, &m, m.l2_bytes as u64);
    append_workshop_json(&mut extra, &ws);
    crate::diag::event("stream_stats", &format!("stream stage {tag}"), &extra);
}

/// Fast O(1) `(wire_bytes_fetched, raw_bytes_served)` for join pulse / failure snapshots.
pub(crate) fn quick_io_stats() -> Option<(u64, u64)> {
    if !is_active() {
        return None;
    }
    let c = client()?;
    let m = c.metrics();
    let ws = c.workshop_stats();
    Some((
        m.wire_bytes_fetched.saturating_add(ws.network_bytes),
        m.raw_bytes_served.saturating_add(ws.raw_bytes_served),
    ))
}

/// Called from `bench/probe.rs` when map / loading / pawn state transitions.
/// Logs exact streamed bytes & latency milestones at MainMenu and world spawn, and resets
/// per-map spawn/velocity state on map travel (e.g. TheIsland -> Ragnarok -> Gen2 -> Fjordur).
pub fn on_game_context(map: &str, loading: bool, has_pawn: bool) {
    if !is_active() {
        return;
    }
    let last = LAST_MILESTONE_MAP.get_or_init(|| Mutex::new(String::new()));
    if let Ok(mut g) = last.lock() {
        if !map.is_empty() && !g.eq_ignore_ascii_case(map) {
            *g = map.to_string();
            if !map.eq_ignore_ascii_case("MainMenu") {
                LOGGED_SPAWN.store(false, Ordering::Release);
            }
            if let Some(tracker) = SPATIAL_TRACKER.get() {
                if let Ok(mut t) = tracker.lock() {
                    t.last_pos = None;
                    t.last_ms = 0;
                }
            }
            if let Some(thrash) = THRASH_TRACKER.get() {
                if let Ok(mut t) = thrash.lock() {
                    t.reset();
                }
            }
        }
    }
    if !loading && map.eq_ignore_ascii_case("MainMenu") {
        if !LOGGED_MENU.swap(true, Ordering::AcqRel) {
            log_milestone("main_menu", map);
        }
    }
    if !loading && has_pawn && !map.is_empty() && !map.eq_ignore_ascii_case("MainMenu") {
        if !LOGGED_SPAWN.swap(true, Ordering::AcqRel) {
            log_milestone("world_spawn", map);
        }
    }
}

/// Pure, unit-testable visibility-prioritized sublevel scorer combining `[!CanSee]` frustum
/// checks with distance & predicted velocity:
/// - Visible inside camera frustum (`in_camera_frustum`) receives a `4x` priority boost over
///   `[!CanSee]` behind-camera zones so streaming bandwidth focuses on what the player sees!
pub fn score_sublevel_for_prefetch(
    snap: &VisibilitySnapshot,
    sublevel_xy: (i32, i32),
    pred_xy: (f32, f32),
) -> (bool, f32) {
    let dx = sublevel_xy.0 as f32 - pred_xy.0;
    let dy = sublevel_xy.1 as f32 - pred_xy.1;
    let dist = (dx * dx + dy * dy).sqrt();
    // Sublevel tile half-extent ~100,000 cm (1 km tile)
    let tile_center = [sublevel_xy.0 as f32, sublevel_xy.1 as f32, snap.view_origin[2]];
    let in_view = snap.in_camera_frustum(tile_center, 141_421.0, [100_000.0, 100_000.0, 50_000.0]);
    let effective_score = if in_view { dist * 0.25 } else { dist };
    (in_view, effective_score)
}

/// Called periodically (~500 ms) from Game Thread (`bench/probe.rs`): combines player position
/// and `vis_oracle::latest_snapshot()` camera frustum to drive predictive spatial prefetch.
pub fn tick_spatial_prefetch(player_pos: Option<[f32; 3]>, active_map: &str) {
    let Some(c) = client() else { return };
    if active_map.is_empty() || active_map.eq_ignore_ascii_case("MainMenu") {
        return;
    }
    // Empty (invalid) when `vis_oracle` is off; publishing checks the opt itself.
    let snap: VisibilitySnapshot = crate::vis_oracle::latest_snapshot();
    let pos = if snap.valid {
        snap.view_origin
    } else if let Some(p) = player_pos {
        p
    } else {
        return;
    };
    if !pos[0].is_finite() || !pos[1].is_finite() {
        return;
    }

    let now_ms = crate::diag::elapsed_ms();
    let tracker = SPATIAL_TRACKER.get_or_init(|| {
        Mutex::new(SpatialTracker {
            last_pos: None,
            last_ms: 0,
        })
    });
    let (vx, vy) = {
        let Ok(mut t) = tracker.lock() else { return };
        let dt_ms = now_ms.saturating_sub(t.last_ms);
        if t.last_pos.is_some() && dt_ms < 2000 {
            return;
        }
        let vel = match t.last_pos {
            Some(prev) if dt_ms > 0 => {
                let dt_s = (dt_ms as f32) / 1000.0;
                ((pos[0] - prev[0]) / dt_s, (pos[1] - prev[1]) / dt_s)
            }
            _ => (0.0, 0.0),
        };
        t.last_pos = Some(pos);
        t.last_ms = now_ms;
        vel
    };

    // Feed Layer-2 `STREAM_THRASH_OSCILLATION` on the 2-second cadence (zero hot-path locks).
    let m = c.metrics();
    EVICTION_GEN.store(m.l1_evictions.saturating_add(m.l2_evictions), Ordering::Relaxed);
    let thrash_probe = {
        let tt = THRASH_TRACKER.get_or_init(|| Mutex::new(StreamThrashTracker::default()));
        tt.lock().ok().map(|mut g| {
            g.on_camera_sample(now_ms, pos);
            g.build_probe(true, now_ms)
        })
    };
    if let Some(p) = thrash_probe {
        crate::invariants::publish_stream_thrash(p);
    }

    // Rank active map sublevels using `vis_oracle` camera frustum (`[!CanSee]` deprioritization)
    // + 3-second velocity lookahead, resolving all 13 official map package aliases (`Gen2` ->
    // `genesis2`, `Aberration_P` -> `aberration`, `Aquatica` -> `abyss`, etc.).
    let map_filter = ark_stream::maps::canonical_map_key(active_map)
        .map(str::to_string)
        .unwrap_or_else(|| active_map.to_ascii_lowercase());
    let pred_xy = (pos[0] + vx * 3.0, pos[1] + vy * 3.0);
    let candidates = c.sublevel_candidates(&map_filter);
    if !candidates.is_empty() {
        let mut ranked: Vec<(bool, f32, u32, u32)> = candidates
            .into_iter()
            .filter_map(|(fid, xy, n_blk)| {
                let (in_view, score) = score_sublevel_for_prefetch(&snap, xy, pred_xy);
                // Prioritize visible in-frustum sublevels or near-camera (<3.5 km) tiles
                if in_view || score <= 350_000.0 {
                    Some((in_view, score, fid, n_blk))
                } else {
                    None
                }
            })
            .collect();
        ranked.sort_by(|a, b| a.1.total_cmp(&b.1));
        let mut blocks = Vec::with_capacity(12);
        for (_, _, fid, n_blk) in ranked {
            for b in 0..n_blk {
                if blocks.len() >= 12 {
                    break;
                }
                blocks.push((fid, b));
            }
            if blocks.len() >= 12 {
                break;
            }
        }
        if !blocks.is_empty() {
            c.enqueue_prefetch_blocks(blocks);
            SPATIAL_HINTS_SENT.fetch_add(1, Ordering::Relaxed);
            return;
        }
    }

    c.enqueue_spatial_hint(
        pos[0] as i32,
        pos[1] as i32,
        vx as i32,
        vy as i32,
        350_000,
        12,
        map_filter,
    );
    SPATIAL_HINTS_SENT.fetch_add(1, Ordering::Relaxed);
}
