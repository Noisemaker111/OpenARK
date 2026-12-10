#![forbid(unsafe_code)]

//! CLI entry point for `ark-render-lint`.
//!
//! Subcommands:
//! - `ark-render-lint check <audit.json> [--strict] [--json]`
//! - `ark-render-lint explain <E001..E008|W001..W006>`
//! - `ark-render-lint verify-offsets [--sdk <path>] [--json]`
//! - `ark-render-lint dump-fixture <phase2e|clean>`

use ark_render_lint::audit::RenderParityAudit;
use ark_render_lint::fixtures::{clean_1to1_scene_fixture, phase_2e_ps2_scene_fixture};
use ark_render_lint::report::{
    format_explanation, format_human_report, format_json_report, format_sdk_verification,
};
use ark_render_lint::rules::{explain_code, lint_audit, RULE_CATALOG};
use ark_render_lint::ue5_scene_truth::{discover_sdk_client_path, verify_against_sdk_file};
use std::path::PathBuf;
use std::process::ExitCode;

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
    if args.is_empty() || args[0] == "--help" || args[0] == "-h" || args[0] == "help" {
        print_usage();
        return Ok(ExitCode::SUCCESS);
    }

    match args[0].as_str() {
        "check" => cmd_check(&args[1..]),
        "explain" => cmd_explain(&args[1..]),
        "verify-offsets" => cmd_verify_offsets(&args[1..]),
        "dump-fixture" => cmd_dump_fixture(&args[1..]),
        other => Err(format!(
            "unknown subcommand `{other}` (run `ark-render-lint --help` for usage)"
        )),
    }
}

fn cmd_check(args: &[String]) -> Result<ExitCode, String> {
    let mut audit_path: Option<PathBuf> = None;
    let mut strict = false;
    let mut json = false;

    for arg in args {
        match arg.as_str() {
            "--strict" => strict = true,
            "--json" => json = true,
            "-h" | "--help" => {
                println!("Usage: ark-render-lint check <audit.json> [--strict] [--json]");
                return Ok(ExitCode::SUCCESS);
            }
            flag if flag.starts_with('-') => {
                return Err(format!("unknown flag `{flag}` for `check`"));
            }
            path => {
                if audit_path.is_some() {
                    return Err(format!("unexpected extra argument `{path}`"));
                }
                audit_path = Some(PathBuf::from(path));
            }
        }
    }

    let path = audit_path.ok_or_else(|| {
        "missing <audit.json> path (usage: ark-render-lint check <audit.json> [--strict] [--json])"
            .to_string()
    })?;

    let audit = RenderParityAudit::from_file(&path)?;
    let result = lint_audit(&audit);

    if json {
        let out = format_json_report(&result)?;
        println!("{out}");
    } else {
        print!("{}", format_human_report(&result));
    }

    if strict && result.has_errors() {
        Ok(ExitCode::from(1))
    } else {
        Ok(ExitCode::SUCCESS)
    }
}

fn cmd_explain(args: &[String]) -> Result<ExitCode, String> {
    let Some(code) = args.first() else {
        let codes: Vec<&str> = RULE_CATALOG.iter().map(|r| r.code).collect();
        return Err(format!(
            "missing rule code (available: {})",
            codes.join(", ")
        ));
    };

    if code == "-h" || code == "--help" {
        println!("Usage: ark-render-lint explain <E001..E008|W001..W006>");
        return Ok(ExitCode::SUCCESS);
    }

    let Some(exp) = explain_code(code) else {
        let codes: Vec<&str> = RULE_CATALOG.iter().map(|r| r.code).collect();
        return Err(format!(
            "unknown rule code `{code}` (available: {})",
            codes.join(", ")
        ));
    };

    print!("{}", format_explanation(exp));
    Ok(ExitCode::SUCCESS)
}

fn cmd_verify_offsets(args: &[String]) -> Result<ExitCode, String> {
    let mut sdk_arg: Option<PathBuf> = None;
    let mut json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--sdk" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    return Err("--sdk requires a path argument".to_string());
                };
                sdk_arg = Some(PathBuf::from(val));
            }
            "--json" => json = true,
            "-h" | "--help" => {
                println!("Usage: ark-render-lint verify-offsets [--sdk <path>] [--json]");
                return Ok(ExitCode::SUCCESS);
            }
            other => return Err(format!("unknown argument `{other}` for `verify-offsets`")),
        }
        i += 1;
    }

    let path = discover_sdk_client_path(sdk_arg.as_deref()).ok_or_else(|| {
        "sdk-client.json not found (pass --sdk <path> or set ASA_SDK_CLIENT_PATH)".to_string()
    })?;

    let report = verify_against_sdk_file(&path)?;
    if json {
        let out = serde_json::to_string_pretty(&report)
            .map_err(|e| format!("JSON serialization failed: {e}"))?;
        println!("{out}");
    } else {
        print!("{}", format_sdk_verification(&report));
    }

    if report.is_clean() {
        Ok(ExitCode::SUCCESS)
    } else {
        Ok(ExitCode::from(1))
    }
}

fn cmd_dump_fixture(args: &[String]) -> Result<ExitCode, String> {
    let which = args
        .first()
        .map(String::as_str)
        .ok_or_else(|| "missing fixture name (`phase2e` or `clean`)".to_string())?;
    let fixture = match which {
        "phase2e" => phase_2e_ps2_scene_fixture(),
        "clean" => clean_1to1_scene_fixture(),
        other => return Err(format!("unknown fixture `{other}` (use `phase2e` or `clean`)")),
    };
    let json = serde_json::to_string_pretty(&fixture)
        .map_err(|e| format!("JSON serialization failed: {e}"))?;
    println!("{json}");
    Ok(ExitCode::SUCCESS)
}

fn print_usage() {
    println!(
        "\
ark-render-lint — Deterministic UE 5.8.3 -> Vulkan Render Parity Linter

USAGE:
    ark-render-lint check <audit.json> [--strict] [--json]
    ark-render-lint explain <E001..E008|W001..W006>
    ark-render-lint verify-offsets [--sdk <path>] [--json]
    ark-render-lint dump-fixture <phase2e|clean>

RULES:
    E001  Nanite fallback / RootData-only geometry degradation
    E002  Material silent fallback / unmapped PBR channels
    E003  Texture mip degradation (<256px) / VT miss / BC5/normal sRGB bug
    E004  Landscape synthetic weightmap fallback or missing layer textures
    E005  Foliage / beach clutter dropped (>10% loss or 0 clutter drawn)
    E006  Live UE5 lighting / atmosphere / cloud / fog / exposure / water drift
    E007  Slate R8G8B8A8_UNORM RT redirect fallback / 2-bit alpha loss
    E008  Shader & geometry invariants (DX normal Y, tangents, sRGB, skinning, NaN/Inf)
    W001..W006  Non-fatal parity warnings"
    );
}
