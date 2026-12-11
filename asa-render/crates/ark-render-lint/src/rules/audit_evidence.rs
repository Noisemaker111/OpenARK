//! `E009` missing/unproven audit-evidence and real-shader receipt rules.

use super::*;
use crate::audit::{
    EvidenceStatus, MapNameSource, RealShaderReceiptsFile, StrictParityAudit, REAL_SHADER_RECEIPT_SCHEMA_VERSION,
};

pub(super) fn check_e009_real_shader_receipts(receipts: &RealShaderReceiptsFile) -> Option<Diagnostic> {
    let mut offenders = Vec::new();
    let mut score = 0.0_f64;

    if receipts.schema_version != REAL_SHADER_RECEIPT_SCHEMA_VERSION {
        score += 45.0;
        offenders.push(OffenderItem {
            name: "schema_version".to_string(),
            detail: format!(
                "pass_receipts.json schema_version={} (expected {REAL_SHADER_RECEIPT_SCHEMA_VERSION})",
                receipts.schema_version
            ),
            impact_weight: 50.0,
        });
    }

    let t = &receipts.telemetry;
    if !t.active {
        score += 55.0;
        offenders.push(OffenderItem {
            name: "telemetry.active".to_string(),
            detail: "real_shader_cutover.active=false (ark_vk_pipeline.dll did not arm cleanly)".to_string(),
            impact_weight: 60.0,
        });
    }
    if let Some(err) = t.last_error.as_deref().filter(|s| !s.trim().is_empty()) {
        score += 50.0;
        offenders.push(OffenderItem {
            name: "telemetry.last_error".to_string(),
            detail: format!("fatal real_shader_cutover error recorded: `{err}`"),
            impact_weight: 55.0,
        });
    }
    if t.registered_psos == 0 {
        score += 40.0;
        offenders.push(OffenderItem {
            name: "telemetry.registered_psos".to_string(),
            detail: "0 real DXIL PSOs registered with ark_vk_pipeline.dll".to_string(),
            impact_weight: 45.0,
        });
    }
    // Cumulative GPU time was never validated: NaN/negative slips past JSON
    // round-trips in-memory and must fail closed like per-receipt gpu_ms.
    if !t.total_vulkan_gpu_ms.is_finite() || t.total_vulkan_gpu_ms < 0.0 {
        score += 30.0;
        offenders.push(OffenderItem {
            name: "telemetry.total_vulkan_gpu_ms".to_string(),
            detail: format!(
                "total_vulkan_gpu_ms={} is non-finite or negative",
                t.total_vulkan_gpu_ms
            ),
            impact_weight: 35.0,
        });
    }
    let total_routed = t
        .cutover_passes
        .saturating_add(t.shadow_passes)
        .saturating_add(t.native_fallback_passes);
    if total_routed == 0 || receipts.receipts.is_empty() {
        score += 40.0;
        offenders.push(OffenderItem {
            name: "receipts".to_string(),
            detail: format!(
                "no pass execution receipts recorded (total_routed={total_routed}, receipts_len={})",
                receipts.receipts.len()
            ),
            impact_weight: 45.0,
        });
    }

    let mut invalid_vk_receipts = 0usize;
    let mut unverified_cutover_receipts = 0usize;
    for r in &receipts.receipts {
        if r.executed_on_vulkan {
            let valid_spv = r.spirv_hash.len() == 64 && r.spirv_hash.bytes().all(|b| b.is_ascii_hexdigit());
            let valid_decision = r.decision == "ShadowVerify" || r.decision == "PixelExactCutover";
            let valid_ms = r.vulkan_gpu_ms.is_finite() && r.vulkan_gpu_ms >= 0.0;
            if !valid_spv || !valid_decision || !valid_ms {
                invalid_vk_receipts += 1;
            }
        }
        if r.replaced_native {
            let has_e010 = r.e010_receipt_hash.as_deref().is_some_and(|h| !h.trim().is_empty());
            if r.decision != "PixelExactCutover" || !r.executed_on_vulkan || !has_e010 {
                unverified_cutover_receipts += 1;
            }
        }
    }
    if invalid_vk_receipts > 0 {
        score += 35.0;
        offenders.push(OffenderItem {
            name: "vulkan_executed_receipts".to_string(),
            detail: format!(
                "{invalid_vk_receipts} Vulkan-executed receipt(s) missing valid 64-hex spirv_hash, decision, or finite gpu_ms"
            ),
            impact_weight: 40.0,
        });
    }
    if unverified_cutover_receipts > 0 {
        score += 45.0;
        offenders.push(OffenderItem {
            name: "unverified_native_replacement".to_string(),
            detail: format!(
                "{unverified_cutover_receipts} receipt(s) set replaced_native=true without PixelExactCutover + bound e010_receipt_hash"
            ),
            impact_weight: 50.0,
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
    Some(Diagnostic {
        code: "E009".to_string(),
        slug: "missing-evidence".to_string(),
        severity: Severity::Error,
        pillar: Pillar::AuditEvidence,
        impact_score: (55.0 + score * 0.45).min(100.0),
        title: format!(
            "{count} real-shader pass_receipts.json evidence check(s) failed"
        ),
        offenders,
        notes: vec![
            "Real-shader Vulkan 1.3 evidence requires active=true, last_error=null, registered_psos>0, non-empty pass receipts, and valid 64-hex spirv_hash on every Vulkan-executed pass.".to_string(),
        ],
        help: vec![
            "Inspect pass_receipts.json telemetry and ensure ark_vk_pipeline.dll armed cleanly with zero fatal last_error.".to_string(),
        ],
    })
}

// =============================================================================
// E009 — Missing or unproven audit evidence (closes P2 #8 empty/omitted PASS)
// =============================================================================

pub(super) fn check_e009_missing_evidence(audit: &StrictParityAudit) -> Option<Diagnostic> {
    let mut offenders = Vec::new();
    let mut score = 0.0_f64;

    if let Some(missing_path) = &audit.missing_audit_file {
        score += 55.0;
        offenders.push(OffenderItem {
            name: "parity-audit.json".to_string(),
            detail: format!(
                "audit file missing on disk at `{missing_path}` (cannot certify render parity without telemetry)"
            ),
            impact_weight: 60.0,
        });
    }

    let check_vec_section = |offenders: &mut Vec<OffenderItem>,
                             score: &mut f64,
                             name: &str,
                             status: &EvidenceStatus,
                             len: usize| {
        match status {
            EvidenceStatus::Omitted => {
                *score += 18.0;
                offenders.push(OffenderItem {
                    name: name.to_string(),
                    detail: format!(
                        "section `{name}` was omitted from audit JSON (must be populated or marked EvidenceStatus::ProvenAbsent with non-empty reason)"
                    ),
                    impact_weight: 28.0,
                });
            }
            EvidenceStatus::ProvenAbsent { reason } => {
                if reason.trim().is_empty() {
                    *score += 18.0;
                    offenders.push(OffenderItem {
                        name: name.to_string(),
                        detail: format!("section `{name}` marked ProvenAbsent with an empty reason"),
                        impact_weight: 26.0,
                    });
                }
            }
            EvidenceStatus::Present => {
                if len == 0 {
                    *score += 16.0;
                    offenders.push(OffenderItem {
                        name: name.to_string(),
                        detail: format!(
                            "section `{name}` is an empty array `[]` without EvidenceStatus::ProvenAbsent {{ reason }}"
                        ),
                        impact_weight: 24.0,
                    });
                }
            }
        }
    };

    let check_opt_section = |offenders: &mut Vec<OffenderItem>,
                             score: &mut f64,
                             name: &str,
                             status: &EvidenceStatus,
                             present: bool| {
        match status {
            EvidenceStatus::Omitted => {
                *score += 20.0;
                offenders.push(OffenderItem {
                    name: name.to_string(),
                    detail: format!(
                        "required section `{name}` was omitted from audit JSON (must be present or ProvenAbsent with reason)"
                    ),
                    impact_weight: 30.0,
                });
            }
            EvidenceStatus::ProvenAbsent { reason } => {
                if reason.trim().is_empty() {
                    *score += 18.0;
                    offenders.push(OffenderItem {
                        name: name.to_string(),
                        detail: format!("section `{name}` marked ProvenAbsent with an empty reason"),
                        impact_weight: 26.0,
                    });
                }
            }
            EvidenceStatus::Present => {
                if !present {
                    *score += 20.0;
                    offenders.push(OffenderItem {
                        name: name.to_string(),
                        detail: format!("section `{name}` declared Present but value is null"),
                        impact_weight: 28.0,
                    });
                }
            }
        }
    };

    check_vec_section(
        &mut offenders,
        &mut score,
        "meshes",
        &audit.section_evidence.meshes,
        audit.meshes.len(),
    );
    check_vec_section(
        &mut offenders,
        &mut score,
        "materials",
        &audit.section_evidence.materials,
        audit.materials.len(),
    );
    check_vec_section(
        &mut offenders,
        &mut score,
        "textures",
        &audit.section_evidence.textures,
        audit.textures.len(),
    );
    check_vec_section(
        &mut offenders,
        &mut score,
        "landscape",
        &audit.section_evidence.landscape,
        audit.landscape.len(),
    );
    check_opt_section(
        &mut offenders,
        &mut score,
        "scene_lighting",
        &audit.section_evidence.scene_lighting,
        audit.scene_lighting.is_some(),
    );
    check_opt_section(
        &mut offenders,
        &mut score,
        "cutover",
        &audit.section_evidence.cutover,
        audit.cutover.is_some(),
    );
    check_opt_section(
        &mut offenders,
        &mut score,
        "shader_invariants",
        &audit.section_evidence.shader_invariants,
        audit.shader_invariants.is_some(),
    );

    if audit.map_name.trim().is_empty() {
        score += 12.0;
        offenders.push(OffenderItem {
            name: "map_name".to_string(),
            detail: "map_name is missing or empty".to_string(),
            impact_weight: 16.0,
        });
    } else if audit.map_name_source == Some(MapNameSource::DefaultFallback) {
        score += 12.0;
        offenders.push(OffenderItem {
            name: "map_name".to_string(),
            detail: format!(
                "map_name=\"{}\" came from hardcoded DefaultFallback instead of live UWorld",
                audit.map_name
            ),
            impact_weight: 16.0,
        });
    }

    if audit.resolution[0] == 0 || audit.resolution[1] == 0 {
        score += 10.0;
        offenders.push(OffenderItem {
            name: "resolution".to_string(),
            detail: format!(
                "capture resolution {}x{} is missing or zero",
                audit.resolution[0], audit.resolution[1]
            ),
            impact_weight: 14.0,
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
    Some(Diagnostic {
        code: "E009".to_string(),
        slug: "missing-evidence".to_string(),
        severity: Severity::Error,
        pillar: Pillar::AuditEvidence,
        impact_score: (55.0 + score * 0.45).min(100.0),
        title: format!(
            "{count} required audit evidence section(s) or metadata field(s) missing without EvidenceStatus::ProvenAbsent"
        ),
        offenders,
        notes: vec![
            "Omitted JSON sections or empty arrays never count as PASS; absent scene subsystems must be explicitly declared via EvidenceStatus::ProvenAbsent { reason }.".to_string(),
        ],
        help: vec![
            "Emit all 7 sections (meshes, materials, textures, landscape, scene_lighting, cutover, shader_invariants) in parity-audit.json, or include typed section_evidence ProvenAbsent reasons.".to_string(),
        ],
    })
}
