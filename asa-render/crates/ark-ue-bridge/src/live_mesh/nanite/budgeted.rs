//! See `super` module documentation for the UE 5.8.3 Nanite decoder overview.

use super::{cluster::*, decode::*, format::*, hierarchy::*, meta::*, page::*, selection::*, streaming::*};
use crate::extract::MemoryReader;
use std::collections::{BTreeMap, BTreeSet};

/// Handoff between [`decode_static_mesh_nanite_budgeted_ex`] (core) and its `Option` wrappers.
pub(crate) struct BudgetedDecodeOutcome {
    pub(crate) mesh: Option<DecodedNaniteMesh>,
    pub(crate) reason: Option<NaniteFallbackReason>,
}

/// Budgeted, progressive, multi-page UE 5.8.3 Nanite decoder with pluggable streaming-page loader.
///
/// Always selects a **complete, hole-free, non-overlapping** hierarchy cut whose triangle count
/// stays within `max_triangles`:
/// - For cooked UE 5.8.3 pages carrying `FFixupChunk` (`GroupFixup` / `PartFixup` / `ParentFixup`),
///   starts from the root cut (`0..NumRootPages`) and installs streaming pages & cluster groups
///   coarse-to-fine (highest parent error first), fetching ONLY the minimal pages needed to fill
///   `max_triangles` instead of decompressing every leaf page of a 2M-tri asset!
/// - For synthetic or legacy pages without `FFixupChunk` tables, uses `HierarchyNodes` + leaf
///   flags + `lod_error` tiers while still honoring `max_triangles` without parent/child overlap.
/// - Resolves UE 5.8.3 cross-page vertex refs (`RefPageIndex > 0`) via `PageDependencies` in
///   ascending dependency order.
pub fn decode_static_mesh_nanite_budgeted<R, F>(
    reader: &R,
    exe_base: u64,
    static_mesh_ptr: u64,
    target_lod_error: f32,
    max_triangles: usize,
    load_streaming_page: F,
) -> Option<DecodedNaniteMesh>
where
    R: MemoryReader,
    F: FnMut(u32, &PageStreamingState) -> Option<Vec<u8>>,
{
    decode_static_mesh_nanite_budgeted_ex(
        reader,
        exe_base,
        static_mesh_ptr,
        target_lod_error,
        max_triangles,
        load_streaming_page,
    )
    .mesh
}

/// Diagnosed variant of [`decode_static_mesh_nanite_budgeted`]: identical geometry selection, but
/// every failure returns the exact [`NaniteFallbackReason`] (never a blind `None`) so callers can
/// record it verbatim in `fallback_reason`. The `Option` wrappers keep their historic signatures.
pub fn decode_static_mesh_nanite_budgeted_diag<R, F>(
    reader: &R,
    exe_base: u64,
    static_mesh_ptr: u64,
    target_lod_error: f32,
    max_triangles: usize,
    load_streaming_page: F,
) -> Result<DecodedNaniteMesh, NaniteFallbackReason>
where
    R: MemoryReader,
    F: FnMut(u32, &PageStreamingState) -> Option<Vec<u8>>,
{
    let outcome = decode_static_mesh_nanite_budgeted_ex(
        reader,
        exe_base,
        static_mesh_ptr,
        target_lod_error,
        max_triangles,
        load_streaming_page,
    );
    match outcome.mesh {
        Some(mesh) => Ok(mesh),
        None => Err(outcome
            .reason
            .unwrap_or(NaniteFallbackReason::ResourcesHeaderUnreadable)),
    }
}

pub(crate) fn decode_static_mesh_nanite_budgeted_ex<R, F>(
    reader: &R,
    exe_base: u64,
    static_mesh_ptr: u64,
    target_lod_error: f32,
    max_triangles: usize,
    load_streaming_page: F,
) -> BudgetedDecodeOutcome
where
    R: MemoryReader,
    F: FnMut(u32, &PageStreamingState) -> Option<Vec<u8>>,
{
    let fail = |reason: NaniteFallbackReason| BudgetedDecodeOutcome {
        mesh: None,
        reason: Some(reason),
    };
    let Some(meta) = read_static_mesh_nanite_header(reader, static_mesh_ptr) else {
        return fail(diagnose_static_mesh_nanite_header(reader, static_mesh_ptr));
    };
    if !meta.has_nanite_data() {
        return fail(no_nanite_data_reason(&meta));
    }
    let Some(states) = read_nanite_page_streaming_states(reader, &meta) else {
        return fail(NaniteFallbackReason::PageStreamingStatesUnreadable {
            page_streaming_states_ptr: meta.page_streaming_states_ptr,
            page_streaming_states_num: meta.page_streaming_states_num,
        });
    };
    if states.is_empty() {
        return fail(NaniteFallbackReason::PageStreamingStatesEmpty {
            page_streaming_states_num: meta.page_streaming_states_num,
        });
    }

    let root_count = meta.num_root_pages.min(states.len() as u32);
    let page_deps = read_nanite_page_dependencies(reader, &meta).unwrap_or_default();
    let page_range_lookup = read_nanite_page_range_lookup(reader, &meta).unwrap_or_default();
    let nodes = read_nanite_hierarchy_nodes(reader, &meta).unwrap_or_default();
    let root_offsets = read_nanite_hierarchy_root_offsets(reader, &meta).unwrap_or_default();

    let mut parsed_pages: BTreeMap<u32, ParsedNanitePage> = BTreeMap::new();
    let mut root_pages_parsed = 0usize;
    let mut first_failure: Option<NaniteFallbackReason> = None;

    // 1. Load CPU-resident RootData pages (0..NumRootPages), remembering the FIRST exact failure
    //    so an all-pages-failed outcome can report it instead of a generic string (Stage 3B.3).
    for root_idx in 0..root_count {
        let Some(page_bytes) = read_nanite_root_page_bytes(reader, &meta, &states, root_idx) else {
            if first_failure.is_none() {
                first_failure = Some(diagnose_root_page_bytes(&meta, &states, root_idx));
            }
            continue;
        };
        match parse_nanite_page_headers(page_bytes, meta.position_precision, meta.normal_precision) {
            Ok(parsed) => {
                parsed_pages.insert(root_idx, parsed);
                root_pages_parsed += 1;
            }
            Err(e) => {
                if first_failure.is_none() {
                    first_failure = Some(NaniteFallbackReason::PageHeaderParseFailed {
                        page_index: root_idx,
                        source: e,
                    });
                }
            }
        }
    }

    // Prepare opportunistic CPU-staged pending pages (zero disk I/O).
    let mut staged_pages =
        if exe_base != 0 && meta.is_registered_in_streaming_manager() && (states.len() as u32) > root_count {
            read_streaming_manager_staged_pages(reader, exe_base, &meta, &states)
        } else {
            BTreeMap::new()
        };

    let mut load_streaming_page = load_streaming_page;
    let mut first_stream_failure: Option<NaniteFallbackReason> = None;
    let mut fetch_stream_page = |page_idx: u32| -> Option<ParsedNanitePage> {
        let state = states.get(page_idx as usize)?;
        let raw = match read_nanite_streamable_page_bytes(reader, &meta, &states, page_idx)
            .or_else(|| staged_pages.remove(&page_idx))
            .or_else(|| load_streaming_page(page_idx, state))
        {
            Some(raw) => raw,
            None => {
                if first_stream_failure.is_none() {
                    first_stream_failure = Some(diagnose_streamable_page_bytes(&meta, &states, page_idx));
                }
                return None;
            }
        };
        match parse_nanite_page_headers(raw, meta.position_precision, meta.normal_precision) {
            Ok(parsed) => Some(parsed),
            Err(e) => {
                if first_stream_failure.is_none() {
                    first_stream_failure = Some(NaniteFallbackReason::PageHeaderParseFailed {
                        page_index: page_idx,
                        source: e,
                    });
                }
                None
            }
        }
    };

    // Determine whether root pages already carry real UE 5.8.3 FFixupChunk hierarchy tables
    // and whether root alone already fills `max_triangles` (avoiding unnecessary streaming I/O).
    let mut has_real_fixups = parsed_pages
        .values()
        .any(|p| p.fixup.as_ref().is_some_and(ParsedFixupChunk::has_hierarchy_fixups));

    let total_pages = states.len() as u32;
    let has_streaming_states = total_pages > root_count;
    let effective_budget = max_triangles.max(1);

    let root_seed = if root_pages_parsed > 0 {
        Some(seed_root_fixup_cut(
            &parsed_pages,
            root_count,
            target_lod_error,
            effective_budget,
        ))
    } else {
        None
    };
    let root_already_full = root_seed.as_ref().is_some_and(|(_, tris)| *tris >= effective_budget);

    // If root pages had no fixups (or RootData was evicted) AND we still have triangle headroom,
    // probe the first streaming page to detect whether streaming pages carry real FFixupChunk
    // parent/part tables.
    if !has_real_fixups && has_streaming_states && !root_already_full {
        if let Some(first_sp) = fetch_stream_page(root_count) {
            if first_sp
                .fixup
                .as_ref()
                .is_some_and(ParsedFixupChunk::has_hierarchy_fixups)
            {
                has_real_fixups = true;
            }
            parsed_pages.insert(root_count, first_sp);
        }
    }

    if parsed_pages.is_empty() {
        return fail(NaniteFallbackReason::NoPagesParsed {
            root_pages_attempted: root_count,
            streamable_pages_attempted: total_pages.saturating_sub(root_count),
            first_error: Box::new(
                first_failure
                    .or(first_stream_failure)
                    .unwrap_or_else(|| no_resident_pages_reason(&meta)),
            ),
        });
    }

    let selected_keys: Vec<(u32, usize)> = if root_already_full {
        root_seed.unwrap().0.into_iter().collect()
    } else if has_real_fixups && root_pages_parsed > 0 {
        // Exact UE 5.8.3 FFixupChunk progressive coarse-to-fine streaming cut!
        let (mut active_clusters, mut active_tris) = root_seed.unwrap();
        let mut installed_groups: BTreeSet<(u32, usize)> = BTreeSet::new();

        // Apply any groups from streaming page(s) already probed above (e.g. `root_count`).
        if active_tris < effective_budget && parsed_pages.keys().any(|&p| p >= root_count) {
            apply_ready_fixup_groups(
                &parsed_pages,
                &page_range_lookup,
                root_count,
                target_lod_error,
                effective_budget,
                &mut installed_groups,
                &mut active_clusters,
                &mut active_tris,
            );
        }

        // Stream additional pages in coarse-to-fine topological order ONLY while headroom remains!
        let mut consecutive_no_progress = 0usize;
        for page_idx in root_count..total_pages {
            if active_tris >= effective_budget || consecutive_no_progress >= 3 {
                break;
            }
            if !parsed_pages.contains_key(&page_idx) {
                // Skip if a required dependency page was skipped/unavailable.
                let deps = page_dependency_indices(&states, &page_deps, page_idx);
                if deps.iter().any(|d| *d < page_idx && !parsed_pages.contains_key(d)) {
                    consecutive_no_progress += 1;
                    continue;
                }
                let Some(parsed) = fetch_stream_page(page_idx) else {
                    consecutive_no_progress += 1;
                    continue;
                };
                parsed_pages.insert(page_idx, parsed);
            } else if page_idx == root_count {
                // Already processed above.
                continue;
            }

            let installed_now = apply_ready_fixup_groups(
                &parsed_pages,
                &page_range_lookup,
                root_count,
                target_lod_error,
                effective_budget,
                &mut installed_groups,
                &mut active_clusters,
                &mut active_tris,
            );
            if installed_now > 0 {
                consecutive_no_progress = 0;
            } else {
                consecutive_no_progress += 1;
            }
        }

        // Stage 3H.3 rescue: fixup tables yielded zero covering triangles (e.g. every group
        // parenting on the voxel root was invalid for a reason other than the seeded
        // placeholders above). Never emit the old `zero_output_tris` outcome while loaded
        // pages hold real triangle clusters — fall back to the multipage leaf selection
        // (tier-clamped to the budget) over the pages already parsed.
        if active_tris == 0 {
            let rescue = select_multipage_cluster_keys(
                &parsed_pages,
                &nodes,
                &root_offsets,
                meta.num_root_pages,
                states.len(),
                meta.root_page_index,
                target_lod_error,
            );
            let rescue_tri: Vec<(u32, usize)> = rescue
                .into_iter()
                .filter(|&(p, c)| cluster_tri_count(&parsed_pages, p, c) > 0)
                .collect();
            if !rescue_tri.is_empty() {
                let chosen =
                    if max_triangles < usize::MAX && keys_tri_count(&parsed_pages, &rescue_tri) > effective_budget {
                        let tiered = select_best_error_tier_within_budget(
                            &parsed_pages,
                            &rescue_tri,
                            target_lod_error,
                            effective_budget,
                        );
                        if tiered.is_empty() {
                            rescue_tri
                        } else {
                            tiered
                        }
                    } else {
                        rescue_tri
                    };
                active_clusters.clear();
                active_clusters.extend(chosen);
            }
        }

        active_clusters.into_iter().collect()
    } else {
        // Non-fixup / synthetic / evicted-root fallback path: load streaming pages up to a safe
        // triangle cap, then select a non-overlapping cut respecting `effective_budget`.
        let mut loaded_stream_tris: usize = parsed_pages
            .iter()
            .filter(|(&p, _)| p >= root_count)
            .map(|(_, pg)| pg.packed_clusters.iter().map(|h| h.num_tris as usize).sum::<usize>())
            .sum();
        let stream_probe_cap = effective_budget.saturating_mul(2).max(4_096);
        for page_idx in root_count..total_pages {
            if parsed_pages.contains_key(&page_idx) {
                continue;
            }
            if max_triangles < usize::MAX && loaded_stream_tris >= stream_probe_cap {
                break;
            }
            if let Some(parsed) = fetch_stream_page(page_idx) {
                loaded_stream_tris = loaded_stream_tris.saturating_add(
                    parsed
                        .packed_clusters
                        .iter()
                        .map(|h| h.num_tris as usize)
                        .sum::<usize>(),
                );
                parsed_pages.insert(page_idx, parsed);
            }
        }

        let mut keys = select_multipage_cluster_keys(
            &parsed_pages,
            &nodes,
            &root_offsets,
            meta.num_root_pages,
            states.len(),
            meta.root_page_index,
            target_lod_error,
        );

        // Enforce strict per-mesh triangle cap without introducing holes or parent+child overlap:
        // climb coarser LOD error tiers, then fall back to root-only leaves if streaming leaves overflow.
        if max_triangles < usize::MAX && keys_tri_count(&parsed_pages, &keys) > effective_budget {
            let all_keys: Vec<(u32, usize)> = parsed_pages
                .iter()
                .flat_map(|(&p, pg)| (0..pg.packed_clusters.len()).map(move |c| (p, c)))
                .collect();
            let tiered =
                select_best_error_tier_within_budget(&parsed_pages, &all_keys, target_lod_error, effective_budget);
            if keys_tri_count(&parsed_pages, &tiered) <= effective_budget {
                keys = tiered;
            } else if root_pages_parsed > 0 {
                let (root_set, root_tris) =
                    seed_root_fixup_cut(&parsed_pages, root_count, target_lod_error, effective_budget);
                if root_tris > 0 && root_tris < keys_tri_count(&parsed_pages, &keys) {
                    keys = root_set.into_iter().collect();
                }
            }
        }
        keys
    };

    if selected_keys.is_empty() {
        return fail(NaniteFallbackReason::NoClustersSelected {
            parsed_pages: parsed_pages.len(),
        });
    }

    let total_source_clusters: usize = parsed_pages.values().map(|p| p.packed_clusters.len()).sum();
    // Provenance recount below: only streaming pages that yield at least one successfully
    // decoded + selected cluster are counted, so `streamable_pages_decoded` never overclaims
    // leaf pages whose clusters all failed to decode (the old selected-keys count did).

    // Pre-decode any UE 5.8.3 pages (transitively including all `PageDependencies` parent pages
    // in ascending `page_idx` order so cross-page `RefPageIndex > 0` vertex refs resolve cleanly).
    let mut ue58_needed_pages: BTreeSet<u32> = BTreeSet::new();
    let mut dep_queue: Vec<u32> = Vec::new();
    for &(page_idx, _) in &selected_keys {
        if parsed_pages
            .get(&page_idx)
            .is_some_and(|p| matches!(p.format, ParsedPageFormat::Ue58 { .. }))
            && ue58_needed_pages.insert(page_idx)
        {
            dep_queue.push(page_idx);
        }
    }
    while let Some(cur_page) = dep_queue.pop() {
        for dep_page in page_dependency_indices(&states, &page_deps, cur_page) {
            // Transitive fetch: a parent page not yet parsed (e.g. only reachable via
            // `PageDependencies`) must be fetched now so cross-page vertex refs resolve.
            if !parsed_pages.contains_key(&dep_page) {
                if let Some(parsed) = fetch_stream_page(dep_page) {
                    parsed_pages.insert(dep_page, parsed);
                }
            }
            if parsed_pages
                .get(&dep_page)
                .is_some_and(|p| matches!(p.format, ParsedPageFormat::Ue58 { .. }))
                && ue58_needed_pages.insert(dep_page)
            {
                dep_queue.push(dep_page);
            }
        }
    }

    let mut ue58_decoded_pages: BTreeMap<u32, Vec<Option<DecodedNaniteCluster>>> = BTreeMap::new();
    for page_idx in ue58_needed_pages {
        let Some(page) = parsed_pages.get(&page_idx) else {
            continue;
        };
        let ParsedPageFormat::Ue58 {
            page_hdr,
            disk_headers,
            extras,
        } = &page.format
        else {
            continue;
        };
        let disk = &page.raw_bytes[page.disk_offset..];
        let st_opt = states.get(page_idx as usize);
        let resolver = |ref_page_1based: u32, ref_cl: usize, ref_v: usize| {
            let st = st_opt?;
            let dep_slot = (st.dependencies_start as usize).checked_add((ref_page_1based as usize).checked_sub(1)?)?;
            let raw_dep = *page_deps.get(dep_slot)?;
            // `PageDependencies` stores ABSOLUTE page indices (UE 5.8 `FCluster.cs:596`),
            // regardless of `NANITE_PAGE_FLAG_RELATIVE_ENCODING`.
            let dep_page = absolute_dependency_page(raw_dep);
            if dep_page == page_idx || (dep_page as usize) >= states.len() {
                return None;
            }
            let parent_clusters = ue58_decoded_pages.get(&dep_page)?;
            let src_cl = parent_clusters.get(ref_cl)?.as_ref()?;
            if ref_v >= src_cl.positions.len() {
                return None;
            }
            Some((
                src_cl.positions[ref_v],
                src_cl.normals[ref_v],
                src_cl.tangents[ref_v],
                src_cl.uv0[ref_v],
                src_cl.uv1.as_ref().and_then(|u| u.get(ref_v).copied()),
            ))
        };
        let decoded_page = decode_ue58_page_all_clusters(
            disk,
            page_hdr,
            disk_headers,
            &page.packed_clusters,
            extras,
            Some(&resolver),
        );
        ue58_decoded_pages.insert(page_idx, decoded_page);
    }

    let mut all_clusters = Vec::with_capacity(selected_keys.len());
    let mut first_cluster_error: Option<String> = None;
    let mut decoded_streamable_pages: BTreeSet<u32> = BTreeSet::new();
    for &(page_idx, cluster_idx) in &selected_keys {
        let Some(page) = parsed_pages.get(&page_idx) else {
            continue;
        };
        match &page.format {
            ParsedPageFormat::Ue58 { .. } => {
                if let Some(cl) = ue58_decoded_pages
                    .get(&page_idx)
                    .and_then(|v| v.get(cluster_idx))
                    .and_then(|o| o.as_ref())
                {
                    all_clusters.push(cl.clone());
                    if page_idx >= root_count {
                        decoded_streamable_pages.insert(page_idx);
                    }
                } else if first_cluster_error.is_none() {
                    first_cluster_error = Some(format!(
                        "invalid_page_header:page={page_idx} cluster={cluster_idx} decode returned None (geometry/strip bounds or vertex-ref bitmask mismatch)"
                    ));
                }
            }
            ParsedPageFormat::Legacy { page_hdr, disk_headers } => {
                let disk = &page.raw_bytes[page.disk_offset..];
                match decode_single_cluster(
                    cluster_idx,
                    disk,
                    page_hdr,
                    &disk_headers[cluster_idx],
                    &page.packed_clusters[cluster_idx],
                ) {
                    Ok(cluster) => {
                        all_clusters.push(cluster);
                        if page_idx >= root_count {
                            decoded_streamable_pages.insert(page_idx);
                        }
                    }
                    Err(e) => {
                        if first_cluster_error.is_none() {
                            first_cluster_error =
                                Some(format!("cluster_decode_err:page={page_idx} cluster={cluster_idx}: {e}"));
                        }
                    }
                }
            }
        }
    }
    if all_clusters.is_empty() {
        return fail(NaniteFallbackReason::AllClustersFailedDecode {
            selected_clusters: selected_keys.len(),
            first_error: first_cluster_error
                .unwrap_or_else(|| "cluster_decode_err:no selected cluster was attempted".to_string()),
        });
    }
    let mut mesh = merge_clusters_to_mesh(&all_clusters);
    mesh.source_cluster_count = total_source_clusters;
    mesh.selected_cluster_count = all_clusters.len();
    mesh.root_pages_decoded = root_pages_parsed;
    mesh.streamable_pages_decoded = decoded_streamable_pages.len();
    if mesh.positions.is_empty() || mesh.indices.is_empty() {
        fail(NaniteFallbackReason::ZeroOutputTriangles {
            decoded_clusters: all_clusters.len(),
        })
    } else {
        BudgetedDecodeOutcome {
            mesh: Some(mesh),
            reason: None,
        }
    }
}

/// End-to-end live-memory Nanite decoder reading BOTH CPU-resident `RootData` pages
/// (`0..NumRootPages`) AND any CPU-resident leaf pages from `StreamablePages` (`FByteBulkData` at
/// `+0x10`, direct or `FOwnedBulkDataPtr`) or `Nanite::GStreamingManager::PendingPages`
/// (`exe_base + 0x0DAB3490 + 0x5B0`), using `HierarchyNodes` and leaf flags to select the finest
/// available LOD cut without double-drawing parent + child clusters.
pub fn decode_static_mesh_nanite_ex(
    reader: &impl MemoryReader,
    exe_base: u64,
    static_mesh_ptr: u64,
    target_lod_error: f32,
) -> Option<DecodedNaniteMesh> {
    decode_static_mesh_nanite_ex_diag(reader, exe_base, static_mesh_ptr, target_lod_error).ok()
}

/// Diagnosed variant of [`decode_static_mesh_nanite_ex`]. Stage 3B.3 fix: the old resident gate
/// (`has_resident_root_data || has_resident_streamable_pages`) returned `None` before the core
/// ever consulted `GStreamingManager::PendingPages` staged buffers, so registered meshes whose
/// CPU `RootData`/`StreamablePages` were released after GPU upload fell straight to
/// `Lod0Fallback` even when staged leaf pages were sitting in memory. The core's
/// `fetch_stream_page` already tries resident -> staged -> loader in order, so the gate is now
/// purely diagnostic: it is only consulted to report `NoResidentPages` when the core (which had
/// staged/loader fallbacks) still produced nothing.
pub fn decode_static_mesh_nanite_ex_diag(
    reader: &impl MemoryReader,
    exe_base: u64,
    static_mesh_ptr: u64,
    target_lod_error: f32,
) -> Result<DecodedNaniteMesh, NaniteFallbackReason> {
    let meta = read_static_mesh_nanite_header(reader, static_mesh_ptr)
        .ok_or_else(|| diagnose_static_mesh_nanite_header(reader, static_mesh_ptr))?;
    if !meta.has_nanite_data() {
        return Err(no_nanite_data_reason(&meta));
    }
    let resident_reason = (!meta.has_resident_root_data() && !meta.has_resident_streamable_pages())
        .then(|| meta.diagnose_missing_data())
        .flatten();
    match decode_static_mesh_nanite_budgeted_diag(
        reader,
        exe_base,
        static_mesh_ptr,
        target_lod_error,
        usize::MAX,
        |_, _| None,
    ) {
        Ok(mesh) => Ok(mesh),
        Err(reason) => Err(resident_reason.unwrap_or(reason)),
    }
}

/// End-to-end live-memory convenience entry point for `ark-renderer-host/src/live/cache_mesh.rs`.
///
/// Inspects `UStaticMesh` -> `RenderData` (`+0xF0`) -> `NaniteResourcesPtr` (`+0x40`).
/// Decodes resident `RootData` and `StreamablePages` at `target_lod_error`.
/// Returns `None` cleanly for classic non-Nanite static meshes or if decoding fails closed.
pub fn decode_static_mesh_nanite(
    reader: &impl MemoryReader,
    static_mesh_ptr: u64,
    target_lod_error: f32,
) -> Option<DecodedNaniteMesh> {
    decode_static_mesh_nanite_ex(reader, 0, static_mesh_ptr, target_lod_error)
}

/// Diagnosed variant of [`decode_static_mesh_nanite`] (see [`decode_static_mesh_nanite_ex_diag`]).
pub fn decode_static_mesh_nanite_diag(
    reader: &impl MemoryReader,
    static_mesh_ptr: u64,
    target_lod_error: f32,
) -> Result<DecodedNaniteMesh, NaniteFallbackReason> {
    decode_static_mesh_nanite_ex_diag(reader, 0, static_mesh_ptr, target_lod_error)
}

// ===========================================================================
// Offline unit tests & binary-anchor verification
// ===========================================================================
