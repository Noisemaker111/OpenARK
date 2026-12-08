// main.rs — asatool CLI: PE64 binary recon scanner + global finder + live Win32 memory/thread profiler for ASA.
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
