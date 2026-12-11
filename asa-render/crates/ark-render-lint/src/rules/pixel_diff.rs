//! `E010` visual pixel-differential diagnostic rule.

use super::*;

use crate::pixel_diff::{evaluate_pixel_diff, PixelDiffReport};

pub(super) fn evaluate_pixel_diff_diagnostic(
    pixel_input: Option<&PixelDiffInput>,
    diagnostics: &mut Vec<Diagnostic>,
    pixel_diff_report: &mut Option<PixelDiffReport>,
) {
    if let Some(p_in) = pixel_input {
        match evaluate_pixel_diff(p_in) {
            Ok(report) => {
                if let Some(d) = check_e010_visual_pixel_diff(&report) {
                    diagnostics.push(d);
                }
                *pixel_diff_report = Some(report);
            }
            Err(err_msg) => {
                diagnostics.push(Diagnostic {
                    code: "E010".to_string(),
                    slug: "visual-pixel-diff".to_string(),
                    severity: Severity::Error,
                    pillar: Pillar::VisualPixelDiff,
                    impact_score: 100.0,
                    title: format!("Visual pixel diff failed to evaluate: {err_msg}"),
                    offenders: vec![OffenderItem {
                        name: "pixel_diff_input".to_string(),
                        detail: err_msg,
                        impact_weight: 100.0,
                    }],
                    notes: vec![
                        "Native and Vulkan PNG captures must be valid, non-empty, and identical in resolution."
                            .to_string(),
                    ],
                    help: vec![
                        "Verify --native-png, --vulkan-png, and --baseline-png paths and matching capture dimensions."
                            .to_string(),
                    ],
                });
            }
        }
    }
}

// =============================================================================
// E010 — Deterministic whole-frame & 8x8 worst-tile visual pixel differential
// =============================================================================

pub(super) fn check_e010_visual_pixel_diff(report: &PixelDiffReport) -> Option<Diagnostic> {
    if !report.has_failures() {
        return None;
    }

    let mut offenders = Vec::new();
    let wf = &report.whole_frame;

    if !report.whole_frame_failures.is_empty() {
        offenders.push(OffenderItem {
            name: format!("whole_frame [0..{}, 0..{}]", report.width, report.height),
            detail: format!(
                "deltaE(mean={:.2}, p95={:.2}, max={:.2}), ssim={:.4}, luma_jsd={:.4}, chroma_jsd={:.4}, HFx={:.3}x, luma_delta={:+.2}, clip_delta={:+.2}pp | failures=[{}]",
                wf.delta_e_mean,
                wf.delta_e_p95,
                wf.delta_e_max,
                wf.ssim,
                wf.luma_hist_jsd,
                wf.chroma_hist_jsd,
                wf.hf_ratio,
                wf.luma_mean_delta,
                wf.highlight_clip_delta_pct,
                report.whole_frame_failures.join("; ")
            ),
            impact_weight: 200.0 + wf.delta_e_mean * 2.0,
        });
    }

    for tile in &report.worst_tiles {
        if !tile.failed {
            continue;
        }
        let m = &tile.metrics;
        offenders.push(OffenderItem {
            name: tile.locator(),
            detail: format!(
                "deltaE(mean={:.2}, p95={:.2}, max={:.2}), ssim={:.4}, luma_jsd={:.4}, chroma_jsd={:.4}, HFx={:.3}x, luma_delta={:+.1}, clip_delta={:+.2}pp | reasons=[{}]",
                m.delta_e_mean,
                m.delta_e_p95,
                m.delta_e_max,
                m.ssim,
                m.luma_hist_jsd,
                m.chroma_hist_jsd,
                m.hf_ratio,
                m.luma_mean_delta,
                m.highlight_clip_delta_pct,
                tile.failure_reasons.join(", ")
            ),
            impact_weight: tile.severity_score,
        });
    }

    if let Some(base) = &report.baseline {
        for reg in base.regressions.iter().take(8) {
            offenders.push(OffenderItem {
                name: format!("baseline_regression({})", reg.scope),
                detail: reg.reason.clone(),
                impact_weight: 120.0 + reg.severity_score,
            });
        }
    }

    offenders.sort_by(|a, b| {
        b.impact_weight
            .partial_cmp(&a.impact_weight)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.name.cmp(&b.name))
    });

    let baseline_regs = report.baseline.as_ref().map_or(0, |b| b.regressions.len());
    let tile_ratio = (report.failing_tile_count as f64) / ((report.grid[0] * report.grid[1]).max(1) as f64);
    let impact_score = (55.0 + wf.delta_e_mean * 1.5 + tile_ratio * 30.0).min(100.0);

    Some(Diagnostic {
        code: "E010".to_string(),
        slug: "visual-pixel-diff".to_string(),
        severity: Severity::Error,
        pillar: Pillar::VisualPixelDiff,
        impact_score,
        title: format!(
            "Visual pixel diff failed ({}x{}, {}/{} 8x8 tiles failed, {} baseline regression(s)): deltaE_mean={:.2}, p95={:.2}, ssim={:.4}, HFx={:.3}x, luma_jsd={:.4}, chroma_jsd={:.4}, clip_delta={:+.2}pp",
            report.width,
            report.height,
            report.failing_tile_count,
            report.grid[0] * report.grid[1],
            baseline_regs,
            wf.delta_e_mean,
            wf.delta_e_p95,
            wf.ssim,
            wf.hf_ratio,
            wf.luma_hist_jsd,
            wf.chroma_hist_jsd,
            wf.highlight_clip_delta_pct
        ),
        offenders,
        notes: vec![
            format!("Native PNG: {}", report.native_path),
            format!("Vulkan PNG: {}", report.vulkan_path),
        ],
        help: vec![
            "Inspect failing tile(col, row) [x0..x1, y0..y1] coordinates for water, shadows, obelisk emissive blowout, rock/clutter detail loss, and exposure mismatch.".to_string(),
        ],
    })
}
