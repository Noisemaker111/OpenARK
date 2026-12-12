//! Budgeted Nanite and classic LOD0 mesh loading, vertex packing, and landscape weightmap/clutter helpers.

use super::*;

/// Output of resolving a `UStaticMesh`'s near + optional far LOD geometry (Nanite-first with
/// fail-closed `LODResources` fallback).
pub(crate) struct ResolvedStaticMeshLods {
    pub near_mesh: MeshTriangles,
    /// Stage 3B mid distance LOD (`55..120 m`, `~20%` tris) for high-tri meshes.
    pub mid_mesh: Option<MeshTriangles>,
    pub far_mesh: Option<MeshTriangles>,
    pub used_nanite: bool,
    pub nanite_clusters_decoded: usize,
    pub nanite_tris_decoded: usize,
    pub nanite_root_pages_decoded: usize,
    pub nanite_streamable_pages_decoded: usize,
    /// Exact `NaniteFallbackReason` `Display` token when Nanite was attempted but the
    /// mesh resolved from classic `LODResources` (Stage 3C.3); `None` on Nanite success
    /// or when no Nanite decode was attempted (non-Nanite mesh).
    pub nanite_fallback_reason: Option<String>,
}

/// Returns `true` if destructive spatial vertex-clustering decimation (`decimate_mesh_far_lod`)
/// MUST be skipped so palm crowns, trees, cliffs, boulders, and Nanite meshes never collapse
/// into PS2 blobs past 90 m.

/// Returns `true` if a lowercased mesh name matches small beach/ground clutter props
/// (pebbles, twigs, driftwood, grass tufts, shells, ferns, small shoreline stones).
#[inline]
pub(crate) fn is_ground_clutter_name(lower: &str) -> bool {
    lower.contains("pebble")
        || lower.contains("gravel")
        || lower.contains("twig")
        || lower.contains("stick")
        || lower.contains("driftwood")
        || lower.contains("debris")
        || lower.contains("shell")
        || lower.contains("clam")
        || lower.contains("grass")
        || lower.contains("tuft")
        || lower.contains("fern")
        || lower.contains("reed")
        || lower.contains("weed")
        || lower.contains("clump")
        || lower.contains("smallrock")
        || lower.contains("small_rock")
        || lower.contains("rock_small")
        || lower.contains("rock_s_")
        || lower.contains("stone_small")
        || lower.contains("groundcover")
        || lower.contains("ground_cover")
}

/// Resolves near and optional far `MeshTriangles` for `mesh_ptr`:
/// 1. When `has_nanite_data()` (`NumRootPages > 0` or registered) and `mode != Disabled`, attempts
///    `decode_static_mesh_nanite_ex` FIRST (reading CPU-resident `RootData`, `StreamablePages`, and
///    `GStreamingManager::PendingPages`).
/// 2. Whenever CPU-resident Nanite decoding returns `None` OR only coarse root pages
///    (`streamable_pages_decoded == 0` while `page_streaming_states_num > num_root_pages`),
///    falls back to IoStore (`decode_static_mesh_nanite_with_iostore`) to decode full leaf
///    clusters directly from `.utoc`/`.ucas` BEFORE ever dropping to 250-tri `LODResources`.
/// 3. Prefers decoded Nanite geometry whenever it is valid and richer than the fallback LOD
///    (or `mode == Force`, or no fallback LOD exists, or streaming leaf pages decoded).
/// 4. Preserves exact `material_slot` `MeshSection` grouping and local bounds, and avoids
///    destructive vertex-clustered far LODs that turn palm crowns/cliffs into PS2 blobs.
/// 5. Fails closed to classic `LODResources` for non-Nanite meshes or unreadable pages.
pub(crate) fn resolve_static_mesh_lods<R: MemoryReader>(
    mem: &R,
    exe_base: u64,
    mesh_ptr: u64,
    mesh_name: &str,
    mode: NaniteDecodeMode,
    counters: &NaniteDecodeCounters,
) -> Option<ResolvedStaticMeshLods> {
    resolve_static_mesh_lods_with_decoder(
        mem,
        exe_base,
        mesh_ptr,
        mesh_name,
        mode,
        counters,
        global_nanite_vram_budget(),
        |r, base, ptr, err, max_tris| {
            oodle_iostore::try_decode_nanite_mesh_iostore_budgeted(r, base, ptr, err, max_tris)
        },
    )
}

#[cfg(test)]
pub(crate) fn resolve_static_mesh_lods_with_iostore<R: MemoryReader>(
    mem: &R,
    exe_base: u64,
    mesh_ptr: u64,
    mesh_name: &str,
    mode: NaniteDecodeMode,
    counters: &NaniteDecodeCounters,
    iostore: &mut IoStoreBulkReader,
) -> Option<ResolvedStaticMeshLods> {
    let test_budget = NaniteVramBudget::new(DEFAULT_NANITE_VRAM_BUDGET_MB * 1024 * 1024);
    resolve_static_mesh_lods_with_decoder(
        mem,
        exe_base,
        mesh_ptr,
        mesh_name,
        mode,
        counters,
        &test_budget,
        |r, base, ptr, err, max_tris| {
            oodle_iostore::decode_nanite_mesh_with_reader_budgeted(iostore, None, r, base, ptr, err, max_tris)
        },
    )
}

pub(crate) fn decode_nanite_at_error<R: MemoryReader, F>(
    mem: &R,
    exe_base: u64,
    mesh_ptr: u64,
    has_streaming_pages: bool,
    target_err: f32,
    max_triangles: usize,
    decode_iostore: &mut F,
) -> (Option<DecodedNaniteMesh>, bool, Option<NaniteFallbackReason>)
where
    F: FnMut(&R, u64, u64, f32, usize) -> Option<DecodedNaniteMesh>,
{
    // Stage 3C.3: use the diagnosed decoder so a RAM failure carries its exact
    // `NaniteFallbackReason` instead of a blind `None` (cleared when IoStore succeeds).
    let (ram_mesh, ram_reason) = match decode_static_mesh_nanite_budgeted_diag(
        mem,
        exe_base,
        mesh_ptr,
        target_err,
        max_triangles,
        |_, _| None,
    ) {
        Ok(m) => (Some(m), None),
        Err(reason) => (None, Some(reason)),
    };
    let needs_iostore = match &ram_mesh {
        None => true,
        Some(m) => m.streamable_pages_decoded == 0 && has_streaming_pages && (m.indices.len() / 3) < max_triangles,
    };
    if !needs_iostore {
        return (ram_mesh, false, ram_reason);
    }
    match (
        ram_mesh,
        decode_iostore(mem, exe_base, mesh_ptr, target_err, max_triangles),
    ) {
        (None, Some(io_mesh)) => (Some(io_mesh), true, None),
        (Some(ram), Some(io_mesh)) => {
            let io_tris = io_mesh.indices.len() / 3;
            let ram_tris = ram.indices.len() / 3;
            let io_fits = io_tris > 0 && io_tris <= max_triangles;
            let ram_fits = ram_tris > 0 && ram_tris <= max_triangles;
            let io_richer = if io_fits && !ram_fits {
                true
            } else if !io_fits && ram_fits {
                false
            } else {
                io_mesh.streamable_pages_decoded > ram.streamable_pages_decoded
                    || io_mesh.indices.len() > ram.indices.len()
            };
            if io_richer {
                (Some(io_mesh), true, None)
            } else {
                (Some(ram), false, None)
            }
        }
        (ram_opt, None) => (ram_opt, false, ram_reason),
    }
}

/// Selects the finest complete Nanite hierarchy cut whose triangle count strictly fits
/// `tri_budget` and whose GPU vertex+index buffer footprint strictly fits `max_vram_bytes`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn decode_nanite_within_budget<R: MemoryReader, F>(
    mem: &R,
    exe_base: u64,
    mesh_ptr: u64,
    has_streaming_pages: bool,
    initial_err: f32,
    tri_budget: usize,
    max_vram_bytes: u64,
    error_ladder: &[f32],
    allow_finer_probe: bool,
    decode_iostore: &mut F,
) -> (Option<DecodedNaniteMesh>, bool)
where
    F: FnMut(&R, u64, u64, f32, usize) -> Option<DecodedNaniteMesh>,
{
    let (mesh, used_io, _reason) = decode_nanite_within_budget_diag(
        mem,
        exe_base,
        mesh_ptr,
        has_streaming_pages,
        initial_err,
        tri_budget,
        max_vram_bytes,
        error_ladder,
        allow_finer_probe,
        decode_iostore,
    );
    (mesh, used_io)
}

/// Diagnosed variant of [`decode_nanite_within_budget`]: also returns the exact
/// [`NaniteFallbackReason`] of the last failed decode attempt when no cut fits.
#[allow(clippy::too_many_arguments)]
pub(crate) fn decode_nanite_within_budget_diag<R: MemoryReader, F>(
    mem: &R,
    exe_base: u64,
    mesh_ptr: u64,
    has_streaming_pages: bool,
    initial_err: f32,
    tri_budget: usize,
    max_vram_bytes: u64,
    error_ladder: &[f32],
    allow_finer_probe: bool,
    decode_iostore: &mut F,
) -> (Option<DecodedNaniteMesh>, bool, Option<NaniteFallbackReason>)
where
    F: FnMut(&R, u64, u64, f32, usize) -> Option<DecodedNaniteMesh>,
{
    let fits = |m: &DecodedNaniteMesh| -> bool {
        let tris = m.indices.len() / 3;
        let bytes = mesh_gpu_vram_bytes(m.positions.len(), m.indices.len());
        tris > 0 && tris <= tri_budget && bytes <= max_vram_bytes
    };

    let (mut best, mut best_used_io, mut best_reason) = decode_nanite_at_error(
        mem,
        exe_base,
        mesh_ptr,
        has_streaming_pages,
        initial_err,
        tri_budget,
        decode_iostore,
    );

    if let Some(ref cur) = best {
        if fits(cur) {
            // If an adaptive near initial_err > 0 jumped much coarser than our budget (< 25% of
            // budget), probe one finer cut (initial_err * 0.25) so we keep the crispest near LOD
            // that still fits (disabled for far-LOD cuts, which intentionally stay coarse).
            let cur_tris = cur.indices.len() / 3;
            if allow_finer_probe && initial_err > 0.0 && cur_tris.saturating_mul(4) < tri_budget {
                let finer_err = if initial_err * 0.25 >= 0.125 {
                    initial_err * 0.25
                } else {
                    0.0
                };
                let (finer, finer_io, _finer_reason) = decode_nanite_at_error(
                    mem,
                    exe_base,
                    mesh_ptr,
                    has_streaming_pages,
                    finer_err,
                    tri_budget,
                    decode_iostore,
                );
                if let Some(f_mesh) = finer {
                    if fits(&f_mesh) && f_mesh.indices.len() > cur.indices.len() {
                        return (Some(f_mesh), finer_io, None);
                    }
                }
            }
            return (best, best_used_io, None);
        }

        // Initial cut exceeded tri_budget or max_vram_bytes -> climb error ladder until it fits.
        for &err in error_ladder {
            if err <= initial_err * 1.15 {
                continue;
            }
            let (cand, cand_io, cand_reason) = decode_nanite_at_error(
                mem,
                exe_base,
                mesh_ptr,
                has_streaming_pages,
                err,
                tri_budget,
                decode_iostore,
            );
            if cand_reason.is_some() {
                best_reason = cand_reason;
            }
            if let Some(c_mesh) = cand {
                if fits(&c_mesh) {
                    return (Some(c_mesh), cand_io, None);
                }
                let smaller = best.as_ref().is_none_or(|b| {
                    mesh_gpu_vram_bytes(c_mesh.positions.len(), c_mesh.indices.len())
                        < mesh_gpu_vram_bytes(b.positions.len(), b.indices.len())
                });
                if smaller {
                    best = Some(c_mesh);
                    best_used_io = cand_io;
                }
            }
        }
    }

    // Strictly enforce BOTH `tri_budget` and `max_vram_bytes` so no single mega-mesh can ever
    // blow past the per-mesh triangle budget and starve sibling meshes out of VRAM!
    if best.as_ref().is_some_and(|m| !fits(m)) {
        return (None, false, best_reason);
    }
    (best, best_used_io, best_reason)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve_static_mesh_lods_with_decoder<R: MemoryReader, F>(
    mem: &R,
    exe_base: u64,
    mesh_ptr: u64,
    mesh_name: &str,
    mode: NaniteDecodeMode,
    counters: &NaniteDecodeCounters,
    vram_budget: &NaniteVramBudget,
    mut decode_iostore: F,
) -> Option<ResolvedStaticMeshLods>
where
    F: FnMut(&R, u64, u64, f32, usize) -> Option<DecodedNaniteMesh>,
{
    let nanite_meta = read_static_mesh_nanite_header(mem, mesh_ptr);
    let has_nanite = nanite_meta.as_ref().is_some_and(|m| m.has_nanite_data());
    // Stage 3C.3: exact `NaniteFallbackReason` token threaded into the audit meta
    // whenever this mesh ultimately resolves from classic `LODResources`.
    let mut nanite_fallback_reason: Option<String> = None;

    if has_nanite {
        if mode == NaniteDecodeMode::Disabled {
            counters.nanite_fallback_count.fetch_add(1, Ordering::Relaxed);
            nanite_fallback_reason = Some(
                nanite_meta
                    .as_ref()
                    .and_then(|m| m.diagnose_missing_data())
                    .map(|r| r.to_string())
                    .unwrap_or_else(|| "nanite_decode_disabled_by_mode".to_string()),
            );
        } else if let Some(near_tri_budget) = vram_budget.near_tri_budget() {
            let has_streaming_pages = nanite_meta
                .as_ref()
                .is_some_and(|m| m.page_streaming_states_num > m.num_root_pages);
            // Pass `0.0` initial error into our strictly budgeted progressive hierarchy decoder so
            // FFixupChunk-backed meshes fill cleanly right up to `near_tri_budget` in a single pass
            // (and non-fixup meshes still honor `near_tri_budget` + climb `NANITE_NEAR_ERROR_LADDER`
            // if a cut exceeds VRAM).
            let initial_err = 0.0;
            let remaining_vram = vram_budget.remaining_bytes();
            let (nanite_near, used_iostore_near, diag_reason) = decode_nanite_within_budget_diag(
                mem,
                exe_base,
                mesh_ptr,
                has_streaming_pages,
                initial_err,
                near_tri_budget,
                remaining_vram,
                NANITE_NEAR_ERROR_LADDER,
                false,
                &mut decode_iostore,
            );
            if nanite_near.is_none() {
                nanite_fallback_reason = diag_reason.as_ref().map(|r| r.to_string());
            }

            if let Some(nanite_near) = nanite_near {
                let nanite_tris = nanite_near.indices.len() / 3;
                let near_vram_bytes = mesh_gpu_vram_bytes(nanite_near.positions.len(), nanite_near.indices.len());
                let fallback_pair = static_mesh_lod_pair(mem, mesh_ptr);
                let fallback_tris = fallback_pair
                    .as_ref()
                    .map(|(near, _)| near.indices.len() / 3)
                    .unwrap_or(0);

                let prefer_nanite = nanite_tris > 0
                    && nanite_tris <= near_tri_budget
                    && near_vram_bytes <= remaining_vram
                    && (mode == NaniteDecodeMode::Force
                        || fallback_pair.is_none()
                        || nanite_tris > fallback_tris
                        || nanite_near.streamable_pages_decoded > 0);

                if prefer_nanite {
                    let clusters_decoded = nanite_near.selected_cluster_count;
                    let root_pages = nanite_near.root_pages_decoded;
                    let streamable_pages = nanite_near.streamable_pages_decoded;
                    let render_data_ptr = nanite_meta.map(|m| m.render_data_ptr).unwrap_or(0);
                    let near_mesh = nanite_near.into_mesh_triangles(render_data_ptr, 0);

                    // Prefer a real coarser Nanite LOD cut (<= 3,072 tris) for distant (> 95 m)
                    // instances while sufficient VRAM headroom remains; never run destructive decimation.
                    let far_budget_bytes = remaining_vram.saturating_sub(near_vram_bytes);
                    let nanite_far = if vram_budget.allow_far_lod() && far_budget_bytes > 0 {
                        let (raw_far, _) = if used_iostore_near {
                            decode_nanite_within_budget(
                                mem,
                                exe_base,
                                mesh_ptr,
                                has_streaming_pages,
                                NANITE_FAR_LOD_TARGET_ERROR,
                                NANITE_FAR_TRI_BUDGET,
                                far_budget_bytes,
                                NANITE_FAR_ERROR_LADDER,
                                false,
                                &mut decode_iostore,
                            )
                        } else {
                            let mut no_io = |_: &R, _: u64, _: u64, _: f32, _: usize| None;
                            decode_nanite_within_budget(
                                mem,
                                exe_base,
                                mesh_ptr,
                                false,
                                NANITE_FAR_LOD_TARGET_ERROR,
                                NANITE_FAR_TRI_BUDGET,
                                far_budget_bytes,
                                NANITE_FAR_ERROR_LADDER,
                                false,
                                &mut no_io,
                            )
                        };
                        raw_far
                            .filter(|far| {
                                let far_tris = far.indices.len() / 3;
                                far_tris > 0
                                    && far_tris < nanite_tris
                                    && far_tris <= NANITE_FAR_TRI_BUDGET
                                    && (far_tris >= MIN_CLEAN_FAR_LOD_TRIS || far_tris * 4 >= nanite_tris)
                            })
                            .map(|far| far.into_mesh_triangles(render_data_ptr, 1))
                    } else {
                        None
                    };

                    let far_mesh = nanite_far.or_else(|| {
                        fallback_pair.and_then(|(ue_lod0, ue_far)| {
                            let valid = |f: &MeshTriangles| {
                                let ft = f.indices.len() / 3;
                                ft >= MIN_CLEAN_FAR_LOD_TRIS && ft.saturating_mul(2) <= nanite_tris
                            };
                            // Prefer authored UE far LOD if present; otherwise use UE5's authored
                            // classic fallback LOD0 (~2k-7k tris on BigPalm_SM/Kapok_SM/UmbrellaTree_SM)
                            // so distant (>95 m) foliage never rasterizes full 16k near Nanite cuts!
                            ue_far.filter(valid).or_else(|| Some(ue_lod0).filter(valid))
                        })
                    });

                    counters.nanite_meshes_decoded.fetch_add(1, Ordering::Relaxed);
                    counters
                        .nanite_clusters_decoded
                        .fetch_add(clusters_decoded as u64, Ordering::Relaxed);
                    counters
                        .nanite_tris_decoded
                        .fetch_add(nanite_tris as u64, Ordering::Relaxed);
                    counters
                        .nanite_root_pages_decoded
                        .fetch_add(root_pages as u64, Ordering::Relaxed);
                    counters
                        .nanite_streamable_pages_decoded
                        .fetch_add(streamable_pages as u64, Ordering::Relaxed);

                    // Stage 3B: synthesize 55/120 m distance tiers for high-tri rocks whose
                    // Nanite/UE far cut is missing, filtered out, or only mid-density.
                    let (mid_mesh, far_mesh) = synthesize_distance_lods(mesh_name, &near_mesh, far_mesh);
                    return Some(ResolvedStaticMeshLods {
                        near_mesh,
                        mid_mesh,
                        far_mesh,
                        used_nanite: true,
                        nanite_clusters_decoded: clusters_decoded,
                        nanite_tris_decoded: nanite_tris,
                        nanite_root_pages_decoded: root_pages,
                        nanite_streamable_pages_decoded: streamable_pages,
                        nanite_fallback_reason: None,
                    });
                }

                // Fallback LOD had strictly more triangles than root-only Nanite decode -> keep richer fallback.
                if nanite_fallback_reason.is_none() {
                    nanite_fallback_reason = Some("nanite_cut_not_preferred_over_classic_lod".to_string());
                }
                counters.nanite_fallback_count.fetch_add(1, Ordering::Relaxed);
                if let Some((near_mesh, ue_far_mesh)) = fallback_pair {
                    let near_tris = near_mesh.indices.len() / 3;
                    let far_mesh = ue_far_mesh.or_else(|| {
                        if should_avoid_destructive_far_lod(mesh_name, false, near_tris) {
                            None
                        } else {
                            decimate_mesh_far_lod(&near_mesh)
                        }
                    });
                    let (mid_mesh, far_mesh) = synthesize_distance_lods(mesh_name, &near_mesh, far_mesh);
                    return Some(ResolvedStaticMeshLods {
                        near_mesh,
                        mid_mesh,
                        far_mesh,
                        used_nanite: false,
                        nanite_clusters_decoded: 0,
                        nanite_tris_decoded: 0,
                        nanite_root_pages_decoded: 0,
                        nanite_streamable_pages_decoded: 0,
                        nanite_fallback_reason: diag_reason
                            .as_ref()
                            .map(|r| r.to_string())
                            .or_else(|| Some("nanite_cut_not_preferred_over_classic_lod".to_string())),
                    });
                }
            } else {
                counters.nanite_fallback_count.fetch_add(1, Ordering::Relaxed);
            }
        } else {
            // Total Nanite VRAM budget reached -> fail closed cleanly to classic LODResources.
            counters.nanite_fallback_count.fetch_add(1, Ordering::Relaxed);
            nanite_fallback_reason = Some(
                nanite_meta
                    .as_ref()
                    .and_then(|m| m.diagnose_missing_data())
                    .map(|r| r.to_string())
                    .unwrap_or_else(|| "nanite_vram_budget_exhausted".to_string()),
            );
        }
    }

    let (near_mesh, ue_far_mesh) = static_mesh_lod_pair(mem, mesh_ptr)?;
    let near_tris = near_mesh.indices.len() / 3;
    // Use real UE far LOD whenever present; skip destructive 13x13x13 vertex clustering on palm
    // crowns, foliage, rocks, and cliffs so distant silhouettes never become PS2 blobs!
    let far_mesh = ue_far_mesh.or_else(|| {
        if should_avoid_destructive_far_lod(mesh_name, false, near_tris) {
            None
        } else {
            decimate_mesh_far_lod(&near_mesh)
        }
    });
    let (mid_mesh, far_mesh) = synthesize_distance_lods(mesh_name, &near_mesh, far_mesh);
    Some(ResolvedStaticMeshLods {
        near_mesh,
        mid_mesh,
        far_mesh,
        used_nanite: false,
        nanite_clusters_decoded: 0,
        nanite_tris_decoded: 0,
        nanite_root_pages_decoded: 0,
        nanite_streamable_pages_decoded: 0,
        nanite_fallback_reason,
    })
}

#[cfg(test)]
pub(crate) struct LandscapeWeightmapAndClutter {
    pub(super) weightmap: LandscapeWeightmapTile,
    pub(super) clutter: Option<LandscapeClutterBatch>,
}

/// Maps a `ClutterKind` to its primary semantic `LandscapeLayerKind` mask when a live UE5
/// `FGrassVariety` does not explicitly specify a layer name.
#[cfg(test)]
#[inline]
fn default_weight_mask_for_clutter(kind: ClutterKind) -> ClutterWeightMask {
    match kind {
        ClutterKind::BeachPebble | ClutterKind::Driftwood | ClutterKind::Shell => {
            ClutterWeightMask::Kind(LandscapeLayerKind::DrySand)
        }
        ClutterKind::ShorelineRock => ClutterWeightMask::Kind(LandscapeLayerKind::WetSand),
        ClutterKind::Twig => ClutterWeightMask::Kind(LandscapeLayerKind::Dirt),
        ClutterKind::GrassTuft | ClutterKind::Fern | ClutterKind::Custom => {
            ClutterWeightMask::Kind(LandscapeLayerKind::Grass)
        }
    }
}

/// Pure, self-contained helper extracting real UE 5.8.3 landscape weightmaps (with elevation/slope
/// fallback) and deterministic beach/ground clutter scatter instances for one landscape tile.
#[cfg(test)]
pub(crate) fn extract_landscape_weightmap_and_clutter<R: MemoryReader>(
    mem: &R,
    exe_base: u64,
    tile: &LandscapeTilePod,
    lmesh: &LandscapeMeshData,
    water_level_z: f64,
) -> Option<LandscapeWeightmapAndClutter> {
    let weightmap = read_landscape_weightmap_tile(mem, exe_base, tile)
        .or_else(|| synthesize_elevation_slope_weightmap(tile, lmesh, water_level_z))?;

    let live_varieties = read_landscape_grass_varieties(mem, exe_base, tile);
    let rules: Vec<ClutterScatterRule> = if !live_varieties.is_empty() {
        live_varieties
            .iter()
            .filter(|v| v.grass_density > 0.0)
            .map(|v| {
                let mask = if v.layer_id >= 0 && (v.layer_id as usize) < weightmap.layers.len() {
                    ClutterWeightMask::LayerIndex(v.layer_id as usize)
                } else {
                    default_weight_mask_for_clutter(v.clutter_kind)
                };
                ClutterScatterRule::from_grass_variety(v, mask)
            })
            .collect()
    } else {
        default_beach_clutter_rules()
    };

    let seed = tile.component_ptr ^ 0xA5A5_5A5A_1234_5678;
    let clutter = generate_landscape_clutter(tile, lmesh, &weightmap, &rules, water_level_z, seed);
    Some(LandscapeWeightmapAndClutter { weightmap, clutter })
}

pub(crate) fn build_cached_ism_batch(
    batch: &InstancedStaticMeshBatchPod,
    parent_rs: [[f32; 3]; 3],
    raw_bytes: &[u8],
    local_center: [f32; 3],
    local_extent: [f32; 3],
    end_cull_distance: f32,
    override_mat0: u64,
) -> CachedIsmBatch {
    let count = raw_bytes.len() / 64;
    let mut rel_rows = Vec::with_capacity(count);
    let mut aabb_soa = AabbSoa::zeroed(count);
    let mut rad_sq = AlignedBuf::zeroed(count);
    let parent_rel: Affine = [
        [parent_rs[0][0], parent_rs[0][1], parent_rs[0][2], 0.0],
        [parent_rs[1][0], parent_rs[1][1], parent_rs[1][2], 0.0],
        [parent_rs[2][0], parent_rs[2][1], parent_rs[2][2], 0.0],
    ];
    let mut bmin = [f32::INFINITY; 3];
    let mut bmax = [f32::NEG_INFINITY; 3];
    let mut max_rad_sq = 0.0f32;
    let mut written = 0usize;
    for chunk in raw_bytes.chunks_exact(64) {
        let rows = compose_ism(parent_rel, chunk);
        let (wc, we, rad) = world_aabb(rows, local_center, local_extent);
        if !wc[0].is_finite() || !wc[1].is_finite() || !wc[2].is_finite() || !rad.is_finite() {
            continue;
        }
        let r2 = rad * rad;
        aabb_soa.cx[written] = wc[0];
        aabb_soa.cy[written] = wc[1];
        aabb_soa.cz[written] = wc[2];
        aabb_soa.ex[written] = we[0];
        aabb_soa.ey[written] = we[1];
        aabb_soa.ez[written] = we[2];
        rad_sq[written] = r2;
        max_rad_sq = max_rad_sq.max(r2);
        for k in 0..3 {
            bmin[k] = bmin[k].min(wc[k] - we[k]);
            bmax[k] = bmax[k].max(wc[k] + we[k]);
        }
        rel_rows.push(rows);
        written += 1;
    }
    if written < count {
        let mut trimmed = AabbSoa::zeroed(written);
        let mut trimmed_r2 = AlignedBuf::zeroed(written);
        trimmed.cx[..written].copy_from_slice(&aabb_soa.cx[..written]);
        trimmed.cy[..written].copy_from_slice(&aabb_soa.cy[..written]);
        trimmed.cz[..written].copy_from_slice(&aabb_soa.cz[..written]);
        trimmed.ex[..written].copy_from_slice(&aabb_soa.ex[..written]);
        trimmed.ey[..written].copy_from_slice(&aabb_soa.ey[..written]);
        trimmed.ez[..written].copy_from_slice(&aabb_soa.ez[..written]);
        trimmed_r2[..written].copy_from_slice(&rad_sq[..written]);
        aabb_soa = trimmed;
        rad_sq = trimmed_r2;
    }

    let (chunk_aabbs, chunk_max_rad_sq) = if written >= 128 {
        let n_chunks = written.div_ceil(64);
        let mut ca = AabbSoa::zeroed(n_chunks);
        let mut cr = vec![0.0f32; n_chunks];
        for c in 0..n_chunks {
            let start = c * 64;
            let end = (start + 64).min(written);
            let mut cmin = [f32::INFINITY; 3];
            let mut cmax = [f32::NEG_INFINITY; 3];
            let mut cmr2 = 0.0f32;
            for i in start..end {
                cmin[0] = cmin[0].min(aabb_soa.cx[i] - aabb_soa.ex[i]);
                cmin[1] = cmin[1].min(aabb_soa.cy[i] - aabb_soa.ey[i]);
                cmin[2] = cmin[2].min(aabb_soa.cz[i] - aabb_soa.ez[i]);
                cmax[0] = cmax[0].max(aabb_soa.cx[i] + aabb_soa.ex[i]);
                cmax[1] = cmax[1].max(aabb_soa.cy[i] + aabb_soa.ey[i]);
                cmax[2] = cmax[2].max(aabb_soa.cz[i] + aabb_soa.ez[i]);
                cmr2 = cmr2.max(rad_sq[i]);
            }
            ca.cx[c] = 0.5 * (cmin[0] + cmax[0]);
            ca.cy[c] = 0.5 * (cmin[1] + cmax[1]);
            ca.cz[c] = 0.5 * (cmin[2] + cmax[2]);
            ca.ex[c] = 0.5 * (cmax[0] - cmin[0]);
            ca.ey[c] = 0.5 * (cmax[1] - cmin[1]);
            ca.ez[c] = 0.5 * (cmax[2] - cmin[2]);
            cr[c] = cmr2;
        }
        (Some(ca), cr)
    } else {
        (None, Vec::new())
    };

    let batch_center = if written > 0 {
        std::array::from_fn(|k| 0.5 * (bmin[k] + bmax[k]))
    } else {
        [0.0; 3]
    };
    let batch_extent = if written > 0 {
        std::array::from_fn(|k| 0.5 * (bmax[k] - bmin[k]))
    } else {
        [0.0; 3]
    };
    CachedIsmBatch {
        static_mesh_ptr: batch.static_mesh_ptr,
        instance_data_ptr: batch.instance_data_ptr,
        instance_count: batch.instance_count,
        origin: batch.transform.translation_xyz,
        parent_rot_scale: parent_rs,
        end_cull_distance,
        batch_center,
        batch_extent,
        max_rad_sq,
        rel_rows,
        rad_sq,
        aabb_soa,
        chunk_aabbs,
        chunk_max_rad_sq,
        override_mat0,
    }
}
