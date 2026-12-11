//! CLI binary `ark-vk-pipeline` for replaying Track 26 D3D12 PSO manifests on Vulkan 1.3
//! and running the end-to-end real-shader selftest + `ark-render-lint E010` pixel-exact gate.
//!
//! Usage:
//! - `ark-vk-pipeline replay-manifest <manifest.json> --out <dir> [--cache-dir <dir>] [--icd <path>] [--width <W>] [--height <H>] [--json]`
//! - `ark-vk-pipeline selftest [--out <dir>] [--cache-dir <dir>] [--icd <path>] [--json]`

use std::path::PathBuf;
use std::process::ExitCode;

use ark_vk_pipeline::capture_replay::{replay_capture, CaptureReplayOptions};
use ark_vk_pipeline::replay::{replay_manifest, ReplayOptions};
use ark_vk_pipeline::selftest::{run_selftest, SelftestOptions};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(code) => code,
        Err(msg) => {
            eprintln!("error: {msg}");
            ExitCode::from(2)
        }
    }
}

fn run(args: &[String]) -> Result<ExitCode, String> {
    if args.is_empty() || args[0] == "-h" || args[0] == "--help" || args[0] == "help" {
        print_usage();
        return Ok(ExitCode::SUCCESS);
    }

    match args[0].as_str() {
        "replay-manifest" => cmd_replay_manifest(&args[1..]),
        "replay-capture" => cmd_replay_capture(&args[1..]),
        "selftest" => cmd_selftest(&args[1..]),
        other => Err(format!(
            "unknown subcommand `{other}` (run `ark-vk-pipeline --help` for usage)"
        )),
    }
}

fn cmd_replay_manifest(args: &[String]) -> Result<ExitCode, String> {
    let mut manifest_path: Option<PathBuf> = None;
    let mut out_dir: Option<PathBuf> = None;
    let mut cache_dir: Option<PathBuf> = None;
    let mut icd_override: Option<PathBuf> = None;
    let mut width: u32 = 64;
    let mut height: u32 = 64;
    let mut validate_spirv = true;
    let mut json_output = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--out" => {
                i += 1;
                let val = args.get(i).ok_or("--out requires a directory path")?;
                out_dir = Some(PathBuf::from(val));
            }
            "--cache-dir" => {
                i += 1;
                let val = args.get(i).ok_or("--cache-dir requires a directory path")?;
                cache_dir = Some(PathBuf::from(val));
            }
            "--icd" => {
                i += 1;
                let val = args.get(i).ok_or("--icd requires a Vulkan ICD JSON path")?;
                icd_override = Some(PathBuf::from(val));
            }
            "--width" => {
                i += 1;
                let val = args.get(i).ok_or("--width requires a u32")?;
                width = val
                    .parse::<u32>()
                    .map_err(|_| format!("invalid --width `{val}`"))?;
            }
            "--height" => {
                i += 1;
                let val = args.get(i).ok_or("--height requires a u32")?;
                height = val
                    .parse::<u32>()
                    .map_err(|_| format!("invalid --height `{val}`"))?;
            }
            "--no-validate" => validate_spirv = false,
            "--json" => json_output = true,
            "-h" | "--help" => {
                println!(
                    "Usage: ark-vk-pipeline replay-manifest <manifest.json> --out <dir> [--cache-dir <dir>] [--icd <path>] [--width W] [--height H] [--no-validate] [--json]"
                );
                return Ok(ExitCode::SUCCESS);
            }
            flag if flag.starts_with('-') => {
                return Err(format!("unknown flag `{flag}` for `replay-manifest`"));
            }
            pos => {
                if manifest_path.is_some() {
                    return Err(format!("unexpected extra argument `{pos}`"));
                }
                manifest_path = Some(PathBuf::from(pos));
            }
        }
        i += 1;
    }

    let manifest_path = manifest_path.ok_or("missing <manifest.json> argument")?;
    let out_dir = out_dir.ok_or("missing required --out <dir> argument")?;

    let opts = ReplayOptions {
        out_dir,
        cache_dir,
        icd_override,
        width: width.max(1),
        height: height.max(1),
        validate_spirv,
    };

    let report = replay_manifest(&manifest_path, &opts).map_err(|e| e.to_string())?;
    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
        );
    } else {
        println!(
            "ark-vk-pipeline replay-manifest PASS | device={} (Vulkan {})",
            report.driver.device_name, report.driver.api_version
        );
        println!(
            "  shaders: {} translated ({} validated) | PSOs: {} compiled ({} skipped) | passes executed: {} | GPU total: {:.3} ms",
            report.shaders_translated,
            report.shaders_validated,
            report.psos_compiled,
            report.psos_skipped_unsupported,
            report.passes_executed,
            report.total_gpu_time_ms,
        );
        println!(
            "  cache: spirv hits/misses={}/{} | vk_pso disk_warm/cold={}/{} | master_cache={} B",
            report.cache_stats.spirv_hits,
            report.cache_stats.spirv_misses,
            report.cache_stats.pipeline_disk_warm_hits,
            report.cache_stats.pipeline_disk_cold_builds,
            report.cache_stats.master_cache_flushed_bytes,
        );
        println!("  out: {}", report.out_dir);
    }
    Ok(ExitCode::SUCCESS)
}

fn cmd_replay_capture(args: &[String]) -> Result<ExitCode, String> {
    let mut capture_dir: Option<PathBuf> = None;
    let mut manifest_path: Option<PathBuf> = None;
    let mut max_passes: Option<usize> = None;
    let mut validate_layer = false;
    let mut json_output = false;
    let mut cache_dir: Option<PathBuf> = None;
    let mut icd_override: Option<PathBuf> = None;
    let mut out_dir: Option<PathBuf> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--capture" => {
                i += 1;
                let val = args.get(i).ok_or("--capture requires a directory path")?;
                capture_dir = Some(PathBuf::from(val));
            }
            "--manifest" => {
                i += 1;
                let val = args.get(i).ok_or("--manifest requires a path")?;
                manifest_path = Some(PathBuf::from(val));
            }
            "--max-passes" => {
                i += 1;
                let val = args.get(i).ok_or("--max-passes requires a count")?;
                max_passes = Some(
                    val.parse::<usize>()
                        .map_err(|_| format!("invalid --max-passes `{val}`"))?,
                );
            }
            "--validate" => validate_layer = true,
            "--cache-dir" => {
                i += 1;
                let val = args.get(i).ok_or("--cache-dir requires a directory path")?;
                cache_dir = Some(PathBuf::from(val));
            }
            "--icd" => {
                i += 1;
                let val = args.get(i).ok_or("--icd requires a Vulkan ICD JSON path")?;
                icd_override = Some(PathBuf::from(val));
            }
            "--out" => {
                i += 1;
                let val = args.get(i).ok_or("--out requires a directory path")?;
                out_dir = Some(PathBuf::from(val));
            }
            "--json" => json_output = true,
            "-h" | "--help" => {
                println!(
                    "Usage: ark-vk-pipeline replay-capture --capture <dir> [--manifest <path>] [--max-passes N] [--validate] [--cache-dir <dir>] [--icd <path>] [--out <dir>] [--json]"
                );
                return Ok(ExitCode::SUCCESS);
            }
            flag if flag.starts_with('-') => {
                return Err(format!("unknown flag `{flag}` for `replay-capture`"));
            }
            pos => {
                if capture_dir.is_some() {
                    return Err(format!("unexpected extra argument `{pos}`"));
                }
                capture_dir = Some(PathBuf::from(pos));
            }
        }
        i += 1;
    }

    let capture_dir = capture_dir.ok_or("missing required --capture <dir> argument")?;
    let opts = CaptureReplayOptions {
        capture_dir,
        manifest_path,
        max_passes,
        validate_layer,
        icd_override,
        cache_dir,
    };
    let report = replay_capture(&opts).map_err(|e| e.to_string())?;

    if let Some(out) = &out_dir {
        std::fs::create_dir_all(out).map_err(|e| e.to_string())?;
        let json = serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?;
        std::fs::write(out.join("capture_replay_report.json"), json).map_err(|e| e.to_string())?;
    }

    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
        );
    } else {
        let device = report
            .driver
            .as_ref()
            .map_or_else(|| "<none>".to_owned(), |d| d.device_name.clone());
        let status = if report.passed { "PASS" } else { "FAIL" };
        println!(
            "ark-vk-pipeline replay-capture {status} | device={device} cpu={} validation_active={} validation_errors={}",
            report.is_cpu_device, report.validation_layer_active, report.validation_errors
        );
        println!(
            "  passes: {}/{} replayed | events: {} with_pso ({} without) | PSOs: {} ok (map_fail={} spirv_fail={} other_fail={} missing={})",
            report.passes_replayed,
            report.passes_in_manifest,
            report.events_with_pso,
            report.events_without_pso,
            report.psos_registered_ok,
            report.psos_failed_pso_map,
            report.psos_failed_spirv_invalid,
            report.psos_failed_other,
            report.psos_missing_record
        );
        println!(
            "  executed_on_vulkan={} zero_tdr_fail_closed={} native_only={} skipped_not_ready={} unbound_after_real={} execution_failed={} bound_build_failed={} vk_submits={} panics={}",
            report.submits_executed_on_vulkan,
            report.zero_tdr_fail_closed,
            report.native_only_routed,
            report.skipped_not_ready,
            report.unbound_after_real_resources,
            report.execution_failed,
            report.bound_build_failed,
            report.vk_submit_count,
            report.panics
        );
        println!(
            "  resources imported ok={} failed={} | shaders_loaded={} root_sigs_loaded={}",
            report.resources_imported_ok,
            report.resources_import_failed,
            report.shaders_loaded,
            report.root_signatures_loaded
        );
        for (reason, count) in &report.bound_build_failed_reasons {
            println!("  bound_build_failed[{reason}] = {count}");
        }
        for note in &report.failure_notes {
            println!("  note: {note}");
        }
    }
    Ok(if report.passed { ExitCode::SUCCESS } else { ExitCode::from(1) })
}

fn cmd_selftest(args: &[String]) -> Result<ExitCode, String> {
    let mut out_dir: Option<PathBuf> = None;
    let mut cache_dir: Option<PathBuf> = None;
    let mut icd_override: Option<PathBuf> = None;
    let mut json_output = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--out" => {
                i += 1;
                let val = args.get(i).ok_or("--out requires a directory path")?;
                out_dir = Some(PathBuf::from(val));
            }
            "--cache-dir" => {
                i += 1;
                let val = args.get(i).ok_or("--cache-dir requires a directory path")?;
                cache_dir = Some(PathBuf::from(val));
            }
            "--icd" => {
                i += 1;
                let val = args.get(i).ok_or("--icd requires a Vulkan ICD JSON path")?;
                icd_override = Some(PathBuf::from(val));
            }
            "--json" => json_output = true,
            "-h" | "--help" => {
                println!(
                    "Usage: ark-vk-pipeline selftest [--out <dir>] [--cache-dir <dir>] [--icd <path>] [--json]"
                );
                return Ok(ExitCode::SUCCESS);
            }
            other => return Err(format!("unknown argument `{other}` for `selftest`")),
        }
        i += 1;
    }

    let out_dir = out_dir.unwrap_or_else(|| {
        std::env::temp_dir().join(format!("ark-vk-pipeline-selftest-{}", std::process::id()))
    });
    let opts = SelftestOptions {
        out_dir,
        cache_dir,
        icd_override,
    };

    let report = run_selftest(&opts).map_err(|e| e.to_string())?;
    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
        );
    } else {
        println!(
            "ark-vk-pipeline selftest | device={} (Vulkan {}, uuid={})",
            report.driver.device_name,
            report.driver.api_version,
            report.driver.pipeline_cache_uuid_hex
        );
        for c in &report.cases {
            let status = if c.passed { "PASS" } else { "FAIL" };
            println!(
                "  [{status}] {:<40} | {:<24} | checks={:<6} | max_err={:.2e} | gpu={:.3} ms | {}",
                c.name, c.kind, c.assertions_checked, c.max_abs_error, c.gpu_time_ms, c.detail
            );
        }
        println!(
            "  E010 pixel-exact gate: passed={} pixel_exact={} deltaE_mean={:.6} deltaE_max={:.6} ssim={:.6} failing_tiles={}",
            report.graphics_e010.passed,
            report.graphics_e010.pixel_exact,
            report.graphics_e010.delta_e_mean,
            report.graphics_e010.delta_e_max,
            report.graphics_e010.ssim,
            report.graphics_e010.failing_tile_count,
        );
        println!(
            "  PipelineCache: cold_builds={} flushed={} B -> warm_loaded={} B warm_pso_hits={} spirv_hits={}",
            report.cold_cache_stats.pipeline_disk_cold_builds,
            report.cold_cache_stats.master_cache_flushed_bytes,
            report.warm_cache_stats.master_cache_loaded_bytes,
            report.warm_cache_stats.pipeline_disk_warm_hits,
            report.warm_cache_stats.spirv_hits,
        );
        println!(
            "Summary: {}/{} passed, {} failed | artifacts: {}",
            report.passed_cases, report.total_cases, report.failed_cases, report.out_dir
        );
    }

    if report.failed_cases == 0 {
        Ok(ExitCode::SUCCESS)
    } else {
        Ok(ExitCode::from(1))
    }
}

fn print_usage() {
    println!(
        "\
ark-vk-pipeline — Vulkan 1.3 Real-Shader PSO Translator & Pass Executor

USAGE:
    ark-vk-pipeline replay-manifest <manifest.json> --out <dir> [--cache-dir <dir>] [--icd <path>] [--width W] [--height H] [--json]
    ark-vk-pipeline replay-capture --capture <dir> [--manifest <path>] [--max-passes N] [--validate] [--json]
    ark-vk-pipeline selftest [--out <dir>] [--cache-dir <dir>] [--icd <path>] [--json]"
    );
}
