//! `E004` weightmap, `E005` clutter, `W004` projection-cull, and `W006` minor scene-invariant rules.

use super::*;
use crate::audit::{ClutterReferenceSource, StrictParityAudit, WeightmapSource};

// =============================================================================
// E004 — Landscape fallback weight flags, truncated layers, or missing textures
// =============================================================================

pub(super) fn check_e004_landscape_weightmaps(
    audit: &StrictParityAudit,
    enforce_provenance: bool,
) -> Option<Diagnostic> {
    let mut offenders = Vec::new();
    let mut synthetic_count = 0usize;
    let mut missing_weightmap_count = 0usize;
    let mut fallback_flag_count = 0usize;
    let mut missing_layer_tex_tiles = 0usize;
    let total_tiles = audit.landscape.len();

    for tile in &audit.landscape {
        let mut issues = Vec::new();
        let mut weight = 0.0_f64;

        match tile.weightmap_source {
            WeightmapSource::RealUeWeightmap => {
                // Close P2 #4: RealUeWeightmap MUST NOT ignore used_fallback_weights!
                if tile.used_fallback_weights == Some(true) {
                    fallback_flag_count += 1;
                    issues.push("used_fallback_weights=true(despite RealUeWeightmap)".to_string());
                    weight += 12.0;
                } else if enforce_provenance && tile.used_fallback_weights.is_none() {
                    fallback_flag_count += 1;
                    issues.push("used_fallback_weights=unverified(omitted)".to_string());
                    weight += 8.0;
                }
            }
            WeightmapSource::SyntheticSlopeFallback => {
                synthetic_count += 1;
                issues.push("weightmap=SyntheticSlopeFallback".to_string());
                weight += 10.0;
            }
            WeightmapSource::Missing => {
                missing_weightmap_count += 1;
                issues.push("weightmap=Missing".to_string());
                weight += 14.0;
            }
        }

        if let Some(trunc) = tile.weightmap_truncated_layers {
            if trunc > 0 {
                issues.push(format!("weightmap_truncated_layers={trunc}"));
                weight += 6.0 * f64::from(trunc);
            }
        }

        if enforce_provenance && tile.layer_names.is_empty() {
            missing_layer_tex_tiles += 1;
            issues.push("layer_names=[] (no landscape layers bound)".to_string());
            weight += 8.0;
        }

        if !tile.missing_layer_textures.is_empty() {
            missing_layer_tex_tiles += 1;
            issues.push(format!(
                "missing_layer_textures=[{}]",
                tile.missing_layer_textures.join(", ")
            ));
            weight += 6.0 * (tile.missing_layer_textures.len() as f64);
        }

        if !issues.is_empty() {
            offenders.push(OffenderItem {
                name: tile.tile_key.clone(),
                detail: format!("layers=[{}], {}", tile.layer_names.join(", "), issues.join("; ")),
                impact_weight: weight,
            });
        }
    }

    if offenders.is_empty() {
        return None;
    }

    offenders.sort_by(|a, b| {
        b.impact_weight
            .partial_cmp(&a.impact_weight)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.name.cmp(&b.name))
    });

    let affected = offenders.len();
    let ratio = (affected as f64) / (total_tiles.max(1) as f64);
    let impact_score = (55.0 + ratio * 38.0).min(95.0);

    Some(Diagnostic {
        code: "E004".to_string(),
        slug: "landscape-weightmap".to_string(),
        severity: Severity::Error,
        pillar: Pillar::Landscape,
        impact_score,
        title: format!(
            "{affected}/{total_tiles} landscape tile(s) failed weightmap/layer parity ({synthetic_count} synthetic slope, {fallback_flag_count} fallback-weight flag/unverified, {missing_weightmap_count} missing weightmap, {missing_layer_tex_tiles} missing layer textures)"
        ),
        offenders,
        notes: vec![
            "Declaring RealUeWeightmap while used_fallback_weights=true (or omitting used_fallback_weights) fails E004.".to_string(),
        ],
        help: vec![
            "Bind real UE5 landscape weightmap allocations without fallback weights or 8-layer truncation, and emit used_fallback_weights=false with verified layer textures.".to_string(),
        ],
    })
}

// =============================================================================
// E005 — Foliage / beach clutter dropped OR circular synthetic scatter reference
// =============================================================================

pub(super) fn check_e005_clutter_dropped(audit: &StrictParityAudit, enforce_provenance: bool) -> Option<Diagnostic> {
    let mut total_ue: u64 = 0;
    let mut total_drawn: u64 = 0;
    let mut offenders = Vec::new();
    let mut zero_clutter_with_grass = 0usize;
    let mut synthetic_ref_tiles = 0usize;
    let mut overshoot_tiles = 0usize;

    for tile in &audit.landscape {
        total_ue = total_ue.saturating_add(u64::from(tile.ue_foliage_instances));
        total_drawn = total_drawn.saturating_add(u64::from(tile.drawn_clutter_instances));

        let dropped = tile.ue_foliage_instances.saturating_sub(tile.drawn_clutter_instances);
        let tile_drop_ratio = if tile.ue_foliage_instances > 0 {
            f64::from(dropped) / f64::from(tile.ue_foliage_instances)
        } else if tile.ue_grass_varieties > 0 && tile.drawn_clutter_instances == 0 {
            1.0
        } else {
            0.0
        };

        let zero_grass_tile = tile.ue_grass_varieties > 0 && tile.drawn_clutter_instances == 0;
        if zero_grass_tile {
            zero_clutter_with_grass += 1;
        }

        // Close P2 #4: fail on synthetic/host-capped scatter references (circular ground truth!).
        let mut ref_issues = Vec::new();
        if tile.clutter_reference_source == Some(ClutterReferenceSource::HostSyntheticScatter) {
            ref_issues.push("clutter_reference=HostSyntheticScatter".to_string());
        }
        if tile.host_scatter_capped == Some(true) {
            ref_issues.push("host_scatter_capped=true".to_string());
        }
        if enforce_provenance
            && (tile.ue_grass_varieties > 0 || tile.ue_foliage_instances > 0)
            && matches!(
                tile.clutter_reference_source,
                None | Some(ClutterReferenceSource::Unverified)
            )
        {
            if tile.ue_grass_varieties >= 16 && tile.ue_foliage_instances <= 1_536 {
                ref_issues.push(format!(
                    "unverified_and_suspected_host_scatter_cap(varieties={}, ref_inst={})",
                    tile.ue_grass_varieties, tile.ue_foliage_instances
                ));
            } else {
                ref_issues.push("unverified_clutter_reference_source".to_string());
            }
        }
        if !ref_issues.is_empty() {
            synthetic_ref_tiles += 1;
        }

        // Drawn > UE ground truth is impossible evidence (the producer draws
        // only from the UE-published pool); `saturating_sub` above masked it
        // as "0 dropped". Fail closed on fabricated/overshoot counts.
        let overshoot = tile.ue_foliage_instances > 0 && tile.drawn_clutter_instances > tile.ue_foliage_instances;
        if overshoot {
            overshoot_tiles += 1;
            ref_issues.push(format!(
                "invalid_drawn_overshoot(drawn={} > ue={})",
                tile.drawn_clutter_instances, tile.ue_foliage_instances
            ));
        }

        if tile_drop_ratio > 0.10 || zero_grass_tile || !ref_issues.is_empty() {
            let base_weight =
                f64::from(dropped.max(tile.ue_grass_varieties.saturating_mul(50))) * tile_drop_ratio.max(0.5);
            let weight = base_weight + (ref_issues.len() as f64) * 250.0;
            let ref_str = if ref_issues.is_empty() {
                String::new()
            } else {
                format!(", provenance=[{}]", ref_issues.join(", "))
            };
            offenders.push(OffenderItem {
                name: tile.tile_key.clone(),
                detail: format!(
                    "drawn={}/{} (-{:.1}%), ue_grass_varieties={}, culled_by_proj={:.1}%{}",
                    tile.drawn_clutter_instances,
                    tile.ue_foliage_instances,
                    tile_drop_ratio * 100.0,
                    tile.ue_grass_varieties,
                    tile.culled_by_proj_ratio * 100.0,
                    ref_str
                ),
                impact_weight: weight,
            });
        }
    }

    let overall_drop_ratio = if total_ue > 0 {
        (total_ue.saturating_sub(total_drawn) as f64) / (total_ue as f64)
    } else {
        0.0
    };

    let triggered = (total_ue > 0 && (total_drawn == 0 || overall_drop_ratio > 0.10))
        || zero_clutter_with_grass > 0
        || synthetic_ref_tiles > 0
        || overshoot_tiles > 0;
    if !triggered {
        return None;
    }

    offenders.sort_by(|a, b| {
        b.impact_weight
            .partial_cmp(&a.impact_weight)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.name.cmp(&b.name))
    });

    let impact_score = (52.0 + overall_drop_ratio * 35.0 + if synthetic_ref_tiles > 0 { 12.0 } else { 0.0 }).min(94.0);

    Some(Diagnostic {
        code: "E005".to_string(),
        slug: "clutter-dropped".to_string(),
        severity: Severity::Error,
        pillar: Pillar::FoliageClutter,
        impact_score,
        title: format!(
            "Foliage & beach clutter failed parity: drew {total_drawn}/{total_ue} instances (-{:.1}%; {zero_clutter_with_grass} tile(s) drew 0 clutter, {synthetic_ref_tiles} tile(s) used synthetic/host-capped or unverified scatter reference, {overshoot_tiles} tile(s) with drawn > UE ground truth)",
            overall_drop_ratio * 100.0
        ),
        offenders,
        notes: vec![
            "Comparing drawn clutter against the host's own capped synthetic scatter (<=16 rules / 1536 instances) is a circular false-PASS.".to_string(),
        ],
        help: vec![
            "Ingest published UE5 Landscape Grass / HISM PerInstanceSMData buffers and record clutter_reference_source=UePublishedInstanceBuffers with host_scatter_capped=false.".to_string(),
        ],
    })
}

pub(super) fn check_w004_landscape_proj_cull(audit: &StrictParityAudit) -> Option<Diagnostic> {
    let mut offenders = Vec::new();
    for tile in &audit.landscape {
        // Fail closed: NaN ratio (`NaN > 0.35` is false) or a ratio outside
        // the producer's [0,1] range is malformed evidence, not a PASS.
        let r = tile.culled_by_proj_ratio;
        if !r.is_finite() || r > 0.35 || r < 0.0 {
            offenders.push(OffenderItem {
                name: tile.tile_key.clone(),
                detail: format!(
                    "culled_by_proj_ratio={:.1}% (>35.0% threshold or invalid), drawn={}/{}",
                    r * 100.0,
                    tile.drawn_clutter_instances,
                    tile.ue_foliage_instances
                ),
                impact_weight: if r.is_finite() {
                    f64::from(r.max(0.0)) * 100.0
                } else {
                    100.0
                },
            });
        }
    }
    if offenders.is_empty() {
        return None;
    }
    offenders.sort_by(|a, b| {
        b.impact_weight
            .partial_cmp(&a.impact_weight)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.name.cmp(&b.name))
    });
    Some(Diagnostic {
        code: "W004".to_string(),
        slug: "landscape-high-proj-cull".to_string(),
        severity: Severity::Warning,
        pillar: Pillar::FoliageClutter,
        impact_score: 22.0,
        title: format!(
            "{} landscape tile(s) culled >35% of clutter via screen-projection ratio",
            offenders.len()
        ),
        offenders,
        notes: vec![
            "Aggressive screen-space projection culling pops grass and pebbles out too close to the camera.".to_string(),
        ],
        help: vec![
            "Match UE5 InstanceStartCullDistance (+0x08B4) / InstanceEndCullDistance (+0x08B8) instead of a steep projection floor.".to_string(),
        ],
    })
}

pub(super) fn check_w006_minor_scene_invariants(audit: &StrictParityAudit) -> Option<Diagnostic> {
    let mut offenders = Vec::new();
    if audit.resolution[0] == 0 || audit.resolution[1] == 0 {
        offenders.push(OffenderItem {
            name: "resolution".to_string(),
            detail: format!("resolution={}x{} is unset", audit.resolution[0], audit.resolution[1]),
            impact_weight: 12.0,
        });
    }
    for mesh in &audit.meshes {
        if !mesh.uses_normal_map && !mesh.has_tangents && mesh.instance_count > 0 {
            offenders.push(OffenderItem {
                name: mesh.asset_name.clone(),
                detail: format!(
                    "non-normal-mapped mesh missing tangents (instances={})",
                    mesh.instance_count
                ),
                impact_weight: f64::from(mesh.instance_count) * 0.1,
            });
        }
    }
    if offenders.is_empty() {
        return None;
    }
    offenders.sort_by(|a, b| {
        b.impact_weight
            .partial_cmp(&a.impact_weight)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.name.cmp(&b.name))
    });
    Some(Diagnostic {
        code: "W006".to_string(),
        slug: "minor-scene-invariants".to_string(),
        severity: Severity::Warning,
        pillar: Pillar::ShaderInvariants,
        impact_score: 14.0,
        title: format!("{} minor scene/geometry metadata warning(s)", offenders.len()),
        offenders,
        notes: vec!["Capture metadata or non-normal-mapped tangent streams are incomplete.".to_string()],
        help: vec!["Populate capture resolution and retain tangent buffers for shader flexibility.".to_string()],
    })
}
