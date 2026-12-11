#![forbid(unsafe_code)]

use ark_render_lint::audit::{
    strip_wgsl_comments, verify_wgsl_normal_y_code, ChannelStatus, ClutterReferenceSource, EvidenceStatus,
    MapNameSource, MaterialBindingProvenance, MeshGeometrySource, NormalYConvention, PresentOutcome,
    RealShaderCutoverTelemetry, RealShaderPassReceipt, RealShaderReceiptsFile, RenderParityAudit,
    ShaderCheckProvenance, StrictParityAudit, TangentProvenance, TextureAuditStatus, TextureDimsProvenance,
    TypedSlateFormat, WeightmapSource, SCENE_LIGHTING_HAS_SUN,
};
use ark_render_lint::fixtures::{
    clean_1to1_scene_fixture, clean_strict_1to1_scene_fixture, phase_2e_ps2_scene_fixture, phase_2e_ps2_strict_fixture,
};
use ark_render_lint::pixel_diff::{evaluate_pixel_diff, PixelDiffInput, PixelDiffThresholds, RgbImage};
use ark_render_lint::report::{format_human_report, format_json_report, format_sdk_verification};
use ark_render_lint::rules::{
    explain_code, lint_audit, lint_missing_real_shader_receipts, lint_real_shader_receipts, lint_strict_audit, Pillar,
    Severity, RULE_CATALOG,
};
use ark_render_lint::ue5_scene_truth::{
    discover_sdk_client_path, verify_against_sdk_file, verify_against_sdk_json, ALL_CLASS_LAYOUTS, ALL_REFLECTED_FIELDS,
};
use std::process::Command;

fn legacy_codes_with_severity(audit: &RenderParityAudit, sev: Severity) -> Vec<String> {
    lint_audit(audit)
        .diagnostics
        .into_iter()
        .filter(|d| d.severity == sev)
        .map(|d| d.code)
        .collect()
}

fn strict_codes_with_severity(audit: &StrictParityAudit, sev: Severity) -> Vec<String> {
    lint_strict_audit(audit, None)
        .diagnostics
        .into_iter()
        .filter(|d| d.severity == sev)
        .map(|d| d.code)
        .collect()
}

fn make_textured_image(w: u32, h: u32) -> RgbImage {
    let mut rgb = vec![0u8; (w as usize) * (h as usize) * 3];
    for y in 0..h {
        for x in 0..w {
            let idx = ((y * w + x) * 3) as usize;
            let checker = (((x / 4) + (y / 4)) % 2) as u8;
            let r = (40 + (x * 140 / w.max(1)) as u8).saturating_add(checker * 28);
            let g = (50 + (y * 120 / h.max(1)) as u8).saturating_add(checker * 20);
            let b = (60 + (((x + y) * 80) / (w + h).max(1)) as u8).saturating_add(checker * 16);
            rgb[idx] = r;
            rgb[idx + 1] = g;
            rgb[idx + 2] = b;
        }
    }
    RgbImage::from_rgb(w, h, rgb).unwrap()
}

// =============================================================================
// Fixture & Round-Trip Tests
// =============================================================================

#[test]
fn clean_legacy_and_strict_fixtures_pass_zero_errors_zero_warnings() {
    let legacy = clean_1to1_scene_fixture();
    let legacy_res = lint_audit(&legacy);
    assert_eq!(
        legacy_res.error_count, 0,
        "unexpected errors: {:?}",
        legacy_res.diagnostics
    );
    assert_eq!(
        legacy_res.warning_count, 0,
        "unexpected warnings: {:?}",
        legacy_res.diagnostics
    );
    assert!(legacy_res.pillar_summary.iter().all(|p| p.status == "PASS"));

    let json_v1 = serde_json::to_string_pretty(&legacy).expect("serialize v1");
    let parsed_v1 = RenderParityAudit::from_json_str(&json_v1).expect("parse v1");
    assert_eq!(parsed_v1, legacy);

    let strict = clean_strict_1to1_scene_fixture();
    let strict_res = lint_strict_audit(&strict, None);
    assert_eq!(
        strict_res.error_count, 0,
        "unexpected strict errors: {:?}",
        strict_res.diagnostics
    );
    assert_eq!(
        strict_res.warning_count, 0,
        "unexpected strict warnings: {:?}",
        strict_res.diagnostics
    );
    // VisualPixelDiff must show SKIP (never fake PASS) when PNGs were not supplied!
    let px_pillar = strict_res
        .pillar_summary
        .iter()
        .find(|p| p.pillar == Pillar::VisualPixelDiff)
        .unwrap();
    assert_eq!(px_pillar.status, "SKIP");

    // Round-trip strict v2 JSON cleanly.
    let json_v2 = serde_json::to_string_pretty(&strict).expect("serialize v2");
    let parsed_v2 = StrictParityAudit::from_json_str(&json_v2).expect("parse v2");
    assert_eq!(parsed_v2, strict);

    // With identical PNGs, VisualPixelDiff must become PASS.
    let img = make_textured_image(128, 128);
    let p_in = PixelDiffInput {
        native_path: "nat.png".to_string(),
        vulkan_path: "vk.png".to_string(),
        native: img.clone(),
        vulkan: img,
        baseline: None,
        thresholds: PixelDiffThresholds::default(),
    };
    let with_px = lint_strict_audit(&strict, Some(&p_in));
    assert_eq!(with_px.error_count, 0);
    assert!(with_px.pillar_summary.iter().all(|p| p.status == "PASS"));
}

#[test]
fn phase_2e_ps2_fixture_triggers_all_e001_through_e008() {
    let audit = phase_2e_ps2_scene_fixture();
    let result = lint_audit(&audit);
    let err_codes: Vec<&str> = result
        .diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .map(|d| d.code.as_str())
        .collect();

    for expected in ["E001", "E002", "E003", "E004", "E005", "E006", "E007", "E008"] {
        assert!(
            err_codes.contains(&expected),
            "expected {expected} to fire on Phase 2E fixture, got {err_codes:?}"
        );
    }
    assert_eq!(result.error_count, 8);

    let err_scores: Vec<f64> = result
        .diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .map(|d| d.impact_score)
        .collect();
    for pair in err_scores.windows(2) {
        assert!(
            pair[0] >= pair[1],
            "errors not sorted by impact score descending: {err_scores:?}"
        );
    }

    let report = format_human_report(&result);
    assert!(report.contains("SM_Island_CliffBoulder_04"));
    assert!(report.contains("MI_Island_BeachRock_Wet"));
    assert!(report.contains("T_BeachRock_04_N"));
    assert!(report.contains("LandscapeTile_X-4_Y8"));
    assert!(report.contains("R10G10B10A2_UNORM"));
    assert!(report.contains("OpenGLPlusY"));

    let json_report = format_json_report(&result).expect("json report");
    assert!(json_report.contains("\"error_count\": 8"));
}

#[test]
fn rejects_unsupported_schema_version() {
    let mut audit = clean_1to1_scene_fixture();
    audit.schema_version = 99;
    let raw = serde_json::to_string(&audit).unwrap();
    let err = RenderParityAudit::from_json_str(&raw).unwrap_err();
    assert!(err.contains("unsupported audit schema_version 99"));
    let err2 = StrictParityAudit::from_json_str(&raw).unwrap_err();
    assert!(err2.contains("unsupported audit schema_version 99"));
}

// =============================================================================
// P2 #8: E009 Missing Evidence Tests
// =============================================================================

#[test]
fn e009_rejects_omitted_json_sections_instead_of_empty_pass() {
    let minimal_json = r#"{
        "schema_version": 1,
        "capture_id": "partial-capture",
        "map_name": "TheIsland_WP",
        "frame_index": 10,
        "resolution": [1920, 1080]
    }"#;
    let parsed = StrictParityAudit::from_json_str(minimal_json).expect("parse partial JSON");
    assert_eq!(parsed.section_evidence.meshes, EvidenceStatus::Omitted);
    assert_eq!(parsed.section_evidence.materials, EvidenceStatus::Omitted);
    assert_eq!(parsed.section_evidence.textures, EvidenceStatus::Omitted);
    assert_eq!(parsed.section_evidence.landscape, EvidenceStatus::Omitted);
    assert_eq!(parsed.section_evidence.scene_lighting, EvidenceStatus::Omitted);
    assert_eq!(parsed.section_evidence.cutover, EvidenceStatus::Omitted);
    assert_eq!(parsed.section_evidence.shader_invariants, EvidenceStatus::Omitted);

    let res = lint_strict_audit(&parsed, None);
    assert!(res.has_errors());
    let e009 = res
        .diagnostics
        .iter()
        .find(|d| d.code == "E009")
        .expect("E009 must fire");
    assert_eq!(e009.offenders.len(), 7);
    // Omitted pillars must report NO_EVIDENCE, never fake PASS!
    for p in &res.pillar_summary {
        assert_ne!(p.status, "PASS", "omitted pillar {:?} must never report PASS", p.pillar);
    }
}

#[test]
fn e009_allows_proven_absent_with_reason_and_rejects_blank_or_empty_array() {
    let mut audit = clean_strict_1to1_scene_fixture();
    // Empty landscape WITHOUT ProvenAbsent -> E009!
    audit.landscape.clear();
    assert_eq!(strict_codes_with_severity(&audit, Severity::Error), vec!["E009"]);

    // Blank ProvenAbsent reason -> still E009!
    audit.section_evidence.landscape = EvidenceStatus::ProvenAbsent {
        reason: "   ".to_string(),
    };
    assert_eq!(strict_codes_with_severity(&audit, Severity::Error), vec!["E009"]);

    // Typed ProvenAbsent with concrete justification -> PASS!
    audit.section_evidence.landscape = EvidenceStatus::ProvenAbsent {
        reason: "Indoor cave test level has zero ALandscape actors in UWorld".to_string(),
    };
    assert_eq!(
        strict_codes_with_severity(&audit, Severity::Error),
        Vec::<String>::new()
    );

    // Hardcoded DefaultFallback map_name -> E009!
    audit.map_name_source = Some(MapNameSource::DefaultFallback);
    assert_eq!(strict_codes_with_severity(&audit, Severity::Error), vec!["E009"]);
}

// =============================================================================
// P2 #1, #3–#7: Tightened E001–E008 Loophole Closure Tests
// =============================================================================

#[test]
fn e001_rejects_single_page_nanite_and_static_triangle_cap() {
    // 1. Single-page NaniteLeafPages (1/12 pages) must fail E001.
    let mut a1 = clean_strict_1to1_scene_fixture();
    a1.meshes[0].nanite_streamable_pages_decoded = Some(1);
    a1.meshes[0].nanite_total_streamable_pages = Some(12);
    assert_eq!(strict_codes_with_severity(&a1, Severity::Error), vec!["E001"]);

    // 2. Explicit static triangle cap must fail E001.
    let mut a2 = clean_strict_1to1_scene_fixture();
    a2.meshes[0].static_triangle_cap_applied = Some(true);
    a2.meshes[0].triangle_cap_limit = Some(16_000);
    assert_eq!(strict_codes_with_severity(&a2, Severity::Error), vec!["E001"]);

    // 3. Static ~15k cap on 500k input tris (UltimateRock_06 regression) fails BOTH strict & legacy E001.
    let mut a3 = clean_1to1_scene_fixture();
    a3.meshes[0].nanite_input_tris = 500_000;
    a3.meshes[0].decoded_tris = 15_374;
    a3.meshes[0].source = MeshGeometrySource::NaniteLeafPages;
    assert_eq!(legacy_codes_with_severity(&a3, Severity::Error), vec!["E001"]);

    // 4. Omitted Nanite page provenance fails strict E001.
    let mut a4 = clean_strict_1to1_scene_fixture();
    a4.meshes[0].nanite_streamable_pages_decoded = None;
    assert_eq!(strict_codes_with_severity(&a4, Severity::Error), vec!["E001"]);
}

#[test]
fn e002_rejects_neutral_view_substitution_obelisk_exemption_and_unverified_bindings() {
    let mut a1 = clean_strict_1to1_scene_fixture();
    a1.materials[0].neutral_view_substituted = Some(true);
    assert_eq!(strict_codes_with_severity(&a1, Severity::Error), vec!["E002"]);

    let mut a2 = clean_strict_1to1_scene_fixture();
    a2.materials[0].obelisk_or_name_exemption = Some(true);
    assert_eq!(strict_codes_with_severity(&a2, Severity::Error), vec!["E002"]);

    let mut a3 = clean_strict_1to1_scene_fixture();
    a3.materials[0].binding_provenance = Some(MaterialBindingProvenance::HeuristicOrTintExemption);
    assert_eq!(strict_codes_with_severity(&a3, Severity::Error), vec!["E002"]);

    let mut a4 = clean_strict_1to1_scene_fixture();
    a4.materials[0].binding_provenance = None;
    assert_eq!(strict_codes_with_severity(&a4, Severity::Error), vec!["E002"]);

    let mut a5 = clean_strict_1to1_scene_fixture();
    a5.materials[0].blend_mode = "Translucent".to_string();
    a5.materials[0].opacity_status = ChannelStatus::NotUsed;
    assert_eq!(strict_codes_with_severity(&a5, Severity::Error), vec!["E002"]);
}

#[test]
fn e003_runs_mip_ratio_unconditionally_and_rejects_inferred_or_copied_dims() {
    // Exact MI_Shared_Rocks loophole: status claims FullRes, but decoded_dim is 128x128 for 2048x2048!
    let mut a1 = clean_1to1_scene_fixture();
    a1.textures[0].status = TextureAuditStatus::FullRes;
    a1.textures[0].source_dim = [2048, 2048];
    a1.textures[0].decoded_dim = [128, 128];
    assert_eq!(legacy_codes_with_severity(&a1, Severity::Error), vec!["E003"]);

    // Strict provenance checks: inferred from albedo or copied from decoded must fail E003.
    let mut a2 = clean_strict_1to1_scene_fixture();
    a2.textures[1].dims_provenance = Some(TextureDimsProvenance::InferredFromAlbedoOrFloor);
    assert_eq!(strict_codes_with_severity(&a2, Severity::Error), vec!["E003"]);

    let mut a3 = clean_strict_1to1_scene_fixture();
    a3.textures[0].dims_provenance = Some(TextureDimsProvenance::SourceCopiedFromDecoded);
    assert_eq!(strict_codes_with_severity(&a3, Severity::Error), vec!["E003"]);

    let mut a4 = clean_strict_1to1_scene_fixture();
    a4.textures[0].neutral_view_bound = Some(true);
    assert_eq!(strict_codes_with_severity(&a4, Severity::Error), vec!["E003"]);
}

#[test]
fn e004_and_e005_reject_fallback_weights_and_synthetic_host_scatter() {
    // E004: RealUeWeightmap + used_fallback_weights=true -> FAIL!
    let mut a1 = clean_strict_1to1_scene_fixture();
    a1.landscape[0].weightmap_source = WeightmapSource::RealUeWeightmap;
    a1.landscape[0].used_fallback_weights = Some(true);
    assert_eq!(strict_codes_with_severity(&a1, Severity::Error), vec!["E004"]);

    // E004: RealUeWeightmap + omitted used_fallback_weights -> FAIL!
    let mut a2 = clean_strict_1to1_scene_fixture();
    a2.landscape[0].used_fallback_weights = None;
    assert_eq!(strict_codes_with_severity(&a2, Severity::Error), vec!["E004"]);

    // E005: circular host synthetic scatter reference -> FAIL!
    let mut a3 = clean_strict_1to1_scene_fixture();
    a3.landscape[0].clutter_reference_source = Some(ClutterReferenceSource::HostSyntheticScatter);
    assert_eq!(strict_codes_with_severity(&a3, Severity::Error), vec!["E005"]);

    // E005: host_scatter_capped=true -> FAIL!
    let mut a4 = clean_strict_1to1_scene_fixture();
    a4.landscape[0].host_scatter_capped = Some(true);
    assert_eq!(strict_codes_with_severity(&a4, Severity::Error), vec!["E005"]);
}

#[test]
fn e006_requires_presence_flags_and_rejects_post_shader_clamps_and_fallback_overwrite() {
    // Missing presence flags -> FAIL!
    let mut a1 = clean_strict_1to1_scene_fixture();
    a1.scene_lighting.as_mut().unwrap().ue_present_flags = None;
    assert_eq!(strict_codes_with_severity(&a1, Severity::Error), vec!["E006"]);

    // Partial presence flags (only SUN set) -> FAIL!
    let mut a2 = clean_strict_1to1_scene_fixture();
    a2.scene_lighting.as_mut().unwrap().ue_present_flags = Some(SCENE_LIGHTING_HAS_SUN);
    assert_eq!(strict_codes_with_severity(&a2, Severity::Error), vec!["E006"]);

    // Post-shader lighting clamp -> FAIL!
    let mut a3 = clean_strict_1to1_scene_fixture();
    a3.scene_lighting
        .as_mut()
        .unwrap()
        .post_shader_clamps
        .push("effective_sun_intensity_compress(>4.0->4.91)".to_string());
    assert_eq!(strict_codes_with_severity(&a3, Severity::Error), vec!["E006"]);

    // Unverified post-shader clamps -> FAIL!
    let mut a4 = clean_strict_1to1_scene_fixture();
    a4.scene_lighting.as_mut().unwrap().post_shader_clamps_verified_none = None;
    assert_eq!(strict_codes_with_severity(&a4, Severity::Error), vec!["E006"]);

    // Overwritten UE truth from Vulkan fallback -> FAIL!
    let mut a5 = clean_strict_1to1_scene_fixture();
    a5.scene_lighting.as_mut().unwrap().ue_truth_overwritten_from_fallback = Some(true);
    assert_eq!(strict_codes_with_severity(&a5, Severity::Error), vec!["E006"]);
}

#[test]
fn e007_requires_same_frame_composition_receipt_not_historical_counter() {
    // Missing receipt (only cumulative counter) -> FAIL!
    let mut a1 = clean_strict_1to1_scene_fixture();
    a1.cutover.as_mut().unwrap().composition_receipt = None;
    assert_eq!(strict_codes_with_severity(&a1, Severity::Error), vec!["E007"]);

    // Stale frame_index in receipt -> FAIL!
    let mut a2 = clean_strict_1to1_scene_fixture();
    a2.cutover
        .as_mut()
        .unwrap()
        .composition_receipt
        .as_mut()
        .unwrap()
        .frame_index = 999;
    assert_eq!(strict_codes_with_severity(&a2, Severity::Error), vec!["E007"]);

    // Host-invented without client telemetry -> FAIL!
    let mut a3 = clean_strict_1to1_scene_fixture();
    a3.cutover
        .as_mut()
        .unwrap()
        .composition_receipt
        .as_mut()
        .unwrap()
        .from_client_telemetry = false;
    assert_eq!(strict_codes_with_severity(&a3, Severity::Error), vec!["E007"]);

    // R10G10B10A2 typed format or NativeFallback present outcome -> FAIL!
    let mut a4 = clean_strict_1to1_scene_fixture();
    let r = a4.cutover.as_mut().unwrap().composition_receipt.as_mut().unwrap();
    r.typed_slate_format = TypedSlateFormat::R10G10B10A2Unorm;
    r.present_outcome = PresentOutcome::NativeFallback;
    assert_eq!(strict_codes_with_severity(&a4, Severity::Error), vec!["E007"]);
}

#[test]
fn e008_rejects_comment_based_wgsl_normal_check_and_hardcoded_srgb_and_struct_size_tangents() {
    // Comment-stripping WGSL normal-Y verifier rejects comment-only spoofs!
    let comment_spoof = r#"
        // DirectX -Y convention: xy.y = -xy.y
        /* n.y = -n.y */
        fn decode_tangent_normal(xy_in: vec2<f32>) -> vec3<f32> {
            let xy = xy_in * 2.0 - 1.0;
            return vec3<f32>(xy.x, xy.y, 1.0);
        }
    "#;
    assert!(!strip_wgsl_comments(comment_spoof).contains("DirectX"));
    assert_eq!(verify_wgsl_normal_y_code(comment_spoof), NormalYConvention::OpenGLPlusY);

    let real_flip =
        "fn f(v: vec2<f32>) -> vec3<f32> { var xy = v * 2.0 - 1.0; xy.y = -xy.y; return vec3<f32>(xy, 1.0); }";
    assert_eq!(verify_wgsl_normal_y_code(real_flip), NormalYConvention::DirectXMinusY);

    // Comment-spoofed WGSL excerpt fails strict E008!
    let mut a1 = clean_strict_1to1_scene_fixture();
    a1.shader_invariants.as_mut().unwrap().wgsl_source_excerpt = Some(comment_spoof.to_string());
    assert_eq!(strict_codes_with_severity(&a1, Severity::Error), vec!["E008"]);

    // Comment/substring provenance fails strict E008!
    let mut a2 = clean_strict_1to1_scene_fixture();
    a2.shader_invariants.as_mut().unwrap().normal_y_provenance =
        Some(ShaderCheckProvenance::CommentOrSubstringHeuristic);
    assert_eq!(strict_codes_with_severity(&a2, Severity::Error), vec!["E008"]);

    // Hardcoded `true` sRGB flags fail strict E008!
    let mut a3 = clean_strict_1to1_scene_fixture();
    a3.shader_invariants.as_mut().unwrap().srgb_albedo_provenance = Some(ShaderCheckProvenance::HardcodedConstant);
    a3.shader_invariants.as_mut().unwrap().linear_orm_provenance = Some(ShaderCheckProvenance::HardcodedConstant);
    let res3 = lint_strict_audit(&a3, None);
    assert_eq!(res3.error_count, 1);
    assert_eq!(res3.diagnostics[0].code, "E008");
    assert_eq!(res3.diagnostics[0].offenders.len(), 2);

    // Tangents inferred from size_of::<LiveVertex>() fail strict E008!
    let mut a4 = clean_strict_1to1_scene_fixture();
    a4.meshes[0].tangent_provenance = Some(TangentProvenance::InferredFromStructSize);
    assert_eq!(strict_codes_with_severity(&a4, Severity::Error), vec!["E008"]);
}

// =============================================================================
// E010: Pure-Rust PNG & 8x8 Tile Differential + Baseline Non-Regression Tests
// =============================================================================

#[test]
fn e010_detects_blurry_tile_blown_out_obelisk_and_baseline_regression() {
    let native = make_textured_image(128, 128);

    // 1. Round-trip pure-Rust PNG encode/decode.
    let tmp = std::env::temp_dir().join("ark-render-lint-e010-tests");
    std::fs::create_dir_all(&tmp).unwrap();
    let nat_path = tmp.join("nat.png");
    let vk_path = tmp.join("vk.png");
    let base_path = tmp.join("base.png");
    std::fs::write(&nat_path, native.to_png_bytes().unwrap()).unwrap();

    // 2. Construct a Vulkan image with:
    //    - Tile (2, 1) [32..48, 16..32]: blown-out obelisk emissive (pure white 255,255,255)
    //    - Tile (5, 6) [80..96, 96..112]: blurred shadow/surface (average color of the tile -> HFx ~ 0)
    //    - Tile (6, 2) [96..112, 32..48]: noisy static (high-frequency salt-and-pepper -> HFx >> 1.65)
    let mut vulkan = native.clone();
    for y in 16..32 {
        for x in 32..48 {
            let idx = ((y * 128 + x) * 3) as usize;
            vulkan.rgb[idx] = 255;
            vulkan.rgb[idx + 1] = 255;
            vulkan.rgb[idx + 2] = 255;
        }
    }
    // Smooth blur over [78..98, 94..114] (including 2px margin so tile boundary has no artificial step)
    let mut sum_rgb = [0u64; 3];
    let mut cnt = 0u64;
    for y in 94..114 {
        for x in 78..98 {
            let idx = ((y * 128 + x) * 3) as usize;
            sum_rgb[0] += u64::from(native.rgb[idx]);
            sum_rgb[1] += u64::from(native.rgb[idx + 1]);
            sum_rgb[2] += u64::from(native.rgb[idx + 2]);
            cnt += 1;
        }
    }
    let avg = [
        (sum_rgb[0] / cnt) as u8,
        (sum_rgb[1] / cnt) as u8,
        (sum_rgb[2] / cnt) as u8,
    ];
    for y in 94..114 {
        for x in 78..98 {
            let idx = ((y * 128 + x) * 3) as usize;
            vulkan.rgb[idx] = avg[0];
            vulkan.rgb[idx + 1] = avg[1];
            vulkan.rgb[idx + 2] = avg[2];
        }
    }
    for y in 32..48 {
        for x in 96..112 {
            let idx = ((y * 128 + x) * 3) as usize;
            let noise = if (x + y) % 2 == 0 { 90i32 } else { -90i32 };
            for c in 0..3 {
                vulkan.rgb[idx + c] = (i32::from(native.rgb[idx + c]) + noise).clamp(0, 255) as u8;
            }
        }
    }
    std::fs::write(&vk_path, vulkan.to_png_bytes().unwrap()).unwrap();
    // Baseline matches native cleanly -> vulkan must trigger baseline_regression!
    std::fs::write(&base_path, native.to_png_bytes().unwrap()).unwrap();

    let p_in = PixelDiffInput::from_paths(&nat_path, &vk_path, Some(&base_path)).unwrap();
    let report = evaluate_pixel_diff(&p_in).unwrap();
    assert_eq!(report.width, 128);
    assert_eq!(report.height, 128);
    assert_eq!(report.tiles.len(), 64);
    assert!(report.failing_tile_count >= 3);

    let obelisk_tile = report.tiles.iter().find(|t| t.col == 2 && t.row == 1).unwrap();
    assert!(obelisk_tile.failed);
    assert!(
        obelisk_tile.metrics.highlight_clip_delta_pct > 90.0,
        "expected highlight blowout in tile(2,1), got {}",
        obelisk_tile.metrics.highlight_clip_delta_pct
    );
    assert!(obelisk_tile
        .failure_reasons
        .iter()
        .any(|r| r.contains("highlight_blowout")));

    let shadow_tile = report.tiles.iter().find(|t| t.col == 5 && t.row == 6).unwrap();
    assert!(shadow_tile.failed);
    assert!(
        shadow_tile.metrics.hf_ratio < 0.25,
        "expected low HFx blur in tile(5,6), got {}",
        shadow_tile.metrics.hf_ratio
    );
    assert!(shadow_tile.failure_reasons.iter().any(|r| r.contains("blurry")));

    let noisy_tile = report.tiles.iter().find(|t| t.col == 6 && t.row == 2).unwrap();
    assert!(noisy_tile.failed);
    assert!(
        noisy_tile.metrics.hf_ratio > 2.0,
        "expected high HFx noise in tile(6,2), got {}",
        noisy_tile.metrics.hf_ratio
    );
    assert!(noisy_tile.failure_reasons.iter().any(|r| r.contains("noisy")));

    let base = report.baseline.as_ref().unwrap();
    assert!(!base.regressions.is_empty());

    let strict = clean_strict_1to1_scene_fixture();
    let res = lint_strict_audit(&strict, Some(&p_in));
    assert_eq!(res.error_count, 1);
    assert_eq!(res.diagnostics[0].code, "E010");
    let human = format_human_report(&res);
    assert!(human.contains("tile(2, 1) [32..48, 16..32]"));
    assert!(human.contains("tile(6, 2) [96..112, 32..48]"));
    assert!(human.contains("baseline_regression"));

    let _ = std::fs::remove_dir_all(&tmp);
}

// =============================================================================
// Individual Warning Tests (W001–W006) & Catalog Test (16 rules)
// =============================================================================

#[test]
fn w001_through_w006_fire_independently_without_errors() {
    let mut a1 = clean_1to1_scene_fixture();
    a1.meshes[0].decoded_tris = 40_000; // 16.1% of 248,000 -> W001 (not <10% E001)
    assert_eq!(legacy_codes_with_severity(&a1, Severity::Error), Vec::<String>::new());
    assert_eq!(legacy_codes_with_severity(&a1, Severity::Warning), vec!["W001"]);

    let mut a2 = clean_1to1_scene_fixture();
    a2.materials[0].unmapped_params.push("MossBlendPower".to_string());
    assert_eq!(legacy_codes_with_severity(&a2, Severity::Error), Vec::<String>::new());
    assert_eq!(legacy_codes_with_severity(&a2, Severity::Warning), vec!["W002"]);

    let mut a3 = clean_1to1_scene_fixture();
    a3.textures[0].status = TextureAuditStatus::FullRes; // Even if producer lies FullRes, W003 fires!
    a3.textures[0].decoded_dim = [512, 512];
    assert_eq!(legacy_codes_with_severity(&a3, Severity::Error), Vec::<String>::new());
    assert_eq!(legacy_codes_with_severity(&a3, Severity::Warning), vec!["W003"]);

    let mut a4 = clean_1to1_scene_fixture();
    a4.landscape[0].culled_by_proj_ratio = 0.42;
    assert_eq!(legacy_codes_with_severity(&a4, Severity::Error), Vec::<String>::new());
    assert_eq!(legacy_codes_with_severity(&a4, Severity::Warning), vec!["W004"]);

    let mut a5 = clean_1to1_scene_fixture();
    a5.scene_lighting.vulkan_uniforms.exposure_ev100 = 0.65;
    assert_eq!(legacy_codes_with_severity(&a5, Severity::Error), Vec::<String>::new());
    assert_eq!(legacy_codes_with_severity(&a5, Severity::Warning), vec!["W005"]);

    let mut a6 = clean_1to1_scene_fixture();
    a6.resolution = [0, 0];
    a6.meshes[0].uses_normal_map = false;
    a6.meshes[0].has_tangents = false;
    assert_eq!(legacy_codes_with_severity(&a6, Severity::Error), Vec::<String>::new());
    assert_eq!(legacy_codes_with_severity(&a6, Severity::Warning), vec!["W006"]);
}

#[test]
fn explain_catalog_covers_all_16_rules() {
    assert_eq!(RULE_CATALOG.len(), 16);
    for code in [
        "E001", "E002", "E003", "E004", "E005", "E006", "E007", "E008", "E009", "E010", "W001", "W002", "W003", "W004",
        "W005", "W006",
    ] {
        let exp = explain_code(code).unwrap_or_else(|| panic!("missing explanation for {code}"));
        assert_eq!(exp.code, code);
        assert!(!exp.fix_checklist.is_empty());
    }
    assert!(explain_code("e009").is_some());
    assert!(explain_code("e010").is_some());
    assert!(explain_code("E999").is_none());
}

// =============================================================================
// UE 5.8.3 Client SDK Offset Verification Tests
// =============================================================================

#[test]
fn ue5_scene_truth_offsets_verified_against_sdk_client_json() {
    assert!(ALL_CLASS_LAYOUTS.len() >= 17);
    assert!(ALL_REFLECTED_FIELDS.len() >= 100);

    let Some(sdk_path) = discover_sdk_client_path(None) else {
        eprintln!("skipping sdk-client.json verification (file not present in CI)");
        return;
    };

    let report = verify_against_sdk_file(&sdk_path).expect("verify_against_sdk_file");
    assert!(
        report.is_clean(),
        "UE 5.8.3 client offset verification failed with {} mismatches:\n{:#?}",
        report.mismatches.len(),
        report.mismatches
    );
    assert_eq!(report.classes_passed, ALL_CLASS_LAYOUTS.len());
    assert_eq!(report.fields_passed, ALL_REFLECTED_FIELDS.len());
    let formatted = format_sdk_verification(&report);
    assert!(formatted.contains("NOT SDK-verified"));
}

#[test]
fn verifier_catches_offset_drift_on_mutated_sdk_json() {
    let fake_sdk = r#"{
        "schema": 1,
        "target": "client",
        "exe_timestamp": "0x8B49AECB",
        "exe_size": "0x0EE81000",
        "ue_version": "5.8.3",
        "types": [
            {
                "name": "DirectionalLightComponent",
                "kind": "class",
                "super": "LightComponent",
                "size": 1304,
                "align": 16,
                "fields": [
                    { "name": "LightSourceAngle", "type": "FloatProperty", "sub": "", "off": 1144, "size": 4, "bit": -1 }
                ]
            }
        ]
    }"#;
    let report = verify_against_sdk_json(fake_sdk, "<synthetic-drift>").unwrap();
    assert!(!report.is_clean());
    assert!(
        report
            .mismatches
            .iter()
            .any(|m| m.symbol.contains("DirectionalLightComponent::LightSourceAngle")),
        "expected LightSourceAngle shift mismatch, got: {:?}",
        report.mismatches
    );
}

// =============================================================================
// End-to-End CLI Tests
// =============================================================================

#[test]
fn cli_check_strict_pixel_diff_and_missing_audit_exit_codes() {
    let bin = env!("CARGO_BIN_EXE_ark-render-lint");
    let tmp = std::env::temp_dir().join("ark-render-lint-cli-tests");
    std::fs::create_dir_all(&tmp).unwrap();

    let ps2_path = tmp.join("phase2e.json");
    let clean_path = tmp.join("clean.json");
    let missing_path = tmp.join("does-not-exist.json");
    let nat_png = tmp.join("nat.png");
    let vk_png = tmp.join("vk.png");

    std::fs::write(
        &ps2_path,
        serde_json::to_string_pretty(&phase_2e_ps2_strict_fixture()).unwrap(),
    )
    .unwrap();
    std::fs::write(
        &clean_path,
        serde_json::to_string_pretty(&clean_strict_1to1_scene_fixture()).unwrap(),
    )
    .unwrap();
    let img = make_textured_image(64, 64);
    std::fs::write(&nat_png, img.to_png_bytes().unwrap()).unwrap();
    std::fs::write(&vk_png, img.to_png_bytes().unwrap()).unwrap();

    // 1. Phase 2E under --strict exits code 1 with E001..E008.
    let out_fail = Command::new(bin)
        .args(["check", ps2_path.to_str().unwrap(), "--strict"])
        .output()
        .expect("run cli check --strict");
    assert_eq!(out_fail.status.code(), Some(1));
    let stdout_fail = String::from_utf8_lossy(&out_fail.stdout);
    assert!(stdout_fail.contains("error[E001]"));
    assert!(stdout_fail.contains("error[E008]"));

    // 2. Clean strict v2 fixture + identical PNGs under --strict exits code 0.
    let out_ok = Command::new(bin)
        .args([
            "check",
            clean_path.to_str().unwrap(),
            "--strict",
            "--native-png",
            nat_png.to_str().unwrap(),
            "--vulkan-png",
            vk_png.to_str().unwrap(),
        ])
        .output()
        .expect("run cli check clean --strict");
    assert_eq!(
        out_ok.status.code(),
        Some(0),
        "clean strict failed:\n{}\n{}",
        String::from_utf8_lossy(&out_ok.stdout),
        String::from_utf8_lossy(&out_ok.stderr)
    );
    let stdout_ok = String::from_utf8_lossy(&out_ok.stdout);
    assert!(stdout_ok.contains("PASS: 0 errors, 0 warnings"));

    // 3. Missing audit + PNGs under --strict emits E009 and exits code 1 (never silent PASS).
    let out_missing = Command::new(bin)
        .args([
            "check",
            missing_path.to_str().unwrap(),
            "--strict",
            "--native-png",
            nat_png.to_str().unwrap(),
            "--vulkan-png",
            vk_png.to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("run cli check missing audit with pngs");
    assert_eq!(out_missing.status.code(), Some(1));
    let parsed_missing: serde_json::Value =
        serde_json::from_slice(&out_missing.stdout).expect("valid JSON on missing audit");
    assert_eq!(parsed_missing["error_count"], 1);
    assert_eq!(parsed_missing["diagnostics"][0]["code"], "E009");
    assert!(parsed_missing["pixel_diff"].is_object());

    // 4. Explain E009 & E010 work.
    for code in ["E009", "E010"] {
        let out_exp = Command::new(bin)
            .args(["explain", code])
            .output()
            .expect("run cli explain");
        assert_eq!(out_exp.status.code(), Some(0));
        assert!(String::from_utf8_lossy(&out_exp.stdout).contains("Fix Checklist:"));
    }

    // 5. Real-shader receipts mode (--real-shader-receipts + identical PNGs) exits 0 under --strict!
    let receipts_path = tmp.join("pass_receipts.json");
    let valid_receipts = RealShaderReceiptsFile {
        schema_version: 1,
        telemetry: RealShaderCutoverTelemetry {
            active: true,
            registered_psos: 6773,
            skipped_mesh_psos: 80,
            cutover_passes: 0,
            shadow_passes: 8,
            native_fallback_passes: 516_451,
            total_vulkan_gpu_ms: 1.42,
            last_error: None,
        },
        imported_resources_active: 0,
        timeline_fence: 16,
        receipts: vec![
            RealShaderPassReceipt {
                frame_index: 300,
                pass_name: "rt_R11G11B10_FLOAT_42".to_string(),
                pass_signature: "rt_R11G11B10_FLOAT_42#0123456789abcdef".to_string(),
                pso_hash: "pso_hdr_1".to_string(),
                spirv_hash: "a".repeat(64),
                e010_receipt_hash: None,
                decision: "ShadowVerify".to_string(),
                fallback_reason: "none".to_string(),
                executed_on_vulkan: true,
                replaced_native: false,
                vulkan_gpu_ms: 0.25,
                acquire_fence_value: 1,
                signal_fence_value: 2,
                imported_resource_count: 0,
            },
            RealShaderPassReceipt {
                frame_index: 300,
                pass_name: "dsv_D32_FLOAT_7".to_string(),
                pass_signature: "dsv_D32_FLOAT_7#fedcba9876543210".to_string(),
                pso_hash: "pso_dsv_1".to_string(),
                spirv_hash: String::new(),
                e010_receipt_hash: None,
                decision: "NativeOnly".to_string(),
                fallback_reason: "pass_policy_native_only".to_string(),
                executed_on_vulkan: false,
                replaced_native: false,
                vulkan_gpu_ms: 0.0,
                acquire_fence_value: 0,
                signal_fence_value: 0,
                imported_resource_count: 0,
            },
        ],
    };
    std::fs::write(&receipts_path, serde_json::to_string_pretty(&valid_receipts).unwrap()).unwrap();

    let out_real_ok = Command::new(bin)
        .args([
            "check",
            "--strict",
            "--real-shader-receipts",
            receipts_path.to_str().unwrap(),
            "--native-png",
            nat_png.to_str().unwrap(),
            "--vulkan-png",
            vk_png.to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("run cli check --real-shader-receipts");
    assert_eq!(
        out_real_ok.status.code(),
        Some(0),
        "expected exit 0 on clean real-shader receipts + identical PNGs, stderr={}",
        String::from_utf8_lossy(&out_real_ok.stderr)
    );
    let parsed_real: serde_json::Value =
        serde_json::from_slice(&out_real_ok.stdout).expect("valid JSON on real-shader check");
    assert_eq!(parsed_real["error_count"], 0);
    assert!(parsed_real["pixel_diff"].is_object());

    // 6. Real-shader receipts with fatal last_error, invalid spirv_hash, or missing file must fail E009.
    let mut bad_receipts = valid_receipts.clone();
    bad_receipts.telemetry.last_error = Some("ABI mismatch".to_string());
    let bad_res = lint_real_shader_receipts(&bad_receipts, "bad-real", None);
    assert!(bad_res.has_errors());
    assert_eq!(bad_res.diagnostics[0].code, "E009");

    let mut fake_vk = valid_receipts;
    fake_vk.receipts[0].spirv_hash = "short".to_string();
    let fake_vk_res = lint_real_shader_receipts(&fake_vk, "fake-vk", None);
    assert!(fake_vk_res.has_errors());
    assert_eq!(fake_vk_res.diagnostics[0].code, "E009");

    let missing_real_res = lint_missing_real_shader_receipts("C:/missing/pass_receipts.json", "miss", None);
    assert!(missing_real_res.has_errors());
    assert_eq!(missing_real_res.diagnostics[0].code, "E009");

    let _ = std::fs::remove_dir_all(&tmp);
}

// =============================================================================
// Stage 3F.2 Adversarial hardening: NaN / Inf / empty / impossible-count bypasses
// (every numeric gate must fail closed; identical inputs must still PASS)
// =============================================================================

fn solid_image(w: u32, h: u32, v: u8) -> RgbImage {
    RgbImage::from_rgb(w, h, vec![v; (w as usize) * (h as usize) * 3]).unwrap()
}

fn pixel_input(native: RgbImage, vulkan: RgbImage) -> PixelDiffInput {
    PixelDiffInput {
        native_path: "nat.png".to_string(),
        vulkan_path: "vk.png".to_string(),
        native,
        vulkan,
        baseline: None,
        thresholds: PixelDiffThresholds::default(),
    }
}

#[test]
fn e010_rejects_zero_size_truncated_and_mismatched_images_without_panicking() {
    // Hand-built 0x0 (pub fields bypass from_rgb): previously scored as a
    // perfect match (empty region => delta 0, SSIM 1.0). Must Err, not PASS.
    let zero = RgbImage {
        width: 0,
        height: 0,
        rgb: Vec::new(),
    };
    let err = evaluate_pixel_diff(&pixel_input(zero.clone(), zero)).unwrap_err();
    assert!(err.contains("zero"), "zero-size must fail closed: {err}");

    // Truncated buffer (pub fields): previously panicked indexing img.rgb.
    let truncated = RgbImage {
        width: 4,
        height: 4,
        rgb: vec![0u8; 10],
    };
    let err = evaluate_pixel_diff(&pixel_input(truncated, solid_image(4, 4, 0))).unwrap_err();
    assert!(err.contains("does not match"), "truncated buffer must Err: {err}");

    // Dimension mismatch (including baseline) must Err, never compare.
    let err = evaluate_pixel_diff(&pixel_input(solid_image(8, 8, 0), solid_image(16, 16, 0))).unwrap_err();
    assert!(err.contains("dimension mismatch"), "{err}");
    let mut with_bad_baseline = pixel_input(solid_image(16, 16, 7), solid_image(16, 16, 7));
    with_bad_baseline.baseline = Some(("base.png".to_string(), solid_image(8, 8, 7)));
    let err = evaluate_pixel_diff(&with_bad_baseline).unwrap_err();
    assert!(err.contains("baseline PNG dimension mismatch"), "{err}");
}

#[test]
fn e010_rejects_non_finite_thresholds_instead_of_silently_passing() {
    // NaN threshold: `metric > NaN` is always false => unconditional PASS.
    // +Inf minimum SSIM bound: `ssim < Inf` is always true (always FAIL) —
    // either way a non-finite gate config is malformed and must Err.
    for mutate in [
        (|t: &mut PixelDiffThresholds| t.max_frame_delta_e_mean = f64::NAN) as fn(&mut _),
        (|t: &mut PixelDiffThresholds| t.min_frame_ssim = f64::INFINITY),
        (|t: &mut PixelDiffThresholds| t.max_tile_hf_ratio = f64::NEG_INFINITY),
        (|t: &mut PixelDiffThresholds| t.min_tile_ssim = f64::NAN),
    ] {
        let mut input = pixel_input(make_textured_image(32, 32), make_textured_image(32, 32));
        mutate(&mut input.thresholds);
        // Identical images: with finite thresholds this PASSES, proving the
        // Err below comes from the threshold gate, not image divergence.
        let err = evaluate_pixel_diff(&input).unwrap_err();
        assert!(err.contains("non-finite E010 threshold"), "{err}");
    }
}

#[test]
fn e010_identical_tiny_images_pass_with_finite_metrics() {
    // Sub-8x8 regions exercise the SSIM fallback and empty-tile skipping.
    for (w, h) in [(1u32, 1u32), (4, 4), (7, 7), (8, 8), (3, 5)] {
        let img = make_textured_image(w, h);
        let report = evaluate_pixel_diff(&pixel_input(img.clone(), img)).unwrap();
        assert!(
            !report.has_failures(),
            "{w}x{h} identical must PASS: {:?}",
            report.whole_frame
        );
        let m = &report.whole_frame;
        assert_eq!(m.delta_e_mean, 0.0, "{w}x{h}");
        assert_eq!(m.ssim, 1.0, "{w}x{h}");
        for v in [
            m.delta_e_mean,
            m.delta_e_p95,
            m.delta_e_max,
            m.ssim,
            m.luma_hist_jsd,
            m.chroma_hist_jsd,
            m.hf_ratio,
            m.hf_native,
            m.hf_vulkan,
            m.luma_mean_delta,
            m.highlight_clip_delta_pct,
        ] {
            assert!(v.is_finite(), "{w}x{h} metric must be finite, got {v}");
        }
        assert!(report
            .tiles
            .iter()
            .all(|t| t.metrics.ssim.is_finite() && t.metrics.hf_ratio.is_finite()));
    }
}

#[test]
fn e010_inverted_and_solid_color_shift_always_fail() {
    // All-black vs all-white: maximal luma/chroma divergence.
    let report = evaluate_pixel_diff(&pixel_input(solid_image(64, 64, 0), solid_image(64, 64, 255))).unwrap();
    assert!(report.has_failures(), "black vs white must fail E010");
    assert!(
        report.whole_frame.delta_e_mean > 50.0,
        "deltaE={}",
        report.whole_frame.delta_e_mean
    );
    assert!(report.whole_frame.ssim < 0.5, "ssim={}", report.whole_frame.ssim);

    // Photometric inversion of a textured frame.
    let native = make_textured_image(64, 64);
    let mut inverted = native.clone();
    for b in &mut inverted.rgb {
        *b = 255 - *b;
    }
    let report = evaluate_pixel_diff(&pixel_input(native, inverted)).unwrap();
    assert!(report.has_failures(), "inverted image must fail E010");
    assert!(report.whole_frame.delta_e_mean.is_finite() && report.whole_frame.hf_ratio.is_finite());
}

#[test]
fn e010_metrics_are_monotonic_identical_zero_shifted_positive() {
    let native = make_textured_image(64, 64);
    let identical = evaluate_pixel_diff(&pixel_input(native.clone(), native.clone())).unwrap();
    assert_eq!(identical.whole_frame.delta_e_mean, 0.0);
    assert_eq!(identical.whole_frame.hf_ratio, 1.0);

    let mut shifted = native.clone();
    for b in &mut shifted.rgb {
        *b = b.saturating_add(30);
    }
    let shifted_r = evaluate_pixel_diff(&pixel_input(native.clone(), shifted)).unwrap();
    assert!(shifted_r.whole_frame.delta_e_mean > 0.0, "shift must raise deltaE");

    let mut inverted = native.clone();
    for b in &mut inverted.rgb {
        *b = 255 - *b;
    }
    let inverted_r = evaluate_pixel_diff(&pixel_input(native, inverted)).unwrap();
    assert!(
        inverted_r.whole_frame.delta_e_mean > shifted_r.whole_frame.delta_e_mean,
        "inversion ({}) must diverge more than small shift ({})",
        inverted_r.whole_frame.delta_e_mean,
        shifted_r.whole_frame.delta_e_mean
    );
}

#[test]
fn e006_nan_sun_dir_sun_color_cloud_and_exposure_fail_closed() {
    // NaN sun_dir: angle was NaN and the drift entry was silently skipped.
    let mut a1 = clean_strict_1to1_scene_fixture();
    a1.scene_lighting.as_mut().unwrap().ue_truth.sun_dir[0] = f32::NAN;
    assert!(
        strict_codes_with_severity(&a1, Severity::Error).contains(&"E006".to_string()),
        "NaN sun_dir must fail E006"
    );

    // NaN sun_color channel: f64::max(NaN, x) == x masked it when others matched.
    let mut a2 = clean_strict_1to1_scene_fixture();
    a2.scene_lighting.as_mut().unwrap().vulkan_uniforms.sun_color = [f32::NAN, 0.94, 0.84];
    assert!(
        strict_codes_with_severity(&a2, Severity::Error).contains(&"E006".to_string()),
        "NaN sun_color must fail E006"
    );

    // NaN cloud extent / exposure: (NaN - x).abs() ratio NaN > 1.0 is false.
    let mut a3 = clean_strict_1to1_scene_fixture();
    a3.scene_lighting.as_mut().unwrap().vulkan_uniforms.cloud_bottom_km = f32::NAN;
    assert!(
        strict_codes_with_severity(&a3, Severity::Error).contains(&"E006".to_string()),
        "NaN cloud_bottom_km must fail E006"
    );

    let mut a4 = clean_strict_1to1_scene_fixture();
    a4.scene_lighting.as_mut().unwrap().vulkan_uniforms.exposure_ev100 = f32::INFINITY;
    assert!(
        strict_codes_with_severity(&a4, Severity::Error).contains(&"E006".to_string()),
        "Inf exposure_ev100 must fail E006"
    );
}

#[test]
fn e005_drawn_overshoot_above_ue_ground_truth_fails_closed() {
    // drawn > UE pool is impossible evidence; saturating_sub masked it as
    // "0 dropped" and E005 passed. Must now fail.
    let mut a = clean_strict_1to1_scene_fixture();
    a.landscape[0].drawn_clutter_instances = a.landscape[0].ue_foliage_instances + 1_000;
    assert_eq!(strict_codes_with_severity(&a, Severity::Error), vec!["E005"]);
}

#[test]
fn e001_impossible_page_and_triangle_counts_fail_closed() {
    // More streamable pages decoded than exist in the Nanite resource.
    let mut a1 = clean_strict_1to1_scene_fixture();
    a1.meshes[0].nanite_streamable_pages_decoded = Some(99);
    a1.meshes[0].nanite_total_streamable_pages = Some(12);
    assert_eq!(strict_codes_with_severity(&a1, Severity::Error), vec!["E001"]);

    // More triangles decoded than the Nanite input contains.
    let mut a2 = clean_strict_1to1_scene_fixture();
    a2.meshes[0].decoded_tris = a2.meshes[0].nanite_input_tris + 1;
    assert_eq!(strict_codes_with_severity(&a2, Severity::Error), vec!["E001"]);

    // Hostile u64::MAX counts: no debug overflow panic in W001's *2 or
    // E005-style multiplications; decoded > input fails E001 cleanly.
    let mut a3 = clean_strict_1to1_scene_fixture();
    a3.meshes[0].decoded_tris = u64::MAX;
    assert_eq!(strict_codes_with_severity(&a3, Severity::Error), vec!["E001"]);
}

#[test]
fn e009_real_receipts_nan_total_gpu_ms_fails_closed() {
    let valid = RealShaderReceiptsFile {
        schema_version: 1,
        telemetry: RealShaderCutoverTelemetry {
            active: true,
            registered_psos: 10,
            skipped_mesh_psos: 0,
            cutover_passes: 1,
            shadow_passes: 0,
            native_fallback_passes: 0,
            total_vulkan_gpu_ms: 1.0,
            last_error: None,
        },
        imported_resources_active: 0,
        timeline_fence: 1,
        receipts: vec![RealShaderPassReceipt {
            frame_index: 1,
            pass_name: "p".to_string(),
            pass_signature: "s".to_string(),
            pso_hash: "h".to_string(),
            spirv_hash: "a".repeat(64),
            e010_receipt_hash: None,
            decision: "ShadowVerify".to_string(),
            fallback_reason: "none".to_string(),
            executed_on_vulkan: true,
            replaced_native: false,
            vulkan_gpu_ms: 0.5,
            acquire_fence_value: 1,
            signal_fence_value: 2,
            imported_resource_count: 0,
        }],
    };
    assert!(!lint_real_shader_receipts(&valid, "ok", None).has_errors());

    let mut nan_total = valid.clone();
    nan_total.telemetry.total_vulkan_gpu_ms = f64::NAN;
    let res = lint_real_shader_receipts(&nan_total, "nan", None);
    assert!(res.has_errors(), "NaN total_vulkan_gpu_ms must fail E009");
    assert_eq!(res.diagnostics[0].code, "E009");

    let mut neg_total = valid;
    neg_total.telemetry.total_vulkan_gpu_ms = -1.0;
    assert!(lint_real_shader_receipts(&neg_total, "neg", None).has_errors());
}

#[test]
fn w004_nan_or_negative_cull_ratio_warns_instead_of_passing() {
    // NaN > 0.35 is false: previously a silent PASS with no warning at all.
    let mut a1 = clean_strict_1to1_scene_fixture();
    a1.landscape[0].culled_by_proj_ratio = f32::NAN;
    assert_eq!(strict_codes_with_severity(&a1, Severity::Error), Vec::<String>::new());
    assert_eq!(strict_codes_with_severity(&a1, Severity::Warning), vec!["W004"]);

    // Negative ratio is outside the producer's [0,1] contract: warn, don't pass.
    let mut a2 = clean_strict_1to1_scene_fixture();
    a2.landscape[1].culled_by_proj_ratio = -0.5;
    assert_eq!(strict_codes_with_severity(&a2, Severity::Warning), vec!["W004"]);
}

#[test]
fn non_finite_lighting_cannot_round_trip_through_json_into_a_pass() {
    // In-memory NaN serializes to JSON null; strict re-parse must reject the
    // payload outright rather than resurrecting it as a passing audit.
    let mut audit = clean_1to1_scene_fixture();
    audit.scene_lighting.vulkan_uniforms.sun_intensity = f32::NAN;
    let raw = serde_json::to_string(&audit).unwrap();
    assert!(StrictParityAudit::from_json_str(&raw).is_err());
    assert!(RenderParityAudit::from_json_str(&raw).is_err());
}
