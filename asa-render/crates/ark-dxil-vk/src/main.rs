//! `ark-dxil-vk` CLI:
//! - `translate <input.dxil|dir> --out <spv-dir> [--validate] [--optimize[=size|perf]] [--cache-dir <dir>] [--bindless] [--summary-out <path>] [--json-out <path>]`
//! - `batch` is an alias for `translate` (the batch translator).
//! - `inspect <input.dxil> [--out <path>] [--json-out <path>]` — translate one shader in memory and emit its reflection JSON.
//! - `difftest [--icd <path>] [--json] [--optimize] [--out <path>]`
//!
//! `--out <path>` on `difftest`/`inspect` (and `--json-out`/`--summary-out` on
//! `translate`, whose `--out` is the SPIR-V output directory) writes the JSON
//! report atomically (tmp + rename, parent dirs created) so native
//! dxil-spirv/Mesa/driver stdout chatter can never corrupt machine-readable
//! output. Stdout output is unchanged when the file flag is omitted.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::Write as _;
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
        "translate" | "batch" => run_translate_cmd(&args[1..]),
        "inspect" => run_inspect_cmd(&args[1..]),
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
           ark-dxil-vk translate <input.dxil|dir> --out <spv-dir> [--validate] [--optimize[=size|perf]] [--cache-dir <dir>] [--bindless] [--summary-out <path>] [--json-out <path>]\n\
           ark-dxil-vk batch <input.dxil|dir> --out <spv-dir> [...]  (alias for translate)\n\
           ark-dxil-vk inspect <input.dxil> [--out <path>] [--json-out <path>]\n\
           ark-dxil-vk difftest [--icd <path>] [--json] [--optimize] [--out <path>]"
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
            "--summary-out" | "--json-out" => {
                let flag = args[i].clone();
                i += 1;
                if i >= args.len() {
                    eprintln!("{flag} requires a file path");
                    return ExitCode::from(2);
                }
                let next = PathBuf::from(&args[i]);
                if let Some(existing) = &summary_out {
                    if *existing != next {
                        eprintln!(
                            "conflicting {flag} {} (already set to {})",
                            next.display(),
                            existing.display()
                        );
                        return ExitCode::from(2);
                    }
                }
                summary_out = Some(next);
            }
            flag if flag.starts_with("--summary-out=") || flag.starts_with("--json-out=") => {
                let value = flag.split_once('=').map(|(_, v)| v).unwrap_or_default();
                if value.is_empty() {
                    eprintln!("{flag} requires a file path");
                    return ExitCode::from(2);
                }
                let next = PathBuf::from(value);
                if let Some(existing) = &summary_out {
                    if *existing != next {
                        eprintln!(
                            "conflicting {} {} (already set to {})",
                            flag.split('=').next().unwrap_or("--json-out"),
                            next.display(),
                            existing.display()
                        );
                        return ExitCode::from(2);
                    }
                }
                summary_out = Some(next);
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
    if let Err(e) = write_json_atomic(&summary_path, &json) {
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

/// Write `contents` to `path` atomically: create parent dirs, write a
/// uniquely-named tmp file in the same directory, then rename over the
/// destination. Readers only ever see the old complete file or the new
/// complete file — never a torn write — and the tmp file is removed on error.
fn write_json_atomic(path: &Path, contents: &str) -> std::io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new(""));
    if !parent.as_os_str().is_empty() {
        fs::create_dir_all(parent)?;
    }
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "report.json".to_string());
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_name = format!(".{file_name}.{}.{nanos}.tmp", std::process::id());
    let tmp_path = parent.join(&tmp_name);

    let write_result = (|| {
        let mut tmp = fs::File::create(&tmp_path)?;
        tmp.write_all(contents.as_bytes())?;
        if !contents.ends_with('\n') {
            tmp.write_all(b"\n")?;
        }
        tmp.sync_all()?;
        drop(tmp);
        fs::rename(&tmp_path, path)
    })();
    if let Err(e) = write_result {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }
    Ok(())
}

#[derive(Debug, Serialize)]
struct InspectReport {
    backend: String,
    dxil_spirv_version: String,
    input_path: String,
    sha256: Option<String>,
    status: String,
    error: Option<String>,
    shader: Option<ark_dxil_vk::translator::TranslatedShader>,
}

fn run_inspect_cmd(args: &[String]) -> ExitCode {
    let mut input: Option<PathBuf> = None;
    let mut out_path: Option<PathBuf> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--out" | "--json-out" => {
                let flag = args[i].clone();
                i += 1;
                if i >= args.len() {
                    eprintln!("{flag} requires a file path");
                    return ExitCode::from(2);
                }
                out_path = Some(PathBuf::from(&args[i]));
            }
            flag if flag.starts_with("--out=") || flag.starts_with("--json-out=") => {
                let value = flag.split_once('=').map(|(_, v)| v).unwrap_or_default();
                if value.is_empty() {
                    eprintln!("{flag} requires a file path");
                    return ExitCode::from(2);
                }
                out_path = Some(PathBuf::from(value));
            }
            "-h" | "--help" => {
                println!(
                    "Usage: ark-dxil-vk inspect <input.dxil> [--out <path>] [--json-out <path>]"
                );
                return ExitCode::SUCCESS;
            }
            flag if flag.starts_with('-') => {
                eprintln!("unknown inspect flag `{flag}`");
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
        eprintln!("inspect requires <input.dxil>");
        return ExitCode::from(2);
    };

    let (maj, min, pat) = dxil_spirv_version();
    let version = format!("{maj}.{min}.{pat}");
    let (report, code) = match fs::read(&input) {
        Ok(bytes) => {
            let sha = ark_dxil_vk::dxil_container::sha256_hex(&bytes);
            match translate_dxil(&bytes, &TranslateOptions::default()) {
                Ok(shader) => (
                    InspectReport {
                        backend: "vkd3d-proton/dxil-spirv-c".to_string(),
                        dxil_spirv_version: version,
                        input_path: input.display().to_string(),
                        sha256: Some(sha),
                        status: "ok".to_string(),
                        error: None,
                        shader: Some(shader),
                    },
                    ExitCode::SUCCESS,
                ),
                Err(e) => (
                    InspectReport {
                        backend: "vkd3d-proton/dxil-spirv-c".to_string(),
                        dxil_spirv_version: version,
                        input_path: input.display().to_string(),
                        sha256: Some(sha),
                        status: "translate_error".to_string(),
                        error: Some(e.to_string()),
                        shader: None,
                    },
                    ExitCode::FAILURE,
                ),
            }
        }
        Err(e) => (
            InspectReport {
                backend: "vkd3d-proton/dxil-spirv-c".to_string(),
                dxil_spirv_version: version,
                input_path: input.display().to_string(),
                sha256: None,
                status: "read_error".to_string(),
                error: Some(e.to_string()),
                shader: None,
            },
            ExitCode::FAILURE,
        ),
    };

    let json = serde_json::to_string_pretty(&report).expect("serialize InspectReport");
    if let Some(path) = &out_path {
        if let Err(e) = write_json_atomic(path, &json) {
            eprintln!("failed to write inspect report {}: {e}", path.display());
            return ExitCode::FAILURE;
        }
        if code != ExitCode::SUCCESS {
            println!("{json}");
        }
    } else {
        println!("{json}");
    }
    code
}

fn run_difftest_cmd(args: &[String]) -> ExitCode {
    let mut icd: Option<PathBuf> = None;
    let mut json_path: Option<PathBuf> = None;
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
            "--out" | "--json-out" => {
                let flag = args[i].clone();
                i += 1;
                if i >= args.len() {
                    eprintln!("{flag} requires a file path");
                    return ExitCode::from(2);
                }
                json_path = Some(PathBuf::from(&args[i]));
            }
            flag if flag.starts_with("--out=") || flag.starts_with("--json-out=") => {
                let value = flag.split_once('=').map(|(_, v)| v).unwrap_or_default();
                if value.is_empty() {
                    eprintln!("{flag} requires a file path");
                    return ExitCode::from(2);
                }
                json_path = Some(PathBuf::from(value));
            }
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
            // Write the machine-readable report to --out first, atomically,
            // so native stdout chatter can never corrupt or truncate it.
            let report_json = if json_mode || json_path.is_some() {
                let json =
                    serde_json::to_string_pretty(&report).expect("serialize DifftestReport");
                if let Some(path) = &json_path {
                    if let Err(e) = write_json_atomic(path, &json) {
                        eprintln!(
                            "failed to write difftest report {}: {e}",
                            path.display()
                        );
                        return ExitCode::FAILURE;
                    }
                }
                Some(json)
            } else {
                None
            };
            if json_mode {
                if let Some(json) = &report_json {
                    println!("{json}");
                }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch_dir(name: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        env::temp_dir().join(format!(
            "ark-dxil-vk-atomic-test-{name}-{}-{nanos}",
            std::process::id()
        ))
    }

    #[test]
    fn write_json_atomic_creates_parent_dirs_and_writes_complete_json() {
        let dir = scratch_dir("parent");
        let path = dir.join("nested/deeper/report.json");
        write_json_atomic(&path, "{\"ok\":true}").expect("atomic write");
        let content = fs::read_to_string(&path).expect("report readable");
        assert_eq!(content, "{\"ok\":true}\n");
        let mut names: Vec<String> = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(|e| e.ok().map(|de| de.file_name().to_string_lossy().into_owned()))
            .collect();
        names.sort();
        assert_eq!(names, vec!["report.json".to_string()], "no tmp residue");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_json_atomic_overwrites_existing_destination() {
        let dir = scratch_dir("overwrite");
        let path = dir.join("report.json");
        write_json_atomic(&path, "{\"v\":1}").expect("first write");
        write_json_atomic(&path, "{\"v\":2}").expect("second write");
        let content = fs::read_to_string(&path).expect("report readable");
        assert_eq!(content, "{\"v\":2}\n");
        let leftovers: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|de| de.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "tmp residue: {leftovers:?}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_json_atomic_preserves_existing_trailing_newline() {
        let dir = scratch_dir("newline");
        let path = dir.join("report.json");
        write_json_atomic(&path, "{\"v\":3}\n").expect("write");
        let content = fs::read_to_string(&path).expect("report readable");
        assert_eq!(content, "{\"v\":3}\n");
        let _ = fs::remove_dir_all(&dir);
    }
}
