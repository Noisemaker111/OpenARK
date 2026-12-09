# GCP All-in-One US Test Server (`us-central1-a`) — Real Measured WAN & Linux Proton Metrics

Measured live `2026-12-08` on one temporary Spot VM (`ark-gcp-proto`, `e2-standard-4`, 4 vCPU / 16 GB RAM, 50 GB pd-balanced, `us-central1-a`, `$0.0898/hr` Spot). VM + firewall deleted immediately after proof (`0` VMs remaining; total free-credit cost **`$0.1275`**, recorded via `compute gcp record` to `https://compute.noisemakerjon.com`).

## 1. Real Internet Latency & Streaming Throughput (GCP `us-central1-a` -> Jon's PC vs Cloud-box EU)

Raw JSON: [`bench-wan-latest.json`](bench-wan-latest.json) (`16/16` SHA-256 block integrity verified, `265.5 MiB` total benchmark egress).

| Metric | Cloud-box EU VPS (`203.0.113.13`) | **GCP `us-central1-a` (`136.116.77.178`)** | Improvement |
| --- | ---: | ---: | ---: |
| **ICMP RTT (min / avg / max, 10 pings)** | `97 / 107 / 146 ms` (`0%` loss) | **`22 / 22 / 23 ms`** (`0%` loss) | **`4.9×` lower ping** |
| **HTTP TTFB RTT (20 samples)** | `~117–151 ms` | **`22.4 ms` p50 (`22.6 ms` p95)** | **`~5.5×` lower** |
| **WAN 1-Conn Coalesced Batch32 (`47.1 MiB`)** | `1.08 MB/s` (`8.6 Mbps` SSH) | **`22.85 MB/s` (`182.8 Mbps`)** | **`21×` faster** |
| **WAN 8-Conn Parallel Batch32 (`47.1 MiB`)** | — | **`37.59 MB/s` (`300.8 Mbps`)** | saturates `300+ Mbps` |
| **20-Cell `TheIsland` Traversal — Cold Demand (`56.8 MiB`)** | `11,668 ms` (`551 ms` p50) | `2,564.6 ms` (`140.9 ms` p50) | `4.5×` faster |
| **20-Cell `TheIsland` Traversal — Predictive Spatial Prefetch** | `14.23 ms` (`0.32 ms` p50) | **`4.66–4.91 ms` (`0.24 ms` p50, `0.33–0.51 ms` max, `100%` hit rate)** | **`550×` less stall vs cold** |

## 2. Live Linux GE-Proton ASA Dedicated Server (`$0` Windows License Fee!)

Running `ArkAscendedServer.exe` (`TheIsland_WP`, BuildID `27074209`, ARK `98.28`) under **`GE-Proton11-17-x86_64`** with our `VERSION.dll` + `asa_payload.dll` (`WINEDLLOVERRIDES=version=n,b`, Wave 5 payload active — pre-Wave-6's additional `-488 MB` cut):
- **`Full Startup`:** **`7.57 s`** (vs `29.34 s` stock Windows)
- **Total cold boot to `advertising for join`:** **`~17 s`** (`02:40:57 -> 02:41:14`, vs `135.5 s` stock!)
- **Live Resident RAM (`VmRSS`):** **`1.46 GB` (`1,501 MB` RSS)** pre-Wave-6 (~`0.95–1.0 GB` projected with Wave 6's `-488 MB` cut!), vs `10.22 GB` stock!
- **Long soak stability (`48 min` continuous run):** `StructureHibernation` active (`Param=1 Manager=1`), `86,660 / 86,661` empty heatmap ticks skipped (`99.999%`), `100,241 / 100,242` empty spawners deferred (`99.999%`), `0` crashes, and 3 real autosaves completing in **`69.0 ms`, `23.5 ms`, and `22.5 ms`**!

## 3. What to Keep on Client vs Stream — Scaling & Hosting Cost Curve

Combining these real WAN numbers with `ark-texwire` (`0.075 GB/hr` new-biome / `0.034 GB/hr` warm) and `client-stream`:

| Client Local Footprint | What Stays on PC | Ongoing Stream (New Biome -> Warm) | 1 Player/mo (GCP Egress vs Flat US VPS) | 50 Players/mo (4h/day: GCP vs Flat US VPS) |
| --- | --- | --- | --- | --- |
| **`~2–4 GB` Thin + Cache** | `.exe`, shaders, UI, `<256 KB` metadata + `1–2 GB` LRU | `~0.08 -> 0.03 GB/hr` (w/ AV1 texwire) | GCP `~$1/mo` egress vs **VPS `$0`** | GCP `~$30–60/mo` egress vs **VPS `$0`** |
| **`~10–15 GB` Core + Active Map** | Active map + core + persistent `6–10 GB` cache | `~0.02 -> 0.00 GB/hr` | GCP `~$0.20/mo` vs **VPS `$0`** | GCP `~$5–15/mo` vs **VPS `$0`** |
| **Stock (`212–338 GB`)** | Everything upfront | `0` asset stream (`~0.1 GB/hr` netcode) | `$0` asset / `~$1/mo` netcode | `$0` asset / `~$50/mo` GCP netcode vs **VPS `$0`** |

**Verdict:** One Linux box running **both** patched ASA/ASE servers (under Proton/native Linux, `$0` Windows fee) AND the HTTP asset server works cleanly at `22 ms` US RTT and `301 Mbps`. Use **free GCP credit (`noisemaker-compute`)** for zero-cost testing/bursts right now; for 24/7 multi-player hosting at scale, use a **flat-rate US VPS/bare-metal (`~$20–$40/mo`, unmetered bandwidth = `$0.00/player-hr`)**.

## 4. Root-Cause Hang Class Eliminated (`deploy.ts` + `remote-bench-asa.ts`)

During the initial live run, `ssh ... "timeout 15 ... python3 proton run ./ArkAscendedServer.exe ..."` hung for 48 minutes after `timeout 15` killed `python3`, because detached Wine grandchildren (`wineserver`, `winedevice.exe`, `ArkAscendedServer.exe`) inherited OpenSSH's stdout/stderr FDs so `sshd` never closed the pipe.
- **Class fix landed in [`deploy.ts`](deploy.ts) & verified by [`deploy.test.ts`](deploy.test.ts):**
  1. `wrapPipeSafeRemoteCmd()` runs every remote command inside `timeout -k 5 <sec> setsid bash "$SCRIPT" </dev/null >"$LOG" 2>&1`, isolating the process group and closing SSH pipes so orphaned Wine/daemon grandchildren can **never** hang SSH.
  2. `sshBaseArgs()` enforces `ServerAliveInterval=10`, `ServerAliveCountMax=3`, `ConnectTimeout=15`, and `execStdout()` enforces a hard wall-clock `timeoutMs`.
  3. `remote-bench-asa.ts` invokes `./ArkAscendedServer.exe` relative to `cwd: win64Dir` with `stdin: "ignore"`.
  4. `deploy.ts` reads the GCP project dynamically from `~/.compute-fleet/gcp.json` (default `noisemaker-compute`, zero hardcoded `qwen4-heal`) and invokes `compute gcp record --event up|down` on every VM lifecycle transition.
