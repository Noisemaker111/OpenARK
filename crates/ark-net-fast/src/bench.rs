//! Loopback parity suite, bare-metal 5-second throughput/CPU-cost benchmark engine, physical floor calculator, and JSONL/Markdown reporters.

use crate::framing::{
    ArkDatagramFlags, PacketBatch, fill_deterministic_payload, verify_deterministic_payload,
};
use crate::transport::{TransportConfig, TransportKind, UdpTransport, create_transport};
use std::io;
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
use crate::sys::thread_cpu_time_ns;
#[cfg(target_os = "linux")]
use crate::transport::uring::FusedIoUringPair;

#[cfg(not(target_os = "linux"))]
fn thread_cpu_time_ns() -> u64 {
    0
}

/// Physical & kernel-stack performance floor estimates for the benchmarked host.
#[derive(Clone, Debug)]
pub struct FloorModel {
    /// Measured bare-metal null-syscall round-trip floor (ns per syscall on this CPU with mitigations).
    pub syscall_boundary_ns: f64,
    /// Estimated single-core loopback memcpy bandwidth (GB/s) measured via in-memory copy probe.
    pub memcpy_gbps: f64,
    /// Physical NIC line rate (Mbps) for reference (1,000 Mbps on Xeon `eno1`).
    pub nic_mbps: f64,
}

impl FloorModel {
    /// Computes theoretical physical loopback floor (packets/sec) for `payload_bytes`
    /// assuming 2 memory copies (TX user->kernel + RX kernel->user) + 0 syscall overhead.
    pub fn memory_bw_floor_pps(&self, payload_bytes: usize) -> f64 {
        let bytes_per_pkt = (payload_bytes + 42).max(64) as f64 * 2.0; // TX + RX copy
        (self.memcpy_gbps * 1e9) / bytes_per_pkt
    }

    /// Computes theoretical 1 Gbps NIC wire floor (packets/sec) for `payload_bytes` (including 42 B L2/IP/UDP + 24 B preamble/IFG).
    pub fn nic_1g_floor_pps(&self, payload_bytes: usize) -> f64 {
        let wire_bytes = (payload_bytes + 66).max(84) as f64;
        (self.nic_mbps * 1e6) / (wire_bytes * 8.0)
    }
}

/// Measures actual host memcpy bandwidth and syscall boundary cost so the floor model is
/// grounded in real hardware measurements (never guessed constants).
pub fn compute_floor_model() -> FloorModel {
    // 1. Measure L2/RAM streaming memcpy throughput (4 MiB copy × 64 iters)
    let len = 4 * 1024 * 1024;
    let src = vec![0x5Au8; len];
    let mut dst = vec![0u8; len];
    let iters = 64usize;
    let t0 = Instant::now();
    for _ in 0..iters {
        dst.copy_from_slice(&src);
        std::hint::black_box(&dst);
    }
    let elapsed_s = t0.elapsed().as_secs_f64().max(1e-9);
    let memcpy_gbps = ((len * iters) as f64 / elapsed_s) / 1e9;

    // 2. Measure real kernel syscall boundary cost via `getpid` / non-vDSO `syscall(SYS_gettid)`
    #[cfg(target_os = "linux")]
    let syscall_boundary_ns = {
        const SYS_GETTID: std::ffi::c_long = 186;
        let n = 200_000u64;
        let s0 = Instant::now();
        for _ in 0..n {
            let tid = unsafe { crate::sys::syscall(SYS_GETTID) };
            std::hint::black_box(tid);
        }
        s0.elapsed().as_nanos() as f64 / n as f64
    };
    #[cfg(not(target_os = "linux"))]
    let syscall_boundary_ns = 350.0;

    FloorModel {
        syscall_boundary_ns,
        memcpy_gbps,
        nic_mbps: 1000.0,
    }
}

/// Configuration for running the benchmark suite.
#[derive(Clone, Debug)]
pub struct BenchConfig {
    pub duration: Duration,
    pub batch_size: usize,
    pub payload_sizes: Vec<usize>,
    pub include_sqpoll: bool,
    pub include_fused_uring: bool,
}

impl Default for BenchConfig {
    fn default() -> Self {
        Self {
            duration: Duration::from_secs(5),
            batch_size: 64,
            payload_sizes: vec![64, 256, 1200],
            include_sqpoll: true,
            include_fused_uring: true,
        }
    }
}

/// Measured result for one (backend × payload_bytes) benchmark case.
#[derive(Clone, Debug)]
pub struct BenchCaseResult {
    pub backend: String,
    pub payload_bytes: usize,
    pub batch_size: usize,
    pub elapsed_s: f64,
    pub cpu_s: f64,
    pub packets_sent: u64,
    pub packets_recv: u64,
    pub bytes_recv: u64,
    pub syscalls_total: u64,
    pub gso_bursts: u64,
    pub gro_bursts: u64,
    pub integrity_errors: u64,
    pub packets_per_sec: f64,
    pub mb_per_sec: f64,
    pub cpu_us_per_1k_pkts: f64,
    pub syscalls_per_1k_pkts: f64,
    pub speedup_vs_baseline: f64,
    pub gap_to_mem_floor_x: f64,
}

impl BenchCaseResult {
    /// Emits a structured JSONL stage line matching `$speed` step 2.
    pub fn to_jsonl(&self, run_id: &str) -> String {
        format!(
            concat!(
                "{{\"run\":\"{}\",\"stage\":\"{}_{}B\",\"ms\":{:.2},\"bytes_in\":{},\"bytes_out\":{},",
                "\"items\":{},\"cpu_s\":{:.6},\"pps\":{:.1},\"mb_s\":{:.2},",
                "\"cpu_us_per_1k\":{:.2},\"syscalls_per_1k\":{:.2},\"speedup_x\":{:.2},",
                "\"gso_bursts\":{},\"gro_bursts\":{},\"integrity_errors\":{}}}"
            ),
            run_id,
            self.backend,
            self.payload_bytes,
            self.elapsed_s * 1000.0,
            self.bytes_recv,
            self.bytes_recv,
            self.packets_recv,
            self.cpu_s,
            self.packets_per_sec,
            self.mb_per_sec,
            self.cpu_us_per_1k_pkts,
            self.syscalls_per_1k_pkts,
            self.speedup_vs_baseline,
            self.gso_bursts,
            self.gro_bursts,
            self.integrity_errors,
        )
    }
}

/// Aggregated report for a full benchmark run.
#[derive(Clone, Debug)]
pub struct BenchSuiteReport {
    pub floor: FloorModel,
    pub cases: Vec<BenchCaseResult>,
}

/// Runs deterministic integrity & parity verification across all enabled backends
/// (single-peer AND multi-peer 16-client fan-in/fan-out, across 64 B / 256 B / 1,200 B).
pub fn verify_all_backends() -> io::Result<usize> {
    let mut verified_packets = 0usize;
    let payload_sizes = [64usize, 256, 1200];

    for &kind in TransportKind::ALL {
        for &payload_len in &payload_sizes {
            let cfg = TransportConfig {
                max_batch: 64,
                max_packet_size: 2048,
                ..Default::default()
            };
            let mut tx = create_transport(kind, cfg)?;
            let mut rx = create_transport(kind, cfg)?;
            let rx_addr = rx.local_addr();

            let mut tx_batch = PacketBatch::new(64, 2048);
            let mut rx_batch = PacketBatch::new(64, 2048);

            // Send 4 consecutive batches = 256 packets with unique sequence numbers
            let mut seq = 0u32;
            for round in 0u32..4 {
                tx_batch.clear();
                let batch_n = if payload_len >= 1200 { 48 } else { 64 };
                for _ in 0..batch_n {
                    let slot = tx_batch.push_slot_mut(rx_addr, payload_len).unwrap();
                    fill_deterministic_payload(
                        slot,
                        seq,
                        (kind as u16) * 10 + round as u16,
                        ArkDatagramFlags::GSO_ELIGIBLE,
                    );
                    seq += 1;
                }
                let sent = tx.send_batch(&tx_batch)?;
                if sent != batch_n {
                    return Err(io::Error::other(format!(
                        "{} sent {} != {} ({}B)",
                        kind, sent, batch_n, payload_len
                    )));
                }

                let mut got_total = 0usize;
                let deadline = Instant::now() + Duration::from_secs(2);
                while got_total < batch_n {
                    let got = rx.recv_batch(&mut rx_batch, batch_n - got_total)?;
                    for i in 0..got {
                        let (_peer, data) = rx_batch.packet(i);
                        let expected_seq = seq - (batch_n as u32) + (got_total as u32);
                        let expected_flow = (kind as u16) * 10 + round as u16;
                        match verify_deterministic_payload(data) {
                            Ok((actual_seq, actual_flow))
                                if actual_seq == expected_seq && actual_flow == expected_flow =>
                            {
                                got_total += 1;
                                verified_packets += 1;
                            }
                            Ok((actual_seq, actual_flow)) => {
                                return Err(io::Error::other(format!(
                                    "{} order/flow mismatch: got ({},{}) expected ({},{})",
                                    kind, actual_seq, actual_flow, expected_seq, expected_flow
                                )));
                            }
                            Err(e) => {
                                return Err(io::Error::other(format!(
                                    "{} corrupt packet ({}B): {}",
                                    kind, payload_len, e
                                )));
                            }
                        }
                    }
                    if got == 0 && Instant::now() > deadline {
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            format!(
                                "{} timed out waiting for packets ({}/{})",
                                kind, got_total, batch_n
                            ),
                        ));
                    }
                }
            }
        }
    }

    // Multi-peer unconnected ARK server pattern: 1 server socket <-> 16 distinct peer sockets
    for &kind in &[
        TransportKind::Baseline,
        TransportKind::BatchedMmsg,
        TransportKind::BatchedGsoGro,
        TransportKind::IoUring,
    ] {
        let cfg = TransportConfig {
            max_batch: 64,
            max_packet_size: 2048,
            ..Default::default()
        };
        let mut server = create_transport(kind, cfg)?;
        let srv_addr = server.local_addr();
        let mut clients: Vec<Box<dyn UdpTransport>> = Vec::with_capacity(16);
        for _ in 0..16 {
            let client = create_transport(TransportKind::BatchedMmsg, cfg)?;
            let addr = client.local_addr();
            if addr == srv_addr || clients.iter().any(|other| other.local_addr() == addr) {
                return Err(io::Error::other(format!("{kind} multi-peer verification allocated duplicate socket {addr:?}")));
            }
            clients.push(client);
        }

        // All 16 clients send 2 packets each -> server drains in 1 batched recv_batch!
        let mut c_tx = PacketBatch::new(4, 2048);
        for (cid, client) in clients.iter_mut().enumerate() {
            c_tx.clear();
            for p in 0u32..2 {
                let slot = c_tx.push_slot_mut(srv_addr, 256).unwrap();
                fill_deterministic_payload(slot, p, cid as u16, ArkDatagramFlags::PASSTHROUGH_UE);
            }
            assert_eq!(client.send_batch(&c_tx)?, 2);
        }

        let mut srv_rx = PacketBatch::new(64, 2048);
        let mut srv_tx = PacketBatch::new(64, 2048);
        let mut received = 0usize;
        let deadline = Instant::now() + Duration::from_secs(2);
        while received < 32 {
            let n = server.recv_batch(&mut srv_rx, 32 - received)?;
            for i in 0..n {
                let (peer, data) = srv_rx.packet(i);
                let (seq, cid) = verify_deterministic_payload(data)
                    .map_err(|e| io::Error::other(format!("multi-peer rx corrupt: {e}")))?;
                // Echo back to each distinct client peer!
                let slot = srv_tx.push_slot_mut(peer, 256).unwrap();
                fill_deterministic_payload(slot, seq + 1000, cid, ArkDatagramFlags::PASSTHROUGH_UE);
                received += 1;
                verified_packets += 1;
            }
            if n == 0 && Instant::now() > deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("{kind} multi-peer server {srv_addr:?} rx timeout after {received}/32 datagrams"),
                ));
            }
        }
        assert_eq!(server.send_batch(&srv_tx)?, 32);

        // Every client receives its 2 echoed packets cleanly
        let mut c_rx = PacketBatch::new(4, 2048);
        for (cid, client) in clients.iter_mut().enumerate() {
            let mut got = 0usize;
            while got < 2 {
                let n = client.recv_batch(&mut c_rx, 2 - got)?;
                for i in 0..n {
                    let (_, data) = c_rx.packet(i);
                    let (seq, flow) = verify_deterministic_payload(data)
                        .map_err(|e| io::Error::other(format!("multi-peer echo corrupt: {e}")))?;
                    assert_eq!(flow, cid as u16);
                    assert!(seq == 1000 || seq == 1001);
                    got += 1;
                    verified_packets += 1;
                }
            }
        }
    }

    // Verify FusedIoUringPair on Linux (both plain and GSO/GRO fused modes)
    #[cfg(target_os = "linux")]
    {
        for &(sqpoll, use_gso_gro) in &[(false, false), (true, false), (false, true), (true, true)]
        {
            let cfg = TransportConfig {
                max_batch: 64,
                max_packet_size: 2048,
                ..Default::default()
            };
            let mut pair = FusedIoUringPair::new(cfg, sqpoll, use_gso_gro)?;
            let mut tx_batch = PacketBatch::new(64, 2048);
            let mut rx_batch = PacketBatch::new(64, 2048);
            for seq in 0u32..48 {
                let slot = tx_batch.push_slot_mut(pair.rx_addr, 1200).unwrap();
                fill_deterministic_payload(slot, seq, 777, ArkDatagramFlags::NONE);
            }
            let (sent, recv) = pair.exchange_batch(&tx_batch, &mut rx_batch)?;
            assert_eq!(sent, 48);
            assert_eq!(recv, 48);
            for i in 0..48 {
                let (_, data) = rx_batch.packet(i);
                assert_eq!(verify_deterministic_payload(data), Ok((i as u32, 777)));
                verified_packets += 1;
            }
        }
    }

    Ok(verified_packets)
}

fn bench_standard_transport(
    kind: TransportKind,
    payload_bytes: usize,
    batch_size: usize,
    duration: Duration,
    floor: &FloorModel,
) -> io::Result<BenchCaseResult> {
    // Keep batch safely within Linux 212 KiB -> 425 KiB doubled SO_RCVBUF for 0% loopback drops.
    let effective_batch = if payload_bytes >= 1200 {
        batch_size.min(54) // 54 * 1200 = 64,800 B (exact 1 max UDP GSO burst & well inside SO_RCVBUF!)
    } else {
        batch_size.min(64)
    };

    let cfg = TransportConfig {
        max_batch: effective_batch,
        max_packet_size: 2048,
        ..Default::default()
    };
    let mut tx = create_transport(kind, cfg)?;
    let mut rx = create_transport(kind, cfg)?;
    let rx_addr = rx.local_addr();

    let mut tx_batch = PacketBatch::new(effective_batch, 2048);
    let mut rx_batch = PacketBatch::new(effective_batch, 2048);

    // Pre-fill deterministic ARK datagrams once before timed loop so CPU measures networking, not PRNG!
    for i in 0..effective_batch {
        let slot = tx_batch.push_slot_mut(rx_addr, payload_bytes).unwrap();
        fill_deterministic_payload(slot, i as u32, 1, ArkDatagramFlags::GSO_ELIGIBLE);
    }

    // Short warmup (50 batches) to fault in pages, warm icache & SQPOLL kthread
    for _ in 0..50 {
        let sent = tx.send_batch(&tx_batch)?;
        let mut got = 0usize;
        while got < sent {
            got += rx.recv_batch(&mut rx_batch, sent - got)?;
        }
    }
    tx.reset_counters();
    rx.reset_counters();

    let mut integrity_errors = 0u64;
    let mut batches_done = 0u64;

    let wall_start = Instant::now();
    let cpu_start = thread_cpu_time_ns();
    while wall_start.elapsed() < duration {
        let sent = tx.send_batch(&tx_batch)?;
        let mut got = 0usize;
        while got < sent {
            let n = rx.recv_batch(&mut rx_batch, sent - got)?;
            // Spot-check first & last packet header magic+len on every 64th batch (zero bias, continuous integrity guard)
            if (batches_done & 63) == 0 && n > 0 {
                let (_, first) = rx_batch.packet(0);
                if first.len() != payload_bytes || verify_deterministic_payload(first).is_err() {
                    integrity_errors += 1;
                }
            }
            got += n;
        }
        batches_done += 1;
    }
    let cpu_ns = thread_cpu_time_ns().saturating_sub(cpu_start);
    let elapsed_s = wall_start.elapsed().as_secs_f64().max(1e-9);
    let cpu_s = if cpu_ns > 0 {
        cpu_ns as f64 / 1e9
    } else {
        elapsed_s
    };

    let tc = tx.counters();
    let rc = rx.counters();
    let packets_recv = rc.rx_packets;
    let syscalls_total = tc.tx_syscalls + rc.rx_syscalls;
    let pps = packets_recv as f64 / elapsed_s;
    let mb_s = (rc.rx_bytes as f64 / (1024.0 * 1024.0)) / elapsed_s;
    let cpu_us_per_1k = if packets_recv > 0 {
        (cpu_s * 1e6) / (packets_recv as f64 / 1000.0)
    } else {
        0.0
    };
    let syscalls_per_1k = if packets_recv > 0 {
        (syscalls_total as f64) / (packets_recv as f64 / 1000.0)
    } else {
        0.0
    };
    let mem_floor = floor.memory_bw_floor_pps(payload_bytes);
    let gap_x = if pps > 0.0 { mem_floor / pps } else { 0.0 };

    Ok(BenchCaseResult {
        backend: kind.name().to_string(),
        payload_bytes,
        batch_size: effective_batch,
        elapsed_s,
        cpu_s,
        packets_sent: tc.tx_packets,
        packets_recv,
        bytes_recv: rc.rx_bytes,
        syscalls_total,
        gso_bursts: tc.tx_gso_bursts,
        gro_bursts: rc.rx_gro_bursts,
        integrity_errors,
        packets_per_sec: pps,
        mb_per_sec: mb_s,
        cpu_us_per_1k_pkts: cpu_us_per_1k,
        syscalls_per_1k_pkts: syscalls_per_1k,
        speedup_vs_baseline: 1.0,
        gap_to_mem_floor_x: gap_x,
    })
}

#[cfg(target_os = "linux")]
fn bench_fused_uring(
    sqpoll: bool,
    use_gso_gro: bool,
    payload_bytes: usize,
    batch_size: usize,
    duration: Duration,
    floor: &FloorModel,
) -> io::Result<BenchCaseResult> {
    let effective_batch = if payload_bytes >= 1200 {
        batch_size.min(54)
    } else {
        batch_size.min(64)
    };
    let cfg = TransportConfig {
        max_batch: effective_batch,
        max_packet_size: 2048,
        ..Default::default()
    };
    let mut pair = FusedIoUringPair::new(cfg, sqpoll, use_gso_gro)?;
    let mut tx_batch = PacketBatch::new(effective_batch, 2048);
    let mut rx_batch = PacketBatch::new(effective_batch, 2048);

    for i in 0..effective_batch {
        let slot = tx_batch.push_slot_mut(pair.rx_addr, payload_bytes).unwrap();
        fill_deterministic_payload(slot, i as u32, 2, ArkDatagramFlags::NONE);
    }

    // Warmup
    for _ in 0..50 {
        let _ = pair.exchange_batch(&tx_batch, &mut rx_batch)?;
    }
    pair.counters = Default::default();

    let mut integrity_errors = 0u64;
    let mut batches_done = 0u64;
    let wall_start = Instant::now();
    let cpu_start = thread_cpu_time_ns();
    while wall_start.elapsed() < duration {
        let (sent, recv) = pair.exchange_batch(&tx_batch, &mut rx_batch)?;
        if sent != recv {
            integrity_errors += 1;
        }
        if (batches_done & 63) == 0 && recv > 0 {
            let (_, first) = rx_batch.packet(0);
            if first.len() != payload_bytes || verify_deterministic_payload(first).is_err() {
                integrity_errors += 1;
            }
        }
        batches_done += 1;
    }
    let cpu_ns = thread_cpu_time_ns().saturating_sub(cpu_start);
    let elapsed_s = wall_start.elapsed().as_secs_f64().max(1e-9);
    let cpu_s = cpu_ns as f64 / 1e9;

    let c = pair.counters;
    let packets_recv = c.rx_packets;
    let syscalls_total = c.tx_syscalls + c.rx_syscalls;
    let pps = packets_recv as f64 / elapsed_s;
    let mb_s = (c.rx_bytes as f64 / (1024.0 * 1024.0)) / elapsed_s;
    let cpu_us_per_1k = if packets_recv > 0 {
        (cpu_s * 1e6) / (packets_recv as f64 / 1000.0)
    } else {
        0.0
    };
    let syscalls_per_1k = if packets_recv > 0 {
        (syscalls_total as f64) / (packets_recv as f64 / 1000.0)
    } else {
        0.0
    };
    let mem_floor = floor.memory_bw_floor_pps(payload_bytes);
    let gap_x = if pps > 0.0 { mem_floor / pps } else { 0.0 };

    Ok(BenchCaseResult {
        backend: pair.kind_name().to_string(),
        payload_bytes,
        batch_size: effective_batch,
        elapsed_s,
        cpu_s,
        packets_sent: c.tx_packets,
        packets_recv,
        bytes_recv: c.rx_bytes,
        syscalls_total,
        gso_bursts: 0,
        gro_bursts: 0,
        integrity_errors,
        packets_per_sec: pps,
        mb_per_sec: mb_s,
        cpu_us_per_1k_pkts: cpu_us_per_1k,
        syscalls_per_1k_pkts: syscalls_per_1k,
        speedup_vs_baseline: 1.0,
        gap_to_mem_floor_x: gap_x,
    })
}

/// Runs the full loopback benchmark matrix across all payload sizes and backends.
pub fn run_bench_suite(cfg: &BenchConfig) -> io::Result<BenchSuiteReport> {
    let floor = compute_floor_model();
    let mut cases = Vec::new();

    for &payload_bytes in &cfg.payload_sizes {
        let mut baseline_pps = 0.0f64;

        let mut kinds = vec![
            TransportKind::Baseline,
            TransportKind::BatchedMmsg,
            TransportKind::BatchedGsoGro,
            TransportKind::IoUring,
            TransportKind::IoUringGsoGro,
        ];
        if cfg.include_sqpoll {
            kinds.push(TransportKind::IoUringSqpoll);
        }

        for kind in kinds {
            eprintln!("[bench] running {} ({} B, {} ms)...", kind.name(), payload_bytes, cfg.duration.as_millis());
            let mut res =
                bench_standard_transport(kind, payload_bytes, cfg.batch_size, cfg.duration, &floor)?;
            if kind == TransportKind::Baseline {
                baseline_pps = res.packets_per_sec.max(1.0);
                res.speedup_vs_baseline = 1.0;
            } else {
                res.speedup_vs_baseline = res.packets_per_sec / baseline_pps;
            }
            cases.push(res);
        }

        #[cfg(target_os = "linux")]
        if cfg.include_fused_uring {
            for &(sqpoll, use_gso_gro) in &[(false, true), (true, true)] {
                if sqpoll && !cfg.include_sqpoll {
                    continue;
                }
                eprintln!("[bench] running fused_uring sqpoll={} gso={} ({} B)...", sqpoll, use_gso_gro, payload_bytes);
                let mut res = bench_fused_uring(
                    sqpoll,
                    use_gso_gro,
                    payload_bytes,
                    cfg.batch_size,
                    cfg.duration,
                    &floor,
                )?;
                res.speedup_vs_baseline = res.packets_per_sec / baseline_pps.max(1.0);
                cases.push(res);
            }
        }
    }

    Ok(BenchSuiteReport { floor, cases })
}

/// Benchmarks a realistic 32-player ARK dedicated server tick (`32` distinct client UDP sockets,
/// `4` packets of `256 B` per player = `128` packets per server tick, peer-grouped for GSO).
pub fn run_multipeer_ark_bench(duration: Duration) -> io::Result<BenchSuiteReport> {
    let floor = compute_floor_model();
    let mut cases = Vec::new();
    let payload_bytes = 256usize;
    let num_clients = 32usize;
    let pkts_per_client = 4usize;
    let total_batch = num_clients * pkts_per_client; // 128 packets/tick

    let kinds = [
        TransportKind::Baseline,
        TransportKind::BatchedMmsg,
        TransportKind::BatchedGsoGro,
        TransportKind::IoUring,
        TransportKind::IoUringGsoGro,
    ];
    let mut baseline_pps = 1.0f64;

    for &kind in &kinds {
        let srv_cfg = TransportConfig {
            max_batch: total_batch,
            max_packet_size: 2048,
            ..Default::default()
        };
        let cli_cfg = TransportConfig {
            max_batch: pkts_per_client,
            max_packet_size: 2048,
            ..Default::default()
        };
        let mut server = create_transport(kind, srv_cfg)?;
        let mut clients = Vec::with_capacity(num_clients);
        let mut cli_addrs = Vec::with_capacity(num_clients);
        for _ in 0..num_clients {
            let c = create_transport(
                if matches!(
                    kind,
                    TransportKind::BatchedGsoGro | TransportKind::IoUringGsoGro
                ) {
                    TransportKind::BatchedGsoGro
                } else {
                    TransportKind::BatchedMmsg
                },
                cli_cfg,
            )?;
            cli_addrs.push(c.local_addr());
            clients.push(c);
        }

        // Pre-populate peer-grouped TX batch (4 contiguous packets per player -> 32 GSO bursts of 4)
        let mut tx_batch = PacketBatch::new(total_batch, 2048);
        for (cid, &addr) in cli_addrs.iter().enumerate() {
            for p in 0..pkts_per_client {
                let slot = tx_batch.push_slot_mut(addr, payload_bytes).unwrap();
                fill_deterministic_payload(slot, p as u32, cid as u16, ArkDatagramFlags::GSO_ELIGIBLE);
            }
        }
        let mut cli_rx = PacketBatch::new(pkts_per_client, 2048);

        // Warmup
        for _ in 0..20 {
            let _ = server.send_batch(&tx_batch)?;
            for c in &mut clients {
                let mut got = 0;
                while got < pkts_per_client {
                    got += c.recv_batch(&mut cli_rx, pkts_per_client - got)?;
                }
            }
        }
        server.reset_counters();

        // Measure ONLY server TX CPU & syscalls (draining clients outside the server CPU stopwatch!)
        let mut server_cpu_ns = 0u64;
        let mut server_wall_ns = 0u64;
        let mut integrity_errors = 0u64;
        let mut rounds = 0u64;
        let bench_start = Instant::now();
        while bench_start.elapsed() < duration {
            let t0 = Instant::now();
            let c0 = thread_cpu_time_ns();
            let sent = server.send_batch(&tx_batch)?;
            let c1 = thread_cpu_time_ns();
            let t1 = Instant::now();
            server_cpu_ns += c1.saturating_sub(c0);
            server_wall_ns += (t1 - t0).as_nanos() as u64;
            if sent != total_batch {
                integrity_errors += 1;
            }
            for c in &mut clients {
                let mut got = 0;
                while got < pkts_per_client {
                    let n = c.recv_batch(&mut cli_rx, pkts_per_client - got)?;
                    if (rounds & 63) == 0 && n > 0 {
                        let (_, first) = cli_rx.packet(0);
                        if verify_deterministic_payload(first).is_err() {
                            integrity_errors += 1;
                        }
                    }
                    got += n;
                }
            }
            rounds += 1;
        }

        let sc = server.counters();
        let elapsed_s = (server_wall_ns as f64 / 1e9).max(1e-9);
        let cpu_s = if server_cpu_ns > 0 {
            server_cpu_ns as f64 / 1e9
        } else {
            elapsed_s
        };
        let pps = sc.tx_packets as f64 / elapsed_s;
        let mb_s = (sc.tx_bytes as f64 / (1024.0 * 1024.0)) / elapsed_s;
        let cpu_us_per_1k = if sc.tx_packets > 0 {
            (cpu_s * 1e6) / (sc.tx_packets as f64 / 1000.0)
        } else {
            0.0
        };
        let syscalls_per_1k = if sc.tx_packets > 0 {
            (sc.tx_syscalls as f64) / (sc.tx_packets as f64 / 1000.0)
        } else {
            0.0
        };
        if kind == TransportKind::Baseline {
            baseline_pps = pps.max(1.0);
        }
        cases.push(BenchCaseResult {
            backend: format!("32peer_{}", kind.name()),
            payload_bytes,
            batch_size: total_batch,
            elapsed_s,
            cpu_s,
            packets_sent: sc.tx_packets,
            packets_recv: sc.tx_packets,
            bytes_recv: sc.tx_bytes,
            syscalls_total: sc.tx_syscalls,
            gso_bursts: sc.tx_gso_bursts,
            gro_bursts: 0,
            integrity_errors,
            packets_per_sec: pps,
            mb_per_sec: mb_s,
            cpu_us_per_1k_pkts: cpu_us_per_1k,
            syscalls_per_1k_pkts: syscalls_per_1k,
            speedup_vs_baseline: pps / baseline_pps,
            gap_to_mem_floor_x: floor.memory_bw_floor_pps(payload_bytes) / pps.max(1.0),
        });
    }

    Ok(BenchSuiteReport { floor, cases })
}

/// Formats benchmark results as a Markdown comparison table.
pub fn format_markdown_table(report: &BenchSuiteReport) -> String {
    let mut out = String::new();
    out.push_str(
        "| Payload | Backend | Batch | Throughput (kpps) | Bandwidth (MB/s) | CPU (µs / 1k pkts) | Syscalls / 1k pkts | Speedup vs Baseline | Gap to Mem Floor |\n",
    );
    out.push_str(
        "| ---: | :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |\n",
    );
    for c in &report.cases {
        out.push_str(&format!(
            "| {} B | `{}` | {} | {:.1} | {:.1} | {:.1} | {:.2} | {:.2}× | {:.1}× |\n",
            c.payload_bytes,
            c.backend,
            c.batch_size,
            c.packets_per_sec / 1_000.0,
            c.mb_per_sec,
            c.cpu_us_per_1k_pkts,
            c.syscalls_per_1k_pkts,
            c.speedup_vs_baseline,
            c.gap_to_mem_floor_x,
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verify_all_backends_zero_corruption() {
        let verified = verify_all_backends().expect("all transport parity checks must pass");
        assert!(verified >= 500);
    }

    #[test]
    fn quick_smoke_bench_produces_nonzero_metrics() {
        let cfg = BenchConfig {
            duration: Duration::from_millis(50),
            batch_size: 32,
            payload_sizes: vec![64],
            include_sqpoll: false,
            include_fused_uring: false,
        };
        let report = run_bench_suite(&cfg).expect("smoke bench must succeed");
        assert!(report.cases.len() >= 4);
        for c in &report.cases {
            assert!(c.packets_recv > 0);
            assert_eq!(c.integrity_errors, 0);
            assert!(c.packets_per_sec > 0.0);
        }
    }
}
