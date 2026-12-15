//! `arkdiag`: unified offline verification and structured logging CLI for the native Rust ASE
//! dedicated server rewrite.
//!
//! Subcommands:
//!   arkdiag thunk-census <path>... [--top N] [--json [file]] [--stubs <file.rs>] [--module <prefix>]
//!   arkdiag net-diff <expected> <actual> [--max-diffs N] [--ignore-tick] [--json]
//!   arkdiag move-diff <expected> <actual> [--pos-tol F] [--vel-tol F] [--rot-tol F] [--normal-tol F] [--floor-tol F] [--max-diffs N] [--json]
//!   arkdiag boot-summary <diag.jsonl> [--top N] [--max-rss-mib F] [--fail-on-warn] [--json]

use ark_native_diag::{boot_diag, move_diff, net_diff, thunk_census};
use std::path::PathBuf;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help") {
        print_usage();
        return ExitCode::SUCCESS;
    }

    let code = match args[0].as_str() {
        "thunk-census" => cmd_thunk_census(&args[1..]),
        "net-diff" => cmd_net_diff(&args[1..]),
        "move-diff" => cmd_move_diff(&args[1..]),
        "boot-summary" => cmd_boot_summary(&args[1..]),
        other => {
            eprintln!("arkdiag: unknown subcommand '{other}'");
            print_usage();
            2
        }
    };
    ExitCode::from(code as u8)
}

fn print_usage() {
    println!(
        "arkdiag — offline verification & structured logging oracles for native ASE server\n\n\
         USAGE:\n  \
           arkdiag thunk-census <path>... [--top N] [--json [file]] [--stubs <file.rs>] [--module <prefix>]\n  \
           arkdiag net-diff <expected> <actual> [--max-diffs N] [--ignore-tick] [--json]\n  \
           arkdiag move-diff <expected> <actual> [--pos-tol F] [--vel-tol F] [--rot-tol F] [--normal-tol F] [--floor-tol F] [--max-diffs N] [--json]\n  \
           arkdiag boot-summary <diag.jsonl> [--top N] [--max-rss-mib F] [--fail-on-warn] [--json]"
    );
}

fn cmd_thunk_census(args: &[String]) -> i32 {
    let mut paths: Vec<PathBuf> = Vec::new();
    let mut top_n: usize = 50;
    let mut json_stdout = false;
    let mut json_file: Option<PathBuf> = None;
    let mut stubs_file: Option<PathBuf> = None;
    let mut module_filter: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                println!("USAGE: arkdiag thunk-census <path>... [--top N] [--json [file]] [--stubs <file.rs>] [--module <prefix>]");
                return 0;
            }
            "--top" => {
                i += 1;
                let Some(v) = args.get(i).and_then(|s| s.parse::<usize>().ok()) else {
                    eprintln!("thunk-census: --top requires a non-negative integer");
                    return 2;
                };
                top_n = v;
            }
            "--json" => {
                if let Some(next) = args.get(i + 1)
                    && !next.starts_with('-')
                    && next.ends_with(".json")
                {
                    i += 1;
                    json_file = Some(PathBuf::from(next));
                } else {
                    json_stdout = true;
                }
            }
            "--json-out" => {
                i += 1;
                let Some(p) = args.get(i) else {
                    eprintln!("thunk-census: --json-out requires a file path");
                    return 2;
                };
                json_file = Some(PathBuf::from(p));
            }
            "--stubs" => {
                i += 1;
                let Some(p) = args.get(i) else {
                    eprintln!("thunk-census: --stubs requires a file path");
                    return 2;
                };
                stubs_file = Some(PathBuf::from(p));
            }
            "--module" => {
                i += 1;
                let Some(m) = args.get(i) else {
                    eprintln!("thunk-census: --module requires a /Script/... prefix");
                    return 2;
                };
                module_filter = Some(m.clone());
            }
            arg if arg.starts_with('-') => {
                eprintln!("thunk-census: unknown flag '{arg}'");
                return 2;
            }
            p => paths.push(PathBuf::from(p)),
        }
        i += 1;
    }

    if paths.is_empty() {
        eprintln!("thunk-census: provide at least one .uasset/.umap file or directory");
        return 2;
    }

    let report = match thunk_census::run_census(&paths, module_filter) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("thunk-census error: {e}");
            return 2;
        }
    };

    if let Some(path) = json_file
        && let Err(e) = std::fs::write(&path, report.to_json())
    {
        eprintln!("thunk-census: failed writing {}: {e}", path.display());
        return 2;
    }

    if let Some(path) = stubs_file {
        let stubs = report.generate_rust_stubs(top_n);
        if let Err(e) = std::fs::write(&path, stubs) {
            eprintln!("thunk-census: failed writing {}: {e}", path.display());
            return 2;
        }
    }

    if json_stdout {
        println!("{}", report.to_json());
    } else {
        print!("{}", report.to_text(top_n));
    }

    if report.packages_failed > 0 && report.packages_parsed == 0 {
        1
    } else {
        0
    }
}

fn cmd_net_diff(args: &[String]) -> i32 {
    let mut positional: Vec<PathBuf> = Vec::new();
    let mut opts = net_diff::NetDiffOptions::default();
    let mut json_out = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                println!("USAGE: arkdiag net-diff <expected> <actual> [--max-diffs N] [--ignore-tick] [--json]");
                return 0;
            }
            "--max-diffs" => {
                i += 1;
                let Some(v) = args.get(i).and_then(|s| s.parse::<usize>().ok()) else {
                    eprintln!("net-diff: --max-diffs requires a positive integer");
                    return 2;
                };
                opts.max_diffs = v.max(1);
            }
            "--ignore-tick" => opts.ignore_tick = true,
            "--json" => json_out = true,
            arg if arg.starts_with('-') => {
                eprintln!("net-diff: unknown flag '{arg}'");
                return 2;
            }
            p => positional.push(PathBuf::from(p)),
        }
        i += 1;
    }

    if positional.len() != 2 {
        eprintln!("net-diff: expected <expected-trace> <actual-trace>");
        return 2;
    }

    let expected = match net_diff::load_trace(&positional[0]) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("net-diff error: {e}");
            return 2;
        }
    };
    let actual = match net_diff::load_trace(&positional[1]) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("net-diff error: {e}");
            return 2;
        }
    };

    let report = net_diff::diff_traces(&expected, &actual, &opts);
    if json_out {
        println!("{}", report.to_json());
    } else {
        print!("{}", report.to_text());
    }
    if report.is_identical() { 0 } else { 1 }
}

fn cmd_move_diff(args: &[String]) -> i32 {
    let mut positional: Vec<PathBuf> = Vec::new();
    let mut tol = move_diff::MoveTolerances::default();
    let mut json_out = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                println!(
                    "USAGE: arkdiag move-diff <expected> <actual> [--pos-tol F] [--vel-tol F] [--rot-tol F] [--normal-tol F] [--floor-tol F] [--max-diffs N] [--json]"
                );
                return 0;
            }
            "--pos-tol" => {
                i += 1;
                let Some(v) = args.get(i).and_then(|s| s.parse::<f64>().ok()) else {
                    eprintln!("move-diff: --pos-tol requires a float");
                    return 2;
                };
                tol.pos_tol = v;
            }
            "--vel-tol" => {
                i += 1;
                let Some(v) = args.get(i).and_then(|s| s.parse::<f64>().ok()) else {
                    eprintln!("move-diff: --vel-tol requires a float");
                    return 2;
                };
                tol.vel_tol = v;
            }
            "--rot-tol" => {
                i += 1;
                let Some(v) = args.get(i).and_then(|s| s.parse::<f64>().ok()) else {
                    eprintln!("move-diff: --rot-tol requires a float");
                    return 2;
                };
                tol.rot_tol = v;
            }
            "--normal-tol" => {
                i += 1;
                let Some(v) = args.get(i).and_then(|s| s.parse::<f64>().ok()) else {
                    eprintln!("move-diff: --normal-tol requires a float");
                    return 2;
                };
                tol.normal_tol = v;
            }
            "--floor-tol" => {
                i += 1;
                let Some(v) = args.get(i).and_then(|s| s.parse::<f64>().ok()) else {
                    eprintln!("move-diff: --floor-tol requires a float");
                    return 2;
                };
                tol.floor_dist_tol = v;
            }
            "--max-diffs" => {
                i += 1;
                let Some(v) = args.get(i).and_then(|s| s.parse::<usize>().ok()) else {
                    eprintln!("move-diff: --max-diffs requires a positive integer");
                    return 2;
                };
                tol.max_diffs = v.max(1);
            }
            "--json" => json_out = true,
            arg if arg.starts_with('-') => {
                eprintln!("move-diff: unknown flag '{arg}'");
                return 2;
            }
            p => positional.push(PathBuf::from(p)),
        }
        i += 1;
    }

    if positional.len() != 2 {
        eprintln!("move-diff: expected <expected-trace> <actual-trace>");
        return 2;
    }

    let expected = match move_diff::load_trace(&positional[0]) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("move-diff error: {e}");
            return 2;
        }
    };
    let actual = match move_diff::load_trace(&positional[1]) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("move-diff error: {e}");
            return 2;
        }
    };

    let report = move_diff::diff_moves(&expected, &actual, &tol);
    if json_out {
        println!("{}", report.to_json());
    } else {
        print!("{}", report.to_text());
    }
    if report.is_within_tolerance() { 0 } else { 1 }
}

fn cmd_boot_summary(args: &[String]) -> i32 {
    let mut path: Option<PathBuf> = None;
    let mut opts = boot_diag::BootSummaryOptions { top_unhandled: 8, max_rss_mib: None, fail_on_warn: false };
    let mut json_out = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                println!("USAGE: arkdiag boot-summary <diag.jsonl> [--top N] [--max-rss-mib F] [--fail-on-warn] [--json]");
                return 0;
            }
            "--top" => {
                i += 1;
                let Some(v) = args.get(i).and_then(|s| s.parse::<usize>().ok()) else {
                    eprintln!("boot-summary: --top requires a non-negative integer");
                    return 2;
                };
                opts.top_unhandled = v;
            }
            "--max-rss-mib" => {
                i += 1;
                let Some(v) = args.get(i).and_then(|s| s.parse::<f64>().ok()) else {
                    eprintln!("boot-summary: --max-rss-mib requires a float");
                    return 2;
                };
                opts.max_rss_mib = Some(v);
            }
            "--fail-on-warn" => opts.fail_on_warn = true,
            "--json" => json_out = true,
            arg if arg.starts_with('-') => {
                eprintln!("boot-summary: unknown flag '{arg}'");
                return 2;
            }
            p => {
                if path.is_some() {
                    eprintln!("boot-summary: expected a single <diag.jsonl> path");
                    return 2;
                }
                path = Some(PathBuf::from(p));
            }
        }
        i += 1;
    }

    let Some(file) = path else {
        eprintln!("boot-summary: missing <diag.jsonl> path");
        return 2;
    };

    let summary = match boot_diag::analyze_file(&file, &opts) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("boot-summary error: {e}");
            return 2;
        }
    };

    if json_out {
        println!("{}", summary.to_json());
    } else {
        print!("{}", summary.to_one_screen(opts.top_unhandled));
    }
    summary.exit_code()
}
