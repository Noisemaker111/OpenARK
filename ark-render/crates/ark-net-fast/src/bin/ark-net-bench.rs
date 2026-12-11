//! CLI driver for bare-metal kernel capability probe, 100% packet integrity parity suite, and 5-second loopback throughput/CPU benchmarks.

use ark_net_fast::{
    BenchConfig, format_markdown_table, probe_kernel_caps, run_bench_suite,
    bench::{run_multipeer_ark_bench, verify_all_backends},
};
use std::env;
use std::process::ExitCode;
use std::time::Duration;

fn usage() {
    eprintln!(
        "Usage: ark-net-bench <probe|verify|bench> [--seconds N] [--batch N] [--no-sqpoll] [--json]"
    );
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let cmd = args.first().map(|s| s.as_str()).unwrap_or("bench");

    match cmd {
        "probe" => {
            let caps = probe_kernel_caps();
            println!("{caps}");
            ExitCode::SUCCESS
        }
        "verify" => match verify_all_backends() {
            Ok(n) => {
                println!("PARITY OK: verified {n} loopback datagrams across all backends (0 corrupt, 0 reordered, 0 dropped).");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("PARITY FAILED: {e}");
                ExitCode::FAILURE
            }
        },
        "bench" => {
            let mut seconds = 5u64;
            let mut batch = 64usize;
            let mut include_sqpoll = true;
            let mut emit_json = false;

            let mut i = 1usize;
            while i < args.len() {
                match args[i].as_str() {
                    "--seconds" if i + 1 < args.len() => {
                        seconds = args[i + 1].parse().unwrap_or(5);
                        i += 2;
                    }
                    "--batch" if i + 1 < args.len() => {
                        batch = args[i + 1].parse().unwrap_or(64);
                        i += 2;
                    }
                    "--no-sqpoll" => {
                        include_sqpoll = false;
                        i += 1;
                    }
                    "--json" => {
                        emit_json = true;
                        i += 1;
                    }
                    _ => {
                        usage();
                        return ExitCode::FAILURE;
                    }
                }
            }

            let caps = probe_kernel_caps();
            println!("=== Kernel Capabilities ===");
            println!("{caps}\n");

            if let Err(e) = verify_all_backends() {
                eprintln!("Pre-bench parity check failed: {e}");
                return ExitCode::FAILURE;
            }
            println!("Pre-bench parity check: PASS (100% integrity, 0 errors)\n");

            let cfg = BenchConfig {
                duration: Duration::from_secs(seconds),
                batch_size: batch,
                payload_sizes: vec![64, 256, 1200],
                include_sqpoll: include_sqpoll && caps.io_uring_sqpoll,
                include_fused_uring: caps.io_uring_default,
            };

            match run_bench_suite(&cfg) {
                Ok(report) => {
                    println!("=== Physical Floor Probes ===");
                    println!(
                        "Null syscall boundary: {:.1} ns | Single-core memcpy: {:.2} GB/s | NIC ref: {:.0} Mbps\n",
                        report.floor.syscall_boundary_ns,
                        report.floor.memcpy_gbps,
                        report.floor.nic_mbps
                    );
                    println!("=== Loopback Benchmark ({seconds}s per case, ephemeral 127.0.0.1:0) ===");
                    println!("{}", format_markdown_table(&report));
                    if emit_json {
                        println!("=== Structured JSONL ===");
                        let run_id = format!("xeon-bench-{seconds}s-b{batch}");
                        for c in &report.cases {
                            println!("{}", c.to_jsonl(&run_id));
                        }
                    }
                    let mut total_errors: u64 = report.cases.iter().map(|c| c.integrity_errors).sum();

                    match run_multipeer_ark_bench(Duration::from_secs(seconds.min(3).max(1))) {
                        Ok(mp) => {
                            println!("=== Multi-Peer ARK Server TX Benchmark (32 clients × 4 × 256 B = 128 pkts/tick) ===");
                            println!("{}", format_markdown_table(&mp));
                            total_errors += mp.cases.iter().map(|c| c.integrity_errors).sum::<u64>();
                        }
                        Err(e) => {
                            eprintln!("Multi-peer bench failed: {e}");
                            return ExitCode::FAILURE;
                        }
                    }

                    if total_errors > 0 {
                        eprintln!("BENCH INTEGRITY ERRORS: {total_errors}");
                        return ExitCode::FAILURE;
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("Benchmark failed: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        _ => {
            usage();
            ExitCode::FAILURE
        }
    }
}
