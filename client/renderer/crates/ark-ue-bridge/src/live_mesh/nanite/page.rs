//! See `super` module documentation for the UE 5.8.3 Nanite decoder overview.

use super::{format::*, hierarchy::*, meta::*, ue58::*};
use std::collections::{BTreeMap, BTreeSet};

/// Format-specific parsed page headers inside [`ParsedNanitePage`].
pub(crate) enum ParsedPageFormat {
    Legacy {
        page_hdr: PageDiskHeader,
        disk_headers: Vec<ClusterDiskHeader>,
    },
    Ue58 {
        page_hdr: Ue58PageDiskHeader,
        disk_headers: Vec<Ue58ClusterDiskHeader>,
        extras: Vec<Ue58ClusterExtras>,
    },
}

/// Parsed page headers ready for multi-page hierarchy & LOD cluster selection without decoding
/// unselected clusters.
pub(crate) struct ParsedNanitePage {
    pub(crate) disk_offset: usize,
    pub(crate) raw_bytes: Vec<u8>,
    pub(crate) fixup: Option<ParsedFixupChunk>,
    pub(crate) format: ParsedPageFormat,
    pub(crate) packed_clusters: Vec<PackedClusterHeader>,
}

pub(crate) fn parse_nanite_page_headers(
    page_bytes: Vec<u8>,
    position_precision: i32,
    normal_precision: i32,
) -> Result<ParsedNanitePage, NaniteDecodeError> {
    let parsed_fixup = if page_bytes.len() >= offsets::FFIXUP_CHUNK_HEADER_SIZE
        && rd_u16(&page_bytes, 0) == Some(offsets::NANITE_FIXUP_MAGIC)
    {
        Some(ParsedFixupChunk::parse(&page_bytes)?)
    } else {
        None
    };
    let (fixup_opt, disk) = strip_fixup_chunk(&page_bytes)?;
    let disk_offset = page_bytes.len() - disk.len();

    if is_ue58_disk_page(disk) {
        let page_hdr = Ue58PageDiskHeader::parse(disk)?;
        if let Some(fixup) = fixup_opt {
            if fixup.num_clusters != 0 && u32::from(fixup.num_clusters) != page_hdr.num_clusters {
                return Err(NaniteDecodeError::InvalidClusterCount(page_hdr.num_clusters));
            }
        }
        let n = page_hdr.num_clusters as usize;
        let mut disk_headers = Vec::with_capacity(n);
        for c in 0..n {
            let off = offsets::UE58_PAGE_DISK_HEADER_SIZE + c * offsets::UE58_CLUSTER_DISK_HEADER_SIZE;
            disk_headers.push(Ue58ClusterDiskHeader::parse(&disk[off..])?);
        }
        let cl_base = offsets::UE58_PAGE_DISK_HEADER_SIZE
            + n * offsets::UE58_CLUSTER_DISK_HEADER_SIZE
            + offsets::UE58_PAGE_GPU_HEADER_SIZE;
        let mut packed_clusters = Vec::with_capacity(n);
        let mut extras = Vec::with_capacity(n);
        for c in 0..n {
            let mut words = [0u32; 32];
            for stripe in 0..8 {
                let base = cl_base + (stripe * n + c) * 16;
                for lane in 0..4 {
                    words[stripe * 4 + lane] = rd_u32(disk, base + lane * 4)
                        .ok_or(NaniteDecodeError::TruncatedHeader("UE58 FPackedCluster"))?;
                }
            }
            let (hdr, ex) = unpack_ue58_cluster(words, position_precision, normal_precision);
            packed_clusters.push(hdr);
            extras.push(ex);
        }
        return Ok(ParsedNanitePage {
            disk_offset,
            raw_bytes: page_bytes,
            fixup: parsed_fixup,
            format: ParsedPageFormat::Ue58 {
                page_hdr,
                disk_headers,
                extras,
            },
            packed_clusters,
        });
    }

    let page_hdr = PageDiskHeader::parse(disk)?;

    if let Some(fixup) = fixup_opt {
        if fixup.num_clusters != 0 && u32::from(fixup.num_clusters) != page_hdr.num_clusters {
            return Err(NaniteDecodeError::InvalidClusterCount(page_hdr.num_clusters));
        }
    }

    let num_clusters = page_hdr.num_clusters as usize;
    let cluster_hdrs_off = offsets::FPAGE_DISK_HEADER_SIZE;
    let cluster_hdrs_end = cluster_hdrs_off
        .checked_add(
            num_clusters
                .checked_mul(offsets::FCLUSTER_DISK_HEADER_SIZE)
                .ok_or(NaniteDecodeError::InvalidClusterCount(page_hdr.num_clusters))?,
        )
        .ok_or(NaniteDecodeError::TruncatedHeader("FClusterDiskHeader[]"))?;
    if cluster_hdrs_end > disk.len() {
        return Err(NaniteDecodeError::TruncatedHeader("FClusterDiskHeader[]"));
    }

    let mut disk_headers = Vec::with_capacity(num_clusters);
    for c in 0..num_clusters {
        let off = cluster_hdrs_off + c * offsets::FCLUSTER_DISK_HEADER_SIZE;
        disk_headers.push(ClusterDiskHeader::parse(&disk[off..])?);
    }

    let raw_float4_base = cluster_hdrs_end;
    let required_cluster_bytes = num_clusters.saturating_mul(offsets::FPACKED_CLUSTER_SIZE);
    let raw_float4_end = raw_float4_base
        .checked_add(required_cluster_bytes)
        .ok_or(NaniteDecodeError::TruncatedHeader("FPackedCluster[]"))?;
    if raw_float4_end > disk.len() {
        return Err(NaniteDecodeError::TruncatedHeader("FPackedCluster[]"));
    }

    let mut packed_clusters = Vec::with_capacity(num_clusters);
    for c in 0..num_clusters {
        let mut words = [0u32; 16];
        for stripe in 0..4 {
            let base = raw_float4_base + (stripe * num_clusters + c) * 16;
            for lane in 0..4 {
                words[stripe * 4 + lane] =
                    rd_u32(disk, base + lane * 4).ok_or(NaniteDecodeError::TruncatedHeader("FPackedCluster"))?;
            }
        }
        packed_clusters.push(PackedClusterHeader::unpack_from_words(
            words,
            position_precision,
            normal_precision,
        ));
    }

    Ok(ParsedNanitePage {
        disk_offset,
        raw_bytes: page_bytes,
        fixup: parsed_fixup,
        format: ParsedPageFormat::Legacy { page_hdr, disk_headers },
        packed_clusters,
    })
}

/// Resolves a hierarchy leaf's `page_index` to a local resource page in `pages` (supporting both
/// un-fixed local page indices and root-offset GPU page indices).
#[inline]
pub(crate) fn resolve_leaf_page_index(
    raw_page_index: u32,
    root_page_index: i32,
    pages: &BTreeMap<u32, ParsedNanitePage>,
) -> Option<u32> {
    if pages.contains_key(&raw_page_index) {
        return Some(raw_page_index);
    }
    if root_page_index > 0 {
        let base = root_page_index as u32;
        if let Some(local) = raw_page_index.checked_sub(base) {
            if pages.contains_key(&local) {
                return Some(local);
            }
        }
    }
    None
}

/// Selects a non-overlapping set of `(page_index, cluster_index)` across all CPU-available
/// root and streamable pages, using `HierarchyNodes` when resident and never double-drawing
/// parent + child clusters of the same surface.
pub(crate) fn select_multipage_cluster_keys(
    pages: &BTreeMap<u32, ParsedNanitePage>,
    nodes: &[PackedHierarchyNode],
    root_offsets: &[u32],
    num_root_pages: u32,
    total_pages: usize,
    root_page_index: i32,
    target_lod_error: f32,
) -> Vec<(u32, usize)> {
    if pages.is_empty() {
        return Vec::new();
    }
    let threshold = target_lod_error.max(0.0);

    // 1. Collect candidate (page_index, cluster_index) keys.
    //    If HierarchyNodes resolve to available pages, traverse the BVH first so only reachable
    //    cluster groups satisfying `max_parent_lod_error > threshold` are considered.
    let mut candidates: Vec<(u32, usize)> = Vec::new();
    let mut seen: BTreeSet<(u32, usize)> = BTreeSet::new();

    if !nodes.is_empty() {
        let roots: Vec<usize> = if root_offsets.is_empty() {
            vec![0]
        } else {
            root_offsets
                .iter()
                .map(|&r| r as usize)
                .filter(|&r| r < nodes.len())
                .collect()
        };
        let mut stack = Vec::with_capacity(64);
        let mut visited_nodes: BTreeSet<usize> = BTreeSet::new();
        for r in roots {
            stack.push(r);
        }
        let max_visits = nodes.len().min(65_536);

        while let Some(node_idx) = stack.pop() {
            if visited_nodes.len() >= max_visits || !visited_nodes.insert(node_idx) {
                continue;
            }
            let Some(node) = nodes.get(node_idx) else {
                continue;
            };
            for child in &node.children {
                if !child.is_enabled() {
                    continue;
                }
                if child.is_leaf() {
                    let parent_too_coarse =
                        threshold <= 0.0 || child.max_parent_lod_error > threshold || child.max_parent_lod_error <= 0.0;
                    if !parent_too_coarse {
                        continue;
                    }
                    let (raw_page, first_cluster) = child.leaf_page_and_cluster();
                    let Some(page_idx) = resolve_leaf_page_index(raw_page, root_page_index, pages) else {
                        continue;
                    };
                    let page = &pages[&page_idx];
                    let start = first_cluster as usize;
                    let end = start
                        .saturating_add(child.leaf_cluster_count() as usize)
                        .min(page.packed_clusters.len());
                    for c in start..end {
                        if seen.insert((page_idx, c)) {
                            candidates.push((page_idx, c));
                        }
                    }
                } else {
                    let next_idx = child.child_start_reference as usize;
                    if next_idx < nodes.len() && (threshold <= 0.0 || child.max_parent_lod_error > threshold) {
                        stack.push(next_idx);
                    }
                }
            }
        }
    }

    // Also include any available streaming/root pages not referenced by un-fixed HierarchyNodes
    // (e.g., when UE5 only patched GPU hierarchy copies or synthetic meshes omit HierarchyNodes).
    let hierarchy_hit_streaming = candidates.iter().any(|&(p, _)| p >= num_root_pages);
    let available_has_streaming = pages.keys().any(|&p| p >= num_root_pages);
    if candidates.is_empty() || (available_has_streaming && !hierarchy_hit_streaming) {
        candidates.clear();
        seen.clear();
        for (&page_idx, page) in pages {
            for c in 0..page.packed_clusters.len() {
                if seen.insert((page_idx, c)) {
                    candidates.push((page_idx, c));
                }
            }
        }
    }

    // 2. Enforce strict parent/child non-duplication across root & streaming pages.
    // Stage 3H.3: this path's output is the FINAL cut (no parent-replacement step), so a
    // zero-triangle voxel/curve candidate can only poison it — e.g. a `FULL_LEAF` voxel root
    // winning the `all_streaming_loaded` early return below while real `STREAMING_LEAF`
    // triangle leaves are dropped, yielding `zero_output_tris:decoded_clusters=1` on foliage
    // (`BigPalm_SM`/`Kapok_SM`/`UmbrellaTree_SM`). Drop zero-tri candidates whenever any
    // triangle candidate exists; they remain reachable only when nothing else was loaded.
    if candidates
        .iter()
        .any(|&(p, c)| pages[&p].packed_clusters[c].num_tris > 0)
    {
        candidates.retain(|&(p, c)| pages[&p].packed_clusters[c].num_tris > 0);
    }
    let has_streaming = candidates.iter().any(|&(p, _)| p >= num_root_pages);
    let all_streaming_loaded =
        total_pages > num_root_pages as usize && (num_root_pages..total_pages as u32).all(|p| pages.contains_key(&p));

    if threshold <= 0.0 {
        if has_streaming {
            // Streaming leaf pages are available: prefer FULL_LEAF clusters everywhere (both root
            // FULL_LEAF clusters that have no finer children and streaming FULL_LEAF clusters),
            // NEVER double-drawing coarse ROOT_LEAF-only parents whose children are resident!
            let full_leaves: Vec<(u32, usize)> = candidates
                .iter()
                .copied()
                .filter(|&(p, c)| (pages[&p].packed_clusters[c].flags & offsets::NANITE_CLUSTER_FLAG_FULL_LEAF) != 0)
                .collect();
            let streaming_leaves: Vec<(u32, usize)> = candidates
                .iter()
                .copied()
                .filter(|&(p, c)| {
                    p >= num_root_pages
                        && (pages[&p].packed_clusters[c].flags
                            & (offsets::NANITE_CLUSTER_FLAG_FULL_LEAF | offsets::NANITE_CLUSTER_FLAG_STREAMING_LEAF))
                            != 0
                })
                .collect();

            // Stage 3H.3: the fully-loaded early return must include STREAMING_LEAF-only
            // streaming clusters (the partial branch below already does). Returning FULL_LEAF
            // clusters alone dropped real triangle leaves whose flag is STREAMING_LEAF and
            // could return a lone zero-tri voxel root (`zero_output_tris:decoded_clusters=1`).
            let full_or_streaming_leaves: Vec<(u32, usize)> = candidates
                .iter()
                .copied()
                .filter(|&(p, c)| {
                    let f = pages[&p].packed_clusters[c].flags;
                    (f & offsets::NANITE_CLUSTER_FLAG_FULL_LEAF) != 0
                        || (p >= num_root_pages && (f & offsets::NANITE_CLUSTER_FLAG_STREAMING_LEAF) != 0)
                })
                .collect();
            if all_streaming_loaded && !full_or_streaming_leaves.is_empty() {
                return full_or_streaming_leaves;
            }
            if !full_leaves.is_empty() || !streaming_leaves.is_empty() {
                // Partial streaming: keep all FULL_LEAF + STREAMING_LEAF clusters, plus any
                // ROOT_LEAF-only cluster whose group_index is NOT superseded by a loaded streaming cluster.
                let streaming_groups: BTreeSet<u32> = candidates
                    .iter()
                    .filter(|&&(p, _)| p >= num_root_pages)
                    .map(|&(p, c)| pages[&p].packed_clusters[c].group_index)
                    .collect();
                let mut out = Vec::with_capacity(candidates.len());
                for &(p, c) in &candidates {
                    let hdr = &pages[&p].packed_clusters[c];
                    let is_full_leaf = (hdr.flags & offsets::NANITE_CLUSTER_FLAG_FULL_LEAF) != 0;
                    let is_stream_leaf =
                        p >= num_root_pages && (hdr.flags & offsets::NANITE_CLUSTER_FLAG_STREAMING_LEAF) != 0;
                    let is_root_leaf = p < num_root_pages && (hdr.flags & offsets::NANITE_CLUSTER_FLAG_ROOT_LEAF) != 0;
                    if is_full_leaf || is_stream_leaf || (is_root_leaf && !streaming_groups.contains(&hdr.group_index))
                    {
                        out.push((p, c));
                    }
                }
                if !out.is_empty() {
                    return out;
                }
            }
        } else {
            // Root-pages-only: keep FULL_LEAF | ROOT_LEAF clusters, excluding coarse internal parents.
            let leaves: Vec<(u32, usize)> = candidates
                .iter()
                .copied()
                .filter(|&(p, c)| {
                    (pages[&p].packed_clusters[c].flags
                        & (offsets::NANITE_CLUSTER_FLAG_FULL_LEAF | offsets::NANITE_CLUSTER_FLAG_ROOT_LEAF))
                        != 0
                })
                .collect();
            if !leaves.is_empty() {
                return leaves;
            }
        }

        // Fallback when leaf flags are unset: select only the finest LOD-error tier.
        let min_err = candidates
            .iter()
            .map(|&(p, c)| pages[&p].packed_clusters[c].lod_error.max(0.0))
            .fold(f32::INFINITY, f32::min);
        let tol = (min_err * 0.05).max(1e-4);
        let finest: Vec<(u32, usize)> = candidates
            .iter()
            .copied()
            .filter(|&(p, c)| pages[&p].packed_clusters[c].lod_error.max(0.0) <= min_err + tol)
            .collect();
        return if finest.is_empty() { candidates } else { finest };
    }

    // Distance/budget selection (`target_lod_error > 0.0`): pick the single coarsest LOD-error tier
    // whose error <= threshold across all candidate clusters (never mixing parent + child tiers).
    let mut best_tier_err: Option<f32> = None;
    for &(p, c) in &candidates {
        let e = pages[&p].packed_clusters[c].lod_error.max(0.0);
        if e <= threshold {
            best_tier_err = Some(match best_tier_err {
                Some(prev) => prev.max(e),
                None => e,
            });
        }
    }
    let chosen_err = best_tier_err.unwrap_or_else(|| {
        candidates
            .iter()
            .map(|&(p, c)| pages[&p].packed_clusters[c].lod_error.max(0.0))
            .fold(f32::INFINITY, f32::min)
    });
    let tol = (chosen_err * 0.05).max(1e-4);
    let selected: Vec<(u32, usize)> = candidates
        .iter()
        .copied()
        .filter(|&(p, c)| (pages[&p].packed_clusters[c].lod_error.max(0.0) - chosen_err).abs() <= tol)
        .collect();
    if selected.is_empty() {
        candidates
    } else {
        selected
    }
}
