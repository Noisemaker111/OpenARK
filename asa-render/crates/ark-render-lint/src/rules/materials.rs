//! `E002` material fallback, `E003` texture, `W002` unmapped-param, and `W003` mip-cap rules.

use super::*;
use crate::audit::{MaterialBindingProvenance, StrictParityAudit, TextureAuditStatus, TextureDimsProvenance};

// =============================================================================
// E002 — Material silent fallback / unverified bindings / neutral-view spoof
// =============================================================================

pub(super) fn check_e002_materials(audit: &StrictParityAudit, enforce_provenance: bool) -> Option<Diagnostic> {
    let mut offenders = Vec::new();
    let mut total_impact = 0.0_f64;
    let mut total_instances: u64 = 0;
    let mut unverified_count = 0usize;
    let mut spoofed_count = 0usize;

    for mat in &audit.materials {
        let mut broken_channels = Vec::new();
        if mat.albedo_status.is_degraded() {
            broken_channels.push(format!("albedo={:?}", mat.albedo_status));
        }

        let sm = mat.shading_model.to_ascii_lowercase();
        let is_lit = !sm.contains("unlit");
        let is_sss = sm.contains("subsurface") || sm.contains("foliage");
        let bm = mat.blend_mode.to_ascii_lowercase();
        let needs_opacity = bm.contains("masked") || bm.contains("translucent");

        if is_lit && mat.normal_status.is_degraded() {
            broken_channels.push(format!("normal={:?}", mat.normal_status));
        }
        if is_lit && mat.orm_status.is_degraded() {
            broken_channels.push(format!("orm={:?}", mat.orm_status));
        }
        if mat.emissive_status.is_degraded() {
            broken_channels.push(format!("emissive={:?}", mat.emissive_status));
        }
        if is_sss && mat.subsurface_status.is_degraded() {
            broken_channels.push(format!("subsurface={:?}", mat.subsurface_status));
        }
        if needs_opacity && mat.opacity_status.is_degraded() {
            broken_channels.push(format!("opacity={:?}", mat.opacity_status));
        }
        if bm.contains("translucent") && mat.opacity_status != crate::audit::ChannelStatus::Mapped {
            if !mat.opacity_status.is_degraded() {
                broken_channels.push(format!("translucent_opacity={:?}", mat.opacity_status));
            }
        }

        // Close P2 #3: reject tint/obelisk exemptions, neutral-view substitutions, and unverified Mapped claims.
        let mut prov_issues = Vec::new();
        if mat.neutral_view_substituted == Some(true)
            || mat.binding_provenance == Some(MaterialBindingProvenance::NeutralViewSubstituted)
        {
            spoofed_count += 1;
            prov_issues.push("neutral_view_substituted".to_string());
        }
        if mat.obelisk_or_name_exemption == Some(true)
            || mat.binding_provenance == Some(MaterialBindingProvenance::HeuristicOrTintExemption)
        {
            spoofed_count += 1;
            prov_issues.push("heuristic_or_obelisk_tint_exemption".to_string());
        }

        let claims_any_mapped = [
            mat.albedo_status,
            mat.normal_status,
            mat.orm_status,
            mat.emissive_status,
            mat.subsurface_status,
            mat.opacity_status,
        ]
        .contains(&crate::audit::ChannelStatus::Mapped);

        if enforce_provenance
            && claims_any_mapped
            && matches!(
                mat.binding_provenance,
                None | Some(MaterialBindingProvenance::Unverified)
            )
        {
            unverified_count += 1;
            prov_issues.push("unverified_material_binding_provenance".to_string());
        }

        let has_fallback = mat.fallback_reason.is_some();
        if !has_fallback && broken_channels.is_empty() && prov_issues.is_empty() {
            continue;
        }

        let inst = u64::from(mat.instance_count.max(1));
        total_instances = total_instances.saturating_add(u64::from(mat.instance_count));
        let severity_mult = (broken_channels.len().max(1) as f64)
            + (prov_issues.len() as f64) * 1.5
            + if has_fallback { 1.5 } else { 0.0 };
        let weight = (inst as f64) * severity_mult;
        total_impact += weight;

        let parent = mat.parent_name.as_deref().unwrap_or("<none>");
        let unmapped = if mat.unmapped_params.is_empty() {
            String::new()
        } else {
            format!(", unmapped_params=[{}]", mat.unmapped_params.join(", "))
        };
        let prov = if prov_issues.is_empty() {
            String::new()
        } else {
            format!(", provenance=[{}]", prov_issues.join(", "))
        };
        let reason = mat
            .fallback_reason
            .as_deref()
            .map(|r| format!(", fallback_reason=\"{r}\""))
            .unwrap_or_default();

        offenders.push(OffenderItem {
            name: mat.material_name.clone(),
            detail: format!(
                "parent={parent}, model={}/{}, degraded=[{}], instances={}{}{}{}",
                mat.shading_model,
                mat.blend_mode,
                broken_channels.join(", "),
                mat.instance_count,
                prov,
                unmapped,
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
    let impact_score = (total_impact.ln_1p() * 16.0).min(96.0);

    Some(Diagnostic {
        code: "E002".to_string(),
        slug: "material-fallback".to_string(),
        severity: Severity::Error,
        pillar: Pillar::Materials,
        impact_score,
        title: format!(
            "{count} material(s) fell back, dropped PBR channels, or lacked verified draw provenance ({spoofed_count} neutral/exemption spoofs, {unverified_count} unverified; {total_instances} instances)"
        ),
        offenders,
        notes: vec![
            "Reporting `Mapped` via scalar tint/obelisk exemption, neutral 1x1 view substitution, or without VerifiedDrawBindings provenance fails E002.".to_string(),
        ],
        help: vec![
            "Bind real shader/SRV resources at draw time without substituting 1x1 neutral views and record binding_provenance=VerifiedDrawBindings.".to_string(),
        ],
    })
}

// =============================================================================
// E003 — Unconditional texture mip ratio check + dim provenance + BC5 sRGB bug
// =============================================================================

pub(super) fn check_e003_textures(audit: &StrictParityAudit, enforce_provenance: bool) -> Option<Diagnostic> {
    let mut offenders = Vec::new();
    let mut total_impact = 0.0_f64;
    let mut mip_degraded_count = 0usize;
    let mut vt_unreadable_count = 0usize;
    let mut neutral_fallback_count = 0usize;
    let mut normal_srgb_bug_count = 0usize;
    let mut provenance_fail_count = 0usize;

    for tex in &audit.textures {
        let src_max = tex.source_dim[0].max(tex.source_dim[1]);
        let dec_max = tex.decoded_dim[0].max(tex.decoded_dim[1]);

        // Close P2 #3 (`MI_Shared_Rocks` loophole): run mip ratio checks UNCONDITIONALLY,
        // never trusting whether producer declared `TextureAuditStatus::MipDegraded`!
        let zero_dim =
            tex.source_dim[0] == 0 || tex.source_dim[1] == 0 || tex.decoded_dim[0] == 0 || tex.decoded_dim[1] == 0;
        let severe_mip = zero_dim
            || (src_max >= 512 && dec_max < 256)
            || (src_max >= 2048 && dec_max < 512)
            || (src_max > 1 && dec_max <= 1);
        let is_neutral = tex.status == TextureAuditStatus::Neutral1x1Fallback || tex.neutral_view_bound == Some(true);
        let is_gpu_only = tex.status == TextureAuditStatus::GpuOnlyUnreadable;
        let is_bc5 =
            tex.pixel_format.eq_ignore_ascii_case("BC5") || tex.pixel_format.to_ascii_uppercase().contains("BC5");
        let srgb_normal_bug = (tex.is_normal_map || is_bc5) && tex.is_srgb_gpu;

        let prov_bad = match tex.dims_provenance {
            Some(TextureDimsProvenance::InferredFromAlbedoOrFloor) => Some("dims_inferred_from_albedo_or_256px_floor"),
            Some(TextureDimsProvenance::SourceCopiedFromDecoded) => Some("source_dim_copied_from_decoded_dim"),
            Some(TextureDimsProvenance::Unverified) if enforce_provenance => Some("unverified_texture_dims_provenance"),
            None if enforce_provenance => Some("missing_texture_dims_provenance"),
            _ => None,
        };

        if !severe_mip && !is_neutral && !is_gpu_only && !srgb_normal_bug && prov_bad.is_none() {
            continue;
        }

        let mut tags = Vec::new();
        let mut severity_mult = 0.0_f64;
        if severe_mip {
            mip_degraded_count += 1;
            tags.push(format!(
                "mip_degraded({}x{} -> {}x{}, declared={:?})",
                tex.source_dim[0], tex.source_dim[1], tex.decoded_dim[0], tex.decoded_dim[1], tex.status
            ));
            severity_mult += 2.2;
        }
        if is_neutral {
            neutral_fallback_count += 1;
            tags.push("neutral_1x1_fallback".to_string());
            severity_mult += 3.0;
        }
        if is_gpu_only {
            vt_unreadable_count += 1;
            tags.push(if tex.is_virtual_texture {
                "vt_gpu_only_unreadable".to_string()
            } else {
                "gpu_only_unreadable".to_string()
            });
            severity_mult += 2.5;
        }
        if srgb_normal_bug {
            normal_srgb_bug_count += 1;
            tags.push(format!("srgb_normal_bug(fmt={}, is_srgb_gpu=true)", tex.pixel_format));
            severity_mult += 3.5;
        }
        if let Some(p) = prov_bad {
            provenance_fail_count += 1;
            tags.push(p.to_string());
            severity_mult += 2.0;
        }

        let uses = f64::from(tex.usage_count.max(1));
        let weight = uses * severity_mult;
        total_impact += weight;

        offenders.push(OffenderItem {
            name: tex.texture_name.clone(),
            detail: format!(
                "fmt={}, vt={}, status={:?}, issues=[{}], usages={}",
                tex.pixel_format,
                tex.is_virtual_texture,
                tex.status,
                tags.join(", "),
                tex.usage_count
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
    let impact_score = (total_impact.ln_1p() * 15.0).min(94.0);

    Some(Diagnostic {
        code: "E003".to_string(),
        slug: "texture-degradation".to_string(),
        severity: Severity::Error,
        pillar: Pillar::Textures,
        impact_score,
        title: format!(
            "{count} texture(s) degraded or unverified ({mip_degraded_count} severe mip loss, {vt_unreadable_count} GPU-only/VT miss, {neutral_fallback_count} 1x1/neutral fallback, {normal_srgb_bug_count} normal/BC5 sRGB bug, {provenance_fail_count} dim-provenance failure)"
        ),
        offenders,
        notes: vec![
            "E003 enforces mip ratios unconditionally regardless of producer-declared TextureAuditStatus, and rejects normal/ORM dims inferred from albedo or non-VT source dims copied from decoded dims.".to_string(),
        ],
        help: vec![
            "Read authored source dimensions directly from UTexture2D/VT headers, verify GPU VkImageView dimensions/formats, and set dims_provenance=VerifiedSourceAndGpuView.".to_string(),
        ],
    })
}

pub(super) fn check_w002_material_unmapped_params(audit: &StrictParityAudit) -> Option<Diagnostic> {
    let mut offenders = Vec::new();
    for mat in &audit.materials {
        let primary_ok = mat.fallback_reason.is_none()
            && !mat.albedo_status.is_degraded()
            && !mat.normal_status.is_degraded()
            && !mat.orm_status.is_degraded()
            && !mat.emissive_status.is_degraded()
            && !mat.subsurface_status.is_degraded()
            && !mat.opacity_status.is_degraded();
        if primary_ok && !mat.unmapped_params.is_empty() {
            offenders.push(OffenderItem {
                name: mat.material_name.clone(),
                detail: format!(
                    "unmapped_params=[{}] (instances={})",
                    mat.unmapped_params.join(", "),
                    mat.instance_count
                ),
                impact_weight: (mat.unmapped_params.len() as f64) * f64::from(mat.instance_count.max(1)),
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
        code: "W002".to_string(),
        slug: "material-unmapped-params".to_string(),
        severity: Severity::Warning,
        pillar: Pillar::Materials,
        impact_score: 28.0,
        title: format!(
            "{} mapped material(s) still have unmapped secondary parameters",
            offenders.len()
        ),
        offenders,
        notes: vec![
            "Primary PBR channels are bound, but secondary UE5 parameters (detail normal scale, wetness, wind WPO) are ignored.".to_string(),
        ],
        help: vec![
            "Extend crates/ark-material-bridge parameter classifier to forward secondary scalar/vector overrides.".to_string(),
        ],
    })
}

pub(super) fn check_w003_texture_mild_mip_cap(audit: &StrictParityAudit) -> Option<Diagnostic> {
    let mut offenders = Vec::new();
    for tex in &audit.textures {
        let dec_max = tex.decoded_dim[0].max(tex.decoded_dim[1]);
        let src_max = tex.source_dim[0].max(tex.source_dim[1]);
        // Unconditional mild mip check (does not require producer-declared MipDegraded).
        let severe =
            (src_max >= 512 && dec_max < 256) || (src_max >= 2048 && dec_max < 512) || (src_max > 1 && dec_max <= 1);
        if !severe && dec_max >= 256 && dec_max < src_max {
            offenders.push(OffenderItem {
                name: tex.texture_name.clone(),
                detail: format!(
                    "decoded {}x{} < source {}x{} (fmt={}, vt={}, status={:?})",
                    tex.decoded_dim[0],
                    tex.decoded_dim[1],
                    tex.source_dim[0],
                    tex.source_dim[1],
                    tex.pixel_format,
                    tex.is_virtual_texture,
                    tex.status
                ),
                impact_weight: f64::from(tex.usage_count.max(1)),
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
        code: "W003".to_string(),
        slug: "texture-mild-mip-cap".to_string(),
        severity: Severity::Warning,
        pillar: Pillar::Textures,
        impact_score: 24.0,
        title: format!(
            "{} texture(s) decoded below native source resolution (>=256px cap)",
            offenders.len()
        ),
        offenders,
        notes: vec![
            "Textures are >=256px (not critical E003 blur), but streaming higher mips will sharpen close-up bark/rock surfaces.".to_string(),
        ],
        help: vec![
            "Raise VT/non-VT decode cap toward 1024-2048px when VRAM budget allows.".to_string(),
        ],
    })
}
