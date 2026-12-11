#![forbid(unsafe_code)]

//! CLI entry point for `ark-render-lint`.
//!
//! Subcommands:
//! - `ark-render-lint check [audit.json] [--strict] [--json] [--out <path>] [--native-png <path> --vulkan-png <path> [--baseline-png <path>]]`
//! - `ark-render-lint explain <E001..E010|W001..W006>`
//! - `ark-render-lint verify-offsets [--sdk <path>] [--json] [--out <path>]`
//! - `ark-render-lint dump-fixture <phase2e|clean|phase2e-v1|clean-v1> [--out <path>]`
//!
//! `--out <path>` writes the JSON report atomically (tmp + rename, parent
//! dirs created) so tool runners never parse raw stdout for JSON. Stdout
//! output is unchanged when `--out` is omitted.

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
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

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

/// Handle a `--out <path>` / `--out=<path>` / `--json-out <path>` flag at
/// `args[*i]`. On match, stores the path in `out`, advances `*i` past the
/// value (space form only), and returns `true`.
fn parse_out_flag(
    args: &[String],
    i: &mut usize,
    out: &mut Option<PathBuf>,
) -> Result<bool, String> {
    let flag = args[*i].clone();
    if flag == "--out" || flag == "--json-out" {
        *i += 1;
        let Some(val) = args.get(*i) else {
            return Err(format!("{flag} requires a file path"));
        };
        *out = Some(PathBuf::from(val));
        return Ok(true);
    }
    if let Some(value) = flag
        .strip_prefix("--out=")
        .or_else(|| flag.strip_prefix("--json-out="))
    {
        if value.is_empty() {
            return Err(format!("{flag} requires a file path"));
        }
        *out = Some(PathBuf::from(value));
        return Ok(true);
    }
    Ok(false)
}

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
    let mut out_path: Option<PathBuf> = None;

    let mut i = 0;
    while i < args.len() {
        if parse_out_flag(args, &mut i, &mut out_path)? {
            i += 1;
            continue;
        }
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
                println!("Usage: ark-render-lint check [audit.json | --real-shader-receipts <pass_receipts.json>] [--strict] [--json] [--out <path>] [--native-png <path> --vulkan-png <path> [--baseline-png <path>]]");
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

    if json || out_path.is_some() {
        let payload = format_json_report(&result)?;
        if let Some(path) = &out_path {
            write_json_atomic(path, &payload).map_err(|e| {
                format!("failed to write --out {}: {e}", path.display())
            })?;
        }
        if json {
            println!("{payload}");
        }
    }
    if !json {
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
    let mut out_path: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        if parse_out_flag(args, &mut i, &mut out_path)? {
            i += 1;
            continue;
        }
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
                println!("Usage: ark-render-lint verify-offsets [--sdk <path>] [--json] [--out <path>]");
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
    if json || out_path.is_some() {
        let payload = serde_json::to_string_pretty(&report)
            .map_err(|e| format!("JSON serialization failed: {e}"))?;
        if let Some(out) = &out_path {
            write_json_atomic(out, &payload)
                .map_err(|e| format!("failed to write --out {}: {e}", out.display()))?;
        }
        if json {
            println!("{payload}");
        }
    }
    if !json {
        print!("{}", format_sdk_verification(&report));
    }

    if report.is_clean() {
        Ok(ExitCode::SUCCESS)
    } else {
        Ok(ExitCode::from(1))
    }
}

fn cmd_dump_fixture(args: &[String]) -> Result<ExitCode, String> {
    let mut which: Option<String> = None;
    let mut out_path: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        if parse_out_flag(args, &mut i, &mut out_path)? {
            i += 1;
            continue;
        }
        match args[i].as_str() {
            "-h" | "--help" => {
                println!("Usage: ark-render-lint dump-fixture <phase2e|clean|phase2e-v1|clean-v1> [--out <path>]");
                return Ok(ExitCode::SUCCESS);
            }
            flag if flag.starts_with('-') => {
                return Err(format!("unknown flag `{flag}` for `dump-fixture`"));
            }
            name if which.is_none() => which = Some(name.to_string()),
            other => {
                return Err(format!("unexpected extra argument `{other}` for `dump-fixture`"));
            }
        }
        i += 1;
    }
    let which = which
        .as_deref()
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
    if let Some(path) = &out_path {
        write_json_atomic(path, &json)
            .map_err(|e| format!("failed to write --out {}: {e}", path.display()))?;
    }
    println!("{json}");
    Ok(ExitCode::SUCCESS)
}

fn print_usage() {
    println!(
        "\
ark-render-lint — Deterministic UE 5.8.3 -> Vulkan Render Parity Linter

USAGE:
    ark-render-lint check [audit.json | --real-shader-receipts <pass_receipts.json>] [--strict] [--json] [--out <path>] [--native-png <path> --vulkan-png <path> [--baseline-png <path>]]
    ark-render-lint explain <E001..E010|W001..W006>
    ark-render-lint verify-offsets [--sdk <path>] [--json] [--out <path>]
    ark-render-lint dump-fixture <phase2e|clean|phase2e-v1|clean-v1> [--out <path>]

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

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch_dir(name: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!(
            "ark-render-lint-atomic-test-{name}-{}-{nanos}",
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
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_json_atomic_overwrites_existing_destination_without_tmp_residue() {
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
    fn parse_out_flag_supports_space_and_equals_forms() {
        let mut out: Option<PathBuf> = None;
        let args = vec!["--out".to_string(), "a.json".to_string(), "--out=b.json".to_string()];
        let mut i = 0;
        assert!(parse_out_flag(&args, &mut i, &mut out).expect("parse space form"));
        assert_eq!(out, Some(PathBuf::from("a.json")));
        i = 2;
        assert!(parse_out_flag(&args, &mut i, &mut out).expect("parse equals form"));
        assert_eq!(out, Some(PathBuf::from("b.json")));
        assert!(!parse_out_flag(&["--json".to_string()], &mut 0, &mut out)
            .expect("non-out flag parses"));
        let mut missing: Option<PathBuf> = None;
        assert!(parse_out_flag(&["--out".to_string()], &mut 0, &mut missing).is_err());
    }

    #[test]
    fn dump_fixture_out_writes_fixture_json_file() {
        let dir = scratch_dir("fixture");
        let path = dir.join("sub/fixture.json");
        let code = run(&[
            "dump-fixture".to_string(),
            "clean".to_string(),
            "--out".to_string(),
            path.display().to_string(),
        ])
        .expect("dump-fixture runs");
        assert_eq!(code, ExitCode::SUCCESS);
        let content = fs::read_to_string(&path).expect("fixture file written");
        let parsed: serde_json::Value =
            serde_json::from_str(&content).expect("fixture file is valid JSON");
        assert!(parsed.is_object());
        let _ = fs::remove_dir_all(&dir);
    }
}
