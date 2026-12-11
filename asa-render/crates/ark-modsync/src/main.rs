// main.rs — `ark-modsync` standalone CLI (`keygen`, `serve`, `sync`, `status`/`--health`, `pull-mod`, `hash`) for ASE & ASA client and server.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use ark_hotreload::{
    generate_secret_key, hex_encode, parse_key32_arg, public_key_from_secret, sha256_file,
};
use ark_modsync::{
    pull_mod, status, sync_once, sync_watch, ModManifest, PostVerifyHook, PullModOptions,
    RunningServer, ServerConfig, SyncConfig,
};

const KEY_FILE: &str = "ark-live.key";
const PUB_FILE: &str = "ark-live.pub";

fn usage() -> &'static str {
    "ark-modsync — Standalone Live Mod Sync & Auto-Downloader (Product 5: ark-live)\n\
\n\
USAGE:\n\
  ark-modsync keygen --out <dir> [--force]\n\
      writes <dir>/ark-live.key (secret, keep on the server) and <dir>/ark-live.pub (give to clients)\n\
  ark-modsync serve --mods-dir <dir> [--bind 0.0.0.0:8790] [--game asa|ase|generic] [--watch-ms 500] [--sign-key <ark-live.key|64-hex>]\n\
  ark-modsync sync --server <http://ip:8790> --out <dir> [--watch] [--reload-trigger <path>]\n\
                   [--verify-pubkey <ark-live.pub|64-hex>] [--post-verify-cmd \"<prog> [args]\"]\n\
      signed mode refuses unsigned/forged/older manifests; a push that fails post-sync verification\n\
      (or the post-verify command, run with ARK_MODSYNC_ACTIVE_DIR/GENERATION/MANIFEST_SHA256) is\n\
      quarantined and <out>/active is rolled back to last-known-good\n\
  ark-modsync status --out <dir> [--server <url>] [--deep]      (alias: --health)\n\
      JSON health report; exit 0 only when a verified generation is mounted (and matches --server)\n\
  ark-modsync pull-mod --url <url> --id <modId> --mods-dir <dir> [--filename <name>] [--expected-sha256 <hex>] [--notify-server <url>]\n\
  ark-modsync hash <file>\n"
}

fn parse_key(v: &str, flag: &str) -> Result<[u8; 32], String> {
    parse_key32_arg(v).map_err(|e| format!("{flag}: {e}"))
}

fn next_arg(args: &[String], idx: &mut usize, flag: &str) -> Result<String, String> {
    *idx += 1;
    args.get(*idx)
        .cloned()
        .ok_or_else(|| format!("missing value for {flag}"))
}

fn cmd_keygen(args: &[String]) -> Result<(), String> {
    let mut out: Option<PathBuf> = None;
    let mut force = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--out" => out = Some(PathBuf::from(next_arg(args, &mut i, "--out")?)),
            "--force" => force = true,
            other => return Err(format!("unknown keygen flag: {other}")),
        }
        i += 1;
    }
    let out = out.ok_or_else(|| "keygen requires --out <dir>".to_string())?;
    let key_path = out.join(KEY_FILE);
    let pub_path = out.join(PUB_FILE);
    if key_path.exists() && !force {
        return Err(format!(
            "{} already exists (pass --force to replace it; every client must then get the new .pub)",
            key_path.display()
        ));
    }
    std::fs::create_dir_all(&out).map_err(|e| format!("creating {}: {e}", out.display()))?;
    let sk = generate_secret_key().map_err(|e| format!("OS random: {e}"))?;
    let pk = public_key_from_secret(&sk);
    std::fs::write(&key_path, format!("{}\n", hex_encode(&sk)))
        .map_err(|e| format!("writing {}: {e}", key_path.display()))?;
    std::fs::write(&pub_path, format!("{}\n", hex_encode(&pk)))
        .map_err(|e| format!("writing {}: {e}", pub_path.display()))?;
    println!(
        "{}",
        serde_json::json!({
            "event": "keygen",
            "secret_key_file": key_path.display().to_string(),
            "public_key_file": pub_path.display().to_string(),
            "public_key": hex_encode(&pk),
        })
    );
    Ok(())
}

fn cmd_serve(args: &[String]) -> Result<(), String> {
    let mut mods_dir: Option<PathBuf> = None;
    let mut bind = "0.0.0.0:8790".to_string();
    let mut game = "asa".to_string();
    let mut watch_ms: u64 = 500;
    let mut signing_key: Option<[u8; 32]> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--mods-dir" => mods_dir = Some(PathBuf::from(next_arg(args, &mut i, "--mods-dir")?)),
            "--bind" => bind = next_arg(args, &mut i, "--bind")?,
            "--game" => game = next_arg(args, &mut i, "--game")?,
            "--watch-ms" => {
                let v = next_arg(args, &mut i, "--watch-ms")?;
                watch_ms = v.parse().map_err(|_| format!("invalid --watch-ms '{v}'"))?;
            }
            "--sign-key" => {
                let v = next_arg(args, &mut i, "--sign-key")?;
                signing_key = Some(parse_key(&v, "--sign-key")?);
            }
            other => return Err(format!("unknown serve flag: {other}")),
        }
        i += 1;
    }

    let mods_dir = mods_dir.ok_or_else(|| "serve requires --mods-dir <dir>".to_string())?;
    let mut cfg = ServerConfig::new(mods_dir, bind);
    cfg.game = game;
    cfg.watch_interval = Duration::from_millis(watch_ms.max(25));
    cfg.signing_key = signing_key;

    let server = RunningServer::start(cfg).map_err(|e| format!("failed starting server: {e}"))?;
    let m = server.current_manifest();
    println!(
        "{}",
        serde_json::json!({
            "event": "listening",
            "addr": server.addr().to_string(),
            "game": m.game,
            "generation": m.generation,
            "mods": m.mods.len(),
            "manifest_sha256": m.manifest_sha256,
            "signed": m.signature.is_some(),
            "public_key": signing_key.map(|sk| hex_encode(&public_key_from_secret(&sk))),
        })
    );
    let _ = io::stdout().flush();

    // Block until process terminated.
    loop {
        std::thread::sleep(Duration::from_secs(60));
    }
}

/// `--post-verify-cmd "prog args..."`: run after every mount; non-zero exit rolls the generation back.
fn post_verify_cmd_hook(cmdline: String) -> Result<PostVerifyHook, String> {
    let parts: Vec<String> = cmdline.split_whitespace().map(str::to_string).collect();
    if parts.is_empty() {
        return Err("--post-verify-cmd is empty".to_string());
    }
    Ok(PostVerifyHook(Arc::new(
        move |m: &ModManifest, active: &Path| -> Result<(), String> {
            let out = Command::new(&parts[0])
                .args(&parts[1..])
                .env("ARK_MODSYNC_ACTIVE_DIR", active)
                .env("ARK_MODSYNC_GENERATION", m.generation.to_string())
                .env("ARK_MODSYNC_MANIFEST_SHA256", &m.manifest_sha256)
                .output()
                .map_err(|e| format!("post-verify command '{}' failed to start: {e}", parts[0]))?;
            if out.status.success() {
                return Ok(());
            }
            let err = String::from_utf8_lossy(&out.stderr);
            Err(format!(
                "post-verify command exited {}: {}",
                out.status.code().unwrap_or(-1),
                err.trim().chars().take(400).collect::<String>()
            ))
        },
    )))
}

fn cmd_sync(args: &[String]) -> Result<(), String> {
    let mut server: Option<String> = None;
    let mut out: Option<PathBuf> = None;
    let mut watch = false;
    let mut reload_trigger: Option<PathBuf> = None;
    let mut public_key: Option<[u8; 32]> = None;
    let mut post_verify = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--server" => server = Some(next_arg(args, &mut i, "--server")?),
            "--out" => out = Some(PathBuf::from(next_arg(args, &mut i, "--out")?)),
            "--watch" => watch = true,
            "--reload-trigger" => {
                reload_trigger = Some(PathBuf::from(next_arg(args, &mut i, "--reload-trigger")?))
            }
            "--verify-pubkey" => {
                let v = next_arg(args, &mut i, "--verify-pubkey")?;
                public_key = Some(parse_key(&v, "--verify-pubkey")?);
            }
            "--post-verify-cmd" => {
                post_verify = Some(post_verify_cmd_hook(next_arg(args, &mut i, "--post-verify-cmd")?)?)
            }
            other => return Err(format!("unknown sync flag: {other}")),
        }
        i += 1;
    }

    let server = server.ok_or_else(|| "sync requires --server <url>".to_string())?;
    let out = out.ok_or_else(|| "sync requires --out <dir>".to_string())?;

    let mut cfg = SyncConfig::new(server, out);
    cfg.watch = watch;
    cfg.reload_trigger = reload_trigger;
    cfg.public_key = public_key;
    cfg.post_verify = post_verify;

    let emit_jsonl = |ev: ark_modsync::SyncEvent| {
        if let Ok(line) = serde_json::to_string(&ev) {
            println!("{line}");
            let _ = io::stdout().flush();
        }
    };

    if watch {
        let stop = Arc::new(AtomicBool::new(false));
        sync_watch(&cfg, stop, emit_jsonl, |_| {}).map_err(|e| e.to_string())?;
    } else {
        sync_once(&cfg, emit_jsonl).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn cmd_status(args: &[String]) -> Result<bool, String> {
    let mut out: Option<PathBuf> = None;
    let mut server: Option<String> = None;
    let mut deep = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--out" => out = Some(PathBuf::from(next_arg(args, &mut i, "--out")?)),
            "--server" => server = Some(next_arg(args, &mut i, "--server")?),
            "--deep" => deep = true,
            other => return Err(format!("unknown status flag: {other}")),
        }
        i += 1;
    }
    let out = out.ok_or_else(|| "status requires --out <dir>".to_string())?;
    let report = status(&out, server.as_deref(), deep);
    println!("{}", serde_json::to_string(&report).map_err(|e| e.to_string())?);
    Ok(report.ready)
}

fn cmd_pull_mod(args: &[String]) -> Result<(), String> {
    let mut url: Option<String> = None;
    let mut mod_id: Option<String> = None;
    let mut mods_dir: Option<PathBuf> = None;
    let mut filename: Option<String> = None;
    let mut expected_sha256: Option<String> = None;
    let mut notify_server: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--url" => url = Some(next_arg(args, &mut i, "--url")?),
            "--id" => mod_id = Some(next_arg(args, &mut i, "--id")?),
            "--mods-dir" => mods_dir = Some(PathBuf::from(next_arg(args, &mut i, "--mods-dir")?)),
            "--filename" => filename = Some(next_arg(args, &mut i, "--filename")?),
            "--expected-sha256" => expected_sha256 = Some(next_arg(args, &mut i, "--expected-sha256")?),
            "--notify-server" => notify_server = Some(next_arg(args, &mut i, "--notify-server")?),
            other => return Err(format!("unknown pull-mod flag: {other}")),
        }
        i += 1;
    }

    let opts = PullModOptions {
        url: url.ok_or_else(|| "pull-mod requires --url <url>".to_string())?,
        mod_id: mod_id.ok_or_else(|| "pull-mod requires --id <modId>".to_string())?,
        mods_dir: mods_dir.ok_or_else(|| "pull-mod requires --mods-dir <dir>".to_string())?,
        filename,
        expected_sha256,
        notify_server,
    };

    let result = pull_mod(&opts)?;
    println!("{}", serde_json::to_string(&result).unwrap());
    Ok(())
}

fn cmd_hash(args: &[String]) -> Result<(), String> {
    let path = args
        .first()
        .ok_or_else(|| "hash requires <file>".to_string())?;
    let sha = sha256_file(&PathBuf::from(path)).map_err(|e| format!("hash {path}: {e}"))?;
    println!("{sha}  {path}");
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help") {
        print!("{}", usage());
        return ExitCode::SUCCESS;
    }
    if matches!(args[0].as_str(), "-V" | "--version") {
        println!("ark-modsync {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }

    let res = match args[0].as_str() {
        "keygen" => cmd_keygen(&args[1..]),
        "serve" => cmd_serve(&args[1..]),
        "sync" => cmd_sync(&args[1..]),
        "status" | "--health" => match cmd_status(&args[1..]) {
            Ok(true) => Ok(()),
            Ok(false) => return ExitCode::from(2),
            Err(e) => Err(e),
        },
        "pull-mod" => cmd_pull_mod(&args[1..]),
        "hash" => cmd_hash(&args[1..]),
        other => Err(format!("unknown subcommand '{other}'\n\n{}", usage())),
    };

    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}
