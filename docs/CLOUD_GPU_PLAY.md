# Co-Located Cloud-GPU ASA Node (Option 2: NVIDIA L4 + Wave 9 Loopback + Sunshine/Moonlight)

Runs **both** the Wave 9 `TheIsland_WP` dedicated server (`1.21–1.89 GB` RAM, `15,435` wild dinos, `10.1 s` boot) **and** the slim `ArkAscended.exe` client on a single Ubuntu 24.04 GCP NVIDIA L4 Spot VM (`g2-standard-8`, `1× L4 24 GB VRAM`), streaming `1920×1080@120` HEVC/AV1 NVENC video via Sunshine to a `~50 MB` Moonlight client on Jon's PC.

- **Local RTX 3070 load:** **`0%` rendering** (~2% NVDEC decode only — RTX 3070 stays 100% free for Qwen4/local work).
- **Server ↔ Client netcode:** **`127.0.0.1:7777` loopback (`<0.5 ms` RTT = `0 ms` trajectory desync)**.
- **Zero Windows license tax:** Linux + GE-Proton (`PROTON_ENABLE_NVAPI=1` for L4 Tensor Core DLSS) saves **`$0.368/hr` (`43%`)** on `g2-standard-8` vs Windows Server.
- **Persistent-disk stop/start:** `ark-cloud-play-disk` (`140 GB` `pd-balanced`) persists across VM stops so stopped GPU/CPU billing is **`$0.00/hr`** and next-session resume takes **`<45 s`** with zero re-downloads (`~100 GB` used for Ubuntu + NVIDIA + GE-Proton + `11 GB` Wave 9 server + `80.54 GiB` slim ASA client, `~40 GB` free).
- **Default `--network-tier=STANDARD`:** Includes **`200 GB/mo` free egress** (`29.6 h/mo` @ 15 Mbps AV1 or `22.2 h/mo` @ 20 Mbps HEVC at `$0.00` egress instead of `+$0.81/hr` Premium).

---

## 1. Live Measured Detroit RTT & Regional GCP L4 Pricing (`2026-12-09`)

Measured read-only (`$0.00` GCP spend) from Jon's PC (Detroit) and queried live from Google Cloud Billing Catalog (`cloudbilling.googleapis.com/v1/services/6F81-5844-456A/skus`, project `noisemaker-compute`, verified alongside `compute gcp ps --json`).

### Detroit Latency by GCP L4 Region

| GCP Region | Location | Live Measured RTT (Detroit) | Method | Recommendation |
| --- | --- | ---: | --- | --- |
| **`us-east4`** (`us-east4-a`) | Northern Virginia (Ashburn) | **`21 ms` avg (`21–22 ms`, `0%` loss)** | 10-ping ICMP to live `us-east4-a` VM `35.236.220.226` (warm HTTPS gcping: `27.4 / 29.0 ms`) | **Primary (lowest ping AND cheapest L4 Spot)** |
| **`us-central1`** (`us-central1-a`) | Iowa (Council Bluffs) | **`22 ms` avg (`22–23 ms`, `0%` loss)** | 10-ping ICMP to live `us-central1-a` VM `136.116.77.178` (warm HTTPS gcping: `25.8 / 30.1 ms`) | Fallback (`+1 ms`, `+$0.035/hr` Spot) |
| **`us-east1`** (`us-east1-b`) | South Carolina (Moncks Corner) | `46.3 ms` min / `51.0 ms` p50 | Warm HTTPS gcping regional backend (`+22 ms` regional hop over GFE edge) | Avoid (`2×` higher RTT) |

### Honest Motion-to-Photon Latency Floor (`us-east4-a`)

- **Game server ↔ client (loopback `127.0.0.1:7777`):** `<0.5 ms` (**`0 ms` trajectory/hitreg desync**)
- **Network RTT (Detroit ↔ Ashburn):** `21 ms`
- **NVIDIA L4 Ada NVENC (`hevc_nvenc` / `av1_nvenc`, P1 ultra-low-latency):** `~4 ms`
- **Local PC hardware NVDEC (`Moonlight-Qt`):** `~3 ms`
- **Network + Codec Floor (`RTT + NVENC + NVDEC`):** **`~28 ms`** (`~29 ms` in `us-central1`)
- **Full end-to-end with 120 Hz display scanout (`~8 ms`):** `~36–44 ms`

### Live `g2-standard-4` vs `g2-standard-8` Pricing (`2026-12-09` Cloud Billing Catalog)

| Machine (1× NVIDIA L4 24 GB) | Region | Linux Spot (Compute+L4) | Linux Spot (All-In w/ 100 GB Disk + IP) | Windows Spot All-In (`+$0.046/vCPU-h`) | Linux On-Demand (Compute+L4) | Stopped 100 GB `pd-balanced` Disk |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| **`g2-standard-8`** (8 vCPU / **32 GB RAM**) *(recommended)* | **`us-east4`** | **`$0.4741/hr`** | **`$0.4916/hr`** | `$0.8596/hr` (`+$0.368/hr`) | `$0.8508/hr` | **`$11.00/mo`** (`$0.0151/hr`) |
| `g2-standard-4` (4 vCPU / 16 GB RAM) *(tight RAM)* | `us-east4` | `$0.3925/hr` | `$0.4101/hr` | `$0.5941/hr` (`+$0.184/hr`) | `$0.7045/hr` | `$11.00/mo` (`$0.0151/hr`) |
| `g2-standard-8` (8 vCPU / 32 GB RAM) | `us-central1` | `$0.5108/hr` | `$0.5270/hr` | `$0.8950/hr` (`+$0.368/hr`) | `$0.8536/hr` | `$10.00/mo` (`$0.0137/hr`) |
| `g2-standard-4` (4 vCPU / 16 GB RAM) | `us-central1` | `$0.4230/hr` | `$0.4392/hr` | `$0.6232/hr` (`+$0.184/hr`) | `$0.7068/hr` | `$10.00/mo` (`$0.0137/hr`) |

> **Why `g2-standard-8` (32 GB RAM) is default:** Wave 9 server (`1.21–1.89 GB`) + ASA UE 5.8.3 client (`~10–14 GB`) + GE-Proton/Xorg/Sunshine (`~2–3 GB`) reaches `~14–19 GB` combined RAM, which would swap on `g2-standard-4`'s `16 GB` for only `$0.08/hr` savings.

### Free Play Hours on Remaining `$147.06–$147.15` GCP Credit (`$142.06` usable above `$5.00` safety floor)

| Mode (`g2-standard-8`, `us-east4-a` Spot) | Hourly Rate | Free Hours to `$5` Floor | Notes |
| --- | ---: | ---: | --- |
| **Compute + Disk + IP (within `--network-tier standard` 200 GB/mo free egress)** | **`$0.4916/hr`** | **`~289 hours`** | `200 GB/mo` free egress covers **`29.6 h/mo` @ 15 Mbps AV1** (`6.75 GB/hr`) or **`22.2 h/mo` @ 20 Mbps HEVC** (`9.0 GB/hr`) at `$0` egress |
| **Premium Tier + 15 Mbps AV1 egress (`$0.12/GB` × `6.75 GB/hr` = `+$0.81/hr`)** | `$1.3016/hr` | **`~109 hours`** | Worst-case if playing on `--network-tier premium` with zero free egress tier |
| **Premium Tier + 20 Mbps HEVC egress (`$0.12/GB` × `9.0 GB/hr` = `+$1.08/hr`)** | `$1.5716/hr` | **`~90 hours`** | Highest-bitrate worst case |
| `g2-standard-4` (`us-east4-a`) compute-only / Standard free egress | `$0.4101/hr` | `~346 hours` | Tight 16 GB RAM |

---

## 2. Moonlight Local Status

**Installed (`2026-12-09`):** Portable **Moonlight-Qt `v6.2.0`** is installed with zero UAC at:
- `C:\Users\Jk101\Apps\Moonlight\Moonlight.exe`
- 1-click launcher helper: `C:\Users\Jk101\Apps\Moonlight\Launch-ARK-Cloud.cmd`

Connect once `ark-cloud-play` is live:
```powershell
C:\Users\Jk101\Apps\Moonlight\Moonlight.exe pair <VM_IP>
C:\Users\Jk101\Apps\Moonlight\Launch-ARK-Cloud.cmd <VM_IP>
```

---

## 3. Architecture & Safety Guarantees

1. **Pre-Flight GPU Quota & Budget Guard (`cloud-play.ts`):**
   - Queries live `gcloud compute instances list` + `compute gcp ps --json` before `up` or `start`.
   - Refuses launch if `1/1` project-wide `GPUS_ALL_REGIONS` L4 quota is occupied, printing the exact holder VM, zone, machine, and Detroit auto-delete time (e.g. `qwen4-smart0 ... auto-deletes at 4:30 PM EST`).
   - Refuses launch if remaining credit is at/below the `$5.00` floor or cannot cover a full `--max-hours` session above the floor.
2. **Dual Independent Auto-Stop Safety Nets:**
   - **Safety Net #1 (In-VM systemd idle watchdog):** `ark-idle-watchdog.timer` runs `idle-watchdog.ts` every `60 s`. After `--idle-min 15` minutes with zero active Sunshine/Moonlight streams (`47998–48000`, `48010`), it executes Source RCON `SaveWorld` + `DoExit` (`rcon-save-exit.ts`), stops `asa-wave9-server.service` and `sunshine.service`, and runs `shutdown -h now` (`$0/hr` GPU).
   - **Safety Net #2 (GCP control-plane hard cap):** `--max-run-duration=3h --instance-termination-action=STOP` guarantees the VM stops automatically even if the guest OS or watchdog crashes, while preserving `ark-cloud-play-disk`. Restarting via `start` resets the 3-hour window cleanly.
3. **Strict `/32` Firewall Lockdown + Sunshine PIN Pairing:**
   - Auto-detects Jon's current public IPv4 and enforces `validateSingleHostCidr` (`x.x.x.x/32` only; `0.0.0.0/0`, wider CIDRs, and RFC1918/loopback addresses throw an immediate error).
   - Opens only `tcp:22,tcp:47984,tcp:47989-47990,tcp:48010,udp:47998-48000,udp:48002,udp:48010` to Jon's `/32` IP; `start` automatically refreshes the `/32` CIDR if Jon's ISP IP changed.
4. **Co-Located Loopback Stack (`sunshine-provision.ts`):**
   - Headless NVIDIA L4 Xorg (`1920×1080@120 Hz` synthetic EDID, zero physical monitor).
   - Sunshine (`encoder = nvenc`, `nvenc_preset = 1`, `hevc_mode = 2`, `av1_mode = 2`) with a 1-click **"ARK: Survival Ascended (Wave 9 Loopback)"** app entry.
   - `asa-wave9-server.service`: `ArkAscendedServer.exe` under `GE-Proton` with `VERSION.dll` (`asa_loader.dll`), `asa_payload.dll`, `ASA_ALLOW_LOCAL_MP=1`, and graceful `ExecStop` RCON `SaveWorld` + `DoExit`.
   - `launch-asa-client.sh`: slim `ArkAscended.exe -NoBattlEye` under `GE-Proton` with `PROTON_ENABLE_NVAPI=1` (DLSS), `asa_client_prof.dll`, `ASA_ALLOW_LOCAL_MP=1`, `ASA_CONNECT_URL=127.0.0.1:7777`.
5. **Accurate Fleet Accounting:** Every `up`/`start` and `stop`/`down` calls `compute gcp record --event up|down --name ark-cloud-play --spot --project-tag ark --json` and dynamically resolves the GCP project via `resolveGcpProject()` (`noisemaker-compute`, never hardcoded `qwen4-heal`).

---

## 4. Usage

```powershell
# 1. Zero-cost live pre-flight audit (quota, credit floor, /32 IP, pricing, commands)
bun gcp-node/cloud-play.ts dry-run
bun gcp-node/cloud-play.ts dry-run --zone us-east4-a --machine g2-standard-8 --max-hours 3 --idle-min 15

# 2. First-time launch & provision (defaults: --network-tier standard, --disk-gb 140, automatic zone failover us-east4-a -> us-east4-c -> us-central1-a/b/c)
bun gcp-node/cloud-play.ts up --zone us-east4-a --machine g2-standard-8 --max-hours 3 --idle-min 15

# 2b. Single-pass $0-GCP SteamPipe CDN slim client reconstructor (86.2 MB local meta pack -> exact 80.54 GiB slim client on VM)
bun gcp-node/seed-slim-client.ts pack-meta --out-dir gcp-node/.tmp/slim-meta

# 3. Stop when done ($0/hr GPU, keeps 100 GB persistent disk + world save intact)
bun gcp-node/cloud-play.ts stop

# 4. Resume next session (<45 s, refreshes /32 firewall & fresh 3h hard cap)
bun gcp-node/cloud-play.ts start

# 5. Live read-only status
bun gcp-node/cloud-play.ts status

# 6. Full teardown (add --delete-disk to remove the 100 GB persistent disk and drop to $0.00/mo)
bun gcp-node/cloud-play.ts down
bun gcp-node/cloud-play.ts down --delete-disk
```

---

## 5. Offline Proof

```powershell
bun test gcp-node/cloud-play.test.ts
bun gcp-node/cloud-play.ts dry-run
```
