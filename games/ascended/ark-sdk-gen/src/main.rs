// main.rs — CLI entry point for `cargo run --release -p ark-sdk-gen`.

use std::env;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

use ark_sdk_gen::{run_generation, ClassPreset, GenConfig, GenTarget};

fn find_repo_root() -> PathBuf {
    let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    if cwd.join("Cargo.toml").exists() && cwd.join("games").is_dir() {
        return cwd;
    }
    // Nearest ancestor containing `.git` (works from a worktree too, where
    // `.git` is a file); fallback is the fixed `games/ascended/<crate>` depth.
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    for start in [&cwd, &manifest_dir] {
        if let Some(root) = start.ancestors().find(|p| p.join(".git").exists()).map(PathBuf::from) {
            return root;
        }
    }
    manifest_dir
        .parent()
        .and_then(|p| p.parent())
        .and_then(|p| p.parent())
        .map(PathBuf::from)
        .unwrap_or(cwd)
}

fn usage() {
    eprintln!(
        "Usage: ark-sdk-gen [options]\n\
         \x20 --target <server|client>  Target binary & crate (default: server -> asa-sdk; client -> asa-client-sdk)\n\
         \x20 --allowlist               Per-field allowlist mode (default): only referenced classes/fields/ufuncs\n\
         \x20 --preset <core|renderer|all> Class preset, full-field emission (default: core for server, renderer for client)\n\
         \x20 --full                    Full dump: every field/ufunc of the selected classes (all classes if none selected)\n\
         \x20 --all-classes             Emit every reflected UClass in the SDK JSON (shorthand for --preset all)\n\
         \x20 --sdk <path>              Path to sdk-{{server,client}}.json\n\
         \x20 --client-index <path>     Path to ArkAscended-*.asaindex\n\
         \x20 --server-index <path>     Path to ArkAscendedServer-*.asaindex\n\
         \x20 --client-exe <path>       Optional ArkAscended.exe for PE ctor type verification\n\
         \x20 --server-exe <path>       Optional ArkAscendedServer.exe for PE ctor type verification\n\
         \x20 --client-pak <path>       Optional pakchunk0-Windows.pak for shipped INI provenance\n\
         \x20 --server-pak <path>       Optional pakchunk0-WindowsServer.pak for shipped INI provenance\n\
         \x20 --out <dir>               Output directory (default: games/ascended/{{asa-sdk,asa-client-sdk}}/src/generated)\n\
         \x20 --classes <A,B,C>         Comma-separated UClass names to emit (accepts U/A prefixes)\n\
         \x20 --bootstrap-stub          Allow generating verified CVars + empty class stub when sdk-client.json is not yet dumped\n\
         \x20 --check                   Verify generated files on disk match byte-for-byte (no writes)\n"
    );
}

fn main() -> ExitCode {
    let t0 = Instant::now();
    let repo_root = find_repo_root();
    let args: Vec<String> = env::args().skip(1).collect();

    // First pass: detect --help and --target so defaults match the chosen target before applying overrides.
    let mut target = GenTarget::Server;
    let mut j = 0;
    while j < args.len() {
        match args[j].as_str() {
            "--help" | "-h" => {
                usage();
                return ExitCode::SUCCESS;
            }
            "--target" => {
                j += 1;
                if let Some(v) = args.get(j) {
                    match GenTarget::parse(v) {
                        Ok(t) => target = t,
                        Err(e) => {
                            eprintln!("ark-sdk-gen error: {e}");
                            return ExitCode::FAILURE;
                        }
                    }
                } else {
                    eprintln!("ark-sdk-gen error: --target requires 'server' or 'client'");
                    return ExitCode::FAILURE;
                }
            }
            _ => {}
        }
        j += 1;
    }

    let mut cfg = GenConfig::discover_for_target(&repo_root, target);

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--target" => {
                i += 1; // already applied
            }
            "--preset" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    eprintln!("ark-sdk-gen error: --preset requires 'core', 'renderer', or 'all'");
                    return ExitCode::FAILURE;
                };
                match ClassPreset::parse(v) {
                    Ok(p) => cfg.apply_preset(p),
                    Err(e) => {
                        eprintln!("ark-sdk-gen error: {e}");
                        return ExitCode::FAILURE;
                    }
                }
            }
            "--allowlist" => {
                cfg.apply_allowlist();
            }
            "--full" => {
                cfg.allowlist = false;
                cfg.all_classes = true;
            }
            "--all-classes" => {
                cfg.allowlist = false;
                cfg.all_classes = true;
            }
            "--bootstrap-stub" => {
                cfg.bootstrap_stub = true;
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
                    cfg.allowlist = false;
                    cfg.all_classes = false;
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
                "{verb} {} [target={}] in {ms:.1} ms -> {} ({} classes, {} fields [{} typed], {} ufuncs, {} client CVars, {} server CVars)",
                cfg.target.crate_name(),
                cfg.target.as_str(),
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
