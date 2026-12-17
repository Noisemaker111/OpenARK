//! CLI entry point for the standalone native Rust ASE dedicated server (`ark-server`).

use ark_server::{LaunchConfig, run_server};
use std::process::ExitCode;

#[cfg(unix)]
fn install_shutdown_signals() {
    extern "C" fn on_signal(_sig: i32) {
        ark_server::request_graceful_shutdown();
    }
    unsafe extern "C" {
        fn signal(sig: i32, handler: extern "C" fn(i32)) -> usize;
    }
    const SIGINT: i32 = 2;
    const SIGTERM: i32 = 15;
    unsafe {
        let _ = signal(SIGINT, on_signal);
        let _ = signal(SIGTERM, on_signal);
    }
}

#[cfg(not(unix))]
fn install_shutdown_signals() {}

fn main() -> ExitCode {
    install_shutdown_signals();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cfg = match LaunchConfig::parse_args(&args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("ark-server: {e}\n\n{}", LaunchConfig::usage());
            return ExitCode::from(2);
        }
    };
    if cfg.show_help {
        println!("{}", LaunchConfig::usage());
        return ExitCode::SUCCESS;
    }

    match run_server(cfg) {
        Ok(summary) => {
            println!(
                "ark-server [{}] map={} boot={:.1}ms steady_rss={:.1}MiB ticks={}@{:.0}Hz mean={:.3}ms p95={:.3}ms p99={:.3}ms max={:.3}ms players_joined={} rpcs={} rcon={}",
                summary.verdict.as_str(),
                summary.map_name,
                summary.cold_boot_ms,
                summary.steady_rss_mib,
                summary.tick_summary.ticks,
                summary.tick_summary.target_hz,
                summary.tick_summary.mean_ms,
                summary.tick_summary.p95_ms,
                summary.tick_summary.p99_ms,
                summary.tick_summary.max_ms,
                summary.players_joined_total,
                summary.rpcs_processed_total,
                summary.rcon_commands_total,
            );
            if let Some(bytes) = summary.save_exported_bytes {
                println!(
                    "  save_export: {:.2} MB (reparse_byte_identical={})",
                    bytes as f64 / 1_000_000.0,
                    summary.save_export_byte_identical.unwrap_or(false)
                );
            }
            if let Some(smoke) = &summary.smoke_report {
                println!(
                    "  smoke_client: PASS welcome='{}' mod_infos={} actor_bunches={} server_move_ack={} a2s_players={} a2s_rules={} rcon_list='{}' rcon_save='{}'",
                    smoke.welcome_map,
                    smoke.mod_infos_received,
                    smoke.replicated_actor_bunches,
                    smoke.server_move_ack_received,
                    smoke.a2s_player_count,
                    smoke.a2s_rules_count,
                    smoke.rcon_list_players.replace('\n', " | "),
                    smoke.rcon_save_world,
                );
            }
            if summary.verdict == ark_native_diag::boot_diag::VerdictStatus::Fail {
                ExitCode::from(1)
            } else {
                ExitCode::SUCCESS
            }
        }
        Err(e) => {
            eprintln!("ark-server error: {e}");
            ExitCode::from(1)
        }
    }
}
