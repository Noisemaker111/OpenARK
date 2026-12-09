use asa_client_stream::bench::run_full_benchmark;
use asa_client_stream::server::{LiveIoStoreServer, WireCompression};
use asa_client_stream::utoc::load_paks_dir;
use std::env;
use std::io;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

fn main() -> io::Result<()> {
    let args: Vec<String> = env::args().collect();
    let cmd = args.get(1).map(|s| s.as_str()).unwrap_or("bench");
    let paks_dir = args
        .get(2)
        .map(|s| s.as_str())
        .unwrap_or(r"C:\Users\Jk101\asa-server\server\ShooterGame\Content\Paks");

    match cmd {
        "bench" => {
            let summary = run_full_benchmark(paks_dir)?;
            println!("{}", serde_json::to_string_pretty(&summary).unwrap());
        }
        "serve" => {
            let bind = args.get(3).map(|s| s.as_str()).unwrap_or("127.0.0.1:8088");
            let containers = Arc::new(load_paks_dir(paks_dir)?);
            let srv = LiveIoStoreServer::start(
                containers.clone(),
                bind,
                WireCompression::AdaptiveZstd,
                0,
            )?;
            println!(
                "Live UE 5.8.3 IoStore server listening on http://{} ({} containers)",
                srv.addr,
                containers.len()
            );
            loop {
                thread::sleep(Duration::from_secs(60));
            }
        }
        _ => {
            eprintln!("Usage: asa-stream <bench|serve> [paks_dir] [bind_addr]");
            std::process::exit(1);
        }
    }
    Ok(())
}
