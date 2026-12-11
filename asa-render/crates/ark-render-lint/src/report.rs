//! `rustc`-style terminal report formatting and structured JSON rendering.

use crate::rules::{LintResult, RuleExplanation};
use crate::ue5_scene_truth::SdkVerificationReport;
use std::fmt::Write as _;

/// Maximum number of top offending items printed per diagnostic in human-readable output.
const MAX_OFFENDERS_SHOWN: usize = 5;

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

        let max_shown = if diag.code == "E010" {
            8
        } else {
            MAX_OFFENDERS_SHOWN
        };
        let total_offenders = diag.offenders.len();
        for (idx, item) in diag.offenders.iter().take(max_shown).enumerate() {
            let _ = writeln!(
                out,
                "   | #{:<2} {} -- {}",
                idx + 1,
                item.name,
                item.detail
            );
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
        let _ = writeln!(out, "=== Visual Pixel Diff Summary (E010, {}x{}, {}x{} grid) ===", pd.width, pd.height, pd.grid[0], pd.grid[1]);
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

    let _ = writeln!(
        out,
        "=== Render Parity Summary by Pillar ==="
    );
    let _ = writeln!(
        out,
        "{:<24} {:>6} {:>8}  {}",
        "Pillar", "Errors", "Warnings", "Status"
    );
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
            if result.error_count > 0 {
                "FAIL"
            } else {
                "WARN"
            },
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
    let _ = writeln!(
        out,
        "ark-render-lint verify-offsets: sdk=\"{}\"",
        report.sdk_path
    );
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
            let _ = writeln!(
                out,
                "  - {}: expected {}, actual {}",
                m.symbol, m.expected, m.actual
            );
        }
    }
    out
}
