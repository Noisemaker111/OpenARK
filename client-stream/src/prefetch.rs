//! Game-server-driven predictive spatial prefetch engine for WorldPartition traversal.
//! Because we control the ASA game server too, the server knows the player's position + velocity vector
//! and sends upcoming WorldPartition cell chunk manifests 2-5 s before arrival.
//! Background HTTP workers warm those `.ucas` blocks into the local sparse LRU cache so the
//! client game/render thread hits RAM/NVMe in microseconds with 0 ms network stall.

use crate::cache::{BlockKey, SparseLruCache};
use crate::server::StreamHttpClient;
use crate::utoc::IoStoreContainer;
use std::collections::HashSet;
use std::io;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct WorldCellWorkload {
    pub cell_name: String,
    pub blocks: Vec<BlockKey>,
    pub total_compressed_bytes: u64,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct TraversalReport {
    pub mode: String,
    pub rtt_ms: u64,
    pub cells_visited: usize,
    pub total_block_reads: usize,
    pub cache_hits: u64,
    pub prefetch_hits: u64,
    pub cache_misses: u64,
    pub hit_rate_pct: f64,
    pub total_frame_stall_ms: f64,
    pub p50_cell_stall_ms: f64,
    pub p95_cell_stall_ms: f64,
    pub max_cell_stall_ms: f64,
    pub wire_bytes_fetched: u64,
    pub cache_used_mb: f64,
    pub cache_evictions: u64,
}

/// Extract real `TheIsland_WP` / `TheIslandSubMaps` WorldPartition cell clusters (ordered spatially by path)
/// from the loaded UE 5.8.3 `.utoc` containers, capped to realistic per-cell streaming granularity (~64-128 blocks
/// / ~1.5-4 MB per WorldPartition cell transition).
pub fn build_island_wp_cells(containers: &[IoStoreContainer], max_cells: usize) -> Vec<WorldCellWorkload> {
    let mut cell_files: Vec<(String, usize, usize)> = Vec::new();
    for (ci, c) in containers.iter().enumerate() {
        for f in &c.files {
            let norm = crate::utoc::normalize_virtual_path(&f.path);
            if (norm.starts_with("Maps/TheIslandSubMaps/") || norm.contains("TheIsland"))
                && (norm.ends_with(".uasset") || norm.ends_with(".umap"))
            {
                cell_files.push((norm, ci, f.toc_entry_index as usize));
            }
        }
    }
    // Sort lexicographically so WorldPartition grid cells are spatially contiguous.
    cell_files.sort_by(|a, b| a.0.cmp(&b.0));

    let target_blocks_per_cell = 96usize;
    let mut cells = Vec::with_capacity(max_cells);
    let mut cur_seen = HashSet::new();
    let mut cur_blocks = Vec::new();
    let mut cur_bytes = 0u64;
    let mut cur_label = String::new();

    for (path, ci, entry_idx) in cell_files {
        if cells.len() >= max_cells {
            break;
        }
        if let Some(range) = containers[ci].blocks_for_entry(entry_idx) {
            // Skip monolithic multi-hundred-MB bulk blobs inside single cells; real WP streaming cells are 1-6 MB.
            if range.len() == 0 || range.len() > 160 {
                continue;
            }
            if cur_label.is_empty() {
                cur_label = path.rsplit('/').next().unwrap_or("cell").to_string();
            }
            for bi in range {
                let key = BlockKey {
                    container_idx: ci as u16,
                    block_idx: bi as u32,
                };
                if cur_seen.insert(key) {
                    cur_bytes += containers[ci].compression_blocks[bi].compressed_size as u64;
                    cur_blocks.push(key);
                }
            }
            if cur_blocks.len() >= target_blocks_per_cell {
                let idx = cells.len();
                cells.push(WorldCellWorkload {
                    cell_name: format!("WP_{idx:02}_{cur_label}"),
                    blocks: std::mem::take(&mut cur_blocks),
                    total_compressed_bytes: cur_bytes,
                });
                cur_seen.clear();
                cur_bytes = 0;
                cur_label.clear();
            }
        }
    }
    if !cur_blocks.is_empty() && cells.len() < max_cells {
        let idx = cells.len();
        cells.push(WorldCellWorkload {
            cell_name: format!("WP_{idx:02}_{cur_label}"),
            blocks: cur_blocks,
            total_compressed_bytes: cur_bytes,
        });
    }
    cells
}

/// Run an apples-to-apples WorldPartition traversal comparing:
/// - `predictive_lookahead == 0`: Cold on-demand fetch when entering each cell (blocks render/game thread).
/// - `predictive_lookahead > 0`: Game server sends prefetch manifests `lookahead` cells ahead to background
///   HTTP keep-alive workers while the player travels between cells (`cell_travel_ms` apart).
pub fn run_traversal_experiment(
    addr: SocketAddr,
    cells: &[WorldCellWorkload],
    cache_capacity_bytes: u64,
    rtt_ms: u64,
    predictive_lookahead: usize,
    prefetch_workers: usize,
    cell_travel_ms: u64,
) -> io::Result<TraversalReport> {
    let cache = Arc::new(Mutex::new(SparseLruCache::new_memory(cache_capacity_bytes)));
    let inflight = Arc::new(Mutex::new(HashSet::<BlockKey>::new()));
    let wire_bytes = Arc::new(std::sync::atomic::AtomicU64::new(0));

    // Persistent background HTTP keep-alive worker pool (zero TCP handshake / thread-spawn churn per cell!)
    let (tx, rx) = std::sync::mpsc::channel::<Vec<BlockKey>>();
    let rx = Arc::new(Mutex::new(rx));
    let mut bg_handles = Vec::with_capacity(prefetch_workers.max(1));
    if predictive_lookahead > 0 {
        for _ in 0..prefetch_workers.max(1) {
            let rx_c = rx.clone();
            let cache_c = cache.clone();
            let inf_c = inflight.clone();
            let wb_c = wire_bytes.clone();
            bg_handles.push(thread::spawn(move || {
                let Ok(mut client) = StreamHttpClient::connect(addr) else {
                    return;
                };
                loop {
                    let job = {
                        let guard = rx_c.lock().unwrap();
                        guard.recv()
                    };
                    let Ok(keys) = job else {
                        break;
                    };
                    let batch: Vec<(u16, u32)> = keys.iter().map(|k| (k.container_idx, k.block_idx)).collect();
                    if let Ok((payloads, stat)) = client.fetch_batch(&batch) {
                        wb_c.fetch_add(stat.wire_bytes as u64, std::sync::atomic::Ordering::Relaxed);
                        let mut c = cache_c.lock().unwrap();
                        for (k, bytes) in keys.iter().zip(payloads.into_iter()) {
                            c.insert(*k, bytes, true);
                        }
                    }
                    let mut inf = inf_c.lock().unwrap();
                    for k in keys {
                        inf.remove(&k);
                    }
                }
            }));
        }
    }

    let enqueue_prefetch = |cell_idx: usize| {
        if cell_idx >= cells.len() {
            return;
        }
        let mut to_fetch = Vec::new();
        {
            let c = cache.lock().unwrap();
            let mut inf = inflight.lock().unwrap();
            for &k in &cells[cell_idx].blocks {
                if !c.contains(k) && inf.insert(k) {
                    to_fetch.push(k);
                }
            }
        }
        // Dispatch in 32-block coalesced HTTP batches across the persistent keep-alive workers
        for chunk in to_fetch.chunks(32) {
            let _ = tx.send(chunk.to_vec());
        }
    };

    if predictive_lookahead > 0 {
        for ahead in 0..predictive_lookahead.min(cells.len()) {
            enqueue_prefetch(ahead);
        }
        // Wait for initial spawn lookahead window (represents spawn load screen before moving)
        let spawn_wait = (cell_travel_ms * 2).max(rtt_ms * 3 + 50);
        thread::sleep(Duration::from_millis(spawn_wait));
    }

    let mut foreground_client = StreamHttpClient::connect(addr)?;
    let mut cell_stalls_ms = Vec::with_capacity(cells.len());
    let mut total_block_reads = 0usize;

    for (i, cell) in cells.iter().enumerate() {
        // Trigger server-driven spatial prefetch for upcoming cell (i + lookahead)
        if predictive_lookahead > 0 {
            let target = i + predictive_lookahead;
            if target < cells.len() {
                enqueue_prefetch(target);
            }
        }

        // Player enters cell `i`: measure exact Game/Render Thread stall time for all needed blocks!
        let t_cell = Instant::now();
        let mut misses_to_fetch = Vec::new();
        {
            let mut c = cache.lock().unwrap();
            for &k in &cell.blocks {
                total_block_reads += 1;
                if c.get(k).is_none() {
                    misses_to_fetch.push(k);
                }
            }
        }
        if !misses_to_fetch.is_empty() {
            // Foreground stall: must fetch missing blocks over HTTP before frame can render full detail
            for chunk in misses_to_fetch.chunks(32) {
                let batch: Vec<(u16, u32)> = chunk.iter().map(|k| (k.container_idx, k.block_idx)).collect();
                let (payloads, stat) = foreground_client.fetch_batch(&batch)?;
                wire_bytes.fetch_add(stat.wire_bytes as u64, std::sync::atomic::Ordering::Relaxed);
                let mut c = cache.lock().unwrap();
                for (k, bytes) in chunk.iter().zip(payloads.into_iter()) {
                    c.insert(*k, bytes, false);
                }
            }
        }
        let stall_ms = t_cell.elapsed().as_secs_f64() * 1000.0;
        cell_stalls_ms.push(stall_ms);

        // Player travels through cell `i` before reaching cell `i + 1`
        if predictive_lookahead > 0 && i + 1 < cells.len() && cell_travel_ms > 0 {
            thread::sleep(Duration::from_millis(cell_travel_ms));
        }
    }

    drop(tx);
    for h in bg_handles {
        let _ = h.join();
    }

    cell_stalls_ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let total_stall: f64 = cell_stalls_ms.iter().sum();
    let p50 = percentile(&cell_stalls_ms, 0.50);
    let p95 = percentile(&cell_stalls_ms, 0.95);
    let max = cell_stalls_ms.last().copied().unwrap_or(0.0);

    let m = cache.lock().unwrap().metrics.clone();
    Ok(TraversalReport {
        mode: if predictive_lookahead > 0 {
            format!("predictive_lookahead_{predictive_lookahead}_workers_{prefetch_workers}")
        } else {
            "cold_demand_fetch".to_string()
        },
        rtt_ms,
        cells_visited: cells.len(),
        total_block_reads,
        cache_hits: m.hits,
        prefetch_hits: m.prefetch_hits,
        cache_misses: m.misses,
        hit_rate_pct: m.hit_rate_pct(),
        total_frame_stall_ms: total_stall,
        p50_cell_stall_ms: p50,
        p95_cell_stall_ms: p95,
        max_cell_stall_ms: max,
        wire_bytes_fetched: wire_bytes.load(std::sync::atomic::Ordering::Relaxed),
        cache_used_mb: m.used_bytes as f64 / (1024.0 * 1024.0),
        cache_evictions: m.evictions,
    })
}

pub fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}
