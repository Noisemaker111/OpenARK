//! Single compiler-checked telemetry schema, 130+ metric catalog, statistics, comparisons, and indexed JSONL store.
pub mod catalog;
pub mod schema;
pub mod stats;
pub mod store;

pub use catalog::{Direction, HumanOutcome, MetricId, MetricMeta, Pillar, Unit, all_meta, by_outcome, by_pillar};
pub use schema::{
    BenchmarkRun, BenchmarkSample, ClientTelemetryFrame, ComparisonReport, ComparisonRow, DistributionStats,
    FramePacingStats, RegressionDiff, RegressionStatus, Renderer, ScalingPoint, ServerCombatStats, ServerProcessStats,
    ServerTelemetryFrame, ServerTickStats, ServerWorldStats, TELEMETRY_SCHEMA_VERSION, Variant,
};
pub use stats::{
    capacity_cliff, compare_metric, compare_runs_with_band, compare_stock_vs_ours, compute_distribution,
    compute_frame_pacing, diff_runs, percentile_sorted, utc_day_from_ms,
};
pub use store::{IngestReport, MetricsStore, RunFilter, RunIndexEntry, StoreSummary};

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, HashSet};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn tmp_dir(tag: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("ark_metrics_{tag}_{}_{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn sample_run(id: &str, variant: Variant, players: u32, metrics: &[(MetricId, f64)]) -> BenchmarkRun {
        BenchmarkRun {
            id: id.to_string(),
            timestamp_ms: 1_796_601_600_000 + u64::from(players) * 1000,
            git_sha: "abc1234".into(),
            variant,
            renderer: Renderer::Server,
            gpu: None,
            resolution: None,
            quality: None,
            map: "TheIsland".into(),
            scenario: "player_scaling_ladder".into(),
            player_count: players,
            duration_s: 60.0,
            notes: None,
            metrics: metrics.iter().copied().collect(),
            samples: vec![BenchmarkSample {
                t_offset_s: 10.0,
                metrics: metrics.iter().copied().collect(),
            }],
        }
    }

    #[test]
    fn catalog_is_complete_unique_and_covers_all_pillars_and_outcomes() {
        assert!(
            MetricId::ALL.len() >= 120,
            "expected >= 120 metrics in catalog, got {}",
            MetricId::ALL.len()
        );
        let mut keys = HashSet::new();
        let mut pillars = HashSet::new();
        let mut outcomes = HashSet::new();

        for &id in MetricId::ALL {
            let meta = id.meta();
            assert_eq!(meta.id, id);
            assert_eq!(meta.key, id.key());
            assert!(!meta.key.is_empty());
            assert!(!meta.label.is_empty());
            assert!(!meta.why_it_matters.is_empty());
            assert!(keys.insert(meta.key), "duplicate metric key: {}", meta.key);
            assert_eq!(MetricId::from_key(meta.key), Some(id));
            // Verify serde JSON string matches canonical key exactly.
            let encoded = serde_json::to_string(&id).expect("serialize metric id");
            assert_eq!(encoded, format!("\"{}\"", meta.key));
            let decoded: MetricId = serde_json::from_str(&encoded).expect("deserialize metric id");
            assert_eq!(decoded, id);
            pillars.insert(meta.pillar);
            outcomes.insert(meta.outcome);
        }

        for &p in Pillar::ALL {
            assert!(pillars.contains(&p), "pillar {p:?} has no metrics");
            assert!(!by_pillar(p).is_empty());
        }
        for &o in HumanOutcome::ALL {
            assert!(outcomes.contains(&o), "outcome {o:?} has no metrics");
            assert!(!by_outcome(o).is_empty());
        }
    }

    #[test]
    fn distribution_and_percentiles_are_exact() {
        let samples: Vec<f64> = (1..=1000).map(|x| x as f64).collect();
        let d = compute_distribution(&samples);
        assert_eq!(d.count, 1000);
        assert!((d.min - 1.0).abs() < 1e-9);
        assert!((d.max - 1000.0).abs() < 1e-9);
        assert!((d.mean - 500.5).abs() < 1e-9);
        assert!((d.p50 - 500.5).abs() < 1e-6);
        assert!((d.p95 - 950.05).abs() < 1e-6);
        assert!((d.p99 - 990.01).abs() < 1e-6);
        assert!((d.p99_9 - 999.001).abs() < 1e-6);
        assert!(d.stddev > 288.0 && d.stddev < 289.0);

        // Non-finite values are filtered safely.
        let dirty = [10.0, f64::NAN, 20.0, f64::INFINITY, 30.0];
        let d2 = compute_distribution(&dirty);
        assert_eq!(d2.count, 3);
        assert!((d2.p50 - 20.0).abs() < 1e-9);
        assert_eq!(compute_distribution(&[]).count, 0);
    }

    #[test]
    fn frame_pacing_computes_avg_one_pct_and_point_one_pct_lows() {
        // 990 steady 10 ms frames (100 FPS) + 9 slow 40 ms frames + 1 freeze 200 ms frame = 1000 frames.
        let mut frames = vec![10.0; 990];
        frames.extend(std::iter::repeat_n(40.0, 9));
        frames.push(200.0);

        let p = compute_frame_pacing(&frames);
        // Mean frame time = (990*10 + 9*40 + 200) / 1000 = 10.46 ms -> 95.60 FPS.
        assert!((p.frame_ms.mean - 10.46).abs() < 1e-6);
        assert!((p.avg_fps - (1000.0 / 10.46)).abs() < 1e-4);
        assert!((p.median_fps - 100.0).abs() < 1e-6);
        // Slowest 1% = 10 frames (9*40 + 200 = 560 -> mean 56 ms -> 17.857 FPS).
        assert!((p.one_pct_low_fps - (1000.0 / 56.0)).abs() < 1e-4);
        // Slowest 0.1% = 1 frame (200 ms -> 5.0 FPS).
        assert!((p.point_one_pct_low_fps - 5.0).abs() < 1e-6);
        assert!(p.point_one_pct_low_fps <= p.one_pct_low_fps);
        assert!(p.one_pct_low_fps <= p.avg_fps);
        assert_eq!(p.stutter_count, 10); // all 40ms and 200ms > 2 * 10ms
        assert_eq!(p.over_33ms, 10);
        assert_eq!(p.over_100ms, 1);
        assert_eq!(p.over_500ms, 0);
    }

    #[test]
    fn capacity_cliff_detects_exact_passing_ceiling_at_30_60_120_hz() {
        let curve = vec![
            ScalingPoint {
                player_count: 10,
                variant: Variant::Ours,
                achieved_hz: 120.0,
                tick_mean_ms: 2.1,
                tick_p99_ms: 4.5,
                rss_mb: 8000.0,
                net_kbps_per_player: 20.0,
                cpu_pct: 40.0,
            },
            ScalingPoint {
                player_count: 30,
                variant: Variant::Ours,
                achieved_hz: 120.0,
                tick_mean_ms: 4.0,
                tick_p99_ms: 7.8,
                rss_mb: 8200.0,
                net_kbps_per_player: 22.0,
                cpu_pct: 65.0,
            },
            ScalingPoint {
                player_count: 70,
                variant: Variant::Ours,
                achieved_hz: 118.0,
                tick_mean_ms: 7.5,
                tick_p99_ms: 14.2,
                rss_mb: 8600.0,
                net_kbps_per_player: 25.0,
                cpu_pct: 95.0,
            },
            ScalingPoint {
                player_count: 100,
                variant: Variant::Ours,
                achieved_hz: 85.0,
                tick_mean_ms: 11.4,
                tick_p99_ms: 22.0,
                rss_mb: 9100.0,
                net_kbps_per_player: 28.0,
                cpu_pct: 125.0,
            },
            ScalingPoint {
                player_count: 250,
                variant: Variant::Ours,
                achieved_hz: 24.0,
                tick_mean_ms: 41.0,
                tick_p99_ms: 68.0,
                rss_mb: 11000.0,
                net_kbps_per_player: 35.0,
                cpu_pct: 180.0,
            },
        ];
        // Unsorted order still produces the exact same cliff.
        let mut shuffled = curve.clone();
        shuffled.reverse();
        assert_eq!(capacity_cliff(&shuffled, 120.0), Some(30));
        assert_eq!(capacity_cliff(&shuffled, 60.0), Some(70));
        assert_eq!(capacity_cliff(&shuffled, 30.0), Some(100));
        assert_eq!(capacity_cliff(&[], 60.0), None);
        assert_eq!(capacity_cliff(&shuffled, 240.0), None);
    }

    #[test]
    fn stock_vs_ours_and_regression_diff_respect_metric_direction() {
        let stock = sample_run(
            "stock-1",
            Variant::Stock,
            70,
            &[
                (MetricId::ServerTickP99Ms, 40.0),
                (MetricId::ServerTickAchievedHz, 30.0),
                (MetricId::ServerRssMb, 14_000.0),
                (MetricId::ServerWorldClockRate, 0.72),
            ],
        );
        let ours = sample_run(
            "ours-1",
            Variant::Ours,
            70,
            &[
                (MetricId::ServerTickP99Ms, 10.0),
                (MetricId::ServerTickAchievedHz, 120.0),
                (MetricId::ServerRssMb, 15_500.0), // regression!
                (MetricId::ServerWorldClockRate, 1.00),
            ],
        );
        let report = compare_stock_vs_ours(&stock, &ours);
        assert_eq!(report.improved_count, 3);
        assert_eq!(report.regressed_count, 1);

        let p99 = report
            .rows
            .iter()
            .find(|r| r.metric == MetricId::ServerTickP99Ms)
            .unwrap();
        assert_eq!(p99.status, RegressionStatus::Improved);
        assert!((p99.gain_factor.unwrap() - 4.0).abs() < 1e-6);

        let hz = report
            .rows
            .iter()
            .find(|r| r.metric == MetricId::ServerTickAchievedHz)
            .unwrap();
        assert_eq!(hz.status, RegressionStatus::Improved);
        assert!((hz.gain_factor.unwrap() - 4.0).abs() < 1e-6);

        let rss = report.rows.iter().find(|r| r.metric == MetricId::ServerRssMb).unwrap();
        assert_eq!(rss.status, RegressionStatus::Regressed);

        let diff = diff_runs(&stock, &ours, 5.0);
        assert!(!diff.passed);
        assert_eq!(diff.regressions.len(), 1);
        assert_eq!(diff.regressions[0].metric, MetricId::ServerRssMb);
    }

    #[test]
    fn store_roundtrips_runs_telemetry_scaling_and_rebuilds_index() {
        let dir = tmp_dir("store");
        let store = MetricsStore::open(&dir).expect("open store");

        let r_stock = sample_run(
            "run-stock-30",
            Variant::Stock,
            30,
            &[
                (MetricId::ServerTickAchievedHz, 45.0),
                (MetricId::ServerTickMeanMs, 18.0),
                (MetricId::ServerTickP99Ms, 31.0),
                (MetricId::ServerRssMb, 12_500.0),
            ],
        );
        let r_ours_30 = sample_run(
            "run-ours-30",
            Variant::Ours,
            30,
            &[
                (MetricId::ServerTickAchievedHz, 120.0),
                (MetricId::ServerTickMeanMs, 3.8),
                (MetricId::ServerTickP99Ms, 6.2),
                (MetricId::ServerRssMb, 9_800.0),
            ],
        );
        let r_ours_100 = sample_run(
            "run-ours-100",
            Variant::Ours,
            100,
            &[
                (MetricId::ServerTickAchievedHz, 92.0),
                (MetricId::ServerTickMeanMs, 10.5),
                (MetricId::ServerTickP99Ms, 15.8),
                (MetricId::ServerRssMb, 10_600.0),
            ],
        );
        store.append_run(&r_stock).unwrap();
        store.append_run(&r_ours_30).unwrap();
        store.append_run(&r_ours_100).unwrap();

        // Force index rebuild by deleting runs.index.json and re-querying.
        std::fs::remove_file(dir.join("runs.index.json")).unwrap();
        let (s, o) = store
            .latest_pair("player_scaling_ladder", Some("TheIsland"), Some(30))
            .unwrap()
            .expect("expected stock+ours pair");
        assert_eq!(s.id, "run-stock-30");
        assert_eq!(o.id, "run-ours-30");

        let curve = store
            .scaling_curve("player_scaling_ladder", Some("TheIsland"), Variant::Ours)
            .unwrap();
        assert_eq!(curve.len(), 2);
        assert_eq!(curve[0].player_count, 30);
        assert_eq!(curve[1].player_count, 100);
        assert_eq!(capacity_cliff(&curve, 60.0), Some(100));
        assert_eq!(capacity_cliff(&curve, 120.0), Some(30));

        // Server telemetry frame round-trip + metric projection + file ingest.
        let frame = ServerTelemetryFrame {
            schema_version: TELEMETRY_SCHEMA_VERSION,
            timestamp_ms: 1_796_601_600_000,
            map: "Ragnarok".into(),
            hires: false,
            cadence_s: 10.0,
            tick: ServerTickStats {
                target_hz: 120.0,
                tick_hz: 119.8,
                sample_count: 1198,
                mean_ms: 2.4,
                p50_ms: 2.1,
                p95_ms: 4.5,
                p99_ms: 6.1,
                p99_9_ms: 11.2,
                max_ms: 14.0,
                world_clock_rate: Some(1.0),
                uptime_s: 3600.0,
                ..ServerTickStats::default()
            },
            world: ServerWorldStats {
                online_players: 12,
                capable_players: 10,
                wild_dinos: Some(24_500),
                tamed_dinos: Some(180),
                total_actors: Some(58_200),
                uobject_count: Some(412_000),
                open_beds: Some(42),
                active_mods: 4,
            },
            combat: ServerCombatStats {
                shots_judged: 50,
                client_assisted_hits: 14,
                instant_settles: 48,
                multi_arrow_waits: 2,
                broken_arrow_fallbacks: 3,
                reload_lock_resyncs: 1,
                netrate_synced_targets: 18,
                netrate_animated_targets: 18,
                netrate_tick_ms: 0.32,
                ..ServerCombatStats::default()
            },
            process: ServerProcessStats {
                pid: 4242,
                rss_mb: 10_240.0,
                pss_mb: Some(9_900.0),
                private_dirty_mb: Some(9_750.0),
                shared_clean_mb: Some(320.0),
                swap_mb: 512.0,
                threads: 28,
                cpu_total_pct: 42.5,
                save_size_mb: Some(84.2),
                last_autosave_freeze_ms: Some(11.4),
                last_autosave_wall_ms: Some(4_210.0),
                last_autosave_ok: Some(true),
                ..ServerProcessStats::default()
            },
            telemetry_us_per_min: 1_200.0,
            telemetry_overhead_pct: 0.002,
        };
        let proj = frame.to_metric_map();
        assert_eq!(proj.get(&MetricId::ServerOpenBedCount), Some(&42.0));
        assert_eq!(proj.get(&MetricId::CombatInstantSettlePct), Some(&96.0));
        assert_eq!(proj.get(&MetricId::ServerTelemetryCostUsPerMin), Some(&1_200.0));

        let single_file = dir.join("telemetry-latest.json");
        std::fs::write(&single_file, serde_json::to_string_pretty(&frame).unwrap()).unwrap();
        let rep = store.ingest_file(&single_file).unwrap();
        assert_eq!(rep.server_frames_ingested, 1);
        assert_eq!(rep.skipped_lines, 0);

        let frames = store
            .query_server_frames(Some("Ragnarok"), None, None, Some(5))
            .unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0], frame);

        let sum = store.summary().unwrap();
        assert_eq!(sum.total_runs, 3);
        assert_eq!(sum.stock_runs, 1);
        assert_eq!(sum.ours_runs, 2);
        assert_eq!(sum.server_frames, 1);

        // Client frame metric projection check.
        let cframe = ClientTelemetryFrame {
            schema_version: TELEMETRY_SCHEMA_VERSION,
            timestamp_ms: 1_796_601_600_000,
            map: "TheIsland".into(),
            renderer: Renderer::Vulkan,
            resolution: "2560x1440".into(),
            quality: "Epic".into(),
            gpu_name: "RTX 3070".into(),
            pacing: compute_frame_pacing(&[8.0, 8.2, 8.1, 16.0]),
            gt_ms: 3.1,
            rt_ms: 2.9,
            rhi_ms: 0.8,
            gpu_ms: 7.4,
            draw_calls: 1200,
            triangles: 4_500_000,
            occlusion_queries: 120,
            vram_used_mb: 5800.0,
            vram_budget_mb: 7200.0,
            vram_spill_mb: 0.0,
            gpu_util_pct: 97.0,
            gpu_power_w: 210.0,
            gpu_temp_c: 68.0,
            working_set_mb: 7100.0,
            pso_stalls: 0,
            pso_stall_ms: 0.0,
            extra: BTreeMap::new(),
        };
        let cproj = cframe.to_metric_map();
        assert!(cproj.get(&MetricId::ClientFpsPerWatt).unwrap() > &0.4);
        store.append_client_frame(&cframe).unwrap();
        assert_eq!(store.summary().unwrap().client_frames, 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn utc_day_matches_known_dates() {
        assert_eq!(utc_day_from_ms(0), "1970-01-01");
        assert_eq!(utc_day_from_ms(951_782_400_000), "2000-02-29");
        assert_eq!(utc_day_from_ms(1_796_601_600_000), "2026-12-07");
    }
}
