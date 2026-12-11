#![forbid(unsafe_code)]

//! CLI entry point for `ark-render-lint`.
//!
//! Subcommands:
//! - `ark-render-lint check [audit.json] [--strict] [--json] [--native-png <path> --vulkan-png <path> [--baseline-png <path>]]`
//! - `ark-render-lint explain <E001..E010|W001..W006>`
//! - `ark-render-lint verify-offsets [--sdk <path>] [--json]`
//! - `ark-render-lint dump-fixture <phase2e|clean|phase2e-v1|clean-v1>`

use ark_render_lint::audit::{RealShaderReceiptsFile, StrictParityAudit};
use ark_render_lint::fixtures::{
    clean_1to1_scene_fixture, clean_strict_1to1_scene_fixture, phase_2e_ps2_scene_fixture,
    phase_2e_ps2_strict_fixture,
};
use ark_render_lint::pixel_diff::PixelDiffInput;
use ark_render_lint::report::{
    format_explanation, format_human_report, format_json_report, format_sdk_verification,
};
use ark_render_lint::rules::{
    explain_code, lint_missing_real_shader_receipts, lint_real_shader_receipts, lint_strict_audit,
    RULE_CATALOG,
};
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
    let mut real_shader_receipts_path: Option<PathBuf> = None;
    let mut native_png: Option<PathBuf> = None;
    let mut vulkan_png: Option<PathBuf> = None;
    let mut baseline_png: Option<PathBuf> = None;
    let mut strict = false;
    let mut json = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--strict" => strict = true,
            "--json" => json = true,
            "--real-shader-receipts" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    return Err("--real-shader-receipts requires a pass_receipts.json path".to_string());
                };
                real_shader_receipts_path = Some(PathBuf::from(val));
            }
            "--native-png" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    return Err("--native-png requires a PNG path".to_string());
                };
                native_png = Some(PathBuf::from(val));
            }
            "--vulkan-png" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    return Err("--vulkan-png requires a PNG path".to_string());
                };
                vulkan_png = Some(PathBuf::from(val));
            }
            "--baseline-png" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    return Err("--baseline-png requires a PNG path".to_string());
                };
                baseline_png = Some(PathBuf::from(val));
            }
            "-h" | "--help" => {
                println!("Usage: ark-render-lint check [audit.json | --real-shader-receipts <pass_receipts.json>] [--strict] [--json] [--native-png <path> --vulkan-png <path> [--baseline-png <path>]]");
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
        i += 1;
    }

    if audit_path.is_some() && real_shader_receipts_path.is_some() {
        return Err("cannot combine positional legacy [audit.json] with --real-shader-receipts".to_string());
    }
    if native_png.is_some() != vulkan_png.is_some() {
        return Err("--native-png and --vulkan-png must be provided together".to_string());
    }
    if baseline_png.is_some() && native_png.is_none() {
        return Err("--baseline-png requires --native-png and --vulkan-png".to_string());
    }

    let pixel_input = match (native_png.as_deref(), vulkan_png.as_deref()) {
        (Some(nat), Some(vk)) => Some(PixelDiffInput::from_paths(
            nat,
            vk,
            baseline_png.as_deref(),
        )?),
        _ => None,
    };

    let result = if let Some(ref receipts_path) = real_shader_receipts_path {
        let cap_id = receipts_path
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("real-shader-cutover");
        if receipts_path.exists() {
            let receipts = RealShaderReceiptsFile::from_file(receipts_path)?;
            lint_real_shader_receipts(&receipts, cap_id, pixel_input.as_ref())
        } else {
            lint_missing_real_shader_receipts(&receipts_path.display().to_string(), cap_id, pixel_input.as_ref())
        }
    } else {
        let audit = match audit_path {
            Some(ref path) if path.exists() => StrictParityAudit::from_file(path)?,
            Some(ref path) if pixel_input.is_some() => {
                let cap_id = path
                    .parent()
                    .and_then(|p| p.file_name())
                    .and_then(|n| n.to_str())
                    .unwrap_or("missing-audit");
                StrictParityAudit::missing_audit_file(path.display().to_string(), cap_id)
            }
            Some(ref path) => {
                return Err(format!(
                    "failed to read audit file `{}`: file not found",
                    path.display()
                ));
            }
            None if pixel_input.is_some() => {
                let cap_id = vulkan_png
                    .as_deref()
                    .and_then(|p| p.parent())
                    .and_then(|p| p.file_name())
                    .and_then(|n| n.to_str())
                    .unwrap_or("pixel-diff-only");
                StrictParityAudit::missing_audit_file("<not provided>", cap_id)
            }
            None => {
                return Err(
                    "missing <audit.json> or --real-shader-receipts <pass_receipts.json> (or pass --native-png <path> --vulkan-png <path>)"
                        .to_string(),
                );
            }
        };
        lint_strict_audit(&audit, pixel_input.as_ref())
    };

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
        println!("Usage: ark-render-lint explain <E001..E010|W001..W006>");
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
        .ok_or_else(|| "missing fixture name (`phase2e`, `clean`, `phase2e-v1`, or `clean-v1`)".to_string())?;
    let json = match which {
        "phase2e" => serde_json::to_string_pretty(&phase_2e_ps2_strict_fixture())
            .map_err(|e| format!("JSON serialization failed: {e}"))?,
        "clean" => serde_json::to_string_pretty(&clean_strict_1to1_scene_fixture())
            .map_err(|e| format!("JSON serialization failed: {e}"))?,
        "phase2e-v1" => serde_json::to_string_pretty(&phase_2e_ps2_scene_fixture())
            .map_err(|e| format!("JSON serialization failed: {e}"))?,
        "clean-v1" => serde_json::to_string_pretty(&clean_1to1_scene_fixture())
            .map_err(|e| format!("JSON serialization failed: {e}"))?,
        other => {
            return Err(format!(
                "unknown fixture `{other}` (use `phase2e`, `clean`, `phase2e-v1`, or `clean-v1`)"
            ));
        }
    };
    println!("{json}");
    Ok(ExitCode::SUCCESS)
}

fn print_usage() {
    println!(
        "\
ark-render-lint — Deterministic UE 5.8.3 -> Vulkan Render Parity Linter

USAGE:
    ark-render-lint check [audit.json | --real-shader-receipts <pass_receipts.json>] [--strict] [--json] [--native-png <path> --vulkan-png <path> [--baseline-png <path>]]
    ark-render-lint explain <E001..E010|W001..W006>
    ark-render-lint verify-offsets [--sdk <path>] [--json]
    ark-render-lint dump-fixture <phase2e|clean|phase2e-v1|clean-v1>

RULES:
    E001  Nanite fallback, single-page leaf decode, or static triangle cap
    E002  Material silent fallback, neutral-view spoof, or unverified draw provenance
    E003  Unconditional texture mip degradation / VT miss / BC5 sRGB / dim provenance
    E004  Landscape synthetic weightmap, fallback weight flags, or missing layer textures
    E005  Foliage / beach clutter dropped or circular synthetic scatter reference
    E006  Lighting/atmosphere drift, missing presence flags, or post-shader clamps
    E007  Slate R8G8B8A8_UNORM fallback or missing same-frame composition receipt
    E008  Shader/geometry invariants (executable WGSL normal Y, verified sRGB, tangents, NaN)
    E009  Missing or unproven audit evidence without EvidenceStatus::ProvenAbsent
    E010  Deterministic whole-frame & 8x8 tile visual pixel diff (CIELAB, SSIM, JSD, HFx, clip)
    W001..W006  Non-fatal parity warnings"
    );
}
