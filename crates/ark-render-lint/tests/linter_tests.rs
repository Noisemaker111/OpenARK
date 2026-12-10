#![forbid(unsafe_code)]

use ark_render_lint::audit::{
    ChannelStatus, MeshGeometrySource, NormalYConvention, RenderParityAudit, SlateRtMode,
    TextureAuditStatus, WeightmapSource,
};
use ark_render_lint::fixtures::{clean_1to1_scene_fixture, phase_2e_ps2_scene_fixture};
use ark_render_lint::report::{format_human_report, format_json_report};
use ark_render_lint::rules::{explain_code, lint_audit, Severity, RULE_CATALOG};
use ark_render_lint::ue5_scene_truth::{
    discover_sdk_client_path, verify_against_sdk_file, verify_against_sdk_json, ALL_CLASS_LAYOUTS,
    ALL_REFLECTED_FIELDS,
};
use std::process::Command;

fn codes_with_severity(audit: &RenderParityAudit, sev: Severity) -> Vec<String> {
    lint_audit(audit)
        .diagnostics
        .into_iter()
        .filter(|d| d.severity == sev)
        .map(|d| d.code)
        .collect()
}

// =============================================================================
// Fixture & Round-Trip Tests
// =============================================================================

#[test]
fn clean_fixture_has_zero_errors_and_zero_warnings() {
    let audit = clean_1to1_scene_fixture();
    let result = lint_audit(&audit);
    assert_eq!(result.error_count, 0, "unexpected errors: {:?}", result.diagnostics);
    assert_eq!(result.warning_count, 0, "unexpected warnings: {:?}", result.diagnostics);
    assert!(result.pillar_summary.iter().all(|p| p.status == "PASS"));

    let json = serde_json::to_string_pretty(&audit).expect("serialize clean fixture");
    let parsed = RenderParityAudit::from_json_str(&json).expect("deserialize clean fixture");
    assert_eq!(parsed, audit);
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

    // Diagnostics within the same severity must be sorted by descending impact_score.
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
}

// =============================================================================
// Individual Rule Tests (E001–E008)
// =============================================================================

#[test]
fn e001_detects_nanite_root_only_and_lod0_fallback() {
    let mut audit = clean_1to1_scene_fixture();
    audit.meshes[0].source = MeshGeometrySource::NaniteRootOnly;
    audit.meshes[0].decoded_tris = 1_200;
    audit.meshes[0].fallback_reason = Some("leaf stream pages missing".to_string());

    let errs = codes_with_severity(&audit, Severity::Error);
    assert_eq!(errs, vec!["E001"]);
}

#[test]
fn e002_detects_material_channel_fallback_and_opacity_loss() {
    let mut audit = clean_1to1_scene_fixture();
    audit.materials[1].subsurface_status = ChannelStatus::Missing;
    audit.materials[1].opacity_status = ChannelStatus::FallbackConstant;

    let errs = codes_with_severity(&audit, Severity::Error);
    assert_eq!(errs, vec!["E002"]);
}

#[test]
fn e003_detects_mip_degradation_and_bc5_srgb_bug() {
    let mut audit = clean_1to1_scene_fixture();
    audit.textures[0].status = TextureAuditStatus::MipDegraded;
    audit.textures[0].decoded_dim = [128, 128];
    audit.textures[1].is_srgb_gpu = true; // BC5 normal map marked sRGB

    let res = lint_audit(&audit);
    assert_eq!(res.error_count, 1);
    assert_eq!(res.diagnostics[0].code, "E003");
    assert_eq!(res.diagnostics[0].offenders.len(), 2);
}

#[test]
fn e004_detects_synthetic_weightmap_and_missing_layer_textures() {
    let mut audit = clean_1to1_scene_fixture();
    audit.landscape[0].weightmap_source = WeightmapSource::SyntheticSlopeFallback;
    audit.landscape[1].missing_layer_textures.push("T_Cliff_N".to_string());

    let res = lint_audit(&audit);
    assert_eq!(res.error_count, 1);
    assert_eq!(res.diagnostics[0].code, "E004");
    assert_eq!(res.diagnostics[0].offenders.len(), 2);
}

#[test]
fn e005_detects_clutter_drop_over_10_percent() {
    let mut audit = clean_1to1_scene_fixture();
    audit.landscape[0].drawn_clutter_instances = 10_000; // out of 28,400

    let errs = codes_with_severity(&audit, Severity::Error);
    assert_eq!(errs, vec!["E005"]);
}

#[test]
fn e006_detects_lighting_atmosphere_cloud_fog_exposure_water_drift() {
    let mut audit = clean_1to1_scene_fixture();
    audit.scene_lighting.vulkan_uniforms.sun_intensity = 5.0;
    audit.scene_lighting.vulkan_uniforms.cloud_bottom_km = 0.0;
    audit.scene_lighting.vulkan_uniforms.exposure_ev100 = -0.8;
    audit.scene_lighting.vulkan_uniforms.water_level_z = -14400.0;

    let res = lint_audit(&audit);
    assert_eq!(res.error_count, 1);
    assert_eq!(res.diagnostics[0].code, "E006");
    assert_eq!(res.diagnostics[0].offenders.len(), 4);
}

#[test]
fn e007_detects_slate_r10g10b10a2_fallback_and_zero_draws() {
    let mut audit = clean_1to1_scene_fixture();
    audit.cutover.slate_format = "R10G10B10A2_UNORM".to_string();
    audit.cutover.slate_rt_mode = SlateRtMode::BackbufferCopyFallback;
    audit.cutover.slate_draws_redirected = 0;

    let res = lint_audit(&audit);
    assert_eq!(res.error_count, 1);
    assert_eq!(res.diagnostics[0].code, "E007");
    assert_eq!(res.diagnostics[0].offenders.len(), 3);
}

#[test]
fn e008_detects_normal_y_tangents_srgb_skinning_and_nan() {
    let mut audit = clean_1to1_scene_fixture();
    audit.shader_invariants.normal_y_convention = NormalYConvention::OpenGLPlusY;
    audit.shader_invariants.srgb_albedo_decoded_linear = false;
    audit.shader_invariants.nan_uniform_count = 2;
    audit.shader_invariants.unskinned_skeletal_draws = 5;
    audit.meshes[0].has_tangents = false;

    let res = lint_audit(&audit);
    assert_eq!(res.error_count, 1);
    assert_eq!(res.diagnostics[0].code, "E008");
    assert_eq!(res.diagnostics[0].offenders.len(), 5);
}

// =============================================================================
// Individual Warning Tests (W001–W006)
// =============================================================================

#[test]
fn w001_through_w006_fire_independently_without_errors() {
    // W001: Nanite leaf pages decoded <50% input tris
    let mut a1 = clean_1to1_scene_fixture();
    a1.meshes[0].decoded_tris = 40_000; // < 50% of 248,000
    assert_eq!(codes_with_severity(&a1, Severity::Error), Vec::<String>::new());
    assert_eq!(codes_with_severity(&a1, Severity::Warning), vec!["W001"]);

    // W002: Clean mapped material with unmapped secondary params
    let mut a2 = clean_1to1_scene_fixture();
    a2.materials[0].unmapped_params.push("MossBlendPower".to_string());
    assert_eq!(codes_with_severity(&a2, Severity::Error), Vec::<String>::new());
    assert_eq!(codes_with_severity(&a2, Severity::Warning), vec!["W002"]);

    // W003: Mild mip cap (>=256px but < source_dim)
    let mut a3 = clean_1to1_scene_fixture();
    a3.textures[0].status = TextureAuditStatus::MipDegraded;
    a3.textures[0].decoded_dim = [512, 512];
    assert_eq!(codes_with_severity(&a3, Severity::Error), Vec::<String>::new());
    assert_eq!(codes_with_severity(&a3, Severity::Warning), vec!["W003"]);

    // W004: High projection cull ratio > 35%
    let mut a4 = clean_1to1_scene_fixture();
    a4.landscape[0].culled_by_proj_ratio = 0.42;
    assert_eq!(codes_with_severity(&a4, Severity::Error), Vec::<String>::new());
    assert_eq!(codes_with_severity(&a4, Severity::Warning), vec!["W004"]);

    // W005: Lighting minor drift (between 50% and 100% of E006 tolerance)
    let mut a5 = clean_1to1_scene_fixture();
    a5.scene_lighting.vulkan_uniforms.exposure_ev100 = 0.65; // delta 0.20 EV (80% of 0.25 limit)
    assert_eq!(codes_with_severity(&a5, Severity::Error), Vec::<String>::new());
    assert_eq!(codes_with_severity(&a5, Severity::Warning), vec!["W005"]);

    // W006: Unset capture resolution or non-normal-mapped mesh missing tangents
    let mut a6 = clean_1to1_scene_fixture();
    a6.resolution = [0, 0];
    a6.meshes[0].uses_normal_map = false;
    a6.meshes[0].has_tangents = false;
    assert_eq!(codes_with_severity(&a6, Severity::Error), Vec::<String>::new());
    assert_eq!(codes_with_severity(&a6, Severity::Warning), vec!["W006"]);
}

#[test]
fn explain_catalog_covers_all_14_rules() {
    assert_eq!(RULE_CATALOG.len(), 14);
    for code in [
        "E001", "E002", "E003", "E004", "E005", "E006", "E007", "E008", "W001", "W002", "W003",
        "W004", "W005", "W006",
    ] {
        let exp = explain_code(code).unwrap_or_else(|| panic!("missing explanation for {code}"));
        assert_eq!(exp.code, code);
        assert!(!exp.fix_checklist.is_empty());
    }
    assert!(explain_code("e006").is_some());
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
        // Gracefully skip in environments without the untracked 25 MiB sdk-client.json dump.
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
fn cli_check_strict_and_clean_exit_codes() {
    let bin = env!("CARGO_BIN_EXE_ark-render-lint");
    let tmp = std::env::temp_dir().join("ark-render-lint-cli-tests");
    std::fs::create_dir_all(&tmp).unwrap();

    let ps2_path = tmp.join("phase2e.json");
    let clean_path = tmp.join("clean.json");
    std::fs::write(
        &ps2_path,
        serde_json::to_string_pretty(&phase_2e_ps2_scene_fixture()).unwrap(),
    )
    .unwrap();
    std::fs::write(
        &clean_path,
        serde_json::to_string_pretty(&clean_1to1_scene_fixture()).unwrap(),
    )
    .unwrap();

    // 1. Phase 2E under --strict must exit with code 1 and report all E001..E008.
    let out_fail = Command::new(bin)
        .args(["check", ps2_path.to_str().unwrap(), "--strict"])
        .output()
        .expect("run cli check --strict");
    assert_eq!(out_fail.status.code(), Some(1));
    let stdout_fail = String::from_utf8_lossy(&out_fail.stdout);
    assert!(stdout_fail.contains("error[E001]"));
    assert!(stdout_fail.contains("error[E008]"));
    assert!(stdout_fail.contains("FAIL: 8 error(s)"));

    // 2. Phase 2E with --json outputs parseable JSON.
    let out_json = Command::new(bin)
        .args(["check", ps2_path.to_str().unwrap(), "--json"])
        .output()
        .expect("run cli check --json");
    assert_eq!(out_json.status.code(), Some(0));
    let parsed: serde_json::Value =
        serde_json::from_slice(&out_json.stdout).expect("valid JSON output");
    assert_eq!(parsed["error_count"], 8);

    // 3. Clean fixture under --strict exits with code 0.
    let out_ok = Command::new(bin)
        .args(["check", clean_path.to_str().unwrap(), "--strict"])
        .output()
        .expect("run cli check clean --strict");
    assert_eq!(out_ok.status.code(), Some(0));
    let stdout_ok = String::from_utf8_lossy(&out_ok.stdout);
    assert!(stdout_ok.contains("PASS: 0 errors, 0 warnings"));

    // 4. Explain subcommand prints root cause and checklist.
    let out_exp = Command::new(bin)
        .args(["explain", "E006"])
        .output()
        .expect("run cli explain E006");
    assert_eq!(out_exp.status.code(), Some(0));
    let stdout_exp = String::from_utf8_lossy(&out_exp.stdout);
    assert!(stdout_exp.contains("UE 5.8.3 Root Cause:"));
    assert!(stdout_exp.contains("Fix Checklist:"));

    // 5. verify-offsets succeeds locally when sdk-client.json is available.
    if let Some(sdk_path) = discover_sdk_client_path(None) {
        let out_ver = Command::new(bin)
            .args(["verify-offsets", "--sdk", sdk_path.to_str().unwrap()])
            .output()
            .expect("run cli verify-offsets");
        assert_eq!(
            out_ver.status.code(),
            Some(0),
            "verify-offsets failed:\n{}\n{}",
            String::from_utf8_lossy(&out_ver.stdout),
            String::from_utf8_lossy(&out_ver.stderr)
        );
        assert!(String::from_utf8_lossy(&out_ver.stdout).contains("PASS:"));
    }

    let _ = std::fs::remove_dir_all(&tmp);
}
