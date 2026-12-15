//! `arkthunks`: verification and coverage CLI for `ark-bp-thunks`.
//!
//! Subcommands:
//!   arkthunks verify <file|dir>... [--top-missing N] [--diag-out <file.jsonl>]
//!       Scans cooked `.uasset`/`.umap` files, reports exact static call-site coverage %
//!       (baseline `ark-bpvm` builtins vs `ArkNativeHost`), AND executes real cooked ARK/mod
//!       Blueprint functions with baseline `MemoryHost` vs `ArkNativeHost` to report the exact
//!       before/after executed-function jump and top remaining missing thunks.
//!   arkthunks coverage <census.json> [--top-missing N]
//!       Evaluates static call-site coverage of a saved `arkdiag thunk-census` JSON report.

use ark_bp_thunks::{ArkNativeHost, MissingThunkTracker, evaluate_census_coverage, is_supported_thunk};
use ark_bpvm::{MemoryHost, Value, Vm, VmError, load_package};
use ark_native_diag::boot_diag::{
    BootStartEvent, DiagEvent, DiagPayload, PhaseEvent, PhaseStatus, Severity, VerdictEvent,
    VerdictStatus, encode_jsonl,
};
use ark_native_diag::json::parse as parse_json;
use ark_native_diag::thunk_census::CensusBuilder;
use ark_package::Package;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

fn walk_packages(path: &Path, out: &mut Vec<PathBuf>) {
    if path.is_dir() {
        let Ok(rd) = std::fs::read_dir(path) else {
            return;
        };
        let mut kids: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
        kids.sort();
        for k in kids {
            walk_packages(&k, out);
        }
    } else if path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("uasset") || ext.eq_ignore_ascii_case("umap"))
    {
        out.push(path.to_path_buf());
    }
}

fn default_param_value(prop_class: &str) -> Value {
    match prop_class {
        "BoolProperty" => Value::Bool(false),
        "ByteProperty" => Value::Byte(1),
        "IntProperty" | "Int8Property" | "Int16Property" | "UInt16Property" | "UInt32Property" => Value::Int(1),
        "Int64Property" | "UInt64Property" => Value::Int64(1),
        "FloatProperty" => Value::Float(10.0),
        "DoubleProperty" => Value::Double(10.0),
        "StrProperty" => Value::Str("Test".into()),
        "NameProperty" => Value::Name("None".into()),
        "ArrayProperty" => Value::Array(Vec::new()),
        "ObjectProperty" | "WeakObjectProperty" => Value::Object(None),
        "ClassProperty" => Value::Class(None),
        _ => Value::None,
    }
}

fn is_scalar_input(prop_class: &str) -> bool {
    matches!(
        prop_class,
        "BoolProperty"
            | "ByteProperty"
            | "IntProperty"
            | "FloatProperty"
            | "DoubleProperty"
            | "StrProperty"
            | "NameProperty"
    )
}

#[derive(Default)]
struct RunCounts {
    tried: u64,
    ok: u64,
    missing_native: u64,
    other_err: u64,
    steps: u64,
}

fn cmd_verify(args: &[String]) -> i32 {
    let mut paths: Vec<PathBuf> = Vec::new();
    let mut top_missing: usize = 25;
    let mut diag_out: Option<PathBuf> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                println!("USAGE: arkthunks verify <file|dir>... [--top-missing N] [--diag-out <file.jsonl>]");
                return 0;
            }
            "--top-missing" => {
                i += 1;
                let Some(n) = args.get(i).and_then(|s| s.parse::<usize>().ok()) else {
                    eprintln!("arkthunks verify: --top-missing requires a non-negative integer");
                    return 2;
                };
                top_missing = n;
            }
            "--diag-out" => {
                i += 1;
                let Some(p) = args.get(i) else {
                    eprintln!("arkthunks verify: --diag-out requires a file path");
                    return 2;
                };
                diag_out = Some(PathBuf::from(p));
            }
            arg if arg.starts_with('-') => {
                eprintln!("arkthunks verify: unknown flag '{arg}'");
                return 2;
            }
            p => paths.push(PathBuf::from(p)),
        }
        i += 1;
    }

    if paths.is_empty() {
        eprintln!("arkthunks verify: provide at least one .uasset/.umap file or directory");
        return 2;
    }

    let t0 = Instant::now();
    let mut files = Vec::new();
    for p in &paths {
        walk_packages(p, &mut files);
    }

    let mut census_builder = CensusBuilder::new();
    let vm = Vm::new();
    let mut pkgs_loaded = 0u64;
    let mut baseline_scalar = RunCounts::default();
    let mut native_scalar = RunCounts::default();
    let mut baseline_all = RunCounts::default();
    let mut native_all = RunCounts::default();
    let mut merged_missing = MissingThunkTracker::new();
    let mut other_err_samples: Vec<String> = Vec::new();

    for file in &files {
        let Ok(bytes) = std::fs::read(file) else {
            continue;
        };
        let label = file.to_string_lossy().into_owned();
        census_builder.scan_bytes(&label, &bytes);

        let Ok(pkg) = Package::read(&bytes) else {
            continue;
        };
        let mut base_host = MemoryHost::new();
        base_host.fail_on_assert = false;
        let Ok(loaded) = load_package(&pkg, &bytes, &mut base_host) else {
            continue;
        };

        let mut native_host = ArkNativeHost::new();
        let Ok(_) = native_host.load_package(&pkg, &bytes) else {
            continue;
        };
        pkgs_loaded += 1;

        for (cls, fn_name) in &loaded.functions {
            if fn_name.starts_with("ExecuteUbergraph_") || fn_name.eq_ignore_ascii_case("UserConstructionScript") {
                continue;
            }
            let Some(cdef) = base_host.classes.get(&cls.to_ascii_lowercase()) else {
                continue;
            };
            let Some(compiled) = cdef.functions.get(&fn_name.to_ascii_lowercase()).cloned() else {
                continue;
            };
            if compiled.stmts.is_empty() {
                continue;
            }

            let input_params: Vec<_> = compiled
                .params
                .iter()
                .filter(|p| p.is_parm() && !p.is_out() && !p.is_return())
                .collect();
            let all_scalar = input_params.iter().all(|p| is_scalar_input(&p.prop_class));

            let build_args = || -> Vec<Value> {
                compiled
                    .params
                    .iter()
                    .filter(|p| p.is_parm() && !p.is_return())
                    .map(|p| default_param_value(&p.prop_class))
                    .collect()
            };

            // Baseline execution (MemoryHost)
            let base_obj = base_host.spawn_object(format!("Base_{cls}"), cls.clone());
            let mut base_args = build_args();
            baseline_all.tried += 1;
            if all_scalar {
                baseline_scalar.tried += 1;
            }
            match vm.exec_function(&mut base_host, base_obj, &compiled, &mut base_args) {
                Ok(res) => {
                    baseline_all.ok += 1;
                    baseline_all.steps += res.steps;
                    if all_scalar {
                        baseline_scalar.ok += 1;
                        baseline_scalar.steps += res.steps;
                    }
                }
                Err(VmError::FunctionNotFound { .. }) => {
                    baseline_all.missing_native += 1;
                    if all_scalar {
                        baseline_scalar.missing_native += 1;
                    }
                }
                Err(_) => {
                    baseline_all.other_err += 1;
                    if all_scalar {
                        baseline_scalar.other_err += 1;
                    }
                }
            }

            // ArkNativeHost execution
            let nat_obj = native_host.spawn_actor_at(cls, ark_bpvm::Vec3::ZERO, None);
            let mut nat_args = build_args();
            let caller = format!("{cls}::{fn_name}");
            native_host.set_active_caller(Some(&caller), Some(&label));
            native_all.tried += 1;
            if all_scalar {
                native_scalar.tried += 1;
            }
            match vm.exec_function(&mut native_host, nat_obj, &compiled, &mut nat_args) {
                Ok(res) => {
                    native_all.ok += 1;
                    native_all.steps += res.steps;
                    if all_scalar {
                        native_scalar.ok += 1;
                        native_scalar.steps += res.steps;
                    }
                }
                Err(VmError::FunctionNotFound { .. }) => {
                    native_all.missing_native += 1;
                    if all_scalar {
                        native_scalar.missing_native += 1;
                    }
                }
                Err(e) => {
                    native_all.other_err += 1;
                    if all_scalar {
                        native_scalar.other_err += 1;
                    }
                    if other_err_samples.len() < 10 {
                        other_err_samples.push(format!("{caller}: {e}"));
                    }
                }
            }
            native_host.set_active_caller(None, None);
        }

        merged_missing.merge(&native_host.missing_thunks());
    }

    let census_report = census_builder.finish(t0);
    let cov = evaluate_census_coverage(&census_report, top_missing);
    let elapsed_ms = t0.elapsed().as_secs_f64() * 1_000.0;

    let pct = |num: u64, den: u64| -> f64 {
        if den == 0 { 100.0 } else { (num as f64) * 100.0 / (den as f64) }
    };

    println!(
        "arkthunks verify: {pkgs_loaded} packages scanned in {:.2} s ({} scripts, {} native /Script/* calls, {} unique)",
        elapsed_ms / 1_000.0,
        census_report.scripts_decoded,
        cov.total_call_sites,
        cov.total_unique_thunks
    );
    println!(
        "  static call-site coverage: baseline ark-bpvm = {}/{} ({:.2}%) -> ArkNativeHost = {}/{} ({:.2}%, +{} calls / +{:.2} pp)",
        cov.builtin_call_sites,
        cov.total_call_sites,
        cov.builtin_percent(),
        cov.covered_call_sites,
        cov.total_call_sites,
        cov.covered_percent(),
        cov.covered_call_sites.saturating_sub(cov.builtin_call_sites),
        cov.covered_percent() - cov.builtin_percent()
    );
    println!(
        "  executed pure/scalar BP functions: baseline {}/{} ({:.2}%) -> ArkNativeHost {}/{} ({:.2}%, +{} funcs; missing_native {} -> {}, other_err {})",
        baseline_scalar.ok,
        baseline_scalar.tried,
        pct(baseline_scalar.ok, baseline_scalar.tried),
        native_scalar.ok,
        native_scalar.tried,
        pct(native_scalar.ok, native_scalar.tried),
        native_scalar.ok.saturating_sub(baseline_scalar.ok),
        baseline_scalar.missing_native,
        native_scalar.missing_native,
        native_scalar.other_err
    );
    println!(
        "  executed ALL non-ubergraph BP functions: baseline {}/{} ({:.2}%) -> ArkNativeHost {}/{} ({:.2}%, +{} funcs, {} VM steps; missing_native {} -> {}, other_err {})",
        baseline_all.ok,
        baseline_all.tried,
        pct(baseline_all.ok, baseline_all.tried),
        native_all.ok,
        native_all.tried,
        pct(native_all.ok, native_all.tried),
        native_all.ok.saturating_sub(baseline_all.ok),
        native_all.steps,
        baseline_all.missing_native,
        native_all.missing_native,
        native_all.other_err
    );

    if !other_err_samples.is_empty() {
        println!("  other VM error samples:");
        for s in &other_err_samples {
            println!("    {s}");
        }
    }

    let ranked_missing = merged_missing.ranked();
    if !ranked_missing.is_empty() && top_missing > 0 {
        println!(
            "  top runtime missing_thunk telemetry ({} unique, {} calls):",
            merged_missing.unique_count(),
            merged_missing.total_calls()
        );
        for rec in ranked_missing.iter().take(top_missing) {
            let sample = rec.sample_callers.first().map(String::as_str).unwrap_or("-");
            println!("    {:5}x  {}  (caller: {})", rec.count, rec.symbol, sample);
        }
    }

    if !cov.top_uncovered.is_empty() && top_missing > 0 {
        println!("  top static uncovered /Script/* thunks:");
        for (sym, calls) in cov.top_uncovered.iter().take(top_missing) {
            println!("    {:6}  {sym}", calls);
        }
    }

    if let Some(out_path) = diag_out {
        let mut events = Vec::new();
        events.push(DiagEvent {
            ts_ms: 0,
            payload: DiagPayload::BootStart(BootStartEvent {
                map: paths.first().map_or_else(|| "unknown".into(), |p| p.display().to_string()),
                server_version: "ark-bp-thunks-0.1.0".into(),
                build_sha: "local".into(),
                tick_hz: 30.0,
                pid: std::process::id(),
            }),
        });
        events.push(DiagEvent {
            ts_ms: elapsed_ms as u64,
            payload: DiagPayload::Phase(PhaseEvent {
                name: "bp_thunk_verify".into(),
                status: if native_all.other_err == 0 { PhaseStatus::Ok } else { PhaseStatus::Warn },
                duration_ms: elapsed_ms,
                rss_mib: None,
                detail: Some(format!(
                    "static_cov={:.2}% scalar_exec={}/{} all_exec={}/{}",
                    cov.covered_percent(),
                    native_scalar.ok,
                    native_scalar.tried,
                    native_all.ok,
                    native_all.tried
                )),
            }),
        });
        events.extend(merged_missing.to_diag_events(elapsed_ms as u64, Severity::Warn));
        events.push(DiagEvent {
            ts_ms: elapsed_ms as u64,
            payload: DiagPayload::Verdict(VerdictEvent {
                status: if native_all.other_err == 0 { VerdictStatus::Pass } else { VerdictStatus::Warn },
                exit_code: 0,
                reason: None,
                checks_passed: native_all.ok,
                checks_failed: native_all.other_err,
            }),
        });
        if let Err(e) = std::fs::write(&out_path, encode_jsonl(&events)) {
            eprintln!("arkthunks verify: failed writing {}: {e}", out_path.display());
            return 2;
        }
        println!("  wrote boot_diag JSONL ({} events) to {}", events.len(), out_path.display());
    }

    if native_all.other_err == 0 && native_all.ok > 0 { 0 } else { 1 }
}

fn cmd_coverage(args: &[String]) -> i32 {
    let mut json_path: Option<PathBuf> = None;
    let mut top_missing: usize = 30;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                println!("USAGE: arkthunks coverage <census.json> [--top-missing N]");
                return 0;
            }
            "--top-missing" => {
                i += 1;
                let Some(n) = args.get(i).and_then(|s| s.parse::<usize>().ok()) else {
                    eprintln!("arkthunks coverage: --top-missing requires a non-negative integer");
                    return 2;
                };
                top_missing = n;
            }
            p => json_path = Some(PathBuf::from(p)),
        }
        i += 1;
    }

    let Some(path) = json_path else {
        eprintln!("arkthunks coverage: provide a thunk-census JSON file");
        return 2;
    };
    let text = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("arkthunks coverage: failed reading {}: {e}", path.display());
            return 2;
        }
    };
    let root = match parse_json(&text) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("arkthunks coverage: JSON parse failed: {e}");
            return 2;
        }
    };
    let total_calls = root.get_u64("total_native_calls").unwrap_or(0);
    let Some(thunks) = root.get("thunks").and_then(|v| v.as_array()) else {
        eprintln!("arkthunks coverage: missing 'thunks' array in {}", path.display());
        return 2;
    };

    let (mut builtin_calls, mut builtin_unique) = (0u64, 0usize);
    let (mut covered_calls, mut covered_unique) = (0u64, 0usize);
    let mut uncovered: Vec<(String, u64)> = Vec::new();

    for t in thunks {
        let calls = t.get_u64("call_sites").unwrap_or(0);
        let cls = t.get_str("class_name").filter(|s| !s.is_empty());
        let fn_name = t.get_str("function_name").unwrap_or("");
        let full = t.get_str("full_path").unwrap_or(fn_name);
        let is_b = ark_bpvm::natives::has_builtin(cls, fn_name);
        if is_b {
            builtin_calls += calls;
            builtin_unique += 1;
        }
        if is_supported_thunk(cls, fn_name) {
            covered_calls += calls;
            covered_unique += 1;
        } else if uncovered.len() < top_missing {
            uncovered.push((full.to_string(), calls));
        }
    }

    let pct = |n: u64, d: u64| if d == 0 { 100.0 } else { (n as f64) * 100.0 / (d as f64) };
    println!("arkthunks coverage ({}):", path.display());
    println!(
        "  total: {} calls across {} unique /Script/* thunks",
        total_calls,
        thunks.len()
    );
    println!(
        "  baseline ark-bpvm builtins: {}/{} calls ({:.2}%, {} unique)",
        builtin_calls,
        total_calls,
        pct(builtin_calls, total_calls),
        builtin_unique
    );
    println!(
        "  ArkNativeHost total:        {}/{} calls ({:.2}%, {} unique, +{} calls / +{:.2} pp)",
        covered_calls,
        total_calls,
        pct(covered_calls, total_calls),
        covered_unique,
        covered_calls.saturating_sub(builtin_calls),
        pct(covered_calls, total_calls) - pct(builtin_calls, total_calls)
    );
    if !uncovered.is_empty() {
        println!("  top remaining uncovered thunks:");
        for (sym, calls) in &uncovered {
            println!("    {:6}  {sym}", calls);
        }
    }
    0
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help") {
        println!(
            "arkthunks — native Blueprint thunk bridge verifier\n\n\
             USAGE:\n  \
               arkthunks verify <file|dir>... [--top-missing N] [--diag-out <file.jsonl>]\n  \
               arkthunks coverage <census.json> [--top-missing N]"
        );
        return ExitCode::SUCCESS;
    }
    let code = match args[0].as_str() {
        "verify" => cmd_verify(&args[1..]),
        "coverage" => cmd_coverage(&args[1..]),
        other => {
            eprintln!("arkthunks: unknown subcommand '{other}'");
            2
        }
    };
    ExitCode::from(code as u8)
}
