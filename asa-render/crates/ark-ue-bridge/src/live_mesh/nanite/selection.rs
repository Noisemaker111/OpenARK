//! See `super` module documentation for the UE 5.8.3 Nanite decoder overview.

use super::{format::*, hierarchy::*, meta::*, page::*};
use std::collections::{BTreeMap, BTreeSet};

#[inline]
pub(crate) fn cluster_tri_count(pages: &BTreeMap<u32, ParsedNanitePage>, page_idx: u32, cluster_idx: usize) -> usize {
    pages
        .get(&page_idx)
        .and_then(|p| p.packed_clusters.get(cluster_idx))
        .map(|h| h.num_tris as usize)
        .unwrap_or(0)
}

#[inline]
pub(crate) fn keys_tri_count(pages: &BTreeMap<u32, ParsedNanitePage>, keys: &[(u32, usize)]) -> usize {
    keys.iter().map(|&(p, c)| cluster_tri_count(pages, p, c)).sum()
}

/// Resolves the contiguous cluster range `[start..end)` owned by one `FPartFixup` inside its page.
pub(crate) fn part_fixup_cluster_range(
    page: &ParsedNanitePage,
    part: &PartFixup,
    all_parts: &[PartFixup],
) -> std::ops::Range<usize> {
    let n = page.packed_clusters.len();
    let start = part.start_cluster_index as usize;
    if start >= n {
        return 0..0;
    }
    let next_part_start = all_parts
        .iter()
        .filter(|other| other.page_index == part.page_index && (other.start_cluster_index as usize) > start)
        .map(|other| other.start_cluster_index as usize)
        .min()
        .unwrap_or(n)
        .min(n);
    let gid = page.packed_clusters[start].group_index;
    let mut end = start + 1;
    while end < next_part_start && page.packed_clusters[end].group_index == gid {
        end += 1;
    }
    start..end
}

/// Absolute page index stored in `PageDependencies` (UE 5.8, CUE4Parse `FCluster.cs:596`:
/// `resources.PageDependencies[pageStreamingState.DependenciesStart + (parentPageIndex - 1)]`).
/// `NANITE_PAGE_FLAG_RELATIVE_ENCODING` marks cross-page-relative *vertex* refs resolved through
/// this table; it never means relative page-index subtraction.
pub(crate) fn absolute_dependency_page(raw_dep: u16) -> u32 {
    u32::from(raw_dep)
}

/// Resolves all `PageDependencies` of `page_idx` from `PageStreamingStates` + `PageDependencies`.
pub(crate) fn page_dependency_indices(states: &[PageStreamingState], page_deps: &[u16], page_idx: u32) -> Vec<u32> {
    let Some(st) = states.get(page_idx as usize) else {
        return Vec::new();
    };
    let dep_start = st.dependencies_start as usize;
    let dep_end = dep_start.saturating_add(st.dependencies_num as usize);
    if dep_end > page_deps.len() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(st.dependencies_num as usize);
    for &raw_dep in &page_deps[dep_start..dep_end] {
        let dep_page = absolute_dependency_page(raw_dep);
        if dep_page != page_idx && (dep_page as usize) < states.len() {
            out.push(dep_page);
        }
    }
    out
}

/// Picks the finest complete single `lod_error` tier from `candidates` that stays within
/// `max_triangles` (or the coarsest tier if even the coarsest exceeds `max_triangles`).
pub(crate) fn select_best_error_tier_within_budget(
    pages: &BTreeMap<u32, ParsedNanitePage>,
    candidates: &[(u32, usize)],
    target_lod_error: f32,
    max_triangles: usize,
) -> Vec<(u32, usize)> {
    if candidates.is_empty() {
        return Vec::new();
    }
    // Collect distinct sorted LOD error tiers (ascending: finest -> coarsest).
    let mut errs: Vec<f32> = candidates
        .iter()
        .map(|&(p, c)| pages[&p].packed_clusters[c].lod_error.max(0.0))
        .filter(|e| e.is_finite())
        .collect();
    errs.sort_by(|a, b| a.total_cmp(b));
    let mut tiers: Vec<f32> = Vec::new();
    for e in errs {
        let same = tiers
            .last()
            .is_some_and(|&prev| (e - prev).abs() <= (prev * 0.05).max(1e-4));
        if !same {
            tiers.push(e);
        }
    }
    if tiers.is_empty() {
        return candidates.to_vec();
    }

    let threshold = target_lod_error.max(0.0);
    // Start at the coarsest tier <= threshold (or finest if threshold == 0.0), then climb coarser
    // only as needed to fit `max_triangles`.
    let start_idx = if threshold <= 0.0 {
        0
    } else {
        tiers
            .iter()
            .rposition(|&e| e <= threshold + (e * 0.05).max(1e-4))
            .unwrap_or(0)
    };

    let mut fallback_coarsest: Option<Vec<(u32, usize)>> = None;
    for &tier_err in &tiers[start_idx..] {
        let tol = (tier_err * 0.05).max(1e-4);
        let cut: Vec<(u32, usize)> = candidates
            .iter()
            .copied()
            .filter(|&(p, c)| {
                let hdr = &pages[&p].packed_clusters[c];
                hdr.num_tris > 0 && (hdr.lod_error.max(0.0) - tier_err).abs() <= tol
            })
            .collect();
        if cut.is_empty() {
            continue;
        }
        let tris = keys_tri_count(pages, &cut);
        if tris <= max_triangles {
            return cut;
        }
        fallback_coarsest = Some(cut);
    }
    fallback_coarsest.unwrap_or_else(|| candidates.to_vec())
}

/// Seeds the exact root-only complete cut (pages `0..root_count`) under `max_triangles`.
///
/// Uses `ROOT_LEAF | STREAMING_LEAF | FULL_LEAF` root clusters directly when they fit
/// `max_triangles`; if root alone exceeds `max_triangles`, steps intra-root `GroupFixup`s from
/// the coarsest `ROOT_GROUP` clusters or selects the finest `lod_error` tier within budget.
pub(crate) fn seed_root_fixup_cut(
    parsed_pages: &BTreeMap<u32, ParsedNanitePage>,
    root_count: u32,
    target_lod_error: f32,
    max_triangles: usize,
) -> (BTreeSet<(u32, usize)>, usize) {
    let mut root_leaves: BTreeSet<(u32, usize)> = BTreeSet::new();
    let mut all_root_valid: Vec<(u32, usize)> = Vec::new();
    // Stage 3H.3: UE 5.8 foliage root pages (`BigPalm_SM`, `Kapok_SM`, `UmbrellaTree_SM`, ...)
    // carry ONLY zero-triangle voxel/curve clusters (`NumTris == 0`) as far-distance placeholders
    // whose `GroupFixup` children on streamable pages hold the real triangles. They must seed the
    // active cut (at 0 tris) or `apply_ready_fixup_groups` can never validate their parents
    // (`parents_valid` requires the parent in `active_clusters`) and the decoder aborts before
    // descending — the live `zero_output_tris:decoded_clusters=1` / `no_clusters_selected` foliage
    // collapse. Placeholders decode vertex-only and are removed atomically when a group installs.
    let mut zero_tri_placeholders: BTreeSet<(u32, usize)> = BTreeSet::new();
    for (&page_idx, page) in parsed_pages {
        if page_idx >= root_count {
            continue;
        }
        for (c, hdr) in page.packed_clusters.iter().enumerate() {
            if hdr.num_tris == 0 {
                zero_tri_placeholders.insert((page_idx, c));
                continue;
            }
            all_root_valid.push((page_idx, c));
            let is_leaf = (hdr.flags
                & (offsets::NANITE_CLUSTER_FLAG_ROOT_LEAF
                    | offsets::NANITE_CLUSTER_FLAG_STREAMING_LEAF
                    | offsets::NANITE_CLUSTER_FLAG_FULL_LEAF))
                != 0;
            if is_leaf {
                root_leaves.insert((page_idx, c));
            }
        }
    }

    // Every return unions the zero-tri placeholders (0 tris, so budgets/`root_already_full`
    // are unaffected) so fixup groups parenting on a voxel/curve root cluster can install.
    let with_placeholders = |mut set: BTreeSet<(u32, usize)>| {
        set.extend(zero_tri_placeholders.iter().copied());
        set
    };

    if root_leaves.is_empty() {
        let fallback =
            select_best_error_tier_within_budget(parsed_pages, &all_root_valid, target_lod_error, max_triangles);
        let tris = keys_tri_count(parsed_pages, &fallback);
        return (with_placeholders(fallback.into_iter().collect()), tris);
    }

    let root_leaf_tris: usize = root_leaves
        .iter()
        .map(|&(p, c)| cluster_tri_count(parsed_pages, p, c))
        .sum();
    if root_leaf_tris <= max_triangles {
        return (with_placeholders(root_leaves), root_leaf_tris);
    }

    // Root leaves alone exceeded max_triangles (e.g. multi-root-page mega-mesh or tight far LOD):
    // try coarsest ROOT_GROUP clusters first, then coarsest lod_error tier within max_triangles.
    let root_groups: Vec<(u32, usize)> = all_root_valid
        .iter()
        .copied()
        .filter(|&(p, c)| (parsed_pages[&p].packed_clusters[c].flags & offsets::NANITE_CLUSTER_FLAG_ROOT_GROUP) != 0)
        .collect();
    if !root_groups.is_empty() {
        let rg_tris = keys_tri_count(parsed_pages, &root_groups);
        if rg_tris <= max_triangles {
            return (with_placeholders(root_groups.into_iter().collect()), rg_tris);
        }
    }

    let tiered =
        select_best_error_tier_within_budget(parsed_pages, &all_root_valid, target_lod_error.max(0.5), max_triangles);
    let tiered_tris = keys_tri_count(parsed_pages, &tiered);
    if tiered_tris < root_leaf_tris {
        (with_placeholders(tiered.into_iter().collect()), tiered_tris)
    } else {
        (with_placeholders(root_leaves), root_leaf_tris)
    }
}

/// Applies all ready, budget-fitting `FFixupChunk::GroupFixup` refinements from `parsed_pages`
/// onto `active_clusters`, preserving the exact zero-hole / zero-overlap cut invariant by
/// induction: a group is installed ONLY when all its `PageDependencies` are loaded, all its
/// `ParentFixup` parent clusters are currently active, and `next_tris <= max_triangles`.
///
/// Returns the number of newly installed groups.
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_ready_fixup_groups(
    parsed_pages: &BTreeMap<u32, ParsedNanitePage>,
    page_range_lookup: &[u32],
    root_count: u32,
    target_lod_error: f32,
    max_triangles: usize,
    installed_groups: &mut BTreeSet<(u32, usize)>,
    active_clusters: &mut BTreeSet<(u32, usize)>,
    active_tris: &mut usize,
) -> usize {
    let threshold = target_lod_error.max(0.0);
    let mut total_installed = 0usize;

    // Fixed-point loop so chained groups within the same loaded page refine cleanly in
    // coarsest-parent-first order without exceeding `max_triangles`.
    for _pass in 0..8 {
        let mut ready: Vec<(f32, u32, usize, Vec<(u32, usize)>, Vec<(u32, usize)>)> = Vec::new();

        for (&owner_page, page) in parsed_pages {
            if owner_page < root_count {
                continue;
            }
            let Some(ref fixup) = page.fixup else {
                continue;
            };
            for (g_idx, g) in fixup.group_fixups.iter().enumerate() {
                if installed_groups.contains(&(owner_page, g_idx)) {
                    continue;
                }
                if g.num_part_fixups == 0 || g.num_parent_fixups == 0 {
                    continue;
                }
                if !page_range_key_is_resident(g.page_dependencies, page_range_lookup, root_count, &|p| {
                    parsed_pages.contains_key(&p)
                }) {
                    continue;
                }

                // Collect exact parent clusters from `FParentFixup[]`.
                let par_start = g.first_parent_fixup as usize;
                let par_end = par_start.saturating_add(g.num_parent_fixups as usize);
                if par_end > fixup.parent_fixups.len() {
                    continue;
                }
                let mut removed: Vec<(u32, usize)> = Vec::new();
                let mut parents_valid = true;
                let mut max_parent_err = 0.0f32;
                for pf in &fixup.parent_fixups[par_start..par_end] {
                    let ci_start = pf.first_cluster_index as usize;
                    let ci_end = ci_start.saturating_add(pf.num_cluster_indices as usize);
                    if ci_end > fixup.cluster_indices.len() {
                        parents_valid = false;
                        break;
                    }
                    let parent_page = u32::from(pf.page_index);
                    for &ci in &fixup.cluster_indices[ci_start..ci_end] {
                        let key = (parent_page, usize::from(ci));
                        if !active_clusters.contains(&key) {
                            parents_valid = false;
                            break;
                        }
                        if let Some(hdr) = parsed_pages
                            .get(&parent_page)
                            .and_then(|p| p.packed_clusters.get(usize::from(ci)))
                        {
                            let e = hdr.lod_error.max(0.0);
                            if e.is_finite() {
                                max_parent_err = max_parent_err.max(e);
                            }
                        }
                        if !removed.contains(&key) {
                            removed.push(key);
                        }
                    }
                    if !parents_valid {
                        break;
                    }
                }
                if !parents_valid || removed.is_empty() {
                    continue;
                }
                // Respect target_lod_error: if all parent clusters are already within budget, stop refining this patch.
                if threshold > 0.0 && max_parent_err <= threshold {
                    continue;
                }

                // Collect exact child clusters from `FPartFixup[]`.
                let part_start = g.first_part_fixup as usize;
                let part_end = part_start.saturating_add(g.num_part_fixups as usize);
                if part_end > fixup.part_fixups.len() {
                    continue;
                }
                let mut added: Vec<(u32, usize)> = Vec::new();
                let mut parts_resident = true;
                for part in &fixup.part_fixups[part_start..part_end] {
                    let p_idx = u32::from(part.page_index);
                    let Some(target_page) = parsed_pages.get(&p_idx) else {
                        parts_resident = false;
                        break;
                    };
                    let range = part_fixup_cluster_range(target_page, part, &fixup.part_fixups);
                    for c in range {
                        // Stage 3H.3: keep zero-tri clusters as placeholders too — a later
                        // group may parent on a voxel/curve cluster installed by this group,
                        // and `parents_valid` requires it in `active_clusters`. They add 0 tris
                        // and decode vertex-only (`merge_clusters_to_mesh` skips index-less
                        // clusters), so they never displace real triangle siblings.
                        let key = (p_idx, c);
                        if !added.contains(&key) {
                            added.push(key);
                        }
                    }
                }
                if !parts_resident || added.is_empty() {
                    continue;
                }

                ready.push((max_parent_err, owner_page, g_idx, removed, added));
            }
        }

        if ready.is_empty() {
            break;
        }

        // Refine highest-error parent patches FIRST so visual quality stays uniform across the mesh.
        ready.sort_by(|a, b| {
            b.0.total_cmp(&a.0)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.2.cmp(&b.2))
        });

        // Stage 3H.3 (UltimateRock-style mid-budget cracks): the `active_tris == 0` escape below
        // exists so a mesh whose every covering group alone exceeds the budget still yields SOME
        // geometry. But when the seed is zero-tri placeholders (voxel foliage roots), installing
        // the first oversize group made `active_tris > 0` and blocked every later group — a
        // one-region mesh with holes everywhere else. Only take the escape when NO ready group
        // fits the budget at pass start, and only for the first group installed in the pass.
        let any_group_fits = ready.iter().any(|(_, _, _, removed, added)| {
            let next = (*active_tris)
                .saturating_sub(keys_tri_count(parsed_pages, removed))
                .saturating_add(keys_tri_count(parsed_pages, added));
            next <= max_triangles
        });

        let mut pass_installed = 0usize;
        for (_err, owner_page, g_idx, removed, added) in ready {
            // Re-verify all parents are still active (no overlapping group claimed them this pass).
            if !removed.iter().all(|k| active_clusters.contains(k)) {
                continue;
            }
            let removed_tris = keys_tri_count(parsed_pages, &removed);
            let added_tris = keys_tri_count(parsed_pages, &added);
            let next_tris = active_tris.saturating_sub(removed_tris).saturating_add(added_tris);
            if next_tris > max_triangles && (*active_tris > 0 || any_group_fits || pass_installed > 0) {
                continue;
            }
            for k in &removed {
                active_clusters.remove(k);
            }
            for k in &added {
                active_clusters.insert(*k);
            }
            *active_tris = next_tris;
            installed_groups.insert((owner_page, g_idx));
            pass_installed += 1;
            total_installed += 1;
        }
        if pass_installed == 0 {
            break;
        }
    }

    total_installed
}
