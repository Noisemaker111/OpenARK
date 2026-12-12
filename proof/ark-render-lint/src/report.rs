//! `rustc`-style terminal report formatting and structured JSON rendering.

use crate::rules::{LintResult, RuleExplanation};
use crate::ue5_scene_truth::SdkVerificationReport;
use std::fmt::Write as _;

/// Maximum number of top offending items printed per diagnostic in human-readable output.
const MAX_OFFENDERS_SHOWN: usize = 5;

/// Default number of ranked diagnostics shown in the `Fix these:` action plan.
pub const DEFAULT_ACTION_PLAN_ITEMS: usize = 5;

/// Truncate `text` to at most `max_chars` characters (char-boundary safe), adding `…` when cut.
fn excerpt(text: &str, max_chars: usize) -> String {
    let one_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() <= max_chars {
        return one_line;
    }
    let cut: String = one_line.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{cut}…")
}

/// Concrete `file :: fn -> mechanical fix` target for one diagnostic, derived from its rule
/// code and top-offender detail. Paths are the real current untangled domain modules.
fn action_target(diag: &crate::rules::Diagnostic) -> String {
    let top = diag.offenders.first();
    let name = top.map_or("<top offender>", |o| o.name.as_str());
    let detail = top.map_or("", |o| o.detail.as_str());
    let hay = format!("{name} {detail} {}", diag.title).to_lowercase();
    let short = excerpt(detail, 90);
    let ctx = if short.is_empty() {
        name.to_string()
    } else {
        format!("{name} ({short})")
    };
    match diag.code.as_str() {
        "E001" => format!(
            "`asa-render/crates/ark-ue-bridge/src/live_mesh/nanite/budgeted.rs :: decode_static_mesh_nanite_budgeted_diag` -> inspect exact `fallback_reason` on {ctx}; remove the rejecting page/budget gate (see `asa-render/crates/ark-ue-bridge/src/live_mesh/nanite/selection.rs :: select_best_error_tier_within_budget` and `asa-render/crates/ark-renderer-host/src/live/cache_mesh/decode.rs :: decode_nanite_within_budget_diag`)"
        ),
        "W001" => format!(
            "`asa-render/crates/ark-ue-bridge/src/live_mesh/nanite/selection.rs :: select_best_error_tier_within_budget` -> raise the error tier / tri budget for {ctx} so decoded tris reach the authored Nanite input (also check `asa-render/crates/ark-renderer-host/src/live/cache_mesh/decode.rs :: decode_nanite_within_budget_diag`)"
        ),
        "E002" => format!(
            "`asa-render/crates/ark-renderer-host/src/live/cache_tex/decode.rs :: ensure_material_with_fallback` -> bind the real SRV/shader resources for {ctx} instead of the fallback/neutral view, and record VerifiedDrawBindings provenance (channel mapping in `asa-render/crates/ark-renderer-host/src/live/cache_tex/shading.rs`)"
        ),
        "W002" => format!(
            "`asa-render/crates/ark-ue-bridge/src/live_mesh/material_vt.rs :: score_albedo_candidate` -> map the unmapped material parameter on {ctx} to its real texture/constant instead of dropping it"
        ),
        "E003" => {
            if hay.contains("srgb") || hay.contains("bc5") || hay.contains("normal") {
                format!(
                    "`asa-render/crates/ark-ue-bridge/src/live_mesh/material_vt/scoring.rs :: score_normal_candidate` -> fix sRGB/BC5 handling for {ctx}: upload normal/ORM as linear (never sRGB) and read authored dims from the VT/UTexture2D header (see `asa-render/crates/ark-renderer-host/src/live/cache_tex/decode.rs :: uploaded_tex_meta_map`)"
                )
            } else {
                format!(
                    "`asa-render/crates/ark-renderer-host/src/live/cache_tex/decode.rs :: uploaded_tex_meta_map` -> decode {ctx} at its authored source dimensions (no 1x1/neutral fallback, no mip collapse); recover VT pages via `asa-render/crates/ark-renderer-host/src/live/cache_tex/recover.rs :: detect_recovery_orm_layout`"
                )
            }
        }
        "W003" => format!(
            "`asa-render/crates/ark-renderer-host/src/live/cache_tex/decode.rs :: uploaded_tex_meta_map` -> raise the mip floor for {ctx} so decoded dims stay within the mild-cap ratio of authored dims"
        ),
        "E004" => format!(
            "`asa-render/crates/ark-ue-bridge/src/live_mesh/landscape/weightmap.rs :: sample_weights_bilinear` -> replace the synthetic/fallback weightmap for {ctx} with the real per-layer weights and bind every layer texture (never a single-layer stand-in)"
        ),
        "W004" => format!(
            "`asa-render/crates/ark-ue-bridge/src/live_mesh/landscape/weightmap.rs :: sample_kind_weight` -> fix the projection/cull sample for {ctx} so terrain layers are not culled or mis-projected at tile edges"
        ),
        "E005" => format!(
            "`asa-render/crates/ark-ue-bridge/src/live_mesh/landscape/clutter.rs :: generate_landscape_clutter` -> inspect why spawn tile returns 0 instances for {ctx} and remove the rejecting height/weight gate (host upload: `asa-render/crates/ark-renderer-host/src/live/cache_mesh/decode.rs :: extract_landscape_weightmap_and_clutter`)"
        ),
        "E006" => format!(
            "`asa-render/crates/ark-ue-bridge/src/live_scene.rs :: classify` -> fix the missing/wrong lighting presence flag for {ctx} (sun/sky/fog/water level), then match vanilla in `asa-render/crates/ark-vk-renderer/src/live.wgsl :: eval_ibl_ambient`"
        ),
        "W005" => format!(
            "`asa-render/crates/ark-ue-bridge/src/live_scene.rs :: classify` -> correct the minor lighting drift on {ctx} (intensity/temperature/water level) before it grows into E006"
        ),
        "E007" => format!(
            "`asa-render/client/crates/asa-client-prof/src/cutover.rs :: build_live_cutover_audit_pod` -> emit the same-frame Slate composition receipt for {ctx} instead of the R8G8B8A8_UNORM fallback (arm via `asa-render/crates/ark-swapchain-interop/src/present_hook.rs :: set_slate_ready`)"
        ),
        "E008" => {
            if hay.contains("tangent") || hay.contains("normal") {
                format!(
                    "`asa-render/crates/ark-material-bridge/src/universal_pbr.wgsl :: decode_tangent_normal` -> fix tangent/normal decoding for {ctx} (BC5 linear, UE5 Y convention) and mirror it in `asa-render/crates/ark-vk-renderer/src/live.wgsl :: eval_pbr`"
                )
            } else {
                format!(
                    "`asa-render/crates/ark-vk-renderer/src/live.wgsl :: eval_pbr` -> fix the shader/geometry invariant on {ctx} (verified sRGB decode, tangents, no NaN) and mirror material params in `asa-render/crates/ark-material-bridge/src/universal_pbr.wgsl :: mat_has_flag`"
                )
            }
        }
        "E009" => format!(
            "`asa-render/crates/ark-renderer-host/src/live/audit.rs :: build_parity_audit_with_reader` -> emit the missing audit section for {ctx} in parity-audit.json, or mark it EvidenceStatus::ProvenAbsent with a non-empty reason (never an empty/omitted PASS)"
        ),
        "E010" => {
            let lower_detail = format!("{name} {detail}").to_lowercase();
            if lower_detail.contains("cloud") || lower_detail.contains("highlight") || lower_detail.contains("clip") || lower_detail.contains("blowout") {
                format!(
                    "`asa-render/crates/ark-vk-renderer/src/live/volumetric_clouds.wgsl :: march_sun_light` -> reduce sun march / highlight blowout on worst tile {ctx} (fallback: `asa-render/crates/ark-vk-renderer/src/live.wgsl :: aerial_fog_attenuated_emissive`)"
                )
            } else if lower_detail.contains("hfx") || lower_detail.contains("noise") || lower_detail.contains("noisy") || lower_detail.contains(" hf") {
                format!(
                    "`asa-render/crates/ark-vk-renderer/src/live.wgsl :: fs_main` -> smooth normals / add detail for noisy worst tile {ctx} so HFx matches vanilla (terrain equivalent: `fs_terrain`)"
                )
            } else if lower_detail.contains("exposure") || lower_detail.contains("luma") || lower_detail.contains("terrain") || lower_detail.contains("beach") || lower_detail.contains("shadow") {
                format!(
                    "`asa-render/crates/ark-vk-renderer/src/live.wgsl :: fs_terrain` -> raise warm sand-bounce GI in shadows (`warm_lumen_bounce`) so shaded beach luma matches vanilla on worst tile {ctx} (exposure fallback: `eval_post_mapped`)"
                )
            } else if lower_detail.contains("exposure") {
                format!(
                    "`asa-render/crates/ark-vk-renderer/src/live.wgsl :: eval_post_mapped` -> fix exposure/post mapping on worst tile {ctx} so luma matches vanilla"
                )
            } else {
                format!(
                    "`asa-render/crates/ark-vk-renderer/src/live.wgsl :: fs_terrain` -> inspect worst tile {ctx} against vanilla and fix its dominant metric (deltaE/luma/clip) in the owning shader entry point"
                )
            }
        }
        "W006" => format!(
            "`asa-render/crates/ark-ue-bridge/src/live_scene.rs :: classify` -> correct the minor scene/geometry metadata on {ctx} at the source reader instead of papering over it downstream"
        ),
        _ => format!(
            "`asa-render/crates/ark-vk-renderer/src/live.wgsl :: fs_post` -> inspect {ctx} (code {}) in the owning domain module listed by `ark-render-lint explain {}` and fix the root cause there",
            diag.code, diag.code
        ),
    }
}

/// Renders the crisp top-of-report action plan: ranked `Fix these:` symptoms plus the
/// matching `How to do that:` concrete `file :: fn -> fix` steps. Clean reports render
/// `ALL GATES PASS` with no fix block. Pure and deterministic.
#[must_use]
pub fn format_action_plan(report: &LintResult, max_items: usize) -> String {
    if report.error_count == 0 && report.warning_count == 0 {
        return "ALL GATES PASS: 0 errors, 0 warnings\n".to_string();
    }
    if max_items == 0 {
        return String::new();
    }
    let mut ranked: Vec<&crate::rules::Diagnostic> = report.diagnostics.iter().collect();
    ranked.sort_by(|a, b| {
        a.severity
            .cmp(&b.severity)
            .then_with(|| {
                b.impact_score
                    .partial_cmp(&a.impact_score)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| a.code.cmp(&b.code))
    });
    ranked.truncate(max_items);
    if ranked.is_empty() {
        return "ALL GATES PASS: 0 errors, 0 warnings\n".to_string();
    }
    let mut out = String::from("Fix these:\n");
    for (idx, diag) in ranked.iter().enumerate() {
        let top_name = diag.offenders.first().map_or("", |o| o.name.as_str());
        let offender_suffix = if top_name.is_empty() {
            String::new()
        } else {
            format!(" — top offender: {top_name}")
        };
        let _ = writeln!(
            out,
            "{}. [{}] {}{}",
            idx + 1,
            diag.code,
            excerpt(&diag.title, 180),
            offender_suffix
        );
    }
    let _ = writeln!(out);
    let _ = writeln!(out, "How to do that:");
    for (idx, diag) in ranked.iter().enumerate() {
        let _ = writeln!(out, "{}. {}", idx + 1, action_target(diag));
    }
    out
}

/// Renders a `LintResult` in grouped `rustc`-style diagnostics plus a concise pillar summary table.
#[must_use]
pub fn format_human_report(result: &LintResult) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "ark-render-lint: capture={} map={} engine=\"{}\" frame={}",
        if result.capture_id.is_empty() {
            "<unnamed>"
        } else {
            &result.capture_id
        },
        if result.map_name.is_empty() {
            "<unknown>"
        } else {
            &result.map_name
        },
        result.engine_version,
        result.frame_index
    );
    let _ = writeln!(out);

    // Crisp action plan first, before the detailed diagnostic breakdown.
    let plan = format_action_plan(result, DEFAULT_ACTION_PLAN_ITEMS);
    if !plan.is_empty() {
        out.push_str(&plan);
        let _ = writeln!(out);
    }

    for diag in &result.diagnostics {
        let _ = writeln!(
            out,
            "{}[{}]: {} (impact={:.1}, pillar={})",
            diag.severity.as_str(),
            diag.code,
            diag.title,
            diag.impact_score,
            diag.pillar.label()
        );
        let _ = writeln!(out, "  --> rule: {}", diag.slug);

        let max_shown = if diag.code == "E010" { 8 } else { MAX_OFFENDERS_SHOWN };
        let total_offenders = diag.offenders.len();
        for (idx, item) in diag.offenders.iter().take(max_shown).enumerate() {
            let _ = writeln!(out, "   | #{:<2} {} -- {}", idx + 1, item.name, item.detail);
        }
        if total_offenders > max_shown {
            let _ = writeln!(
                out,
                "   | ... and {} more offending item(s) (use --json for full list)",
                total_offenders - max_shown
            );
        }

        for note in &diag.notes {
            let _ = writeln!(out, "   = note: {note}");
        }
        for help in &diag.help {
            let _ = writeln!(out, "   = help: {help}");
        }
        let _ = writeln!(out);
    }

    if let Some(pd) = &result.pixel_diff {
        let wf = &pd.whole_frame;
        let _ = writeln!(
            out,
            "=== Visual Pixel Diff Summary (E010, {}x{}, {}x{} grid) ===",
            pd.width, pd.height, pd.grid[0], pd.grid[1]
        );
        let _ = writeln!(
            out,
            "  whole_frame: deltaE(mean={:.2}, p95={:.2}, max={:.2}) | ssim={:.4} | luma_jsd={:.4} | chroma_jsd={:.4} | HFx={:.3}x | luma_delta={:+.2} | clip_delta={:+.2}pp (nat={:.2}%, vk={:.2}%)",
            wf.delta_e_mean,
            wf.delta_e_p95,
            wf.delta_e_max,
            wf.ssim,
            wf.luma_hist_jsd,
            wf.chroma_hist_jsd,
            wf.hf_ratio,
            wf.luma_mean_delta,
            wf.highlight_clip_delta_pct,
            wf.highlight_clip_native_pct,
            wf.highlight_clip_vulkan_pct
        );
        let _ = writeln!(
            out,
            "  tiles: {}/{} failed",
            pd.failing_tile_count,
            pd.grid[0] * pd.grid[1]
        );
        if let Some(base) = &pd.baseline {
            let _ = writeln!(
                out,
                "  baseline ({}): deltaE_mean={:+.2}, ssim={:+.4}, luma_jsd={:+.4}, chroma_jsd={:+.4}, regressions={}",
                base.baseline_path,
                base.delta_e_mean_change,
                base.ssim_change,
                base.luma_hist_jsd_change,
                base.chroma_hist_jsd_change,
                base.regressions.len()
            );
        }
        let _ = writeln!(out);
    }

    let _ = writeln!(out, "=== Render Parity Summary by Pillar ===");
    let _ = writeln!(out, "{:<24} {:>6} {:>8}  {}", "Pillar", "Errors", "Warnings", "Status");
    let _ = writeln!(out, "{}", "-".repeat(48));
    for row in &result.pillar_summary {
        let _ = writeln!(
            out,
            "{:<24} {:>6} {:>8}  {}",
            row.pillar.label(),
            row.errors,
            row.warnings,
            row.status
        );
    }
    let _ = writeln!(out, "{}", "-".repeat(48));

    if result.error_count == 0 && result.warning_count == 0 {
        let _ = writeln!(
            out,
            "PASS: 0 errors, 0 warnings (1:1 UE 5.8.3 -> Vulkan render parity invariants clean)"
        );
    } else {
        let _ = writeln!(
            out,
            "{}: {} error(s), {} warning(s) emitted",
            if result.error_count > 0 { "FAIL" } else { "WARN" },
            result.error_count,
            result.warning_count
        );
    }

    out
}

/// Renders a `LintResult` as pretty-printed JSON.
pub fn format_json_report(result: &LintResult) -> Result<String, String> {
    serde_json::to_string_pretty(result).map_err(|e| format!("JSON serialization failed: {e}"))
}

/// Renders a detailed `ark-render-lint explain <CODE>` guide.
#[must_use]
pub fn format_explanation(exp: &RuleExplanation) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{}[{}] ({}) -- {}",
        exp.severity.as_str(),
        exp.code,
        exp.slug,
        exp.pillar.label()
    );
    let _ = writeln!(out, "{}", "=".repeat(72));
    let _ = writeln!(out, "Summary:\n  {}\n", exp.summary);
    let _ = writeln!(out, "Visible Symptoms:\n  {}\n", exp.symptoms);
    let _ = writeln!(out, "UE 5.8.3 Root Cause:\n  {}\n", exp.ue5_root_cause);
    let _ = writeln!(out, "Fix Checklist:");
    for (idx, step) in exp.fix_checklist.iter().enumerate() {
        let _ = writeln!(out, "  {}. {step}", idx + 1);
    }
    out
}

/// Renders an `SdkVerificationReport` for `ark-render-lint verify-offsets`.
#[must_use]
pub fn format_sdk_verification(report: &SdkVerificationReport) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "ark-render-lint verify-offsets: sdk=\"{}\"", report.sdk_path);
    let _ = writeln!(
        out,
        "  target={} ue={} exe_timestamp={} exe_size={}",
        report.target, report.ue_version, report.exe_timestamp, report.exe_size
    );
    let _ = writeln!(
        out,
        "  classes: {}/{} verified | reflected fields: {}/{} verified | non-reflected (NOT SDK-verified, manually documented): {}",
        report.classes_passed,
        report.classes_checked,
        report.fields_passed,
        report.fields_checked,
        report.non_reflected_documented
    );

    if report.mismatches.is_empty() {
        let _ = writeln!(
            out,
            "PASS: all {} reflected UE 5.8.3 client scene-truth offsets match 100% ({} non-reflected private field(s) are NOT verified by sdk-client.json).",
            report.fields_checked, report.non_reflected_documented
        );
    } else {
        let _ = writeln!(out, "FAIL: {} offset mismatch(es):", report.mismatches.len());
        for m in &report.mismatches {
            let _ = writeln!(out, "  - {}: expected {}, actual {}", m.symbol, m.expected, m.actual);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::{Diagnostic, LintResult, OffenderItem, Pillar, Severity};

    fn diag(code: &str, severity: Severity, impact: f64, title: &str, name: &str, detail: &str) -> Diagnostic {
        Diagnostic {
            code: code.to_string(),
            slug: code.to_lowercase(),
            severity,
            pillar: Pillar::Landscape,
            impact_score: impact,
            title: title.to_string(),
            offenders: vec![OffenderItem {
                name: name.to_string(),
                detail: detail.to_string(),
                impact_weight: impact,
            }],
            notes: vec![],
            help: vec![],
        }
    }

    fn result(diagnostics: Vec<Diagnostic>) -> LintResult {
        let error_count = diagnostics.iter().filter(|d| d.severity == Severity::Error).count();
        let warning_count = diagnostics.iter().filter(|d| d.severity == Severity::Warning).count();
        LintResult {
            capture_id: "cap".to_string(),
            map_name: "TheIsland_WP".to_string(),
            engine_version: "UE 5.8.3".to_string(),
            frame_index: 1,
            error_count,
            warning_count,
            diagnostics,
            pillar_summary: vec![],
            pixel_diff: None,
        }
    }

    #[test]
    fn action_plan_ranks_by_impact_with_numbered_fix_and_how_lists() {
        let report = result(vec![
            diag(
                "E001",
                Severity::Error,
                10.0,
                "11 meshes fell back to Lod0Fallback",
                "SM_Rock",
                "source=Lod0Fallback",
            ),
            diag(
                "E005",
                Severity::Error,
                90.0,
                "0 / 89,134 beach clutter instances drawn (26 tiles zero_inst)",
                "tile(0,7)",
                "zero_inst beach clutter",
            ),
            diag(
                "W001",
                Severity::Warning,
                99.0,
                "minor nanite budget note",
                "SM_Palm",
                "decoded 40%",
            ),
        ]);
        let plan = format_action_plan(&report, 5);
        assert!(plan.starts_with("Fix these:\n1. [E005]"), "plan: {plan}");
        assert!(plan.contains("2. [E001] 11 meshes fell back"), "plan: {plan}");
        assert!(plan.contains("3. [W001]"), "warnings rank after errors: {plan}");
        assert!(plan.contains("\nHow to do that:\n1. `asa-render/crates/ark-ue-bridge/src/live_mesh/landscape/clutter.rs :: generate_landscape_clutter`"), "plan: {plan}");
        assert!(plan.contains("2. `asa-render/crates/ark-ue-bridge/src/live_mesh/nanite/budgeted.rs :: decode_static_mesh_nanite_budgeted_diag`"), "plan: {plan}");
        assert!(plan.contains(" -> "), "concrete arrow steps: {plan}");
        let human = format_human_report(&report);
        let fix_at = human.find("Fix these:").expect("fix block");
        assert!(
            fix_at < human.find("error[E005]").expect("breakdown"),
            "plan precedes breakdown: {human}"
        );
    }

    #[test]
    fn action_plan_caps_items_and_routes_e010_worst_tile() {
        let report = result(vec![
            diag(
                "E010",
                Severity::Error,
                80.0,
                "visual diff failed",
                "tile(0,7) beach shadow",
                "dark beach shadow drift dE=50.9 luma_delta=-106.1",
            ),
            diag(
                "E010",
                Severity::Error,
                70.0,
                "visual diff failed",
                "tile(1,1) sky_clouds",
                "highlight_blowout clip_delta=+9pp",
            ),
        ]);
        // Two diags but same code: cap=1 keeps only the higher-impact beach tile.
        let plan = format_action_plan(&report, 1);
        assert!(plan.contains("1. [E010]"), "plan: {plan}");
        assert!(!plan.contains("2. ["), "capped to 1: {plan}");
        assert!(
            plan.contains("live.wgsl :: fs_terrain"),
            "beach/shadow routes to fs_terrain: {plan}"
        );
        assert!(plan.contains("warm_lumen_bounce"), "concrete GI fix: {plan}");

        let cloud = result(vec![diag(
            "E010",
            Severity::Error,
            80.0,
            "visual diff failed",
            "tile(2,2) sky_clouds",
            "highlight_blowout",
        )]);
        let cloud_plan = format_action_plan(&cloud, 5);
        assert!(
            cloud_plan.contains("volumetric_clouds.wgsl :: march_sun_light"),
            "cloud routes to march_sun_light: {cloud_plan}"
        );
    }

    #[test]
    fn action_plan_clean_report_is_all_gates_pass_without_fix_block() {
        let report = result(vec![]);
        let plan = format_action_plan(&report, 5);
        assert!(plan.contains("ALL GATES PASS"), "plan: {plan}");
        assert!(!plan.contains("Fix these:"), "plan: {plan}");
        let human = format_human_report(&report);
        assert!(human.contains("ALL GATES PASS"), "human: {human}");
        assert!(!human.contains("Fix these:"), "human: {human}");
    }
}
