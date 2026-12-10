// main.rs — asatool CLI: persistent PE64 index (functions, strings, xrefs, call graph, CVars, crash triage, abi-match),
// recon, global finder, x64 disassembler/verify, and live Win32 memory/thread profiler for ARK: Survival Ascended.
mod atlas;
mod disasm;
mod globals;
mod index;
mod lint;
mod mmap;
mod pak;
mod pe;
mod prof;
mod query;
mod recon;
mod sdk;
mod utoc;

use std::env;
use std::path::PathBuf;
use std::process;

use index::resolve_target;

fn usage() -> ! {
    eprintln!("Usage (target = server | client | <path-to-exe>):");
    eprintln!("  Indexed (<50 ms warm; auto-builds index on first query):");
    eprintln!("    asatool index <target> [--force]");
    eprintln!("    asatool find <target> <pattern...> [--limit N]");
    eprintln!("    asatool fn <target> <rva_hex> [--disasm [N]]");
    eprintln!("    asatool crash <target> <rva_hex>");
    eprintln!("    asatool calls <target> <rva_hex> [--depth 1|2]");
    eprintln!("    asatool callers <target> <rva_hex> [--depth 1|2]");
    eprintln!("    asatool cvar <target> <pattern> [--limit N]");
    eprintln!("    asatool abi-match <src_target> <dst_target> <src_rva_hex> [--top N]");
    eprintln!("  IoStore (.utoc v8, <100 ms):");
    eprintln!("    asatool utoc <server|client|path> [summary]");
    eprintln!("    asatool utoc <server|client|path> find <pattern...> [--limit N]");
    eprintln!("  UE 5.8.3 Runtime Reflection SDK (<20 ms; target/asatool-index/sdk-{{server,client}}.json):");
    eprintln!("    asatool class <server|client|path> <pattern> [--limit N]");
    eprintln!("    asatool field <server|client|path> <Class::Field|pattern> [--limit N]");
    eprintln!("    asatool ufunc <server|client|path> <Class::Func|pattern> [--limit N]");
    eprintln!("  Static Contract Linter & Offline Atlas (<200 ms - <2 s):");
    eprintln!("    asatool lint cvar [client|server|<exe>] [--table <hooks.rs>] [--ini-dir <dir>] [--json]");
    eprintln!("    asatool lint stream [--pak0 <utoc>] [--pak99 <utoc>] [--orig-pak0 <utoc>] [--overlay <json>] [--cold-blocks <jsonl[.gz]>] [--json]");
    eprintln!("    asatool atlas <server|client|paks-dir> [--out target/asatool-index/world-atlas.json]");
    eprintln!("  Direct / live:");
    eprintln!("    asatool recon <target>");
    eprintln!("    asatool globals <target>");
    eprintln!("    asatool strings <target> <pat...>");
    eprintln!("    asatool verify <target>");
    eprintln!("    asatool disasm <target> <rva_hex> [--count N]");
    eprintln!("    asatool fn-info <target> [--callers] <rva_hex...>");
    eprintln!("    asatool annotate <target> <stack-profile.json>");
    eprintln!("    asatool ptr-xref <target> <rva_hex...>");
    eprintln!("    asatool rip-xref <target> <rva_hex...>");
    eprintln!("    asatool profile --pid <pid> [--duration <sec>] [--interval-ms <ms>] [--out <file.json>]");
    process::exit(2);
}

fn parse_rva_or_exit(s: &str) -> u32 {
    disasm::parse_hex_rva(s).unwrap_or_else(|e| {
        eprintln!("{e}");
        process::exit(2);
    })
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() {
        usage();
    }
    let res = match args[0].as_str() {
        "index" => {
            if args.len() < 2 {
                usage();
            }
            let path = resolve_target(&args[1]);
            let force = args[2..].iter().any(|a| a == "--force" || a == "-f");
            query::run_index(&path, force)
        }
        "find" => {
            if args.len() < 3 {
                usage();
            }
            let path = resolve_target(&args[1]);
            let mut limit = 30usize;
            let mut patterns = Vec::new();
            let mut i = 2;
            while i < args.len() {
                if args[i] == "--limit" {
                    i += 1;
                    limit = args.get(i).and_then(|s| s.parse().ok()).unwrap_or(30);
                } else {
                    patterns.push(args[i].clone());
                }
                i += 1;
            }
            if patterns.is_empty() {
                usage();
            }
            query::run_find(&path, &patterns, limit)
        }
        "fn" => {
            if args.len() < 3 {
                usage();
            }
            let path = resolve_target(&args[1]);
            let rva = parse_rva_or_exit(&args[2]);
            let mut disasm_n: Option<usize> = None;
            let mut i = 3;
            while i < args.len() {
                if args[i] == "--disasm" {
                    if let Some(next) = args.get(i + 1) {
                        if let Ok(n) = next.parse::<usize>() {
                            disasm_n = Some(n);
                            i += 2;
                            continue;
                        }
                    }
                    disasm_n = Some(60);
                }
                i += 1;
            }
            query::run_fn(&path, rva, disasm_n)
        }
        "crash" => {
            if args.len() < 3 {
                usage();
            }
            let path = resolve_target(&args[1]);
            let rva = parse_rva_or_exit(&args[2]);
            query::run_crash(&path, rva)
        }
        "calls" | "callers" => {
            if args.len() < 3 {
                usage();
            }
            let reverse = args[0] == "callers";
            let path = resolve_target(&args[1]);
            let rva = parse_rva_or_exit(&args[2]);
            let mut depth = 1usize;
            let mut i = 3;
            while i < args.len() {
                if args[i] == "--depth" {
                    i += 1;
                    depth = args.get(i).and_then(|s| s.parse().ok()).unwrap_or(1);
                }
                i += 1;
            }
            query::run_call_graph(&path, rva, depth, reverse)
        }
        "cvar" => {
            if args.len() < 3 {
                usage();
            }
            let path = resolve_target(&args[1]);
            let mut limit = 50usize;
            let mut pat_parts = Vec::new();
            let mut i = 2;
            while i < args.len() {
                if args[i] == "--limit" {
                    i += 1;
                    limit = args.get(i).and_then(|s| s.parse().ok()).unwrap_or(50);
                } else {
                    pat_parts.push(args[i].as_str());
                }
                i += 1;
            }
            if pat_parts.is_empty() {
                usage();
            }
            query::run_cvar(&path, &pat_parts.join(" "), limit)
        }
        "abi-match" => {
            if args.len() < 4 {
                usage();
            }
            let src_path = resolve_target(&args[1]);
            let dst_path = resolve_target(&args[2]);
            let src_rva = parse_rva_or_exit(&args[3]);
            let mut top_n = 10usize;
            let mut i = 4;
            while i < args.len() {
                if args[i] == "--top" || args[i] == "--limit" {
                    i += 1;
                    top_n = args.get(i).and_then(|s| s.parse().ok()).unwrap_or(10);
                }
                i += 1;
            }
            query::run_abi_match(&src_path, &dst_path, src_rva, top_n)
        }
        "utoc" => {
            if args.len() < 2 {
                usage();
            }
            let path = utoc::resolve_utoc_target(&args[1]);
            let sub = args.get(2).map(|s| s.as_str()).unwrap_or("summary");
            match sub {
                "summary" => utoc::run_utoc_summary(&path),
                "find" => {
                    let mut limit = 50usize;
                    let mut patterns = Vec::new();
                    let mut i = 3;
                    while i < args.len() {
                        if args[i] == "--limit" {
                            i += 1;
                            limit = args.get(i).and_then(|s| s.parse().ok()).unwrap_or(50);
                        } else {
                            patterns.push(args[i].clone());
                        }
                        i += 1;
                    }
                    if patterns.is_empty() {
                        usage();
                    }
                    utoc::run_utoc_find(&path, &patterns, limit)
                }
                _ => usage(),
            }
        }
        "class" | "field" | "ufunc" => {
            if args.len() < 3 {
                usage();
            }
            let cmd = args[0].as_str();
            let sdk_path = sdk::resolve_sdk_target(&args[1]);
            let mut limit = 40usize;
            let mut pat_parts = Vec::new();
            let mut i = 2;
            while i < args.len() {
                if args[i] == "--limit" {
                    i += 1;
                    limit = args.get(i).and_then(|s| s.parse().ok()).unwrap_or(40);
                } else {
                    pat_parts.push(args[i].as_str());
                }
                i += 1;
            }
            if pat_parts.is_empty() {
                usage();
            }
            let pat = pat_parts.join(" ");
            match cmd {
                "class" => sdk::run_sdk_class(&sdk_path, &pat, limit),
                "field" => sdk::run_sdk_field(&sdk_path, &pat, limit),
                "ufunc" => sdk::run_sdk_ufunc(&sdk_path, &pat, limit),
                _ => unreachable!(),
            }
        }
        "sdk" => {
            if args.len() < 4 {
                usage();
            }
            let sub = args[1].as_str();
            let sdk_path = sdk::resolve_sdk_target(&args[2]);
            let mut limit = 40usize;
            let mut pat_parts = Vec::new();
            let mut i = 3;
            while i < args.len() {
                if args[i] == "--limit" {
                    i += 1;
                    limit = args.get(i).and_then(|s| s.parse().ok()).unwrap_or(40);
                } else {
                    pat_parts.push(args[i].as_str());
                }
                i += 1;
            }
            if pat_parts.is_empty() {
                usage();
            }
            let pat = pat_parts.join(" ");
            match sub {
                "class" => sdk::run_sdk_class(&sdk_path, &pat, limit),
                "field" => sdk::run_sdk_field(&sdk_path, &pat, limit),
                "ufunc" => sdk::run_sdk_ufunc(&sdk_path, &pat, limit),
                _ => usage(),
            }
        }
        "lint" => {
            if args.len() < 2 {
                usage();
            }
            match args[1].as_str() {
                "cvar" => {
                    let mut target_arg = "client".to_string();
                    let mut table_path = PathBuf::from(lint::DEFAULT_CVAR_TABLE_PATH);
                    let mut ini_dirs: Vec<PathBuf> = Vec::new();
                    let mut json_mode = false;
                    let mut i = 2;
                    let mut target_set = false;
                    while i < args.len() {
                        match args[i].as_str() {
                            "--table" => {
                                i += 1;
                                if let Some(v) = args.get(i) {
                                    table_path = PathBuf::from(v);
                                } else {
                                    usage();
                                }
                            }
                            "--ini-dir" => {
                                i += 1;
                                if let Some(v) = args.get(i) {
                                    ini_dirs.push(PathBuf::from(v));
                                } else {
                                    usage();
                                }
                            }
                            "--json" => json_mode = true,
                            s if !s.starts_with('-') && !target_set => {
                                target_arg = s.to_string();
                                target_set = true;
                            }
                            _ => usage(),
                        }
                        i += 1;
                    }
                    let exe_path = resolve_target(&target_arg);
                    lint::run_lint_cvar(&exe_path, &table_path, &ini_dirs, json_mode)
                }
                "stream" => {
                    let mut sargs = lint::StreamLintArgs::defaults();
                    let mut i = 2;
                    while i < args.len() {
                        match args[i].as_str() {
                            "--pak0" => {
                                i += 1;
                                sargs.pak0 = PathBuf::from(args.get(i).unwrap_or_else(|| usage()));
                            }
                            "--pak99" => {
                                i += 1;
                                sargs.pak99 = PathBuf::from(args.get(i).unwrap_or_else(|| usage()));
                            }
                            "--orig-pak0" => {
                                i += 1;
                                sargs.orig_pak0 =
                                    PathBuf::from(args.get(i).unwrap_or_else(|| usage()));
                            }
                            "--overlay" => {
                                i += 1;
                                sargs.overlay =
                                    Some(PathBuf::from(args.get(i).unwrap_or_else(|| usage())));
                            }
                            "--cold-blocks" => {
                                i += 1;
                                sargs.cold_blocks =
                                    Some(PathBuf::from(args.get(i).unwrap_or_else(|| usage())));
                            }
                            "--json" => sargs.json = true,
                            _ => usage(),
                        }
                        i += 1;
                    }
                    lint::run_lint_stream(&sargs)
                }
                _ => usage(),
            }
        }
        "atlas" => {
            if args.len() < 2 {
                usage();
            }
            let target = args[1].as_str();
            let mut out_path = PathBuf::from(atlas::DEFAULT_ATLAS_OUT_PATH);
            let mut i = 2;
            while i < args.len() {
                if args[i] == "--out" {
                    i += 1;
                    out_path = PathBuf::from(args.get(i).unwrap_or_else(|| usage()));
                } else {
                    usage();
                }
                i += 1;
            }
            atlas::run_atlas(target, &out_path)
        }
        "recon" => {
            let path = args.get(1).map(|s| resolve_target(s)).unwrap_or_else(|| usage());
            recon::run_recon(&path)
        }
        "globals" => {
            let path = args.get(1).map(|s| resolve_target(s)).unwrap_or_else(|| usage());
            globals::run_globals(&path)
        }
        "strings" => {
            if args.len() < 3 {
                usage();
            }
            let path = resolve_target(&args[1]);
            globals::run_strings(&path, &args[2..])
        }
        "verify" => {
            let path = args.get(1).map(|s| resolve_target(s)).unwrap_or_else(|| usage());
            disasm::run_verify(&path)
        }
        "disasm" => {
            if args.len() < 3 {
                usage();
            }
            let path = resolve_target(&args[1]);
            let rva = parse_rva_or_exit(&args[2]);
            let mut count = 80usize;
            let mut i = 3;
            while i < args.len() {
                if args[i] == "--count" {
                    i += 1;
                    count = args.get(i).and_then(|s| s.parse().ok()).unwrap_or(80);
                }
                i += 1;
            }
            disasm::run_disasm(&path, rva, count)
        }
        "fn-info" => {
            if args.len() < 3 {
                usage();
            }
            let path = resolve_target(&args[1]);
            let mut show_callers = false;
            let mut rvas = Vec::new();
            for a in &args[2..] {
                if a == "--callers" {
                    show_callers = true;
                } else {
                    rvas.push(parse_rva_or_exit(a));
                }
            }
            if rvas.is_empty() {
                usage();
            }
            disasm::run_fn_info(&path, &rvas, show_callers)
        }
        "annotate" => {
            if args.len() < 3 {
                usage();
            }
            disasm::run_annotate_profile(&resolve_target(&args[1]), &PathBuf::from(&args[2]))
        }
        "ptr-xref" => {
            if args.len() < 3 {
                usage();
            }
            let path = resolve_target(&args[1]);
            let rvas: Vec<u32> = args[2..].iter().map(|a| parse_rva_or_exit(a)).collect();
            disasm::run_ptr_xref(&path, &rvas)
        }
        "rip-xref" => {
            if args.len() < 3 {
                usage();
            }
            let path = resolve_target(&args[1]);
            let rvas: Vec<u32> = args[2..].iter().map(|a| parse_rva_or_exit(a)).collect();
            disasm::run_rip_xref(&path, &rvas)
        }
        "profile" => {
            let mut pid: Option<u32> = None;
            let mut duration: u64 = 20;
            let mut interval_ms: u64 = 1000;
            let mut out: Option<PathBuf> = None;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--pid" => {
                        i += 1;
                        pid = args.get(i).and_then(|s| s.parse().ok());
                    }
                    "--duration" => {
                        i += 1;
                        duration = args.get(i).and_then(|s| s.parse().ok()).unwrap_or(20);
                    }
                    "--interval-ms" => {
                        i += 1;
                        interval_ms = args.get(i).and_then(|s| s.parse().ok()).unwrap_or(1000);
                    }
                    "--out" => {
                        i += 1;
                        out = args.get(i).map(PathBuf::from);
                    }
                    _ => usage(),
                }
                i += 1;
            }
            let Some(p) = pid else { usage() };
            prof::run_profile(p, duration, interval_ms, out.as_deref())
        }
        _ => usage(),
    };
    if let Err(e) = res {
        eprintln!("ERROR: {e}");
        process::exit(1);
    }
}
