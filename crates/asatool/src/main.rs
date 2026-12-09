// main.rs — asatool CLI: PE64 binary recon, global finder, x64 disassembler/xref/verify, and live Win32 memory/thread profiler for ASA.
mod disasm;
mod globals;
mod pe;
mod prof;
mod recon;

use std::env;
use std::path::PathBuf;
use std::process;

fn usage() -> ! {
    eprintln!("Usage:");
    eprintln!("  asatool recon <path-to-ArkAscendedServer.exe>");
    eprintln!("  asatool globals <path-to-ArkAscendedServer.exe>");
    eprintln!("  asatool strings <exe> <pat...>");
    eprintln!("  asatool verify <exe>");
    eprintln!("  asatool disasm <exe> <rva_hex> [--count N]");
    eprintln!("  asatool fn-info <exe> [--callers] <rva_hex...>");
    eprintln!("  asatool annotate <exe> <stack-profile.json>");
    eprintln!("  asatool profile --pid <pid> [--duration <sec>] [--interval-ms <ms>] [--out <file.json>]");
    process::exit(2);
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() {
        usage();
    }
    let res = match args[0].as_str() {
        "recon" => {
            let path = args.get(1).map(PathBuf::from).unwrap_or_else(|| usage());
            recon::run_recon(&path)
        }
        "globals" => {
            let path = args.get(1).map(PathBuf::from).unwrap_or_else(|| usage());
            globals::run_globals(&path)
        }
        "strings" => {
            if args.len() < 3 {
                usage();
            }
            let path = PathBuf::from(&args[1]);
            globals::run_strings(&path, &args[2..])
        }
        "verify" => {
            let path = args.get(1).map(PathBuf::from).unwrap_or_else(|| usage());
            disasm::run_verify(&path)
        }
        "disasm" => {
            if args.len() < 3 {
                usage();
            }
            let path = PathBuf::from(&args[1]);
            let rva = disasm::parse_hex_rva(&args[2]).unwrap_or_else(|e| {
                eprintln!("{e}");
                process::exit(2);
            });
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
            let path = PathBuf::from(&args[1]);
            let mut show_callers = false;
            let mut rvas = Vec::new();
            for a in &args[2..] {
                if a == "--callers" {
                    show_callers = true;
                } else {
                    match disasm::parse_hex_rva(a) {
                        Ok(r) => rvas.push(r),
                        Err(e) => {
                            eprintln!("{e}");
                            process::exit(2);
                        }
                    }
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
            disasm::run_annotate_profile(&PathBuf::from(&args[1]), &PathBuf::from(&args[2]))
        }
        "ptr-xref" => {
            if args.len() < 3 {
                usage();
            }
            let path = PathBuf::from(&args[1]);
            let mut rvas = Vec::new();
            for a in &args[2..] {
                match disasm::parse_hex_rva(a) {
                    Ok(r) => rvas.push(r),
                    Err(e) => {
                        eprintln!("{e}");
                        process::exit(2);
                    }
                }
            }
            disasm::run_ptr_xref(&path, &rvas)
        }
        "rip-xref" => {
            if args.len() < 3 {
                usage();
            }
            let path = PathBuf::from(&args[1]);
            let mut rvas = Vec::new();
            for a in &args[2..] {
                match disasm::parse_hex_rva(a) {
                    Ok(r) => rvas.push(r),
                    Err(e) => {
                        eprintln!("{e}");
                        process::exit(2);
                    }
                }
            }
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
