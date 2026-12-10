# Bare-Metal Linux UDP Fast-Path Benchmark (`io_uring` + `recvmmsg`/`sendmmsg` + `UDP_SEGMENT` GSO / `UDP_GRO`)

Measured on Jon's bare-metal Xeon E3-1270 v6 (`147.135.6.166`, `dev-box`, 22 ms Detroit ping) on **2026-12-09** using standalone crate [`crates/ark-net-fast`](../crates/ark-net-fast/Cargo.toml) over ephemeral loopback ports (`127.0.0.1:0`, zero interference with any live ASE/ASA server).

**One-line summary:** Combining **`io_uring` (`SINGLE_ISSUER | DEFER_TASKRUN`, fixed files + fixed buffers) with `UDP_SEGMENT` (GSO) + `UDP_GRO`** hits **`8.97–9.56 Mpps`** on `64 B` (**`35.2–37.5×`** vs baseline `recvfrom`/`sendto`), **`7.51 Mpps`** on `256 B` (**`29.7×`**), **`3.89 Mpps` / `4,450 MB/s` (`35.6 Gbps` on 1 core, `3.8×` from raw RAM `memcpy` floor)** on `1,200 B` (**`16.0×`**), and **`1.35 Mpps` (`4.18×` vs baseline, `128×` fewer syscalls)** on a realistic **32-player multi-peer ARK dedicated server tick** (`0` corrupt/reordered/dropped bytes).

---

## 1. Bare-Metal Host & Kernel Capability Probe (`147.135.6.166`)

Read-only runtime probe via `ark-net-bench probe` + kernel headers verification:

| Property | Measured Value on `147.135.6.166` |
| :--- | :--- |
| Kernel | `Linux 6.8.0-151-generic #151-Ubuntu SMP PREEMPT_DYNAMIC x86_64` |
| CPU | `Intel(R) Xeon(R) CPU E3-1270 v6 @ 3.80GHz` (4c / 8t, 4.20 GHz boost, AVX2, BMI2, ERMS) |
| Active CPU Mitigations | `Meltdown=PTI`, `Spectre v2=IBRS/IBPB/STIBP`, `Retbleed=IBRS`, `MDS/MMIO=VERW`, `VMSCAPE=IBPB` |
| NIC / Loopback Offloads | `eno1`: `1000 Mb/s` Full Duplex, GSO/GRO/`tx-udp-segmentation: on`; `lo`: MTU `65536`, GSO/GRO/`tx-udp-segmentation: on` |
| Socket Buffer Limits | `net.core.rmem_max = 212,992 B` (`425,984 B` kernel-doubled), `net.core.wmem_max = 212,992 B`, `ulimit -l = 8,190,612 KiB` |
| `io_uring` Status | `kernel.io_uring_disabled = 0`, `features = 0x3fff` (`SINGLE_MMAP`, `NODROP`, `SUBMIT_STABLE`, `FAST_POLL`, `SQPOLL_NONFIXED`, `NATIVE_WORKERS`, `CQE_SKIP`, `REG_REG_RING`) |
| `io_uring` Setup Modes | `DEFAULT = OK`, `SINGLE_ISSUER \| DEFER_TASKRUN = OK`, `COOP_TASKRUN \| SINGLE_ISSUER = OK`, unprivileged `SQPOLL = OK` |
| `io_uring` Socket Ops (`PROBE`) | `RECVMSG = 1`, `SENDMSG = 1`, `RECV = 1`, `SEND = 1`, `SEND_ZC = 1`, `SENDMSG_ZC = 1` |
| UDP Fast-Path Options | `recvmmsg`/`sendmmsg = OK`, `UDP_SEGMENT` (GSO, opt 103) = `OK`, `UDP_GRO` (opt 104) = `OK`, `SO_REUSEPORT` (opt 15) = `OK` |

---

## 2. Physical & Kernel-Stack Floor Analysis (`$speed`)

Measured directly on `147.135.6.166` before running the transport matrix:

| Hardware / Kernel Probe | Measured Value | Implication |
| :--- | ---: | :--- |
| Null syscall boundary (`syscall(SYS_gettid)`) | **`496.4 ns`** | PTI + IBRS + VERW on Kaby Lake makes every `recvfrom`/`sendto` pair cost **`~993 ns`** (`~993 µs / 1,000 pkts`) before touching the UDP stack. |
| Single-core streaming `memcpy` (4 MiB × 64) | **`36.50 GB/s`** | Theoretical 2-copy loopback bandwidth floor: `172.2 Mpps` (`64 B`), `61.2 Mpps` (`256 B`), `14.7 Mpps` (`1,200 B`). |
| Physical NIC `eno1` line rate | **`1,000 Mbps`** | Wire floor: `1.49 Mpps` (`64 B`), `388 kpps` (`256 B`), `98.7 kpps` (`1,200 B`). |

### Why Per-Packet Syscall Batching Alone Only Gains `1.25–1.34×` (and Why GSO/GRO + `io_uring` Gains `16–37×`)

| Assumption in Stock UE4/UE5 `FSocketBSD` | Classification | Measured Cost on Xeon | Redesign That Removes It |
| :--- | :--- | :--- | :--- |
| 1 kernel syscall per UDP datagram (`recvfrom`/`sendto`) | **Choice** | `~993 µs / 1,000 pkts` (24% of baseline CPU) | Batch 64–128 datagrams per `recvmmsg`/`sendmmsg` or `io_uring_enter` (`31.25 -> 15.62 -> 0` syscalls/1k pkts). |
| 1 `sk_buff` alloc + IP route + netfilter/Docker hook + `udp_rcv` + free per datagram | **Choice** | `~2,930–3,130 µs / 1,000 pkts` (**76% of baseline CPU!**) | Coalesce same-peer datagrams with **`UDP_SEGMENT` (GSO)** + **`UDP_GRO`** (`54–64` packets per `sk_buff` on single flow; `4+` packets per player per tick on multi-peer server). |
| Separate TX syscall per destination peer when using GSO (`sendmsg`) | **Choice** | `250 syscalls / 1k pkts` on 32-player server (`+149 µs / 1k pkts`) | Submit all 32 peers' GSO `IORING_OP_SENDMSG` SQEs in **1 single `io_uring_enter`** (`7.81 syscalls / 1k pkts` -> **`4.18×`** vs baseline). |
| Heap allocations & `fget`/`fput` refcounts per packet | **Choice** | Allocator lock + atomic refcount traffic | Pre-allocated 4 KiB-aligned `PacketSlab` (`IORING_REGISTER_BUFFERS`) + `IORING_REGISTER_FILES` (`IOSQE_FIXED_FILE`). |
| Copying payload bytes across user/kernel address space | **Law** (within standard Linux UDP sockets) | `~68 µs / 1k pkts` at `1,200 B` (`36.5 GB/s`) | `io_uring_fused_gso_defer` reaches **`3.8×` of the raw RAM `memcpy` floor** (`4,450 MB/s` = `35.6 Gbps` on 1 core). Breaking below `1×` requires AF_XDP / DPDK NIC bypass. |

---

## 3. Bare-Metal 5-Second Loopback Benchmark Results (`147.135.6.166`)

All runs executed for `5.00 s` per case on ephemeral `127.0.0.1:0` loopback sockets with deterministic FNV-1a payload verification (**`0` integrity errors, `0` dropped/corrupt/reordered packets across all 24 cases and >320M verified datagrams**). CPU time is measured via `CLOCK_THREAD_CPUTIME_ID` (`user + kernel` time on the worker thread).

### 3.1 Single-Flow Sustained Throughput & CPU Cost (`64 B`, `256 B`, `1,200 B`)

| Payload | Backend | Batch | Throughput (kpps) | Bandwidth (MB/s) | CPU (µs / 1k pkts) | Syscalls / 1k pkts | Speedup vs Baseline | Gap to Mem Floor |
| ---: | :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 64 B | `baseline_recvfrom_sendto` | 64 | 254.8 | 15.6 | 3,923.4 | 2,000.00 | 1.00× | 675.6× |
| 64 B | `batched_recvmmsg_sendmmsg` | 64 | 337.5 | 20.6 | 2,962.7 | 31.25 | 1.32× | 510.1× |
| 64 B | `io_uring_fixed` | 64 | 318.2 | 19.4 | 3,142.7 | 31.25 | 1.25× | 541.1× |
| 64 B | `io_uring_sqpoll`\* | 64 | 307.0 | 18.7 | 3,257.0 | 0.00 | 1.20× | 560.8× |
| 64 B | `io_uring_gso_gro` | 64 | 5,872.9 | 358.5 | 170.3 | 31.25 | 23.05× | 29.3× |
| 64 B | `batched_gso_gro` | 64 | 8,411.6 | 513.4 | 118.9 | 31.25 | 33.01× | 20.5× |
| 64 B | **`io_uring_fused_gso_defer`** | 64 | **8,970.6** | **547.5** | **111.5** | **15.62** | **35.20×** | **19.2×** |
| 64 B | **`io_uring_fused_gso_sqpoll`**\* | 64 | **9,559.7** | **583.5** | **104.6** | **0.00** | **37.51×** | **18.0×** |
| 256 B | `baseline_recvfrom_sendto` | 64 | 252.8 | 61.7 | 3,955.6 | 2,000.00 | 1.00× | 242.3× |
| 256 B | `batched_recvmmsg_sendmmsg` | 64 | 339.9 | 83.0 | 2,942.3 | 31.25 | 1.34× | 180.2× |
| 256 B | `io_uring_fixed` | 64 | 312.0 | 76.2 | 3,204.4 | 31.25 | 1.23× | 196.3× |
| 256 B | `io_uring_sqpoll`\* | 64 | 202.5 | 49.4 | 4,412.7 | 0.00 | 0.80× | 302.4× |
| 256 B | `io_uring_gso_gro` | 64 | 5,042.4 | 1,231.0 | 198.3 | 31.25 | 19.95× | 12.1× |
| 256 B | `batched_gso_gro` | 64 | 7,102.4 | 1,734.0 | 140.8 | 31.25 | 28.10× | 8.6× |
| 256 B | **`io_uring_fused_gso_defer`** | 64 | **7,508.2** | **1,833.1** | **133.2** | **15.62** | **29.70×** | **8.2×** |
| 256 B | `io_uring_fused_gso_sqpoll`\* | 64 | 7,309.8 | 1,784.6 | 136.8 | 0.00 | 28.92× | 8.4× |
| 1,200 B | `baseline_recvfrom_sendto` | 54 | 242.5 | 277.5 | 4,124.0 | 2,000.00 | 1.00× | 60.6× |
| 1,200 B | `batched_recvmmsg_sendmmsg` | 54 | 321.6 | 368.1 | 3,108.9 | 37.04 | 1.33× | 45.7× |
| 1,200 B | `io_uring_fixed` | 54 | 294.1 | 336.6 | 3,399.8 | 37.04 | 1.21× | 50.0× |
| 1,200 B | `io_uring_sqpoll`\* | 54 | 285.4 | 326.7 | 3,503.1 | 0.00 | 1.18× | 51.5× |
| 1,200 B | `io_uring_gso_gro` | 54 | 3,075.4 | 3,519.5 | 325.1 | 37.04 | 12.68× | 4.8× |
| 1,200 B | `batched_gso_gro` | 54 | 3,761.6 | 4,304.8 | 265.8 | 37.04 | 15.51× | 3.9× |
| 1,200 B | **`io_uring_fused_gso_defer`** | 54 | **3,888.8** | **4,450.4** | **257.1** | **18.52** | **16.04×** | **3.8×** |
| 1,200 B | `io_uring_fused_gso_sqpoll`\* | 54 | 3,784.6 | 4,331.1 | 264.2 | 0.00 | 15.61× | 3.9× |

*\*Honest CPU note on `SQPOLL`*: `SQPOLL` spins a dedicated kernel thread (`iou-sqp-*`) on a second core, so `0.00` app syscalls trades a second core's CPU for lower app-thread latency. For dense 6-map + ASA co-hosting on a 4c/8t Xeon, **`io_uring` `SINGLE_ISSUER | DEFER_TASKRUN` + `UDP_SEGMENT`/`UDP_GRO`** is strictly superior: zero extra background polling cores, faster at `256 B` and `1,200 B`, and **`35.2×` / `29.7×` / `16.0×`** faster than baseline!

### 3.2 Realistic Multi-Peer ARK Dedicated Server TX Tick (`32` Distinct Clients × `4` × `256 B` = `128` Pkts/Tick)

Models an active 32-player ARK server flushing 4 replication/movement datagrams per player per tick (128 packets across 32 distinct client UDP ports, peer-grouped for GSO):

| Payload | Backend | Batch | Server TX Throughput (kpps) | Bandwidth (MB/s) | Server TX CPU (µs / 1k pkts) | Syscalls / 1k pkts | Speedup vs Baseline |
| ---: | :--- | ---: | ---: | ---: | ---: | ---: | ---: |
| 256 B | `32peer_baseline_recvfrom_sendto` | 128 | 322.5 | 78.7 | 3,094.7 | 1,000.00 | 1.00× |
| 256 B | `32peer_io_uring_fixed` | 128 | 377.2 | 92.1 | 2,644.8 | 7.81 | 1.17× |
| 256 B | `32peer_batched_recvmmsg_sendmmsg` | 128 | 399.5 | 97.5 | 2,497.0 | 7.81 | 1.24× |
| 256 B | `32peer_batched_gso_gro` | 128 | 1,122.2 | 274.0 | 885.0 | 250.00 | 3.48× |
| 256 B | **`32peer_io_uring_gso_gro`** | 128 | **1,348.5** | **329.2** | **735.7** | **7.81** | **4.18×** |

**Key takeaway:** On a real 32-player ARK tick, **`io_uring_gso_gro` wins cleanly (`4.18×` faster, `735.7` vs `3,094.7 µs / 1k pkts`, `128×` fewer syscalls)** because it submits **all 32 players' GSO bursts in ONE single `io_uring_enter` syscall** (`7.81` syscalls/1k pkts vs `250.0` for per-peer `sendmsg` GSO and `1,000.0` for UE4 `sendto`). At 100 players @ 120 Hz (e.g. `40,000 pkts/s` outbound), TX CPU drops from **`123.8 ms/s` (`12.4%` core)** to **`29.4 ms/s` (`2.9%` core)**!

---

## 4. Exact Hook Integration Plan for `libarkfix.so`, `arkswarm`, & WebTransport Relay

`crates/ark-net-fast` exports both native Rust APIs and a zero-dependency C-ABI (`src/cabi.rs`) designed to plug directly into `crates/arkfix` without changing a single byte of UE4's on-the-wire UDP protocol:

### 4.1 `libarkfix.so` (`ShooterGameServer` `LD_PRELOAD` Interposition)

`crates/arkfix/src/handover.rs` already interposes `bind`, `listen`, `getsockname`, and `close` via `dlsym(RTLD_NEXT, ...)` and tracks bound game socket fds in `BOUND_FDS`. Extending `libarkfix.so` with `ark-net-fast` takes three surgical hooks gated behind a new `arkfix_mask` bit (`BIT_NETFAST`):

1. **Socket Attach (in `handover.rs::bind` / `close`):**
   - When `ShooterGameServer` binds the game UDP port (`7777`–`7795`, `SOCK_DGRAM`), attach an `ArkNetEngine` (`TransportKind::IoUringGsoGro`, `max_batch = 128`, `max_packet_size = 2048`) to that `fd` in a small lock-free `[AtomicPtr<ArkNetEngine>; 16]` table indexed by tracked `fd`.
   - Enable `UDP_GRO` on the bound game fd via `setsockopt(fd, IPPROTO_UDP, UDP_GRO, 1)` (harmless when clients don't send coalesced frames; coalesces consecutive same-client datagrams automatically on receive!).
   - Clean up the engine entry in `close()` before forwarding to `real_close(fd)` (preserving zero-leak hot-swap and `SIGUSR2` standby handover semantics).
2. **Inbound Prefetch (`recvfrom` interposition -> `ark_net_rx_pop_one`):**
   - `UIpNetDriver::TickDispatch` calls `FSocketBSD::RecvFrom` -> `libc::recvfrom` in a tight `while (HasPendingData)` loop at the start of every tick.
   - If `fd` is tracked: call `ark_net_rx_pop_one(engine, buf, len, &mut peer)`.
     - On ring miss: drains up to `128` datagrams in **1 `io_uring_enter` / `recvmmsg` call** (`UDP_GRO`-aware) into the pre-allocated `PacketSlab`.
     - On ring hit (next `127` calls): **0 syscalls**, direct L1 copy into `ShooterGameServer`'s stack buffer + `sockaddr_in` writeback; returns `-1` (`errno = EAGAIN`) once drained.
3. **Outbound Peer-Grouped GSO Batch (`sendto` interposition -> `ark_net_tx_push_one` + `UNetDriver::TickFlush` -> `ark_net_flush_tx`):**
   - `UIpNetDriver::LowLevelSend` calls `FSocketBSD::SendTo` -> `libc::sendto` for each replication/RPC/ack packet.
   - If `fd` is tracked: enqueue into `ArkNetEngine`'s TX slab via `ark_net_tx_push_one(engine, dst_peer, buf, len)` (returning `len` immediately; auto-flushing if watermark `128` is hit).
   - At the end of `UNetDriver::TickFlush` (already hooked/observable from `libarkfix.so`'s tick path): sort queued TX slots by `(peer, len desc)` in-place (for `<= 128` items, an inline insertion sort takes `<1 µs`) so all packets targeting the same player within the tick become contiguous, then call `ark_net_flush_tx(engine)` — issuing **1 single `io_uring_enter`** with per-player `UDP_SEGMENT` GSO bursts (`4.18×` faster on 32 players, zero added latency beyond the current tick!).
   - **Safety rail:** Non-game sockets (RCON TCP, Steam query port if excluded, `vigild` loopback) pass straight through to `dlsym(RTLD_NEXT, "recvfrom" / "sendto")`.

### 4.2 `arkswarm` & Future WebTransport-to-UDP Relay

- **`arkswarm` (`crates/arkswarm`):** Replace per-bot `std::net::UdpSocket::send_to`/`recv_from` loops with `ark_net_fast::create_transport(TransportKind::IoUringGsoGro, cfg)` + reusable `PacketBatch` slabs so 100–500 simulated bots run from 1 thread at `<1%` CPU.
- **WebTransport-to-UDP Relay (thin/browser clients):** Use `ArkWireHeader` (`src/framing.rs`, `16 B` header with `ArkDatagramFlags::WEBTRANSPORT_RELAY` + `flow_id` + `seq`) over `IoUringGsoGro` / `FusedIoUringPair` to mux dozens of browser clients over a single `io_uring` loop (`>3.5 Mpps` / `4+ GB/s` capacity per core on `147.135.6.166`, completely saturating the 1 Gbps `eno1` NIC at `<3%` of one core!).

---

## 5. Verification & Reproducibility

```bash
# 1. Portable unit tests & C-ABI parity checks (Windows or Linux, 0 warnings)
cargo test --manifest-path crates/ark-net-fast/Cargo.toml

# 2. Full Linux release tests + kernel probe + 3,872-packet parity verification + 5s Xeon benchmark
cargo test --release --manifest-path crates/ark-net-fast/Cargo.toml
cargo build --release --manifest-path crates/ark-net-fast/Cargo.toml --bin ark-net-bench
./crates/ark-net-fast/target/release/ark-net-bench probe
./crates/ark-net-fast/target/release/ark-net-bench verify
./crates/ark-net-fast/target/release/ark-net-bench bench --seconds 5 --batch 64 --json
```

**Recorded verification on `147.135.6.166` (2026-12-09):**
- `cargo test --release`: **`7/7` passed, `0` failed, `0` warnings** (`5.47 s` compile, `0.38 s` test run).
- `ark-net-bench verify`: **`3,872/3,872` loopback datagrams verified (`0` corrupt, `0` reordered, `0` dropped)** across single-peer, multi-peer (16 clients), and fused `io_uring` GSO/GRO modes.
- Cleanup verified: `/tmp/ark-net-fast-bench` removed, `0` stray processes, all 6 live ASE maps (`PIDs 28336–28351`), `vigild` (`28486`), `stage-theisland` (`327769`), and ASA `:7877` (`251263`) untouched.
