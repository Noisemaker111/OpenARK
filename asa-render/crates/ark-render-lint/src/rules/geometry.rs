//! `E001` Nanite geometry fallback and `W001` Nanite budget rules.

use super::*;
use crate::audit::{MeshGeometrySource, StrictParityAudit};

// =============================================================================
// E001 — Nanite fallback, single-page leaf decode, or static triangle cap
// =============================================================================

pub(super) fn check_e001_nanite(audit: &StrictParityAudit, enforce_provenance: bool) -> Option<Diagnostic> {
    let mut offenders = Vec::new();
    let mut total_missing_tris: u64 = 0;
    let mut total_instances: u64 = 0;
    let mut root_only_count = 0usize;
    let mut lod0_fallback_count = 0usize;
    let mut missing_count = 0usize;
    let mut capped_or_single_page_count = 0usize;
    let mut unverified_leaf_count = 0usize;
    let mut total_impact = 0.0_f64;

    for mesh in &audit.meshes {
        let mut issues: Vec<String> = Vec::new();
        let mut is_degraded = false;

        match mesh.source {
            MeshGeometrySource::Missing => {
                missing_count += 1;
                is_degraded = true;
                issues.push("source=Missing".to_string());
            }
            MeshGeometrySource::NaniteRootOnly if mesh.has_nanite_resources => {
                root_only_count += 1;
                is_degraded = true;
                issues.push("source=NaniteRootOnly".to_string());
            }
            MeshGeometrySource::Lod0Fallback if mesh.has_nanite_resources => {
                lod0_fallback_count += 1;
                is_degraded = true;
                issues.push("source=Lod0Fallback".to_string());
            }
            MeshGeometrySource::NaniteLeafPages if mesh.has_nanite_resources => {
                // Close P2 #5 & P0 #4: never unconditionally PASS NaniteLeafPages!
                let single_page = match (mesh.nanite_streamable_pages_decoded, mesh.nanite_total_streamable_pages) {
                    (Some(dec), Some(tot)) if tot > 1 && dec <= 1 => {
                        issues.push(format!("single_page_nanite_leaf(decoded_pages={dec}/{tot})"));
                        true
                    }
                    (Some(0), Some(tot)) if tot > 0 => {
                        issues.push(format!("zero_pages_decoded(0/{tot})"));
                        true
                    }
                    _ => false,
                };

                let explicit_cap = mesh.static_triangle_cap_applied == Some(true);
                if explicit_cap {
                    let cap_str = mesh
                        .triangle_cap_limit
                        .map(|c| format!("(limit={c})"))
                        .unwrap_or_default();
                    issues.push(format!("static_triangle_cap_applied{cap_str}"));
                }

                // Catch static ~15k-16k triangle cap or >90% collapse even on legacy v1 JSON.
                let severe_ratio_cap = (mesh.nanite_input_tris >= 20_000
                    && mesh.decoded_tris.saturating_mul(10) < mesh.nanite_input_tris)
                    || (mesh.nanite_input_tris >= 50_000 && mesh.decoded_tris <= 16_384);
                if severe_ratio_cap {
                    issues.push(format!(
                        "nanite_static_tri_cap({}/{} = {:.1}%)",
                        mesh.decoded_tris,
                        mesh.nanite_input_tris,
                        (mesh.decoded_tris as f64) * 100.0 / (mesh.nanite_input_tris.max(1) as f64)
                    ));
                }

                // Impossible evidence must fail closed: more pages decoded than
                // exist, or more tris decoded than the Nanite input contains,
                // cannot certify leaf parity (counts are fabricated/misread).
                let invalid_page_count = matches!(
                    (
                        mesh.nanite_streamable_pages_decoded,
                        mesh.nanite_total_streamable_pages
                    ),
                    (Some(dec), Some(tot)) if dec > tot
                );
                if invalid_page_count {
                    issues.push(format!(
                        "invalid_page_count(decoded={:?} > total={:?})",
                        mesh.nanite_streamable_pages_decoded, mesh.nanite_total_streamable_pages
                    ));
                }
                let invalid_tri_count = mesh.nanite_input_tris > 0 && mesh.decoded_tris > mesh.nanite_input_tris;
                if invalid_tri_count {
                    issues.push(format!(
                        "invalid_tri_count(decoded={} > input={})",
                        mesh.decoded_tris, mesh.nanite_input_tris
                    ));
                }

                if single_page || explicit_cap || severe_ratio_cap {
                    capped_or_single_page_count += 1;
                    is_degraded = true;
                }
                if invalid_page_count || invalid_tri_count {
                    is_degraded = true;
                }

                if enforce_provenance
                    && mesh.nanite_input_tris >= 10_000
                    && (mesh.nanite_streamable_pages_decoded.is_none()
                        || mesh.nanite_total_streamable_pages.is_none()
                        || mesh.static_triangle_cap_applied.is_none())
                {
                    unverified_leaf_count += 1;
                    is_degraded = true;
                    issues.push("unverified_nanite_page_provenance".to_string());
                }
            }
            _ => {}
        }

        if !is_degraded {
            continue;
        }

        let missing_tris = mesh.nanite_input_tris.saturating_sub(mesh.decoded_tris);
        let inst = u64::from(mesh.instance_count.max(1));
        total_missing_tris = total_missing_tris.saturating_add(missing_tris.saturating_mul(inst));
        total_instances = total_instances.saturating_add(u64::from(mesh.instance_count));

        let loss_ratio = if mesh.nanite_input_tris > 0 {
            (missing_tris as f64) / (mesh.nanite_input_tris as f64)
        } else {
            1.0
        };
        // Severity-only weight, but sanitize anyway: an Inf coverage would
        // poison total_impact/offender weights into non-finite JSON values.
        let cov_raw = mesh.screen_coverage_pct.unwrap_or(1.0);
        let cov_boost = f64::from(if cov_raw.is_finite() { cov_raw.max(0.5) } else { 1.0 });
        let weight = (inst as f64) * loss_ratio.max(0.25) * cov_boost;
        total_impact += weight;

        let reason = mesh.fallback_reason.as_deref().unwrap_or("unspecified fallback");
        offenders.push(OffenderItem {
            name: mesh.asset_name.clone(),
            detail: format!(
                "source={:?}, issues=[{}], tris={}/{} (-{}%), instances={}, reason=\"{}\"",
                mesh.source,
                issues.join(", "),
                mesh.decoded_tris,
                mesh.nanite_input_tris,
                (loss_ratio * 100.0).round() as u64,
                mesh.instance_count,
                reason
            ),
            impact_weight: weight,
        });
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

    let count = offenders.len();
    let impact_score = (total_impact.ln_1p() * 18.0).min(100.0);

    Some(Diagnostic {
        code: "E001".to_string(),
        slug: "nanite-fallback".to_string(),
        severity: Severity::Error,
        pillar: Pillar::NaniteGeometry,
        impact_score,
        title: format!(
            "{count} Nanite mesh asset(s) degraded ({root_only_count} RootData-only, {lod0_fallback_count} LOD0 fallback, {capped_or_single_page_count} static-cap/single-page leaf, {unverified_leaf_count} unverified provenance, {missing_count} missing; {total_instances} instances, {total_missing_tris} missing instance-tris)"
        ),
        offenders,
        notes: vec![
            "NaniteLeafPages is no longer unconditionally accepted: decoding 1 streamable page, applying a static triangle cap (e.g. ~15k/500k tris), or omitting page-decode provenance fails E001.".to_string(),
            format!("Total instanced triangles lost across frame: {total_missing_tris}."),
        ],
        help: vec![
            "Consume native per-view Nanite cluster visibility/pages without static triangle caps, and emit nanite_streamable_pages_decoded, nanite_total_streamable_pages, and static_triangle_cap_applied=false.".to_string(),
        ],
    })
}

// =============================================================================
// W001–W006 Warnings
// =============================================================================

pub(super) fn check_w001_nanite_budget(audit: &StrictParityAudit) -> Option<Diagnostic> {
    let mut offenders = Vec::new();
    for mesh in &audit.meshes {
        // W001 covers 10%..50% decode ratio (below 10% is now a hard E001 error).
        let is_e001_cap = (mesh.nanite_input_tris >= 20_000
            && mesh.decoded_tris.saturating_mul(10) < mesh.nanite_input_tris)
            || (mesh.nanite_input_tris >= 50_000 && mesh.decoded_tris <= 16_384);
        if mesh.has_nanite_resources
            && mesh.source == MeshGeometrySource::NaniteLeafPages
            && mesh.nanite_input_tris >= 1_000
            && mesh.decoded_tris.saturating_mul(2) < mesh.nanite_input_tris
            && !is_e001_cap
        {
            let ratio = (mesh.decoded_tris as f64) / (mesh.nanite_input_tris as f64);
            offenders.push(OffenderItem {
                name: mesh.asset_name.clone(),
                detail: format!(
                    "NaniteLeafPages decoded only {:.1}% of input tris ({}/{}, instances={})",
                    ratio * 100.0,
                    mesh.decoded_tris,
                    mesh.nanite_input_tris,
                    mesh.instance_count
                ),
                impact_weight: (1.0 - ratio) * f64::from(mesh.instance_count.max(1)),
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
        code: "W001".to_string(),
        slug: "nanite-triangle-budget".to_string(),
        severity: Severity::Warning,
        pillar: Pillar::NaniteGeometry,
        impact_score: 35.0,
        title: format!(
            "{} Nanite leaf-page mesh(es) decoded 10%-50% of input triangle detail",
            offenders.len()
        ),
        offenders,
        notes: vec![
            "Leaf pages are active, but cluster error threshold or streaming cap may still simplify foreground silhouettes.".to_string(),
        ],
        help: vec![
            "Inspect Nanite cluster LOD error metric (`max_pixels_per_edge`) for close-range hero meshes.".to_string(),
        ],
    })
}
