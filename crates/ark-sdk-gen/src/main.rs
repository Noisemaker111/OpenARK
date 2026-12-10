// main.rs — CLI entry point for `cargo run --release -p ark-sdk-gen`.

use std::env;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

use ark_sdk_gen::{run_generation, GenConfig};

fn find_repo_root() -> PathBuf {
    let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    if cwd.join("Cargo.toml").exists() && cwd.join("crates").is_dir() {
        return cwd;
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .map(PathBuf::from)
        .unwrap_or(cwd)
}

fn usage() {
    eprintln!(
        "Usage: ark-sdk-gen [options]\n\
         \x20 --sdk <path>            Path to sdk-server.json (default: target/asatool-index/sdk-server.json)\n\
         \x20 --client-index <path>   Path to ArkAscended-*.asaindex\n\
         \x20 --server-index <path>   Path to ArkAscendedServer-*.asaindex\n\
         \x20 --client-exe <path>     Optional ArkAscended.exe for PE ctor type verification\n\
         \x20 --server-exe <path>     Optional ArkAscendedServer.exe for PE ctor type verification\n\
         \x20 --client-pak <path>     Optional pakchunk0-Windows.pak for shipped INI provenance\n\
         \x20 --server-pak <path>     Optional pakchunk0-WindowsServer.pak for shipped INI provenance\n\
         \x20 --out <dir>             Output directory (default: crates/asa-sdk/src/generated)\n\
         \x20 --classes <A,B,C>       Comma-separated UClass names to emit (default: 17 core classes)\n\
         \x20 --check                 Verify generated files on disk match byte-for-byte (no writes)\n"
    );
}

fn main() -> ExitCode {
    let t0 = Instant::now();
    let repo_root = find_repo_root();
    let mut cfg = GenConfig::discover_defaults(&repo_root);

    let args: Vec<String> = env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--help" | "-h" => {
                usage();
                return ExitCode::SUCCESS;
            }
            "--check" => {
                cfg.check_only = true;
            }
            "--sdk" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    cfg.sdk_path = PathBuf::from(v);
                }
            }
            "--client-index" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    cfg.client_index_path = Some(PathBuf::from(v));
                }
            }
            "--server-index" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    cfg.server_index_path = Some(PathBuf::from(v));
                }
            }
            "--client-exe" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    cfg.client_exe_path = Some(PathBuf::from(v));
                }
            }
            "--server-exe" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    cfg.server_exe_path = Some(PathBuf::from(v));
                }
            }
            "--client-pak" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    cfg.client_pak_path = Some(PathBuf::from(v));
                }
            }
            "--server-pak" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    cfg.server_pak_path = Some(PathBuf::from(v));
                }
            }
            "--out" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    cfg.out_dir = PathBuf::from(v);
                }
            }
            "--classes" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    cfg.classes = v
                        .split(',')
                        .map(|s| s.trim().to_owned())
                        .filter(|s| !s.is_empty())
                        .collect();
                }
            }
            other => {
                eprintln!("Unknown argument: {other}");
                usage();
                return ExitCode::FAILURE;
            }
        }
        i += 1;
    }

    match run_generation(&cfg) {
        Ok(files) => {
            let ms = t0.elapsed().as_secs_f64() * 1000.0;
            let verb = if cfg.check_only { "Verified" } else { "Generated" };
            println!(
                "{verb} asa-sdk in {ms:.1} ms -> {} ({} classes, {} fields [{} typed], {} ufuncs, {} client CVars, {} server CVars)",
                cfg.out_dir.display(),
                files.stats.classes,
                files.stats.fields,
                files.stats.typed_accessors,
                files.stats.ufuncs,
                files.stats.client_cvars,
                files.stats.server_cvars,
            );
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("ark-sdk-gen error: {err}");
            ExitCode::FAILURE
        }
    }
}
