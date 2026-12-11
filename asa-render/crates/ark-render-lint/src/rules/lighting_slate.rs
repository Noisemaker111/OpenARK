//! `E006` lighting drift, `E007` Slate cutover, `E008` shader-invariant, and `W005` minor lighting-drift rules, plus their math helpers.

use super::*;
use crate::audit::{
    verify_wgsl_normal_y_code, LightingState, NormalYConvention, PresentOutcome, ShaderCheckProvenance, SlateRtMode,
    StrictParityAudit, TangentProvenance, REQUIRED_LIGHTING_PRESENT_FLAGS, SCENE_LIGHTING_HAS_HEIGHT_FOG,
    SCENE_LIGHTING_HAS_POST_PROCESS, SCENE_LIGHTING_HAS_SKY_LIGHT, SCENE_LIGHTING_HAS_SUN,
    SCENE_LIGHTING_HAS_VOLUMETRIC_CLOUD, SCENE_LIGHTING_HAS_WATER_LEVEL,
};

// =============================================================================
// E006 — Lighting drift, missing presence flags, fallback overwrite, post-clamps
// =============================================================================

struct LightingDriftEntry {
    param: &'static str,
    ue_str: String,
    vk_str: String,
    delta_str: String,
    ratio_to_limit: f64,
    offset_hint: &'static str,
}

fn compute_lighting_drifts(ue: &LightingState, vk: &LightingState) -> Vec<LightingDriftEntry> {
    let mut drifts = Vec::new();

    // Always emit the sun_dir drift: a non-finite angle (NaN/Inf sun_dir
    // component) must fail closed (ratio pinned to +Inf below), never be
    // silently skipped as it was when guarded by `angle_deg.is_finite()`.
    let angle_deg = angle_between_deg(ue.sun_dir, vk.sun_dir);
    drifts.push(LightingDriftEntry {
        param: "sun_dir",
        ue_str: fmt_vec3(ue.sun_dir),
        vk_str: fmt_vec3(vk.sun_dir),
        delta_str: format!("{angle_deg:.2} deg (limit 2.00 deg)"),
        ratio_to_limit: if angle_deg.is_finite() {
            angle_deg / 2.0
        } else {
            f64::INFINITY
        },
        offset_hint:
            "UDirectionalLightComponent (SceneComponent::ComponentToWorld +0x0230, AtmosphereSunLightIndex +0x04AC)",
    });

    let sun_int_rel = rel_diff(ue.sun_intensity, vk.sun_intensity);
    drifts.push(LightingDriftEntry {
        param: "sun_intensity",
        ue_str: format!("{:.3}", ue.sun_intensity),
        vk_str: format!("{:.3}", vk.sun_intensity),
        delta_str: format!("{:.1}% (limit 10.0%)", sun_int_rel * 100.0),
        ratio_to_limit: sun_int_rel / 0.10,
        offset_hint: "ULightComponentBase::Intensity (+0x02BC) * FinalIntensityScale (+0x02C4)",
    });

    let sun_col_delta = max_vec3_diff(ue.sun_color, vk.sun_color);
    drifts.push(LightingDriftEntry {
        param: "sun_color",
        ue_str: fmt_vec3(ue.sun_color),
        vk_str: fmt_vec3(vk.sun_color),
        delta_str: format!("max_ch={sun_col_delta:.3} (limit 0.050)"),
        ratio_to_limit: sun_col_delta / 0.05,
        offset_hint: "ULightComponentBase::LightColor (+0x02D8) & ULightComponent::Temperature (+0x0310, bUseTemperature +0x031C)",
    });

    let sky_rel = rel_diff(ue.sky_intensity, vk.sky_intensity);
    drifts.push(LightingDriftEntry {
        param: "sky_intensity",
        ue_str: format!("{:.3}", ue.sky_intensity),
        vk_str: format!("{:.3}", vk.sky_intensity),
        delta_str: format!("{:.1}% (limit 15.0%)", sky_rel * 100.0),
        ratio_to_limit: sky_rel / 0.15,
        offset_hint: "USkyLightComponent::Intensity (+0x02BC inherited) & LowerHemisphereColor (+0x0330)",
    });

    let fog_d_rel = rel_diff(ue.fog_density, vk.fog_density);
    drifts.push(LightingDriftEntry {
        param: "fog_density",
        ue_str: format!("{:.5}", ue.fog_density),
        vk_str: format!("{:.5}", vk.fog_density),
        delta_str: format!("{:.1}% (limit 15.0%)", fog_d_rel * 100.0),
        ratio_to_limit: fog_d_rel / 0.15,
        offset_hint: "UExponentialHeightFogComponent::FogDensity (+0x029C)",
    });

    let fog_h_rel = rel_diff(ue.fog_height_falloff, vk.fog_height_falloff);
    drifts.push(LightingDriftEntry {
        param: "fog_height_falloff",
        ue_str: format!("{:.4}", ue.fog_height_falloff),
        vk_str: format!("{:.4}", vk.fog_height_falloff),
        delta_str: format!("{:.1}% (limit 15.0%)", fog_h_rel * 100.0),
        ratio_to_limit: fog_h_rel / 0.15,
        offset_hint: "UExponentialHeightFogComponent::FogHeightFalloff (+0x02A0)",
    });

    let cloud_b_abs = abs_diff_f64(ue.cloud_bottom_km, vk.cloud_bottom_km);
    drifts.push(LightingDriftEntry {
        param: "cloud_bottom_km",
        ue_str: format!("{:.2} km", ue.cloud_bottom_km),
        vk_str: format!("{:.2} km", vk.cloud_bottom_km),
        delta_str: format!("{cloud_b_abs:.2} km (limit 0.25 km)"),
        ratio_to_limit: cloud_b_abs / 0.25,
        offset_hint: "UVolumetricCloudComponent::LayerBottomAltitude (+0x0298)",
    });

    let cloud_h_abs = abs_diff_f64(ue.cloud_height_km, vk.cloud_height_km);
    drifts.push(LightingDriftEntry {
        param: "cloud_height_km",
        ue_str: format!("{:.2} km", ue.cloud_height_km),
        vk_str: format!("{:.2} km", vk.cloud_height_km),
        delta_str: format!("{cloud_h_abs:.2} km (limit 0.50 km)"),
        ratio_to_limit: cloud_h_abs / 0.50,
        offset_hint: "UVolumetricCloudComponent::LayerHeight (+0x029C)",
    });

    let ev_abs = abs_diff_f64(ue.exposure_ev100, vk.exposure_ev100);
    drifts.push(LightingDriftEntry {
        param: "exposure_ev100",
        ue_str: format!("{:+.2} EV", ue.exposure_ev100),
        vk_str: format!("{:+.2} EV", vk.exposure_ev100),
        delta_str: format!("{ev_abs:.2} EV (limit 0.25 EV)"),
        ratio_to_limit: ev_abs / 0.25,
        offset_hint: "APostProcessVolume::Settings (+0x04F0) -> AutoExposureBias (+0x04BC) + GlobalExposureCompensationOffset (+0x1720)",
    });

    let water_abs = abs_diff_f64(ue.water_level_z, vk.water_level_z);
    drifts.push(LightingDriftEntry {
        param: "water_level_z",
        ue_str: format!("{:.1} cm", ue.water_level_z),
        vk_str: format!("{:.1} cm", vk.water_level_z),
        delta_str: format!("{water_abs:.1} cm (limit 5.0 cm)"),
        ratio_to_limit: water_abs / 5.0,
        offset_hint: "UWaterMeshComponent::FarDistanceMeshHeightWithoutOcean (+0x0930)",
    });

    drifts
}

fn missing_lighting_flag_names(mask: u32) -> Vec<&'static str> {
    let required = [
        (SCENE_LIGHTING_HAS_SUN, "SUN"),
        (SCENE_LIGHTING_HAS_SKY_LIGHT, "SKY_LIGHT"),
        (SCENE_LIGHTING_HAS_VOLUMETRIC_CLOUD, "VOLUMETRIC_CLOUD"),
        (SCENE_LIGHTING_HAS_HEIGHT_FOG, "HEIGHT_FOG"),
        (SCENE_LIGHTING_HAS_POST_PROCESS, "POST_PROCESS"),
        (SCENE_LIGHTING_HAS_WATER_LEVEL, "WATER_LEVEL"),
    ];
    required
        .iter()
        .filter(|(bit, _)| (mask & bit) == 0)
        .map(|(_, name)| *name)
        .collect()
}

pub(super) fn check_e006_lighting_drift(audit: &StrictParityAudit, enforce_provenance: bool) -> Option<Diagnostic> {
    let sl = audit.scene_lighting.as_ref()?;
    let drifts = compute_lighting_drifts(&sl.ue_truth, &sl.vulkan_uniforms);

    let mut offenders = Vec::new();
    let mut help_lines = Vec::new();
    let mut max_ratio = 0.0_f64;

    for d in drifts {
        // Fail closed on non-finite ratio (NaN > 1.0 is false); clamp the
        // offender weight so an `Inf` ratio never serializes as JSON null.
        if !d.ratio_to_limit.is_finite() || d.ratio_to_limit > 1.0 {
            if d.ratio_to_limit > max_ratio {
                max_ratio = d.ratio_to_limit;
            }
            offenders.push(OffenderItem {
                name: d.param.to_string(),
                detail: format!("ue5={} vs vulkan={}, delta={}", d.ue_str, d.vk_str, d.delta_str),
                impact_weight: d.ratio_to_limit.min(100.0) * 10.0,
            });
            help_lines.push(format!("Wire `{}` from {}.", d.param, d.offset_hint));
        }
    }

    // Close P2 #1 & #6: require field presence flags, reject fallback overwrite and post-shader clamps!
    if enforce_provenance {
        match sl.ue_present_flags {
            None => {
                max_ratio = max_ratio.max(3.0);
                offenders.push(OffenderItem {
                    name: "ue_present_flags".to_string(),
                    detail: format!(
                        "missing UE5 lighting subsystem presence bitmask (required mask={:#04x})",
                        REQUIRED_LIGHTING_PRESENT_FLAGS
                    ),
                    impact_weight: 32.0,
                });
                help_lines.push(
                    "Export LiveSceneLightingPod::present_flags into scene_lighting.ue_present_flags.".to_string(),
                );
            }
            Some(mask) => {
                let missing = missing_lighting_flag_names(mask);
                if !missing.is_empty() {
                    max_ratio = max_ratio.max(3.0);
                    offenders.push(OffenderItem {
                        name: "ue_present_flags".to_string(),
                        detail: format!(
                            "missing required UE5 lighting components: [{}] (mask={mask:#04x})",
                            missing.join(", ")
                        ),
                        impact_weight: 28.0 + (missing.len() as f64) * 4.0,
                    });
                    help_lines.push(
                        "Extract live UE5 Sun, SkyLight, VolumetricCloud, HeightFog, PostProcess, and WaterLevel before cutover.".to_string(),
                    );
                }
            }
        }
    }

    if sl.ue_truth_overwritten_from_fallback == Some(true) {
        max_ratio = max_ratio.max(3.5);
        offenders.push(OffenderItem {
            name: "ue_truth_overwritten_from_fallback".to_string(),
            detail: "UE5 ground truth was overwritten with Vulkan fallback constant (e.g. cloud_bottom_km)".to_string(),
            impact_weight: 35.0,
        });
        help_lines.push("Never overwrite ue_truth fields with Vulkan defaults before parity comparison.".to_string());
    }

    if !sl.post_shader_clamps.is_empty() {
        max_ratio = max_ratio.max(4.0);
        offenders.push(OffenderItem {
            name: "post_shader_clamps".to_string(),
            detail: format!(
                "shader mutates lighting after E006 comparison: [{}]",
                sl.post_shader_clamps.join(", ")
            ),
            impact_weight: 40.0,
        });
        help_lines.push(
            "Remove post-uniform lighting compression/clamps (e.g. effective_sun_intensity, fog density caps) in the post shader.".to_string(),
        );
    } else if enforce_provenance && sl.post_shader_clamps_verified_none != Some(true) {
        max_ratio = max_ratio.max(2.5);
        offenders.push(OffenderItem {
            name: "post_shader_clamps_verified_none".to_string(),
            detail: "post_shader_clamps_verified_none is not true (unverified whether WGSL compresses sun/fog after uniform upload)".to_string(),
            impact_weight: 28.0,
        });
        help_lines.push(
            "Verify zero post-uniform lighting clamps in the post shader and emit post_shader_clamps_verified_none=true.".to_string(),
        );
    }

    if sl.scene_epoch_matched == Some(false) {
        max_ratio = max_ratio.max(3.0);
        offenders.push(OffenderItem {
            name: "scene_epoch_matched".to_string(),
            detail: "audit lighting snapshot came from a different scene epoch than the rendered frame".to_string(),
            impact_weight: 30.0,
        });
        help_lines.push("Tie lighting audit export to the exact rendered frame's immutable scene epoch.".to_string());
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
    let impact_score = (50.0 + (count as f64) * 5.0 + max_ratio.min(10.0) * 2.0).min(95.0);

    Some(Diagnostic {
        code: "E006".to_string(),
        slug: "lighting-atmosphere-drift".to_string(),
        severity: Severity::Error,
        pillar: Pillar::LightingAtmosphere,
        impact_score,
        title: format!(
            "{count} lighting/atmosphere drift, missing presence-flag, or post-shader clamp violation(s)"
        ),
        offenders,
        notes: vec![
            "Matching 10 scalars without UE5 presence flags, or compressing sun/fog inside WGSL after E006 compares uniforms, fails E006.".to_string(),
        ],
        help: help_lines,
    })
}

// =============================================================================
// E007 — Slate cutover fallback or missing same-frame composition receipt
// =============================================================================

pub(super) fn check_e007_slate_cutover(audit: &StrictParityAudit, enforce_provenance: bool) -> Option<Diagnostic> {
    let c = audit.cutover.as_ref()?;
    let fmt_upper = c.slate_format.to_ascii_uppercase();
    let bad_format =
        fmt_upper.contains("R10G10B10A2") || (!fmt_upper.contains("R8G8B8A8") && !fmt_upper.contains("B8G8R8A8"));
    let bad_mode = c.slate_rt_mode != SlateRtMode::DedicatedRgba8Redirect;
    let zero_draws = c.slate_draws_redirected == 0;
    let has_interop_errs = c.interop_errors > 0;

    let mut offenders = Vec::new();
    let mut score = 0.0_f64;

    if bad_mode {
        score += 18.0;
        let reason = c.fallback_reason.as_deref().unwrap_or("no fallback reason recorded");
        offenders.push(OffenderItem {
            name: "slate_rt_mode".to_string(),
            detail: format!(
                "mode={:?} (expected DedicatedRgba8Redirect), reason=\"{reason}\"",
                c.slate_rt_mode
            ),
            impact_weight: 30.0,
        });
    }
    if bad_format {
        score += 15.0;
        offenders.push(OffenderItem {
            name: "slate_format".to_string(),
            detail: format!(
                "format={} (expected R8G8B8A8_UNORM/B8G8R8A8_UNORM; 2-bit alpha destroys translucent UI)",
                c.slate_format
            ),
            impact_weight: 28.0,
        });
    }
    if zero_draws {
        score += 12.0;
        offenders.push(OffenderItem {
            name: "slate_draws_redirected".to_string(),
            detail: "0 Slate draw calls redirected to dedicated RGBA8 RT".to_string(),
            impact_weight: 24.0,
        });
    }
    if has_interop_errs {
        score += 10.0;
        offenders.push(OffenderItem {
            name: "interop_errors".to_string(),
            detail: format!("{} D3D12/D3D11 <-> Vulkan swapchain interop error(s)", c.interop_errors),
            impact_weight: 22.0,
        });
    }

    // Close P2 #7: require a same-frame composition receipt with typed format & present outcome!
    if enforce_provenance {
        match &c.composition_receipt {
            None => {
                score += 22.0;
                offenders.push(OffenderItem {
                    name: "composition_receipt".to_string(),
                    detail: format!(
                        "missing same-frame FrameCompositionReceipt (historical cumulative slate_draws_redirected={} is insufficient)",
                        c.slate_draws_redirected
                    ),
                    impact_weight: 34.0,
                });
            }
            Some(receipt) => {
                if receipt.frame_index != audit.frame_index {
                    score += 20.0;
                    offenders.push(OffenderItem {
                        name: "composition_receipt.frame_index".to_string(),
                        detail: format!(
                            "stale receipt frame_index={} != audit frame_index={}",
                            receipt.frame_index, audit.frame_index
                        ),
                        impact_weight: 32.0,
                    });
                }
                if !receipt.from_client_telemetry {
                    score += 20.0;
                    offenders.push(OffenderItem {
                        name: "composition_receipt.from_client_telemetry".to_string(),
                        detail: "cutover receipt was host-invented without live client telemetry".to_string(),
                        impact_weight: 32.0,
                    });
                }
                if !receipt.typed_slate_format.has_full_8bit_alpha() {
                    score += 18.0;
                    offenders.push(OffenderItem {
                        name: "composition_receipt.typed_slate_format".to_string(),
                        detail: format!("typed format={:?} lacks 8-bit alpha", receipt.typed_slate_format),
                        impact_weight: 30.0,
                    });
                }
                if receipt.present_outcome != PresentOutcome::CompositedPresented {
                    score += 22.0;
                    offenders.push(OffenderItem {
                        name: "composition_receipt.present_outcome".to_string(),
                        detail: format!(
                            "present_outcome={:?} (expected CompositedPresented)",
                            receipt.present_outcome
                        ),
                        impact_weight: 34.0,
                    });
                }
                if receipt.frame_slate_draws == 0 {
                    score += 14.0;
                    offenders.push(OffenderItem {
                        name: "composition_receipt.frame_slate_draws".to_string(),
                        detail: "0 Slate draws redirected on this frame (cannot rely on historical counter)"
                            .to_string(),
                        impact_weight: 26.0,
                    });
                }
            }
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
        code: "E007".to_string(),
        slug: "slate-cutover-fallback".to_string(),
        severity: Severity::Error,
        pillar: Pillar::SlateCutover,
        impact_score: (60.0 + score).min(97.0),
        title: format!(
            "Slate HUD cutover failed strict receipt/format checks: mode={:?}, format={}, draws={}, interop_errors={}",
            c.slate_rt_mode, c.slate_format, c.slate_draws_redirected, c.interop_errors
        ),
        offenders,
        notes: vec![
            "A cumulative historical redirect counter or host-invented DedicatedRgba8Redirect cannot certify the captured frame; E007 requires a same-frame FrameCompositionReceipt from client telemetry.".to_string(),
        ],
        help: vec![
            "Emit a same-frame composition_receipt matching audit.frame_index with typed_slate_format=R8G8B8A8Unorm, frame_slate_draws>0, present_outcome=CompositedPresented, and from_client_telemetry=true.".to_string(),
        ],
    })
}

// =============================================================================
// E008 — Shader & geometry invariants (reject comment checks & hardcoded flags)
// =============================================================================

pub(super) fn check_e008_shader_invariants(audit: &StrictParityAudit, enforce_provenance: bool) -> Option<Diagnostic> {
    let inv = audit.shader_invariants.as_ref()?;
    let mut offenders = Vec::new();
    let mut score = 0.0_f64;

    if inv.normal_y_convention != NormalYConvention::DirectXMinusY {
        score += 38.0;
        offenders.push(OffenderItem {
            name: "normal_y_convention".to_string(),
            detail: format!(
                "{:?} (UE5 tangent-space normals require DirectXMinusY green-channel flip)",
                inv.normal_y_convention
            ),
            impact_weight: 40.0,
        });
    }

    // Close P2 #5: reject comment-based WGSL normal checks!
    if let Some(excerpt) = &inv.wgsl_source_excerpt {
        if verify_wgsl_normal_y_code(excerpt) != NormalYConvention::DirectXMinusY {
            score += 36.0;
            offenders.push(OffenderItem {
                name: "wgsl_normal_y_executable_check".to_string(),
                detail: "comment-stripped WGSL excerpt contains no executable DirectX -Y normal flip (comment-only mention rejected)".to_string(),
                impact_weight: 38.0,
            });
        }
    }
    if enforce_provenance && inv.normal_y_provenance != Some(ShaderCheckProvenance::VerifiedFromExecutableOrGpuState) {
        score += 24.0;
        offenders.push(OffenderItem {
            name: "normal_y_provenance".to_string(),
            detail: format!(
                "provenance={:?} (rejecting comment/substring heuristic or omitted provenance)",
                inv.normal_y_provenance
            ),
            impact_weight: 30.0,
        });
    }

    if !inv.srgb_albedo_decoded_linear {
        score += 30.0;
        offenders.push(OffenderItem {
            name: "srgb_albedo_decoded_linear".to_string(),
            detail: "false (albedo textures sampled without sRGB -> linear decode wash out shadows/saturation)"
                .to_string(),
            impact_weight: 35.0,
        });
    } else if enforce_provenance
        && inv.srgb_albedo_provenance != Some(ShaderCheckProvenance::VerifiedFromExecutableOrGpuState)
    {
        score += 22.0;
        offenders.push(OffenderItem {
            name: "srgb_albedo_provenance".to_string(),
            detail: format!(
                "provenance={:?} (rejecting hardcoded `true` sRGB albedo flag)",
                inv.srgb_albedo_provenance
            ),
            impact_weight: 28.0,
        });
    }

    if !inv.linear_orm_no_srgb {
        score += 26.0;
        offenders.push(OffenderItem {
            name: "linear_orm_no_srgb".to_string(),
            detail: "false (ORM roughness/metallic/AO maps decoded as sRGB distort PBR specular lobes)".to_string(),
            impact_weight: 30.0,
        });
    } else if enforce_provenance
        && inv.linear_orm_provenance != Some(ShaderCheckProvenance::VerifiedFromExecutableOrGpuState)
    {
        score += 22.0;
        offenders.push(OffenderItem {
            name: "linear_orm_provenance".to_string(),
            detail: format!(
                "provenance={:?} (rejecting hardcoded `true` linear ORM flag)",
                inv.linear_orm_provenance
            ),
            impact_weight: 28.0,
        });
    }

    let non_finite_lighting = audit
        .scene_lighting
        .as_ref()
        .map(|sl| count_non_finite_lighting(&sl.ue_truth) + count_non_finite_lighting(&sl.vulkan_uniforms))
        .unwrap_or(0);
    if inv.nan_uniform_count > 0 || inv.inf_uniform_count > 0 || non_finite_lighting > 0 {
        score += 45.0;
        offenders.push(OffenderItem {
            name: "non_finite_scalars".to_string(),
            detail: format!(
                "nan_uniforms={}, inf_uniforms={}, non_finite_lighting_fields={non_finite_lighting}",
                inv.nan_uniform_count, inv.inf_uniform_count
            ),
            impact_weight: 50.0,
        });
    }

    if inv.unskinned_skeletal_draws > 0 {
        score += 32.0;
        offenders.push(OffenderItem {
            name: "unskinned_skeletal_draws".to_string(),
            detail: format!(
                "{}/{} skeletal mesh draw(s) rendered unskinned in static bind pose",
                inv.unskinned_skeletal_draws,
                inv.total_skeletal_draws.max(inv.unskinned_skeletal_draws)
            ),
            impact_weight: 34.0,
        });
    }

    let mut missing_tangent_meshes: Vec<(&str, u32)> = audit
        .meshes
        .iter()
        .filter(|m| m.uses_normal_map && !m.has_tangents && m.instance_count > 0)
        .map(|m| (m.asset_name.as_str(), m.instance_count))
        .collect();
    missing_tangent_meshes.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));

    if !missing_tangent_meshes.is_empty() {
        let total_inst: u64 = missing_tangent_meshes.iter().map(|(_, c)| u64::from(*c)).sum();
        score += 28.0;
        let sample: Vec<String> = missing_tangent_meshes
            .iter()
            .take(5)
            .map(|(n, c)| format!("{n} ({c} inst)"))
            .collect();
        offenders.push(OffenderItem {
            name: "missing_vertex_tangents".to_string(),
            detail: format!(
                "{} normal-mapped mesh(es) ({total_inst} instances) lack vertex tangents: {}",
                missing_tangent_meshes.len(),
                sample.join(", ")
            ),
            impact_weight: 32.0,
        });
    }

    // Close P2 #5: reject tangents inferred from size_of::<LiveVertex>()!
    if enforce_provenance {
        let mut unverified_tan: Vec<(&str, u32)> = audit
            .meshes
            .iter()
            .filter(|m| {
                m.uses_normal_map
                    && m.has_tangents
                    && m.instance_count > 0
                    && m.tangent_provenance != Some(TangentProvenance::VerifiedPerVertexStream)
            })
            .map(|m| (m.asset_name.as_str(), m.instance_count))
            .collect();
        unverified_tan.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
        if !unverified_tan.is_empty() {
            let total_inst: u64 = unverified_tan.iter().map(|(_, c)| u64::from(*c)).sum();
            score += 22.0;
            let sample: Vec<String> = unverified_tan
                .iter()
                .take(5)
                .map(|(n, c)| format!("{n} ({c} inst)"))
                .collect();
            offenders.push(OffenderItem {
                name: "unverified_vertex_tangents".to_string(),
                detail: format!(
                    "{} normal-mapped mesh(es) ({total_inst} instances) lacked VerifiedPerVertexStream tangent provenance (rejecting size_of::<LiveVertex>() inference): {}",
                    unverified_tan.len(),
                    sample.join(", ")
                ),
                impact_weight: 29.0,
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

    let count = offenders.len();
    Some(Diagnostic {
        code: "E008".to_string(),
        slug: "shader-geometry-invariants".to_string(),
        severity: Severity::Error,
        pillar: Pillar::ShaderInvariants,
        impact_score: score.min(98.0),
        title: format!("{count} shader/geometry shading invariant or provenance violation(s) detected"),
        offenders,
        notes: vec![
            "Comment-based WGSL normal checks, hardcoded `true` sRGB/ORM flags, and size_of::<LiveVertex>() tangent inference are rejected under strict E008.".to_string(),
        ],
        help: vec![
            "Verify DirectX -Y normal flip on comment-stripped executable WGSL, verify sRGB/UNORM from actual VkImageView formats, and record tangent_provenance=VerifiedPerVertexStream per mesh.".to_string(),
        ],
    })
}

pub(super) fn check_w005_lighting_minor_drift(audit: &StrictParityAudit) -> Option<Diagnostic> {
    let sl = audit.scene_lighting.as_ref()?;
    let drifts = compute_lighting_drifts(&sl.ue_truth, &sl.vulkan_uniforms);
    let mut offenders = Vec::new();
    for d in drifts {
        if d.ratio_to_limit > 0.5 && d.ratio_to_limit <= 1.0 {
            offenders.push(OffenderItem {
                name: d.param.to_string(),
                detail: format!(
                    "ue5={} vs vulkan={}, delta={} ({:.0}% of E006 limit)",
                    d.ue_str,
                    d.vk_str,
                    d.delta_str,
                    d.ratio_to_limit * 100.0
                ),
                impact_weight: d.ratio_to_limit * 10.0,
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
        code: "W005".to_string(),
        slug: "lighting-minor-drift".to_string(),
        severity: Severity::Warning,
        pillar: Pillar::LightingAtmosphere,
        impact_score: 20.0,
        title: format!(
            "{} lighting/atmosphere parameter(s) approaching E006 drift threshold (>50% of limit)",
            offenders.len()
        ),
        offenders,
        notes: vec![
            "Parameters are within hard parity bounds but show measurable divergence from UE5 UWorld truth."
                .to_string(),
        ],
        help: vec![
            "Verify per-frame extraction cadence and unit conversions (cm vs km, EV100, Kelvin->linear RGB)."
                .to_string(),
        ],
    })
}

// =============================================================================
// Math helpers
// =============================================================================

fn angle_between_deg(a: [f32; 3], b: [f32; 3]) -> f64 {
    let la = (f64::from(a[0]).powi(2) + f64::from(a[1]).powi(2) + f64::from(a[2]).powi(2)).sqrt();
    let lb = (f64::from(b[0]).powi(2) + f64::from(b[1]).powi(2) + f64::from(b[2]).powi(2)).sqrt();
    // Non-finite length (NaN/Inf component): `la <= 1e-6` is false for NaN and
    // acos(NaN) is NaN, which callers must treat as maximal drift, not skip.
    if !la.is_finite() || !lb.is_finite() {
        return f64::INFINITY;
    }
    if la <= 1e-6 || lb <= 1e-6 {
        return 180.0;
    }
    let dot =
        (f64::from(a[0]) * f64::from(b[0]) + f64::from(a[1]) * f64::from(b[1]) + f64::from(a[2]) * f64::from(b[2]))
            / (la * lb);
    let deg = dot.clamp(-1.0, 1.0).acos().to_degrees();
    if deg.is_finite() {
        deg
    } else {
        f64::INFINITY
    }
}

/// Absolute difference that fails closed: `+Inf` if either side is non-finite
/// (a raw `(NaN - x).abs()` yields NaN, whose `ratio > 1.0` check is false).
fn abs_diff_f64(a: f32, b: f32) -> f64 {
    let (x, y) = (f64::from(a), f64::from(b));
    if !x.is_finite() || !y.is_finite() {
        f64::INFINITY
    } else {
        (x - y).abs()
    }
}

fn rel_diff(ue: f32, vk: f32) -> f64 {
    let a = f64::from(ue);
    let b = f64::from(vk);
    if !a.is_finite() || !b.is_finite() {
        return f64::INFINITY;
    }
    let denom = a.abs().max(1e-6);
    if a.abs() <= 1e-6 && b.abs() <= 1e-6 {
        return 0.0;
    }
    (a - b).abs() / denom
}

fn max_vec3_diff(a: [f32; 3], b: [f32; 3]) -> f64 {
    // `f64::max(NaN, x) == x`, so a NaN channel was silently masked by the
    // other channels. Any non-finite component is maximal drift.
    if a.iter().chain(b.iter()).any(|v| !v.is_finite()) {
        return f64::INFINITY;
    }
    let d0 = f64::from((a[0] - b[0]).abs());
    let d1 = f64::from((a[1] - b[1]).abs());
    let d2 = f64::from((a[2] - b[2]).abs());
    d0.max(d1).max(d2)
}

fn fmt_vec3(v: [f32; 3]) -> String {
    format!("({:.3}, {:.3}, {:.3})", v[0], v[1], v[2])
}

fn count_non_finite_lighting(s: &LightingState) -> u32 {
    let vals = [
        s.sun_dir[0],
        s.sun_dir[1],
        s.sun_dir[2],
        s.sun_intensity,
        s.sun_color[0],
        s.sun_color[1],
        s.sun_color[2],
        s.sky_intensity,
        s.fog_density,
        s.fog_height_falloff,
        s.cloud_bottom_km,
        s.cloud_height_km,
        s.exposure_ev100,
        s.water_level_z,
    ];
    vals.iter().filter(|v| !v.is_finite()).count() as u32
}
