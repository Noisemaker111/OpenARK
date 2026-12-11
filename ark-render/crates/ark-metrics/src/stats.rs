//! Statistical primitives: percentiles, 1%/0.1% lows, capacity-cliff detection, and Stock-vs-Ours comparison math.
use crate::catalog::Direction;
use crate::schema::{
    BenchmarkRun, ComparisonReport, ComparisonRow, DistributionStats, FramePacingStats, RegressionDiff,
    RegressionStatus, ScalingPoint,
};

/// Linear-interpolated percentile over a sorted non-empty slice (`p` in `0.0..=100.0`).
pub fn percentile_sorted(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    if sorted.len() == 1 {
        return sorted[0];
    }
    let clamped = p.clamp(0.0, 100.0);
    let rank = (clamped / 100.0) * (sorted.len() - 1) as f64;
    let lo = rank.floor() as usize;
    let hi = rank.ceil() as usize;
    let frac = rank - lo as f64;
    sorted[lo] + (sorted[hi] - sorted[lo]) * frac
}

/// Computes `min`, `max`, `mean`, `stddev`, and `p50/p95/p99/p99.9` over finite samples.
pub fn compute_distribution(samples: &[f64]) -> DistributionStats {
    let mut vals: Vec<f64> = samples.iter().copied().filter(|v| v.is_finite()).collect();
    if vals.is_empty() {
        return DistributionStats::default();
    }
    vals.sort_by(f64::total_cmp);
    let n = vals.len();
    let sum: f64 = vals.iter().sum();
    let mean = sum / n as f64;
    let variance = vals.iter().map(|&v| (v - mean).powi(2)).sum::<f64>() / n as f64;
    DistributionStats {
        count: n,
        min: vals[0],
        max: vals[n - 1],
        mean,
        stddev: variance.sqrt(),
        p50: percentile_sorted(&vals, 50.0),
        p95: percentile_sorted(&vals, 95.0),
        p99: percentile_sorted(&vals, 99.0),
        p99_9: percentile_sorted(&vals, 99.9),
    }
}

/// Computes PresentMon-grade FPS and frame-pacing stats from chronological frame times (ms).
///
/// - `avg_fps` = `1000.0 / mean_frame_ms`
/// - `median_fps` = `1000.0 / p50_frame_ms`
/// - `one_pct_low_fps` = `1000.0 / mean(slowest ceil(1% of frames))`
/// - `point_one_pct_low_fps` = `1000.0 / mean(slowest ceil(0.1% of frames))`
/// - `jitter_ms` = mean `|ft[i] - ft[i - 1]|` across consecutive frames
/// - `stutter_count` = frames strictly exceeding `2.0 * median_frame_ms`
pub fn compute_frame_pacing(frame_times_ms: &[f64]) -> FramePacingStats {
    let clean: Vec<f64> = frame_times_ms
        .iter()
        .copied()
        .filter(|v| v.is_finite() && *v > 0.0)
        .collect();
    if clean.is_empty() {
        return FramePacingStats::default();
    }
    let dist = compute_distribution(&clean);
    let mut desc = clean.clone();
    desc.sort_by(|a, b| b.total_cmp(a));

    let n = desc.len();
    let k_1pct = ((n as f64 * 0.01).ceil() as usize).clamp(1, n);
    let k_01pct = ((n as f64 * 0.001).ceil() as usize).clamp(1, n);
    let mean_1pct = desc[..k_1pct].iter().sum::<f64>() / k_1pct as f64;
    let mean_01pct = desc[..k_01pct].iter().sum::<f64>() / k_01pct as f64;

    let jitter_ms = if clean.len() >= 2 {
        clean.windows(2).map(|w| (w[1] - w[0]).abs()).sum::<f64>() / (clean.len() - 1) as f64
    } else {
        0.0
    };

    let stutter_thresh = dist.p50 * 2.0;
    let mut stutter_count = 0u32;
    let mut over_33ms = 0u32;
    let mut over_100ms = 0u32;
    let mut over_500ms = 0u32;
    for &ft in &clean {
        if ft > stutter_thresh {
            stutter_count += 1;
        }
        if ft > 33.333 {
            over_33ms += 1;
        }
        if ft > 100.0 {
            over_100ms += 1;
        }
        if ft > 500.0 {
            over_500ms += 1;
        }
    }

    FramePacingStats {
        frame_ms: dist,
        avg_fps: if dist.mean > 0.0 { 1000.0 / dist.mean } else { 0.0 },
        median_fps: if dist.p50 > 0.0 { 1000.0 / dist.p50 } else { 0.0 },
        one_pct_low_fps: if mean_1pct > 0.0 { 1000.0 / mean_1pct } else { 0.0 },
        point_one_pct_low_fps: if mean_01pct > 0.0 { 1000.0 / mean_01pct } else { 0.0 },
        jitter_ms,
        stutter_count,
        over_33ms,
        over_100ms,
        over_500ms,
    }
}

/// Finds the highest proven player count holding `target_hz` before `tick_p99_ms` breaches
/// the `1000.0 / target_hz` budget or `achieved_hz` drops below `95%` of `target_hz`.
///
/// Returns `None` if `points` is empty, `target_hz <= 0.0`, or even the lowest tested
/// player count breaches the budget.
pub fn capacity_cliff(points: &[ScalingPoint], target_hz: f64) -> Option<u32> {
    if points.is_empty() || !target_hz.is_finite() || target_hz <= 0.0 {
        return None;
    }
    let budget_ms = 1000.0 / target_hz;
    let min_hz = target_hz * 0.95;
    let mut sorted = points.to_vec();
    sorted.sort_by_key(|p| p.player_count);

    let mut last_passing: Option<u32> = None;
    for p in sorted {
        let passes = p.tick_p99_ms.is_finite()
            && p.achieved_hz.is_finite()
            && p.tick_p99_ms <= budget_ms
            && p.achieved_hz >= min_hz;
        if passes {
            last_passing = Some(p.player_count);
        } else {
            break;
        }
    }
    last_passing
}

/// Evaluates one metric comparing `stock` (baseline) vs `ours` (candidate).
pub fn compare_metric(
    metric: crate::catalog::MetricId,
    stock: f64,
    ours: f64,
    neutral_band_pct: f64,
) -> ComparisonRow {
    let meta = metric.meta();
    let delta = ours - stock;
    let pct_change = if stock.abs() > 1e-12 {
        Some((delta / stock.abs()) * 100.0)
    } else if ours.abs() <= 1e-12 {
        Some(0.0)
    } else {
        None
    };

    let gain_factor = match meta.direction {
        Direction::HigherBetter => (stock > 1e-12 && ours >= 0.0).then_some(ours / stock),
        Direction::LowerBetter => (ours > 1e-12 && stock >= 0.0).then_some(stock / ours),
        Direction::TargetParity => (stock.abs() > 1e-12).then_some(ours / stock),
    };

    let status = match meta.direction {
        Direction::HigherBetter => match pct_change {
            Some(p) if p > neutral_band_pct => RegressionStatus::Improved,
            Some(p) if p < -neutral_band_pct => RegressionStatus::Regressed,
            None if delta > 0.0 => RegressionStatus::Improved,
            None if delta < 0.0 => RegressionStatus::Regressed,
            _ => RegressionStatus::Neutral,
        },
        Direction::LowerBetter => match pct_change {
            Some(p) if p < -neutral_band_pct => RegressionStatus::Improved,
            Some(p) if p > neutral_band_pct => RegressionStatus::Regressed,
            None if delta < 0.0 => RegressionStatus::Improved,
            None if delta > 0.0 => RegressionStatus::Regressed,
            _ => RegressionStatus::Neutral,
        },
        Direction::TargetParity => {
            // Closer to 1.0 parity (for clock rates) or within band of stock is neutral;
            // moving closer to 1.0 when stock drifted is an improvement.
            let stock_err = (stock - 1.0).abs();
            let ours_err = (ours - 1.0).abs();
            let band = neutral_band_pct / 100.0;
            if (ours_err - stock_err).abs() <= band {
                RegressionStatus::Neutral
            } else if ours_err < stock_err {
                RegressionStatus::Improved
            } else {
                RegressionStatus::Regressed
            }
        }
    };

    let unit = meta.unit.suffix();
    let unit_sp = if unit.is_empty() { String::new() } else { format!(" {unit}") };
    let summary = match gain_factor {
        Some(g) if status == RegressionStatus::Improved && g >= 1.15 => {
            format!("{:.2}{unit_sp} -> {:.2}{unit_sp} ({g:.2}x better)", stock, ours)
        }
        Some(g) if status == RegressionStatus::Regressed && g > 0.0 && g <= 0.87 => {
            format!("{:.2}{unit_sp} -> {:.2}{unit_sp} ({:.2}x worse)", stock, ours, 1.0 / g)
        }
        _ => match pct_change {
            Some(p) => format!("{:.2}{unit_sp} -> {:.2}{unit_sp} ({p:+.1}%)", stock, ours),
            None => format!("{:.2}{unit_sp} -> {:.2}{unit_sp}", stock, ours),
        },
    };

    ComparisonRow {
        metric,
        label: meta.label.to_string(),
        pillar: meta.pillar,
        outcome: meta.outcome,
        direction: meta.direction,
        unit: meta.unit,
        stock,
        ours,
        delta,
        pct_change,
        gain_factor,
        status,
        summary,
    }
}

/// Compares a Stock benchmark run against Ours across every metric present in both runs.
pub fn compare_stock_vs_ours(stock: &BenchmarkRun, ours: &BenchmarkRun) -> ComparisonReport {
    compare_runs_with_band(stock, ours, 1.0)
}

/// Compares two benchmark runs with a configurable neutral percentage band.
pub fn compare_runs_with_band(
    stock: &BenchmarkRun,
    ours: &BenchmarkRun,
    neutral_band_pct: f64,
) -> ComparisonReport {
    let mut rows = Vec::new();
    let mut improved_count = 0usize;
    let mut neutral_count = 0usize;
    let mut regressed_count = 0usize;

    for (&metric, &stock_val) in &stock.metrics {
        let Some(&ours_val) = ours.metrics.get(&metric) else {
            continue;
        };
        if !stock_val.is_finite() || !ours_val.is_finite() {
            continue;
        }
        let row = compare_metric(metric, stock_val, ours_val, neutral_band_pct);
        match row.status {
            RegressionStatus::Improved => improved_count += 1,
            RegressionStatus::Neutral => neutral_count += 1,
            RegressionStatus::Regressed => regressed_count += 1,
        }
        rows.push(row);
    }

    ComparisonReport {
        stock_id: stock.id.clone(),
        ours_id: ours.id.clone(),
        scenario: ours.scenario.clone(),
        map: ours.map.clone(),
        player_count: ours.player_count,
        improved_count,
        neutral_count,
        regressed_count,
        rows,
    }
}

/// Regression check between a baseline and candidate run: fails if any metric regresses past `threshold_pct`.
pub fn diff_runs(baseline: &BenchmarkRun, candidate: &BenchmarkRun, threshold_pct: f64) -> RegressionDiff {
    let report = compare_runs_with_band(baseline, candidate, threshold_pct.abs());
    let mut regressions = Vec::new();
    let mut improvements = Vec::new();
    let mut neutral = Vec::new();
    for row in report.rows {
        match row.status {
            RegressionStatus::Regressed => regressions.push(row),
            RegressionStatus::Improved => improvements.push(row),
            RegressionStatus::Neutral => neutral.push(row),
        }
    }
    RegressionDiff {
        baseline_id: baseline.id.clone(),
        candidate_id: candidate.id.clone(),
        threshold_pct: threshold_pct.abs(),
        passed: regressions.is_empty(),
        regressions,
        improvements,
        neutral,
    }
}

/// Formats a UTC millisecond timestamp as `YYYY-MM-DD` (Howard Hinnant's civil-from-days algorithm).
pub fn utc_day_from_ms(ms: u64) -> String {
    let z = (ms / 86_400_000) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}
