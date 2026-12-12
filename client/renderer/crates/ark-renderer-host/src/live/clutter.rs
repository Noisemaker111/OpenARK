//! Cached landscape clutter: types, generation/sync, batching, and submit into the flat bucket pool.

use super::*;

/// Host-side landscape-clutter visibility floor (`150 m`, Stage V3.1): the bridge
/// `MIN_CLUTTER_END_CULL_CM` 60 m floor still drew `0 / 61,570` in `island-zmQmnh`
/// — the one surviving tile rejected all `488` forward instances on `inst_dist`
/// (nearest forward scatter sat `> 60 m` away across the cove; within-60 m
/// instances were all behind the `174.8°` camera). Flooring every instance and
/// the tile-level gate at `150 m` draws the real foreground shoreline band;
/// per-instance projected-ratio culling still bounds tiny pebbles (~66 m).
pub(crate) const HOST_CLUTTER_END_CULL_FLOOR_CM: f32 = 15_000.0;

/// Pre-grouped deterministic landscape clutter mesh batch (from `ULandscapeGrassType` + weightmaps).
pub(crate) struct CachedClutterGroup {
    pub(super) mesh_radius_cm: f32,
    pub(super) proj_ratio_sq: f32,
    pub(super) buckets: Vec<PrecomputedBucketRef>,
    pub(super) instances: Vec<ClutterInstance>,
}

/// Per-reason landscape-clutter reject counts for one steady-state submit
/// (`clutter_rej(tile_frustum, tile_dist, underwater, inst_dist, proj, frustum)`)
/// so a `0 drawn` beach is diagnosable from telemetry instead of guessed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ClutterRejectCounts {
    pub(super) tile_frustum: u32,
    pub(super) tile_dist: u32,
    pub(super) underwater: u32,
    pub(super) inst_dist: u32,
    pub(super) proj: u32,
    pub(super) frustum: u32,
}

impl ClutterRejectCounts {
    #[inline]
    fn add(&mut self, other: &ClutterRejectCounts) {
        self.tile_frustum = self.tile_frustum.saturating_add(other.tile_frustum);
        self.tile_dist = self.tile_dist.saturating_add(other.tile_dist);
        self.underwater = self.underwater.saturating_add(other.underwater);
        self.inst_dist = self.inst_dist.saturating_add(other.inst_dist);
        self.proj = self.proj.saturating_add(other.proj);
        self.frustum = self.frustum.saturating_add(other.frustum);
    }
}

/// Per-stage landscape-clutter generation skip counts (`clutter_gen_skip(...)` in the
/// 8-pillar log) so a `weightmap_real > clutter_batches` gap is attributable to one
/// exact stage instead of guessed (Stage 3C.3: 27 of 108 tiles generated no batch;
/// see `sync_landscape_weightmaps_and_clutter` for the retry/fallback wiring).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ClutterGenSkipCounts {
    /// `read_landscape_grass_varieties` returned no `FGrassVariety` (and no cached
    /// fallback clutter mesh was available).
    pub(super) no_var: u32,
    /// Varieties existed but every one was filtered out of scatter rules
    /// (`grass_mesh_ptr == 0` / non-finite or non-positive density).
    pub(super) no_rules: u32,
    /// Landscape heightfield mesh unreadable, or `generate_landscape_clutter`
    /// returned `None` (unusable grid dims / span).
    pub(super) no_mesh: u32,
    /// Scatter ran but produced zero instances on this tile's surface/weightmap.
    pub(super) zero_inst: u32,
    /// Instances were generated but every mesh group was filtered out (mesh not
    /// cached, volume/water plane, empty sections, or empty buckets).
    pub(super) no_groups: u32,
}

/// Bounded retry state for a tile whose clutter generation was skipped transiently.
pub(crate) struct ClutterRetryState {
    pub(super) heightmap_ptr: u64,
    pub(super) attempts: u32,
    pub(super) next_frame: u64,
}

/// Maximum clutter-generation attempts per tile before the tile is marked done
/// (prevents per-frame rescans of tiles that legitimately scatter nothing).
pub(crate) const CLUTTER_GEN_MAX_ATTEMPTS: u32 = 6;
/// Base backoff between clutter-generation retries (doubled per attempt, in frames).
pub(crate) const CLUTTER_GEN_RETRY_BASE_FRAMES: u64 = 30;

/// Per-tile cached landscape clutter ready for zero-HashMap per-frame submission into `FlatBucketPool`.
pub(crate) struct CachedLandscapeClutter {
    pub(super) tile_origin: [f64; 3],
    pub(super) local_center: [f32; 3],
    pub(super) local_extent: [f32; 3],
    pub(super) max_end_cull_cm: f32,
    pub(super) groups: Vec<CachedClutterGroup>,
}

impl LiveState {
    /// Records a transient clutter-generation skip and schedules a bounded,
    /// exponentially-backed-off retry (Stage 3C.3). Previously the tile was marked
    /// weightmap-synced BEFORE clutter generation, so any first-pass skip (grass
    /// varieties / heightfield mesh / clutter meshes not yet streamed in) was
    /// permanent — 27 of 108 tiles never produced a batch. After
    /// [`CLUTTER_GEN_MAX_ATTEMPTS`] tries the tile is marked done so legitimately
    /// empty tiles never rescan every frame.
    pub(crate) fn schedule_clutter_gen_retry(&mut self, component_ptr: u64, heightmap_ptr: u64) {
        let frame = self.telemetry.frame_index;
        let state = self.clutter_retry.entry(component_ptr).or_insert(ClutterRetryState {
            heightmap_ptr,
            attempts: 0,
            next_frame: 0,
        });
        if state.heightmap_ptr != heightmap_ptr {
            *state = ClutterRetryState {
                heightmap_ptr,
                attempts: 0,
                next_frame: 0,
            };
        }
        state.attempts = state.attempts.saturating_add(1);
        if state.attempts >= CLUTTER_GEN_MAX_ATTEMPTS {
            self.landscape_clutter_done.insert(component_ptr, heightmap_ptr);
            self.clutter_retry.remove(&component_ptr);
            return;
        }
        let backoff = CLUTTER_GEN_RETRY_BASE_FRAMES << state.attempts.min(5);
        state.next_frame = frame.saturating_add(backoff);
    }

    /// Marks clutter generation finished for this tile (`heightmap_ptr`): removes any
    /// pending retry so steady state stays at zero cost.
    pub(crate) fn mark_clutter_gen_done(&mut self, component_ptr: u64, heightmap_ptr: u64) {
        self.landscape_clutter_done.insert(component_ptr, heightmap_ptr);
        self.clutter_retry.remove(&component_ptr);
    }

    /// Stage 3C.3 fallback: when a tile yields no readable `FGrassVariety` rules
    /// (evicted `NamedGrassTypes`, zero-mesh varieties), synthesize scatter rules
    /// from ground-clutter meshes already cached from statics/ISM (pebbles,
    /// driftwood, twigs, small shoreline rocks, grass tufts) using the curated
    /// `default_beach_clutter_rules` densities/masks with real mesh pointers —
    /// unlike the bare defaults (mesh_ptr=0), these instances actually draw.
    pub(crate) fn fallback_clutter_rules_from_cache(&self) -> Vec<ClutterScatterRule> {
        let mut candidates: Vec<(u64, ClutterKind)> = Vec::new();
        for (&mesh_ptr, meta) in &self.static_meshes {
            let Some(meta) = meta else { continue };
            if meta.skip_as_volume || meta.is_water_plane || meta.near_sections.is_empty() {
                continue;
            }
            let lower = meta.mesh_name.to_ascii_lowercase();
            if !is_ground_clutter_name(&lower) {
                continue;
            }
            if let Some(kind) = fallback_clutter_kind_for_mesh_name(&lower) {
                candidates.push((mesh_ptr, kind));
            }
        }
        candidates.sort_by_key(|(ptr, _)| *ptr);
        candidates.dedup_by(|a, b| a.0 == b.0);
        build_fallback_clutter_rules(&candidates)
    }

    pub(crate) fn sync_landscape_weightmaps_and_clutter(
        &mut self,
        mem: &RawProcessMemory,
        exe_base: u64,
        water_level_z: f64,
    ) {
        if self.landscapes.is_empty() {
            return;
        }
        if self
            .landscape_clutter_water_z
            .is_some_and(|prev| (prev - water_level_z).abs() > 10.0)
        {
            self.landscape_weightmap_synced.clear();
            self.landscape_clutter_batches.clear();
            self.landscape_clutter_done.clear();
            self.clutter_retry.clear();
            self.clutter_gen_skip = ClutterGenSkipCounts::default();
            self.weightmap_tiles_real = 0;
            self.weightmap_tiles_synthesized = 0;
            self.clutter_batches_generated = 0;
            self.clutter_instances_cached = 0;
        }
        self.landscape_clutter_water_z = Some(water_level_z);
        for i in 0..self.landscapes.len() {
            let tile = self.landscapes[i];
            if tile.heightmap_texture_ptr == 0 {
                continue;
            }
            // Stage 3C.3: clutter completion is tracked separately from the weightmap
            // upload. A tile whose first clutter attempt was skipped transiently
            // (varieties/mesh/groups not yet available) retries with backoff instead
            // of being permanently marked synced with no batch.
            let weightmap_done =
                self.landscape_weightmap_synced.get(&tile.component_ptr) == Some(&tile.heightmap_texture_ptr);
            let first_weightmap_pass = !weightmap_done;
            if self.landscape_clutter_done.get(&tile.component_ptr) == Some(&tile.heightmap_texture_ptr) {
                continue;
            }
            if weightmap_done {
                if let Some(retry) = self.clutter_retry.get(&tile.component_ptr) {
                    if retry.heightmap_ptr == tile.heightmap_texture_ptr
                        && self.telemetry.frame_index < retry.next_frame
                    {
                        continue;
                    }
                }
            }
            let Some(Some(_cached_tile)) = self.landscape_tiles.get(&tile.component_ptr) else {
                continue;
            };
            self.landscape_weightmap_synced
                .insert(tile.component_ptr, tile.heightmap_texture_ptr);

            // 1. Try real UE 5.8.3 ULandscapeComponent weightmap textures first.
            let mut lmesh_opt = None;
            let real_wm = read_landscape_weightmap_tile(mem, exe_base, &tile)
                .filter(|wm| wm.readable_texture_count > 0 && !wm.semantic_splat_rgba8.is_empty());
            let (wm_opt, is_real_wm) = match real_wm {
                Some(wm) => (Some(wm), true),
                None => {
                    lmesh_opt = read_landscape_tile_mesh(mem, exe_base, &tile);
                    (
                        lmesh_opt
                            .as_ref()
                            .and_then(|lm| synthesize_elevation_slope_weightmap(&tile, lm, water_level_z)),
                        false,
                    )
                }
            };
            let tile_audit_key = format!("LandscapeTile_X{}_Y{}", tile.section_base_x, tile.section_base_y);
            let Some(wm) = wm_opt else {
                self.landscape_audit_meta.insert(
                    tile.component_ptr,
                    LandscapeTileAuditMeta {
                        tile_key: tile_audit_key,
                        weightmap_source: WeightmapSource::Missing,
                        layer_names: Vec::new(),
                        missing_layer_textures: vec!["WeightmapTextures".to_string()],
                        ue_grass_varieties: 0,
                        ue_foliage_instances: 0,
                    },
                );
                self.schedule_clutter_gen_retry(tile.component_ptr, tile.heightmap_texture_ptr);
                continue;
            };
            if first_weightmap_pass && is_real_wm {
                self.weightmap_tiles_real = self.weightmap_tiles_real.saturating_add(1);
            } else if first_weightmap_pass {
                self.weightmap_tiles_synthesized = self.weightmap_tiles_synthesized.saturating_add(1);
            }
            let wm_layer_names: Vec<String> = wm.layers.iter().map(|l| l.layer_name.clone()).collect();
            self.landscape_audit_meta.insert(
                tile.component_ptr,
                LandscapeTileAuditMeta {
                    tile_key: tile_audit_key,
                    weightmap_source: if is_real_wm {
                        WeightmapSource::RealUeWeightmap
                    } else {
                        WeightmapSource::SyntheticSlopeFallback
                    },
                    layer_names: wm_layer_names,
                    missing_layer_textures: Vec::new(),
                    ue_grass_varieties: 0,
                    ue_foliage_instances: 0,
                },
            );

            // 2. Upload 4-channel semantic splat texture (R=DrySand/Pebbles, G=WetSand, B=Grass/Dirt, A=Rock/Cliff).
            let tile_key = tile.component_ptr | LANDSCAPE_KEY_BIT;
            if let Some(backend) = self.backend.as_mut() {
                backend.upload_landscape_weightmap(tile_key, wm.width, wm.height, &wm.semantic_splat_rgba8);
            }

            // 3. Extract ULandscapeGrassType varieties -> deterministic clutter scatter batches.
            let varieties = read_landscape_grass_varieties(mem, exe_base, &tile);
            if let Some(meta) = self.landscape_audit_meta.get_mut(&tile.component_ptr) {
                meta.ue_grass_varieties = varieties.len() as u32;
            }
            let mut rules = build_clutter_rules_from_varieties(&varieties);
            if rules.is_empty() {
                // Stage 3C.3: no usable live varieties for this tile — fall back to
                // scatter rules over beach clutter meshes already in the static
                // cache so the camera's beach tile still draws pebbles/driftwood.
                rules = self.fallback_clutter_rules_from_cache();
            }
            if rules.is_empty() {
                if varieties.is_empty() {
                    self.clutter_gen_skip.no_var = self.clutter_gen_skip.no_var.saturating_add(1);
                } else {
                    self.clutter_gen_skip.no_rules = self.clutter_gen_skip.no_rules.saturating_add(1);
                }
                self.schedule_clutter_gen_retry(tile.component_ptr, tile.heightmap_texture_ptr);
                continue;
            }
            // Ensure every referenced clutter UStaticMesh + material is uploaded to GPU once.
            for rule in &rules {
                if rule.mesh_ptr != 0 {
                    self.ensure_static_mesh(mem, exe_base, rule.mesh_ptr);
                }
            }
            if lmesh_opt.is_none() {
                lmesh_opt = read_landscape_tile_mesh(mem, exe_base, &tile);
            }
            let Some(lmesh) = lmesh_opt.as_ref() else {
                self.clutter_gen_skip.no_mesh = self.clutter_gen_skip.no_mesh.saturating_add(1);
                self.schedule_clutter_gen_retry(tile.component_ptr, tile.heightmap_texture_ptr);
                continue;
            };
            let seed = tile.component_ptr ^ 0xA5A5_5A5A_1337_BEEFu64;
            let Some(batch) = generate_landscape_clutter(&tile, lmesh, &wm, &rules, water_level_z, seed) else {
                self.clutter_gen_skip.no_mesh = self.clutter_gen_skip.no_mesh.saturating_add(1);
                self.schedule_clutter_gen_retry(tile.component_ptr, tile.heightmap_texture_ptr);
                continue;
            };
            if batch.instances.is_empty() {
                // Stage 3H.2: do NOT permanently mark a zero-instance tile done.
                // A first attempt poisoned by a fallback/wrong water level or a
                // not-yet-classified shoreline mask permanently emptied the
                // beach tile under the player's feet (`zero_inst=25`, drawn=0).
                // Bounded backoff retries (scheduler marks done after
                // `CLUTTER_GEN_MAX_ATTEMPTS`) let the tile re-scatter once the
                // real ocean level (`-14460.2`) and rules are known; truly
                // submerged tiles simply exhaust the retries once.
                self.clutter_gen_skip.zero_inst = self.clutter_gen_skip.zero_inst.saturating_add(1);
                self.schedule_clutter_gen_retry(tile.component_ptr, tile.heightmap_texture_ptr);
                continue;
            }

            // Group clutter instances by mesh_ptr and pre-intern into FlatBucketPool for zero-HashMap per-frame submit.
            let mut by_mesh: HashMap<u64, Vec<ClutterInstance>> = HashMap::new();
            let mut max_end_cull_cm = 0.0f32;
            for inst in batch.instances {
                if inst.mesh_ptr == 0 {
                    continue;
                }
                max_end_cull_cm = max_end_cull_cm.max(inst.end_cull_cm);
                by_mesh.entry(inst.mesh_ptr).or_default().push(inst);
            }
            let mut groups = Vec::with_capacity(by_mesh.len());
            for (mesh_ptr, insts) in by_mesh {
                let Some(Some(meta)) = self.static_meshes.get(&mesh_ptr) else {
                    continue;
                };
                if meta.skip_as_volume || meta.is_water_plane || meta.near_sections.is_empty() {
                    continue;
                }
                let cast_shadow = varieties
                    .iter()
                    .any(|v| v.grass_mesh_ptr == mesh_ptr && v.cast_dynamic_shadow);
                let buckets = Self::precompute_buckets(
                    &mut self.bucket_pool,
                    &self.materials,
                    meta,
                    mesh_ptr,
                    &meta.near_sections,
                    0,
                    cast_shadow,
                    false,
                    false,
                );
                if buckets.is_empty() {
                    continue;
                }
                let group_end_cull = insts.iter().map(|i| i.end_cull_cm).fold(0.0f32, f32::max);
                let proj_ratio_sq = recommended_clutter_proj_ratio_sq(meta.radius, group_end_cull);
                groups.push(CachedClutterGroup {
                    mesh_radius_cm: meta.radius.max(4.0),
                    proj_ratio_sq,
                    buckets,
                    instances: insts,
                });
            }
            if !groups.is_empty() {
                let batch_insts: u32 = groups
                    .iter()
                    .map(|g| g.instances.len() as u32)
                    .fold(0u32, |a, b| a.saturating_add(b));
                self.clutter_batches_generated = self.clutter_batches_generated.saturating_add(1);
                self.clutter_instances_cached = self.clutter_instances_cached.saturating_add(batch_insts);
                if let Some(meta) = self.landscape_audit_meta.get_mut(&tile.component_ptr) {
                    meta.ue_foliage_instances = batch_insts;
                }
                let (local_center, local_extent) = compute_clutter_batch_bounds(&groups);
                self.landscape_clutter_batches.insert(
                    tile.component_ptr,
                    CachedLandscapeClutter {
                        tile_origin: batch.tile_origin,
                        local_center,
                        local_extent,
                        // Stage V3.1: tile-level gate must use the same host
                        // floor as the per-instance cull (raised 60 m -> 150 m:
                        // `island-zmQmnh` rejected 41 tiles on `tile_dist` and
                        // all 488 forward instances on the survivor).
                        max_end_cull_cm: max_end_cull_cm.max(HOST_CLUTTER_END_CULL_FLOOR_CM),
                        groups,
                    },
                );
                self.mark_clutter_gen_done(tile.component_ptr, tile.heightmap_texture_ptr);
            } else {
                self.clutter_gen_skip.no_groups = self.clutter_gen_skip.no_groups.saturating_add(1);
                self.schedule_clutter_gen_retry(tile.component_ptr, tile.heightmap_texture_ptr);
            }
        }
    }

    /// Submits visible cached landscape ground clutter instances into `self.bucket_pool` using
    /// per-instance `end_cull_cm`, frustum culling, and `recommended_clutter_proj_ratio_sq`.
    pub(crate) fn submit_landscape_clutter(
        &mut self,
        camera: CameraSnapshot,
        frustum: &FrustumPlanes6,
        cull_underwater_rel_z: Option<f32>,
    ) -> u32 {
        self.last_clutter_tile_stats.clear();
        self.last_clutter_reject_counts = ClutterRejectCounts::default();
        if self.landscape_clutter_batches.is_empty() {
            return 0;
        }
        let mut total_drawn = 0u32;
        let mut total_rejects = ClutterRejectCounts::default();
        for (&comp_ptr, batch) in &self.landscape_clutter_batches {
            let mut batch_rejects = ClutterRejectCounts::default();
            let (drawn, proj_culled) = submit_single_clutter_batch_into_pool_diag(
                batch,
                camera.origin,
                frustum,
                cull_underwater_rel_z,
                &mut self.bucket_pool,
                &mut batch_rejects,
            );
            total_rejects.add(&batch_rejects);
            self.last_clutter_tile_stats.insert(comp_ptr, (drawn, proj_culled));
            total_drawn = total_drawn.saturating_add(drawn);
        }
        self.last_clutter_reject_counts = total_rejects;
        total_drawn
    }
}

pub(crate) fn clutter_weight_mask_for_variety(variety: &LandscapeGrassVarietyDesc) -> ClutterWeightMask {
    let lower_gt = variety.grass_type_name.to_ascii_lowercase();
    if lower_gt.contains("wetsand") || lower_gt.contains("wet_sand") || lower_gt.contains("shore") {
        return ClutterWeightMask::Kind(LandscapeLayerKind::WetSand);
    }
    if lower_gt.contains("pebble") || lower_gt.contains("sand") || lower_gt.contains("beach") {
        return ClutterWeightMask::Kind(LandscapeLayerKind::DrySand);
    }
    if lower_gt.contains("dirt") || lower_gt.contains("mud") || lower_gt.contains("forest") {
        return ClutterWeightMask::Kind(LandscapeLayerKind::Dirt);
    }
    if lower_gt.contains("rock") || lower_gt.contains("cliff") {
        return ClutterWeightMask::Kind(LandscapeLayerKind::Rock);
    }
    if lower_gt.contains("grass") || lower_gt.contains("fern") || lower_gt.contains("meadow") {
        return ClutterWeightMask::Kind(LandscapeLayerKind::Grass);
    }
    match variety.clutter_kind {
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

/// Maps a lowercased cached mesh name to the fallback clutter kind it can scatter
/// as (Stage 3C.3). Order matters: `smallrock`/`rock_small` must classify as
/// shoreline rock before the generic `rock` arm, shells/pebbles as beach pebbles.
pub(crate) fn fallback_clutter_kind_for_mesh_name(lower: &str) -> Option<ClutterKind> {
    if lower.contains("driftwood") {
        Some(ClutterKind::Driftwood)
    } else if lower.contains("twig") || lower.contains("stick") || lower.contains("debris") {
        Some(ClutterKind::Twig)
    } else if lower.contains("pebble") || lower.contains("gravel") || lower.contains("shell") || lower.contains("clam")
    {
        Some(ClutterKind::BeachPebble)
    } else if lower.contains("smallrock")
        || lower.contains("small_rock")
        || lower.contains("rock_small")
        || lower.contains("rock_s_")
        || lower.contains("stone_small")
        || lower.contains("smallrocks")
    {
        Some(ClutterKind::ShorelineRock)
    } else if lower.contains("grass")
        || lower.contains("tuft")
        || lower.contains("fern")
        || lower.contains("reed")
        || lower.contains("weed")
        || lower.contains("clump")
        || lower.contains("groundcover")
        || lower.contains("ground_cover")
    {
        Some(ClutterKind::GrassTuft)
    } else if lower.contains("rock") || lower.contains("stone") {
        Some(ClutterKind::ShorelineRock)
    } else {
        None
    }
}

/// Builds fallback scatter rules (Stage 3C.3): one rule per cached clutter mesh,
/// cloned from the matching curated default beach rule but carrying the real
/// cached `mesh_ptr` so generated instances survive grouping and draw. Capped at
/// 16 rules / per-rule instance budget like live-variety rules.
pub(crate) fn build_fallback_clutter_rules(candidates: &[(u64, ClutterKind)]) -> Vec<ClutterScatterRule> {
    let defaults = default_beach_clutter_rules();
    let mut rules: Vec<ClutterScatterRule> = Vec::new();
    for (mesh_ptr, kind) in candidates {
        if *mesh_ptr == 0 {
            continue;
        }
        // Shells scatter through the beach-pebble default rule; every other kind
        // matches its own curated default by kind.
        let template_kind = match kind {
            ClutterKind::Shell => ClutterKind::BeachPebble,
            other => *other,
        };
        let Some(template) = defaults.iter().find(|r| r.clutter_kind == template_kind) else {
            continue;
        };
        let mut rule = template.clone();
        rule.mesh_ptr = *mesh_ptr;
        rule.variety_id = 0xF000_0000u32.wrapping_add(rules.len() as u32);
        rules.push(rule);
        if rules.len() >= 16 {
            break;
        }
    }
    if rules.is_empty() {
        return rules;
    }
    let per_rule_cap = (MAX_CLUTTER_PER_TILE / rules.len()).clamp(32, 384);
    for rule in &mut rules {
        rule.max_instances_per_tile = rule.max_instances_per_tile.min(per_rule_cap);
    }
    rules
}

pub(crate) fn build_clutter_rules_from_varieties(varieties: &[LandscapeGrassVarietyDesc]) -> Vec<ClutterScatterRule> {
    // Deduplicate identical (mesh_ptr, weight_mask) pairs keeping the highest density variety.
    let mut dedup: HashMap<(u64, u8), ClutterScatterRule> = HashMap::new();
    for variety in varieties {
        if variety.grass_mesh_ptr == 0 || !variety.grass_density.is_finite() || variety.grass_density <= 0.0 {
            continue;
        }
        let mask = clutter_weight_mask_for_variety(variety);
        let mask_tag = match &mask {
            ClutterWeightMask::Kind(LandscapeLayerKind::DrySand) => 0u8,
            ClutterWeightMask::Kind(LandscapeLayerKind::WetSand) => 1u8,
            ClutterWeightMask::Kind(LandscapeLayerKind::Grass) => 2u8,
            ClutterWeightMask::Kind(LandscapeLayerKind::Dirt) => 3u8,
            ClutterWeightMask::Kind(LandscapeLayerKind::Rock) => 4u8,
            _ => 5u8,
        };
        let rule = ClutterScatterRule::from_grass_variety(variety, mask);
        dedup
            .entry((variety.grass_mesh_ptr, mask_tag))
            .and_modify(|existing| {
                if rule.density_per_100m2 > existing.density_per_100m2 {
                    *existing = rule.clone();
                }
            })
            .or_insert(rule);
    }
    if dedup.is_empty() {
        return Vec::new();
    }
    // Partition by semantic weight mask before capping so high-density grass/fern varieties
    // (density 100+) cannot starve low-density beach pebbles, shoreline rocks, and driftwood
    // (density 2..25) out of the per-tile rule budget.
    let mut by_mask: [Vec<ClutterScatterRule>; 6] = Default::default();
    for ((_, tag), rule) in dedup {
        by_mask[(tag as usize).min(5)].push(rule);
    }
    for bucket in &mut by_mask {
        bucket.sort_by(|a, b| {
            b.density_per_100m2
                .total_cmp(&a.density_per_100m2)
                .then_with(|| a.mesh_ptr.cmp(&b.mesh_ptr))
        });
    }
    // Round-robin across non-empty biome buckets up to 16 rules, guaranteeing every active
    // biome (DrySand, WetSand, Grass, Dirt, Rock) retains its top varieties.
    let mut rules: Vec<ClutterScatterRule> = Vec::with_capacity(16);
    let mut cursors = [0usize; 6];
    while rules.len() < 16 {
        let mut added_any = false;
        for b in 0..6 {
            if cursors[b] < by_mask[b].len() {
                rules.push(by_mask[b][cursors[b]].clone());
                cursors[b] += 1;
                added_any = true;
                if rules.len() >= 16 {
                    break;
                }
            }
        }
        if !added_any {
            break;
        }
    }
    let per_rule_cap = (MAX_CLUTTER_PER_TILE / rules.len()).clamp(32, 384);
    for rule in &mut rules {
        rule.max_instances_per_tile = rule.max_instances_per_tile.min(per_rule_cap);
        if rule.end_cull_cm > 6_500.0 {
            rule.end_cull_cm = 6_500.0;
            rule.start_cull_cm = rule.start_cull_cm.min(5_000.0);
        }
        rule.end_cull_cm = rule.end_cull_cm.max(MIN_CLUTTER_END_CULL_CM);
    }
    rules
}

/// Computes tight world-aligned `(local_center, local_extent)` relative to `batch.tile_origin`
/// directly from cached clutter `tile_relative_rows` so rotated/scaled landscape tiles never fail
/// the tile-level frustum or distance cull gate in `submit_single_clutter_batch_into_pool_diag`.
pub(crate) fn compute_clutter_batch_bounds(groups: &[CachedClutterGroup]) -> ([f32; 3], [f32; 3]) {
    let mut bmin = [f32::INFINITY; 3];
    let mut bmax = [f32::NEG_INFINITY; 3];
    for group in groups {
        for inst in &group.instances {
            let max_scale = inst.scale_xyz[0]
                .abs()
                .max(inst.scale_xyz[1].abs())
                .max(inst.scale_xyz[2].abs())
                .max(0.1);
            let rad = group.mesh_radius_cm * max_scale;
            let p = [
                inst.tile_relative_rows[0][3],
                inst.tile_relative_rows[1][3],
                inst.tile_relative_rows[2][3],
            ];
            if !p[0].is_finite() || !p[1].is_finite() || !p[2].is_finite() || !rad.is_finite() {
                continue;
            }
            for k in 0..3 {
                bmin[k] = bmin[k].min(p[k] - rad);
                bmax[k] = bmax[k].max(p[k] + rad);
            }
        }
    }
    if !bmin[0].is_finite() {
        return ([0.0; 3], [0.0; 3]);
    }
    let center = std::array::from_fn(|k| 0.5 * (bmin[k] + bmax[k]));
    let extent = std::array::from_fn(|k| 0.5 * (bmax[k] - bmin[k]));
    (center, extent)
}

/// Test-only convenience wrapper over the diag submit (Stage 3C.3: gated so the
/// production build carries no dead-code warning; prod submits via the diag fn).
#[cfg(test)]
pub(crate) fn submit_single_clutter_batch_into_pool(
    batch: &CachedLandscapeClutter,
    camera_origin: [f64; 3],
    frustum: &FrustumPlanes6,
    cull_underwater_rel_z: Option<f32>,
    bucket_pool: &mut FlatBucketPool,
) -> (u32, u32) {
    let mut reject_counts = ClutterRejectCounts::default();
    submit_single_clutter_batch_into_pool_diag(
        batch,
        camera_origin,
        frustum,
        cull_underwater_rel_z,
        bucket_pool,
        &mut reject_counts,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn submit_single_clutter_batch_into_pool_diag(
    batch: &CachedLandscapeClutter,
    camera_origin: [f64; 3],
    frustum: &FrustumPlanes6,
    cull_underwater_rel_z: Option<f32>,
    bucket_pool: &mut FlatBucketPool,
    reject_counts: &mut ClutterRejectCounts,
) -> (u32, u32) {
    let mut drawn = 0u32;
    let mut proj_culled = 0u32;
    let ox = (batch.tile_origin[0] - camera_origin[0]) as f32;
    let oy = (batch.tile_origin[1] - camera_origin[1]) as f32;
    let oz = (batch.tile_origin[2] - camera_origin[2]) as f32;
    let cx = ox + batch.local_center[0];
    let cy = oy + batch.local_center[1];
    let cz = oz + batch.local_center[2];
    let ex = batch.local_extent[0] + 100.0;
    let ey = batch.local_extent[1] + 100.0;
    let ez = batch.local_extent[2] + 200.0;
    if !frustum.intersects_aabb_ce(cx, cy, cz, ex, ey, ez) {
        reject_counts.tile_frustum = reject_counts.tile_frustum.saturating_add(1);
        return (0, 0);
    }
    let qx = (cx.abs() - ex).max(0.0);
    let qy = (cy.abs() - ey).max(0.0);
    let qz = (cz.abs() - ez).max(0.0);
    let min_tile_d2 = qx * qx + qy * qy + qz * qz;
    if min_tile_d2 > batch.max_end_cull_cm * batch.max_end_cull_cm {
        reject_counts.tile_dist = reject_counts.tile_dist.saturating_add(1);
        return (0, 0);
    }

    for group in &batch.groups {
        for inst in &group.instances {
            let mut rows = inst.tile_relative_rows;
            rows[0][3] += ox;
            rows[1][3] += oy;
            rows[2][3] += oz;
            let tx = rows[0][3];
            let ty = rows[1][3];
            let tz = rows[2][3];
            let max_scale = inst.scale_xyz[0]
                .abs()
                .max(inst.scale_xyz[1].abs())
                .max(inst.scale_xyz[2].abs())
                .max(0.1);
            let rad = group.mesh_radius_cm * max_scale;
            if let Some(min_z) = cull_underwater_rel_z {
                if tz + rad < min_z {
                    reject_counts.underwater = reject_counts.underwater.saturating_add(1);
                    continue;
                }
            }
            let d2 = tx * tx + ty * ty + tz * tz;
            // Stage V3.1: floor per-instance cull at the host 150 m floor (and
            // cap runaways): the old 60 m floor drew `0 / 61,570` in
            // `island-zmQmnh` (`inst_dist=488` on the sole surviving tile —
            // every forward beach instance sat beyond 60 m). Non-finite
            // values fail closed to the floor rather than drawing unbounded.
            let end_cull = if inst.end_cull_cm.is_finite() {
                inst.end_cull_cm.clamp(HOST_CLUTTER_END_CULL_FLOOR_CM, 15_000.0)
            } else {
                HOST_CLUTTER_END_CULL_FLOOR_CM
            };
            if d2 > end_cull * end_cull {
                reject_counts.inst_dist = reject_counts.inst_dist.saturating_add(1);
                continue;
            }
            let rad_sq = rad * rad;
            // Stage 3B root-cause fix: the group-level `proj_ratio_sq` was calibrated from
            // the UNSCALED mesh radius (`recommended(mesh_radius, group_end)`), but this
            // test compares it against the SCALED per-instance radius
            // (`mesh_radius_cm * max_scale`). UE grass varieties routinely scale instances
            // to 0.2–0.6x, which shrank the effective projected-cull distance to
            // `end_cull * max_scale` (worse under the coarse 0.011 clamp for radius >= 120),
            // so every instance beyond the 45 m near-protect on a beach tile was
            // proj-culled despite being inside its UE end-cull (`culled_by_proj_ratio=1.0`).
            // Recalibrate per instance from the scaled radius actually being tested and
            // never cull earlier than either calibration intends (`min` of the two ratios).
            let inst_ratio_sq = recommended_clutter_proj_ratio_sq(rad, end_cull);
            let ratio_sq = inst_ratio_sq.min(group.proj_ratio_sq);
            // Stage 3.1: mirror the ISM/static near-field protection — ground clutter
            // within 45 m is never projected-size culled (previously the gate engaged
            // at 8 m, so coarse-ratio groups could vanish mid-shore).
            if d2 > CLUTTER_NEAR_PROTECT_DIST_SQ && rad_sq < d2 * ratio_sq {
                proj_culled += 1;
                reject_counts.proj = reject_counts.proj.saturating_add(1);
                continue;
            }
            if !frustum.intersects_aabb_ce(tx, ty, tz, rad, rad, rad) {
                reject_counts.frustum = reject_counts.frustum.saturating_add(1);
                continue;
            }
            for bref in &group.buckets {
                bucket_pool.push_indexed(
                    bref.bucket_idx,
                    LiveInstance {
                        rows,
                        tint: bref.tint,
                        material_params: bref.mat_params,
                    },
                );
            }
            drawn += 1;
        }
    }
    (drawn, proj_culled)
}

#[cfg(test)]
pub(crate) fn submit_clutter_batches_into_pool<'a>(
    batches: impl Iterator<Item = &'a CachedLandscapeClutter>,
    camera_origin: [f64; 3],
    frustum: &FrustumPlanes6,
    cull_underwater_rel_z: Option<f32>,
    bucket_pool: &mut FlatBucketPool,
) -> u32 {
    batches
        .map(|batch| {
            submit_single_clutter_batch_into_pool(batch, camera_origin, frustum, cull_underwater_rel_z, bucket_pool).0
        })
        .sum()
}

/// Maximum total cached clutter instances per landscape tile across all `ULandscapeGrassType` varieties
/// so 108-tile WorldPartition maps stay under ~130k cached instances (<20 ms cold scatter, <0.2 ms cull!).
pub(crate) const MAX_CLUTTER_PER_TILE: usize = 1_536;
