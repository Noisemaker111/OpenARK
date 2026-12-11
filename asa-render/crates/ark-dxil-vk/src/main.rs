//! `ark-dxil-vk` CLI:
//! - `translate <input.dxil|dir> --out <dir> [--validate] [--optimize[=size|perf]] [--cache-dir <dir>] [--bindless] [--summary-out <path>]`
//! - `difftest [--icd <path>] [--json]`

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use serde::Serialize;

use ark_dxil_vk::cache::SpirvDiskCache;
use ark_dxil_vk::difftest::{run_difftest, run_difftest_optimized};
use ark_dxil_vk::translator::{
    dxil_spirv_version, translate_dxil, BindingModel, BoundResource, TranslateOptions,
};
use ark_dxil_vk::spirv_opt::{OptLevel, OptimizeMetrics};
use ark_dxil_vk::validate::validate_spirv;

#[derive(Debug, Serialize)]
struct ShaderTranslateEntry {
    input_path: String,
    output_spv: Option<String>,
    sha256: Option<String>,
    stage: Option<String>,
    shader_model: Option<String>,
    profile: Option<String>,
    entry_point: Option<String>,
    spv_bytes: Option<usize>,
    push_constant_words: Option<u32>,
    bindings: Vec<BoundResource>,
    cache_hit: bool,
    status: String,
    validated: Option<bool>,
    validator: Option<String>,
    error: Option<String>,
    opt_metrics: Option<OptimizeMetrics>,
}

#[derive(Debug, Serialize)]
struct BatchTranslateSummary {
    backend: String,
    dxil_spirv_version: String,
    binding_model: BindingModel,
    validate_requested: bool,
    total: usize,
    translated: usize,
    failed: usize,
    validated: usize,
    validation_failed: usize,
    cache_hits: usize,
    cache_misses: usize,
    optimized_applied: usize,
    total_raw_words: usize,
    total_opt_words: usize,
    total_raw_bytes: usize,
    total_opt_bytes: usize,
    by_stage: BTreeMap<String, usize>,
    by_shader_model: BTreeMap<String, usize>,
    shaders: Vec<ShaderTranslateEntry>,
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() || args[0] == "--help" || args[0] == "-h" {
        print_usage();
        return ExitCode::SUCCESS;
    }

    match args[0].as_str() {
        "translate" => run_translate_cmd(&args[1..]),
        "difftest" => run_difftest_cmd(&args[1..]),
        other => {
            eprintln!("unknown subcommand `{other}`");
            print_usage();
            ExitCode::from(2)
        }
    }
}

fn print_usage() {
    let (maj, min, pat) = dxil_spirv_version();
    println!(
        "ark-dxil-vk (VKD3D-Proton dxil-spirv {maj}.{min}.{pat})\n\
         \n\
         Usage:\n\
           ark-dxil-vk translate <input.dxil|dir> --out <dir> [--validate] [--optimize[=size|perf]] [--cache-dir <dir>] [--bindless] [--summary-out <path>]\n\
           ark-dxil-vk difftest [--icd <path>] [--json] [--optimize]"
    );
}

fn run_translate_cmd(args: &[String]) -> ExitCode {
    let mut input: Option<PathBuf> = None;
    let mut out_dir: Option<PathBuf> = None;
    let mut cache_dir: Option<PathBuf> = None;
    let mut summary_out: Option<PathBuf> = None;
    let mut validate = false;
    let mut bindless = false;
    let mut texel_buffers = false;
    let mut opt_level: Option<OptLevel> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--out" | "-o" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("--out requires a directory path");
                    return ExitCode::from(2);
                }
                out_dir = Some(PathBuf::from(&args[i]));
            }
            "--cache-dir" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("--cache-dir requires a directory path");
                    return ExitCode::from(2);
                }
                cache_dir = Some(PathBuf::from(&args[i]));
            }
            "--summary-out" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("--summary-out requires a file path");
                    return ExitCode::from(2);
                }
                summary_out = Some(PathBuf::from(&args[i]));
            }
            "--validate" => validate = true,
            "--optimize" => opt_level = Some(OptLevel::Size),
            flag if flag.starts_with("--optimize=") => {
                match OptLevel::parse(&flag["--optimize=".len()..]) {
                    Some(l) if l != OptLevel::None => opt_level = Some(l),
                    _ => {
                        eprintln!("--optimize expects =[size|perf]");
                        return ExitCode::from(2);
                    }
                }
            }
            "--opt-level" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("--opt-level requires size|perf");
                    return ExitCode::from(2);
                }
                match OptLevel::parse(&args[i]) {
                    Some(l) if l != OptLevel::None => opt_level = Some(l),
                    _ => {
                        eprintln!("--opt-level expects size|perf");
                        return ExitCode::from(2);
                    }
                }
            }
            "--bindless" => bindless = true,
            "--texel-buffers" => texel_buffers = true,
            flag if flag.starts_with('-') => {
                eprintln!("unknown flag `{flag}`");
                return ExitCode::from(2);
            }
            positional => {
                if input.is_none() {
                    input = Some(PathBuf::from(positional));
                } else {
                    eprintln!("unexpected extra positional argument `{positional}`");
                    return ExitCode::from(2);
                }
            }
        }
        i += 1;
    }

    let Some(input) = input else {
        eprintln!("translate requires <input.dxil|dir>");
        return ExitCode::from(2);
    };
    let Some(out_dir) = out_dir else {
        eprintln!("translate requires --out <dir>");
        return ExitCode::from(2);
    };

    if let Err(e) = fs::create_dir_all(&out_dir) {
        eprintln!("failed to create --out dir {}: {e}", out_dir.display());
        return ExitCode::FAILURE;
    }

    let files = match collect_shader_inputs(&input) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("failed to enumerate {}: {e}", input.display());
            return ExitCode::FAILURE;
        }
    };

    let options = TranslateOptions {
        binding_model: if bindless {
            BindingModel::BindlessVkd3d
        } else {
            BindingModel::Direct
        },
        ssbo_buffers: !texel_buffers,
        optimize_spirv: opt_level.is_some(),
        spirv_opt_level: opt_level.unwrap_or_default(),
        ..TranslateOptions::default()
    };

    let cache = match cache_dir {
        Some(dir) => match SpirvDiskCache::open(&dir) {
            Ok(c) => Some(c),
            Err(e) => {
                eprintln!("failed to open cache {}: {e}", dir.display());
                return ExitCode::FAILURE;
            }
        },
        None => None,
    };

    let mut translated_cnt = 0usize;
    let mut failed_cnt = 0usize;
    let mut validated_cnt = 0usize;
    let mut validation_failed_cnt = 0usize;
    let mut cache_hits = 0usize;
    let mut cache_misses = 0usize;
    let mut optimized_applied = 0usize;
    let mut total_raw_words = 0usize;
    let mut total_opt_words = 0usize;
    let mut by_stage: BTreeMap<String, usize> = BTreeMap::new();
    let mut by_shader_model: BTreeMap<String, usize> = BTreeMap::new();
    let mut entries = Vec::with_capacity(files.len());

    let input_root = if input.is_dir() {
        input.clone()
    } else {
        input.parent().unwrap_or_else(|| Path::new(".")).to_path_buf()
    };

    for path in files {
        let rel = path
            .strip_prefix(&input_root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");

        let bytes = match fs::read(&path) {
            Ok(b) => b,
            Err(e) => {
                failed_cnt += 1;
                entries.push(ShaderTranslateEntry {
                    input_path: rel,
                    output_spv: None,
                    sha256: None,
                    stage: None,
                    shader_model: None,
                    profile: None,
                    entry_point: None,
                    spv_bytes: None,
                    push_constant_words: None,
                    bindings: Vec::new(),
                    cache_hit: false,
                    status: "read_error".to_string(),
                    validated: None,
                    validator: None,
                    error: Some(e.to_string()),
                    opt_metrics: None,
                });
                continue;
            }
        };

        let trans_res = match &cache {
            Some(c) => c
                .get_or_translate(&bytes, &options)
                .map_err(|e| e.to_string()),
            None => translate_dxil(&bytes, &options)
                .map(|s| (s, false))
                .map_err(|e| e.to_string()),
        };

        match trans_res {
            Ok((shader, hit)) => {
                if hit {
                    cache_hits += 1;
                } else {
                    cache_misses += 1;
                }

                let entry_opt_metrics = shader.opt_metrics.clone();
                if let Some(m) = &entry_opt_metrics {
                    total_raw_words += m.raw_words;
                    total_opt_words += m.opt_words;
                    if m.applied {
                        optimized_applied += 1;
                    }
                }

                let stage_key = shader.stage.display_name().to_string();
                let sm_key = shader.shader_model.sm_string();
                *by_stage.entry(stage_key.clone()).or_insert(0) += 1;
                *by_shader_model.entry(sm_key.clone()).or_insert(0) += 1;

                let rel_spv = Path::new(&rel).with_extension("spv");
                let out_spv_path = out_dir.join(&rel_spv);
                if let Some(parent) = out_spv_path.parent() {
                    let _ = fs::create_dir_all(parent);
                }

                let spv_bytes = shader.spirv_bytes();
                if let Err(e) = fs::write(&out_spv_path, &spv_bytes) {
                    failed_cnt += 1;
                    entries.push(ShaderTranslateEntry {
                        input_path: rel,
                        output_spv: None,
                        sha256: Some(shader.reflection.sha256),
                        stage: Some(stage_key),
                        shader_model: Some(sm_key),
                        profile: Some(shader.reflection.profile),
                        entry_point: Some(shader.entry_point),
                        spv_bytes: Some(spv_bytes.len()),
                        push_constant_words: Some(shader.push_constant_words),
                        bindings: shader.bindings,
                        cache_hit: hit,
                        status: "write_error".to_string(),
                        validated: None,
                        validator: None,
                        error: Some(e.to_string()),
                        opt_metrics: entry_opt_metrics,
                    });
                    continue;
                }

                // Write deterministic reflection sidecar next to .spv.
                let reflect_path = out_spv_path.with_extension("reflect.json");
                if let Ok(reflect_json) = serde_json::to_string_pretty(&shader) {
                    let _ = fs::write(&reflect_path, reflect_json);
                }

                let (val_ok, val_name, val_err) = if validate {
                    let rep = validate_spirv(&shader.spirv, false);
                    if rep.valid {
                        validated_cnt += 1;
                        (Some(true), Some(rep.validator), None)
                    } else {
                        validation_failed_cnt += 1;
                        (Some(false), Some(rep.validator), rep.message)
                    }
                } else {
                    (None, None, None)
                };

                translated_cnt += 1;
                let status = if val_ok == Some(false) {
                    "validation_failed"
                } else {
                    "ok"
                };

                entries.push(ShaderTranslateEntry {
                    input_path: rel,
                    output_spv: Some(rel_spv.to_string_lossy().replace('\\', "/")),
                    sha256: Some(shader.reflection.sha256),
                    stage: Some(stage_key),
                    shader_model: Some(sm_key),
                    profile: Some(shader.reflection.profile),
                    entry_point: Some(shader.entry_point),
                    spv_bytes: Some(spv_bytes.len()),
                    push_constant_words: Some(shader.push_constant_words),
                    bindings: shader.bindings,
                    cache_hit: hit,
                    status: status.to_string(),
                    validated: val_ok,
                    validator: val_name,
                    error: val_err,
                    opt_metrics: entry_opt_metrics,
                });
            }
            Err(err) => {
                failed_cnt += 1;
                entries.push(ShaderTranslateEntry {
                    input_path: rel,
                    output_spv: None,
                    sha256: Some(ark_dxil_vk::dxil_container::sha256_hex(&bytes)),
                    stage: None,
                    shader_model: None,
                    profile: None,
                    entry_point: None,
                    spv_bytes: None,
                    push_constant_words: None,
                    bindings: Vec::new(),
                    cache_hit: false,
                    status: "translate_error".to_string(),
                    validated: None,
                    validator: None,
                    error: Some(err),
                    opt_metrics: None,
                });
            }
        }
    }

    let (maj, min, pat) = dxil_spirv_version();
    let summary = BatchTranslateSummary {
        backend: "vkd3d-proton/dxil-spirv-c".to_string(),
        dxil_spirv_version: format!("{maj}.{min}.{pat}"),
        binding_model: options.binding_model,
        validate_requested: validate,
        total: entries.len(),
        translated: translated_cnt,
        failed: failed_cnt,
        validated: validated_cnt,
        validation_failed: validation_failed_cnt,
        cache_hits,
        cache_misses,
        optimized_applied,
        total_raw_words,
        total_opt_words,
        total_raw_bytes: total_raw_words * 4,
        total_opt_bytes: total_opt_words * 4,
        by_stage,
        by_shader_model,
        shaders: entries,
    };

    let json = serde_json::to_string_pretty(&summary).expect("serialize BatchTranslateSummary");
    let summary_path = summary_out.unwrap_or_else(|| out_dir.join("summary.json"));
    if let Err(e) = fs::write(&summary_path, &json) {
        eprintln!("failed to write summary {}: {e}", summary_path.display());
        return ExitCode::FAILURE;
    }
    println!("{json}");

    if failed_cnt > 0 || validation_failed_cnt > 0 {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn collect_shader_inputs(root: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    if root.is_file() {
        out.push(root.to_path_buf());
        return Ok(out);
    }
    walk_shader_dir(root, &mut out)?;
    out.sort();
    Ok(out)
}

fn walk_shader_dir(dir: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)?
        .filter_map(|e| e.ok().map(|de| de.path()))
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            walk_shader_dir(&path, out)?;
        } else if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            let ext_lower = ext.to_ascii_lowercase();
            if matches!(ext_lower.as_str(), "dxil" | "dxbc" | "cso") {
                out.push(path);
            }
        }
    }
    Ok(())
}

fn run_difftest_cmd(args: &[String]) -> ExitCode {
    let mut icd: Option<PathBuf> = None;
    let mut json_mode = false;
    let mut optimized = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--icd" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("--icd requires a path to a Vulkan ICD JSON");
                    return ExitCode::from(2);
                }
                icd = Some(PathBuf::from(&args[i]));
            }
            "--json" => json_mode = true,
            "--optimize" => optimized = true,
            flag => {
                eprintln!("unknown difftest flag `{flag}`");
                return ExitCode::from(2);
            }
        }
        i += 1;
    }

    let result = if optimized {
        run_difftest_optimized(icd.as_deref())
    } else {
        run_difftest(icd.as_deref())
    };
    match result {
        Ok(report) => {
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&report).expect("serialize DifftestReport")
                );
            } else {
                println!(
                    "ark-dxil-vk difftest: {} (Vulkan {}, subgroup_size={}, mesh_shader={})",
                    report.device_name,
                    report.vulkan_api_version,
                    report.subgroup_size,
                    report.mesh_shader_supported
                );
                for c in &report.cases {
                    let tag = if c.passed { "PASS" } else { "FAIL" };
                    println!(
                        "  [{tag}] {:28} {:14} ({:4} assertions) [{}] — {}",
                        c.name, c.profile, c.assertions_checked, c.validated_by, c.detail
                    );
                }
                println!(
                    "Summary: {}/{} passed, {} failed",
                    report.passed_cases, report.total_cases, report.failed_cases
                );
            }
            if report.failed_cases == 0 {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Err(e) => {
            eprintln!("difftest error: {e}");
            ExitCode::FAILURE
        }
    }
}
