//! Perfect-hash table construction for UE5 IoStore TOCs (build side of `@lookup_chunk_index`).
//! Sourced from `asa-iostore::utoc::build_perfect_hash_reordered`; kept
//! out of `utoc.rs` so the parser stays focused (the bridge test fixtures
//! and the ASA stripper both build tables with this).

use crate::utoc::{IoChunkId, hash_chunk_id_with_seed};

/// Build UE5 perfect hash table (`PerfectHashSeeds` + `OverflowIndices`) for a
/// set of chunk IDs WITHOUT reordering them. Exact port of the legacy
/// `asa-iostore::utoc::build_perfect_hash` (kept for API compatibility;
/// [`build_perfect_hash_reordered`] is the always-resolving variant).
pub fn build_perfect_hash(chunk_ids: &[IoChunkId]) -> (Vec<i32>, Vec<u32>) {
    let n = chunk_ids.len();
    if n == 0 {
        return (Vec::new(), Vec::new());
    }
    let seed_count = (n / 2).max(1);
    let mut buckets: Vec<Vec<usize>> = vec![Vec::new(); seed_count];
    for (idx, id) in chunk_ids.iter().enumerate() {
        let b = (hash_chunk_id_with_seed(id, 0) % (seed_count as u64)) as usize;
        buckets[b].push(idx);
    }
    // Sort bucket indices descending by bucket size for greedy placement.
    let mut order: Vec<usize> = (0..seed_count).collect();
    order.sort_by(|&a, &b| buckets[b].len().cmp(&buckets[a].len()));

    let mut seeds = vec![0i32; seed_count];
    let mut used = vec![false; n];
    let mut overflow = Vec::new();
    let mut tmp_slots = Vec::new();

    for b_idx in order {
        let bucket = &buckets[b_idx];
        if bucket.is_empty() {
            continue;
        }
        if bucket.len() == 1 {
            let chunk_i = bucket[0];
            // Single-entry bucket uses negative seed = -(index + 1).
            seeds[b_idx] = -((chunk_i as i32) + 1);
            used[chunk_i] = true;
            continue;
        }
        // Multi-entry bucket: a positive seed only counts if it places every
        // entry at its own exact index (no reordering in this variant);
        // otherwise the whole bucket goes to overflow. See
        // `build_perfect_hash_reordered` for the reordering builder.
        let mut found = false;
        for seed in 1i32..=256 {
            tmp_slots.clear();
            let mut ok = true;
            for &ci in bucket {
                let s = (hash_chunk_id_with_seed(&chunk_ids[ci], seed) % (n as u64)) as usize;
                if s != ci {
                    ok = false;
                    break;
                }
                tmp_slots.push(s);
            }
            if ok {
                seeds[b_idx] = seed;
                found = true;
                break;
            }
        }
        if !found {
            seeds[b_idx] = 0;
            for &ci in bucket {
                overflow.push(ci as u32);
            }
        }
    }
    (seeds, overflow)
}

/// Build UE5 perfect hash map AND return the permutation of chunk indices so 100% of lookups are O(1) with ~0 overflow!
pub fn build_perfect_hash_reordered(chunk_ids: &[IoChunkId]) -> (Vec<usize>, Vec<i32>, Vec<u32>) {
    let n = chunk_ids.len();
    if n == 0 {
        return (Vec::new(), Vec::new(), Vec::new());
    }
    let seed_count = (n / 2).max(1);
    let mut buckets: Vec<Vec<usize>> = vec![Vec::new(); seed_count];
    for (idx, id) in chunk_ids.iter().enumerate() {
        let b = (hash_chunk_id_with_seed(id, 0) % (seed_count as u64)) as usize;
        buckets[b].push(idx);
    }
    let mut order: Vec<usize> = (0..seed_count).collect();
    order.sort_by(|&a, &b| buckets[b].len().cmp(&buckets[a].len()));

    let mut seeds = vec![0i32; seed_count];
    let mut slot_to_orig: Vec<Option<usize>> = vec![None; n];
    let mut overflow_orig = Vec::new();
    let mut single_buckets = Vec::new();
    let mut trial = Vec::new();

    for &b_idx in &order {
        let bucket = &buckets[b_idx];
        if bucket.is_empty() {
            continue;
        }
        if bucket.len() == 1 {
            single_buckets.push((b_idx, bucket[0]));
            continue;
        }
        let mut placed = false;
        for seed in 1i32..=10_000 {
            trial.clear();
            let mut ok = true;
            for &orig_i in bucket {
                let s = (hash_chunk_id_with_seed(&chunk_ids[orig_i], seed) % (n as u64)) as usize;
                if slot_to_orig[s].is_some() || trial.contains(&s) {
                    ok = false;
                    break;
                }
                trial.push(s);
            }
            if ok {
                seeds[b_idx] = seed;
                for (&orig_i, &s) in bucket.iter().zip(trial.iter()) {
                    slot_to_orig[s] = Some(orig_i);
                }
                placed = true;
                break;
            }
        }
        if !placed {
            for &orig_i in bucket {
                overflow_orig.push(orig_i);
            }
        }
    }

    let free_slots: Vec<usize> = slot_to_orig
        .iter()
        .enumerate()
        .filter_map(|(s, v)| if v.is_none() { Some(s) } else { None })
        .collect();
    let mut free_cursor = 0;

    for (b_idx, orig_i) in single_buckets {
        let s = free_slots[free_cursor];
        free_cursor += 1;
        slot_to_orig[s] = Some(orig_i);
        seeds[b_idx] = -((s as i32) + 1);
    }

    let mut overflow_new_indices = Vec::with_capacity(overflow_orig.len());
    for orig_i in overflow_orig {
        let s = free_slots[free_cursor];
        free_cursor += 1;
        slot_to_orig[s] = Some(orig_i);
        overflow_new_indices.push(s as u32);
    }

    let perm: Vec<usize> = slot_to_orig.into_iter().map(|x| x.unwrap()).collect();
    (perm, seeds, overflow_new_indices)
}
