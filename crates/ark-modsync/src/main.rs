// main.rs — `ark-modsync` standalone CLI (`serve`, `sync`, `pull-mod`, `hash`) for ASE & ASA client and server.

use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use ark_hotreload::{hex_decode, sha256_file};
use ark_modsync::{
    pull_mod, sync_once, sync_watch, PullModOptions, RunningServer, ServerConfig, SyncConfig,
};

fn usage() -> &'static str {
    "ark-modsync — Standalone Live Mod Sync & Auto-Downloader (Product 5: ark-live)\n\
\n\
USAGE:\n\
  ark-modsync serve --mods-dir <dir> [--bind 0.0.0.0:8790] [--game asa|ase|generic] [--watch-ms 500] [--signing-key-hex <64-hex>]\n\
  ark-modsync sync --server <http://ip:8790> --out <dir> [--watch] [--reload-trigger <path>] [--public-key-hex <64-hex>]\n\
  ark-modsync pull-mod --url <url> --id <modId> --mods-dir <dir> [--filename <name>] [--expected-sha256 <hex>] [--notify-server <url>]\n\
  ark-modsync hash <file>\n"
}

fn parse_key32(hex: &str, flag: &str) -> Result<[u8; 32], String> {
    let bytes = hex_decode(hex).map_err(|e| format!("{flag}: {e}"))?;
    if bytes.len() != 32 {
        return Err(format!("{flag}: expected 32 bytes (64 hex chars), got {}", bytes.len()));
    }
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&bytes);
    Ok(arr)
}

fn next_arg(args: &[String], idx: &mut usize, flag: &str) -> Result<String, String> {
    *idx += 1;
    args.get(*idx)
        .cloned()
        .ok_or_else(|| format!("missing value for {flag}"))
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
            "--signing-key-hex" => {
                let v = next_arg(args, &mut i, "--signing-key-hex")?;
                signing_key = Some(parse_key32(&v, "--signing-key-hex")?);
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
        })
    );
    let _ = io::stdout().flush();

    // Block until process terminated.
    loop {
        std::thread::sleep(Duration::from_secs(60));
    }
}

fn cmd_sync(args: &[String]) -> Result<(), String> {
    let mut server: Option<String> = None;
    let mut out: Option<PathBuf> = None;
    let mut watch = false;
    let mut reload_trigger: Option<PathBuf> = None;
    let mut public_key: Option<[u8; 32]> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--server" => server = Some(next_arg(args, &mut i, "--server")?),
            "--out" => out = Some(PathBuf::from(next_arg(args, &mut i, "--out")?)),
            "--watch" => watch = true,
            "--reload-trigger" => {
                reload_trigger = Some(PathBuf::from(next_arg(args, &mut i, "--reload-trigger")?))
            }
            "--public-key-hex" => {
                let v = next_arg(args, &mut i, "--public-key-hex")?;
                public_key = Some(parse_key32(&v, "--public-key-hex")?);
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
        "serve" => cmd_serve(&args[1..]),
        "sync" => cmd_sync(&args[1..]),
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
