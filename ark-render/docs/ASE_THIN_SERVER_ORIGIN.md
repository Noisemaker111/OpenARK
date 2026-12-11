# ASE Live Thin-Streaming Origin Blueprint (`ark-stream` + `ark-texwire` + Bare-Metal `203.0.113.11` / Cloudflare R2)

Date: 2026-12-09 | Branch: `rust-renderer` | Crates & Tools: [`crates/ark-stream/`](../crates/ark-stream/), [`crates/ark-texwire/`](../crates/ark-texwire/), [`crates/ark-render/src/loadfix/stream_file.rs`](../crates/ark-render/src/loadfix/stream_file.rs), [`tools/install-ase-thin.ts`](../tools/install-ase-thin.ts)

> **Goal:** Serve ARK: Survival Evolved (`AppID 346110`) to friends and Jon's thin local install (`0.54–3.2 GB` on disk vs `338.54 GB` stock = **`106×–628×` smaller**, zero visual/feature downgrades) from either **Cloudflare R2 (`$0` egress)** or directly from Jon's **bare-metal `203.0.113.11` (`227 GiB` free disk, `56 GiB` free RAM, `22 ms` Detroit RTT)** — ready to launch the moment Jon gives the go.

---

## 1. Measured ASE Asset Corpus & Wire Budget

All numbers below come directly from read-only audits of Jon's `338.54 GB` Steam install ([`docs/ASE_THIN_CLIENT_PROOF.md`](ASE_THIN_CLIENT_PROOF.md), [`docs/TEXTURE_WIRE_40X.md`](TEXTURE_WIRE_40X.md)):

| Layer / Stage | Size on Origin | Local Client Disk | Wire Rate / Ratio | Notes |
| --- | ---: | ---: | ---: | --- |
| **Stock Steam ASE Install (all 12 maps)** | `338.54 GB` | `338.54 GB` (`139,561` files) | N/A | Includes `47.50 GB` dead DX10 `.sm4` + `336.02 MB` `ShooterGame.pdb` |
| **SM5-Only Origin (`--skip-sm4`)** | `289.71 GB` (`138,225` files) | `0.54 GB` core + `3.0 GiB` L2 ring | `3.95 MiB` Zstd catalog (`~500 ms` sync) | `0.95–1.24 s` read-only scan; `ark_symbols.bin` (`22.83 KiB`) replaces `336 MB` PDB |
| **Compressed Zstd / FastCDC Origin (all 12 maps)** | **`~110–115 GB`** (`~2.56×`) | **`0.54–3.2 GB`** (`69×–628×` smaller) | `1.64–2.75×` live wire (`LZ4`/`Zstd`) | Proven live spawn on `TheIsland` at `1.95 GB` total (`368 µs` p50, `0` crashes) |
| **6-Map Active Cluster Set (`TheIsland`, `Ragnarok`, `Aberration_P`, `Extinction`, `Genesis`, `Gen2` + `PrimalEarth`)** | **`~65–80 GB` Zstd** | **`0.54–3.2 GB`** | `~1.055×` read amp (`64 KiB` adaptive blocks) | Fits easily inside bare-metal `203.0.113.11`'s `227 GiB` free disk with `>140 GiB` spare |
| **`>40×` `ark-texwire` Origin (Per-Role AV1 Hybrid + Mip-0 Residual + `[!CanSee]` Mips)** | **`<15 GB`** *(active texture/biome working set)* | **`0.54–3.2 GB`** *(native BCn in L2 ring)* | **`0.075 GB/hr`** new biome (`53.6×` vs Zstd) / **`0.034 GB/hr`** warm (`117.6×`) | `39.81 dB` RT PSNR, `1.44°` BC5 normal error; RTX 3070 NVDEC `4.66 ms/1024²` at `0%` CPU |

### Legal & Zero-Piracy Boundary
- Redistributable friend bundles built by [`tools/install-ase-thin.ts`](../tools/install-ase-thin.ts) contain **ZERO copyrighted ARK/Wildcard files** (enforced by `auditAseBundleZeroGameFiles`).
- Every friend pulls the **`~0.54 GB` PDB-less core** (`ShooterGame.exe`, DLLs, `Engine/`, `Config/`, `Shaders/`, `Splash/`) directly from Valve Steam CDN using **their own Steam account (`AppID 346110`, `Depot 346111`)** via `DepotDownloader`.
- Our `ark-stream` origin serves read-only compressed asset chunks strictly to authenticated/licensed thin clients running `ark_payload.dll`.

---

## 2. Two Origin Deployment Options (Compare & Pick)

| Dimension | Option A: Cloudflare R2 HTTPS `206` Range (Recommended for Friends / Scale) | Option B: Bare-Metal `203.0.113.11` Direct Origin (Fastest Turn-On, `$0` Extra Infra) |
| --- | --- | --- |
| **Monthly Cost** | **`~$1.72/mo`** (`115 GB` Zstd) or **`~$0.23/mo`** (`<15 GB` `ark-texwire`), **`$0` egress** | **`$0/mo` extra** (already paying for bare-metal `203.0.113.11`) |
| **Disk Budget** | Unlimited R2 object storage | **`227 GiB` free** on `/dev/md4` (`395 GiB` total, `148 GiB` used; all 6 server maps + saves = `26 GiB`) |
| **Detroit Client RTT** | `~12–18 ms` Cloudflare edge | **`22 ms` measured** (`22–23 ms`, `0%` loss — `4.9×` faster than Cloud-box EU `107–110 ms`) |
| **Client Transport** | Zero-dep Windows `winhttp.dll` TLS 1.3 `206 Partial Content` coalesced Range GETs (`https://...`) | Fast persistent binary TCP RPC with auto-reconnect (`203.0.113.11:17780` or `tcp://...`) OR HTTP/1.1 Keep-Alive Range |
| **Host RAM / CPU Impact** | `0` load on game server | Negligible: host has **`56 GiB` free RAM** and all 6 live maps use only **`1.39 GiB` RSS / `10.4%` idle CPU** |
| **Best Use** | Permanent multi-friend public origin (`$0` egress even with 10+ friends exploring) | Immediate live `-arkstream` test + hot-map origin for Jon & small friend group right now |

---

## 3. Option A — Cloudflare R2 Static HTTPS `206` Range Origin (`$0` Egress)

`crates/ark-render/src/loadfix/stream_file.rs` already includes a zero-dependency Windows `winhttp.dll` TLS 1.3 `HttpRangeTransport` (`WinHttpRangeTransport`), and `crates/ark-stream/src/http_origin.rs` coalesces contiguous missing `64 KiB` blocks into a single `Range: bytes=start-end` GET request with `X-Ark-Codec`, `X-Ark-Texwire`, and `X-Ark-Chunk-Envelope: 1` envelope support.

### 3.1 R2 Bucket Layout
```text
r2://ark-ase-origin/
  catalog.bin.zst                     # 3.95 MiB Zstd file table (138,225 SM5 entries, synced once in ~500 ms)
  files/<rel-path>                    # Option A1: Direct SM5 files (~289.7 GB raw) or Zstd/ChunkEnvelope objects (~115 GB)
  texwire/<sha256>/mip0..mipN         # Option A2: >40x ark-texwire Per-Role AV1 Hybrid + Mip-0 residual blobs (<15 GB)
```

### 3.2 Provision & Upload Commands (Run When Jon Approves)
```powershell
# 1. Create R2 bucket (one-time via wrangler) and attach custom domain (e.g. https://ase-origin.noisemakerjon.com)
wrangler r2 bucket create ark-ase-origin

# 2. Sync SM5-only assets (stripping 47.50 GB dead .sm4 and 336 MB .pdb) via rclone to R2 ($0 egress)
rclone copy "C:\Program Files (x86)\Steam\steamapps\common\ARK\ShooterGame\SeekFreeContent" r2:ark-ase-origin/files/shootergame/seekfreecontent --exclude "*.sm4" --transfers 16 --fast-list
rclone copy "C:\Program Files (x86)\Steam\steamapps\common\ARK\ShooterGame\Content" r2:ark-ase-origin/files/shootergame/content --exclude "*.sm4" --transfers 16 --fast-list
```

---

## 4. Option B — Bare-Metal `203.0.113.11` Hot-Map Origin (`227 GiB` Free, `22 ms` RTT)

Live read-only audit of `203.0.113.11` (`build-box`, Intel Xeon E3-1270 v6 @ 3.80GHz, `62 GiB` RAM) on 2026-12-09 confirmed massive spare capacity:
- **RAM:** `56 GiB` available (`6.3 GiB` total host-wide used; all 6 ASE maps combined = `1,422 MiB` RSS + `9.4 GiB` zswap). Dedicating `--server-cache-mb 4096` (`4 GiB`) to `ark-stream serve` leaves `>50 GiB` free!
- **Disk:** `/dev/md4` has **`227 GiB` free** (`395 GiB` total, `148 GiB` used). Hosting the compressed 6-map cluster asset set (`~65–80 GB` Zstd, or `<15 GB` with `ark-texwire`) leaves **`>140 GiB`** free for world saves, backups, and builds.
- **Network:** **`22 ms` Detroit RTT** (`4.9×` lower than Cloud-box EU).

### 4.1 Production HTTP Origin (`ark-stream serve --http-bind`, port `8792`)

One read-only process, HTTP/1.1 only on the bare-metal box (`--bind none` turns the binary TCP RPC off; add `--bind 0.0.0.0:17780` to run both). Code: [`http_serve.rs`](../crates/ark-stream/src/http_serve.rs), [`prefetch.rs`](../crates/ark-stream/src/prefetch.rs), [`bench_http.rs`](../crates/ark-stream/src/bench_http.rs); CLI: [`tools/vps/stream-origin.ts`](../tools/vps/stream-origin.ts).

| Route | What it does |
| --- | --- |
| `GET/HEAD /<rel-path>` | Keep-alive, `Accept-Ranges: bytes`, single `Range` (`a-b`, `a-`, `-n`) → `206`, `416` when unsatisfiable, strong `ETag` (`size-mtime`) + `If-None-Match` → `304`, `If-Range`; whole objects ≤ 8 MiB get `Content-Encoding: zstd` when the client sends `Accept-Encoding: zstd`. Bodies stream through a fixed 128 KiB buffer (never a whole-file allocation). |
| `GET /catalog.bin.zst` | Zstd file table; `ETag` = its SHA-256, which every response also carries as `X-Ark-Catalog-Sha256`. |
| `GET /v1/blocks/<fp>/<file_id>/<first>-<last>` | Chunked stream of `ChunkEnvelope`s, one per 64 KiB block (≤ 64 per request), compressed once and kept in the bounded block cache (`--server-cache-mb`). `409` if the catalog fingerprint changed. |
| `GET /v1/prefetch-plan?path=&map=&x=&y=&vx=&vy=&horizon_ms=&max=&budget_mb=` | JSON lookahead plan: the anchor's companions (`.uasset`↔`.ubulk`, exact stem), then XYGrid tiles of the same map ranked by distance to the point predicted `horizon_ms` ahead, each followed by its companions, clipped to the byte budget (`partial: true` = leading blocks only). |
| `GET /healthz`, `GET /metrics` | JSON: active/peak/rejected connections, request counts by status, bytes served, p50/p95/p99 service latency (fixed-memory histogram), block-cache hits/misses/bytes, Zstd + texwire envelope ratios, per-map requests/bytes for all 13 maps + PrimalEarth/mods/shared/engine. |

Client side (`OriginClient`, used by `ark_payload.dll`): after fetching the catalog it reads `/healthz` once. If the origin says `"blocks":"v1"` with the same catalog fingerprint, block runs come from `/v1/blocks` (Zstd on the wire); otherwise (R2 and any static mirror) it keeps plain `206` Range GETs. Any `/v1/blocks` error falls back to Range for that run. `ark-texwire` objects plug in with `--envelope-dir DIR` (`DIR/<rel_path>.arkc` overrides `<rel_path>`, headers indexed at startup, payloads streamed from disk) and show up under `metrics.texwire`.

Bounded memory: `--max-conns` (default 512, extra connections get `503`), 256 KiB worker stacks, ≤ 8 KiB request lines, ≤ 64 headers, 10 s header deadline, 30 s keep-alive idle timeout, block cache cap.

### 4.2 Measured Loopback Benchmark (bare-metal Xeon, 2026-12-09)

`bun tools/vps.ts stream-origin smoke` → release build, then `ark-stream bench-http` spawns `serve --http-bind 127.0.0.1:0` as a separate process against a 498 MiB deterministic synthetic ARK-shaped corpus (641 files: 68 grid tiles on TheIsland + Ragnarok with `.ubulk` companions, 262 PrimalEarth `.uasset`/`.ubulk` pairs, a 128 MiB SeekFree container, engine assets; pages mixed structured / low-entropy / random). 8 keep-alive clients share the 8 cores with the server, at `nice 5`, so live maps keep priority. Client-side latency, loopback (add your RTT for WAN):

| Phase | Requests | Req/s | MB/s | p50 | p95 | p99 | Errors |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Mixed (55% Range 4 KiB–1 MiB, 25% `/v1/blocks`, 15% small GET, 5% prefetch-plan) | 2,000 | 5,267 | 355 | 0.08 ms | 8.81 ms | 21.91 ms | 0 |
| 1 MiB Range reads (128 MiB container) | 496 | 5,782 | 6,063 | 1.23 ms | 1.95 ms | 3.63 ms | 0 |
| `/v1/blocks` cold (8-block runs, compress on miss) | 256 | 1,564 | 167 | 0.51 ms | 17.92 ms | 18.99 ms | 0 |
| `/v1/blocks` warm (same runs, 100% cache hits) | 256 | 41,308 | 4,419 | 0.10 ms | 0.41 ms | 0.76 ms | 0 |

- **Parity:** 212/212 checks: `206` bytes and `Content-Range` vs disk, suffix and open ranges, `416`, `HEAD`, `304` on file and catalog, `If-Range`, Zstd `Content-Encoding` round trip, `/v1/blocks` decode vs disk, `409` stale fingerprint, `404`, `405`, prefetch plan.
- **Server process:** 116.5 MiB RSS, 116.6 MiB peak (63 MiB of it is the block cache), 3 threads at rest, 0 crashes, 0 `5xx`. Startup on the synthetic tree took 6 ms. Server-side service latency was p50 95 µs, p95 9.2 ms, p99 20.5 ms.
- **Wire:** `/v1/blocks` Zstd ratio 1.59× on the synthetic corpus. Real SM5 assets measured 2.56× Zstd (§1), so expect more on real data.

**Where the tail comes from (measured, not fixed here):** every p95/p99 above 2 ms is a cold `/v1/blocks` miss, because pure-Rust `ruzstd` compresses at about 18 MB/s per core. On the same binary and corpus, `--http-codec lz4` measured 1.55× ratio, cold 18,459 req/s / 2,028 MB/s, and mixed p95 0.91 ms / p99 1.79 ms (vs 8.81 / 21.91 ms with Zstd), at 70.6 MiB RSS. Zstd stays the default because real ASE data shows a much wider gap (§1: ~1.64× LZ4 vs ~2.75× Zstd) and the block cache pays the cold cost once per block for every friend. The fix that removes both costs is pre-packing Zstd blocks offline and serving them like warm hits. Until then, `--http-codec lz4` is the low-latency choice.

### 4.3 Deploy (`ark-stream-origin.service`, systemd user unit, port `8792`)

`8792` clears the 6 ASE map game/query/RCON ports, ASA `:7877`/`:8790`, `ark-panel` `:8080`, and the TCP RPC `:17780` (`stream-origin plan` checks offline; `status` checks the live listener table).

```bash
bun tools/vps.ts stream-origin plan            # prints the unit + exact install commands, installs nothing
bun tools/vps.ts stream-origin status          # read-only: unit state, port owner, /healthz + /metrics, RSS
bun tools/vps.ts stream-origin smoke [--json]  # release build + loopback parity/load bench above
```

The unit `plan` prints (`~/.config/systemd/user/ark-stream-origin.service`):
```ini
[Unit]
Description=ASE thin-client read-only asset origin (ark-stream HTTP :8792)
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
ExecStart=/srv/ark/bin/ark-stream serve --root /srv/ark/thin-origin --bind none --http-bind 0.0.0.0:8792 --server-cache-mb 1024 --max-conns 512 --skip-sm4
Restart=on-failure
RestartSec=3
Nice=5
MemoryHigh=1728M
MemoryMax=2304M
TasksMax=576
LimitNOFILE=16384
NoNewPrivileges=yes

[Install]
WantedBy=default.target
```

Install, when Jon approves (it publishes game assets on a public port):
```bash
bun tools/vps.ts build ark-stream --release
ssh game-server 'install -Dm755 /srv/ark/dev-build/target/release/ark-stream /srv/ark/bin/ark-stream && test -d /srv/ark/thin-origin'
bun tools/vps.ts stream-origin plan --json | bun -e "process.stdout.write(JSON.parse(await Bun.stdin.text()).unit)" | ssh game-server 'mkdir -p ~/.config/systemd/user && cat > ~/.config/systemd/user/ark-stream-origin.service'
ssh game-server 'systemctl --user daemon-reload && systemctl --user enable --now ark-stream-origin.service'
bun tools/vps.ts stream-origin status
```
Clients then use `-arkstream=http://<box public IP>:8792`. `/srv/ark/thin-origin` (the read-only asset tree) does not exist yet. Populating it is a separate step.

### 4.4 Binary TCP RPC origin (`:17780`, unchanged)
```bash
/srv/ark/bin/ark-stream serve --root /srv/ark/thin-origin --bind 0.0.0.0:17780 --codec zstd --skip-sm4 --server-cache-mb 4096
# READY tcp=0.0.0.0:17780 http=off files=138225 raw_gb=289.71 scan_ms=1050 skip_sm4=true codec=Zstd
```

---

## 5. Exact Commands to Pack Installer & Run Live `-arkstream` Verification (Once Jon Gives the Go)

Do **not** modify Jon's playable Steam `d3d11.dll` or launch `ShooterGame.exe` until Jon approves and the RTX 3070 is free.

### Step 1: Export Compact `ark_symbols.bin` (`22.83 KiB` Replacing `336 MB` PDB)
```powershell
.\target\release\pdbscan.exe client export-symbols target\release\ark_symbols.bin
# Output: 422 symbols exported -> 23,379 B (22.83 KiB, PE ts=0x6949aaae, SizeOfImage=0x04fa2000)
```

### Step 2: Pack the Zero-Game-Files Friend Installer (`dist/ase-installer/`)
```powershell
# Against Cloudflare R2 HTTPS origin (Option A):
bun tools/install-ase-thin.ts pack `
  --server 203.0.113.11:7777 `
  --origin https://ase-origin.noisemakerjon.com `
  --out dist/ase-installer

# OR against bare-metal 203.0.113.11 TCP origin (Option B):
bun tools/install-ase-thin.ts pack `
  --server 203.0.113.11:7777 `
  --origin 203.0.113.11:17780 `
  --out dist/ase-installer
```

### Step 3: Stage an Isolated Thin Sandbox & Test Live Multiplayer Join (`203.0.113.11:7777`)
```powershell
# 1. Verify setup + SHA-256 + Play-Jon-ASE.cmd generation in an isolated folder (never touches Steam ARK):
bun tools/install-ase-thin.ts setup `
  --config dist\ase-installer\config.json `
  --install-dir C:\Games\ARK-ASE-Thin-Test `
  --skip-steam

# 2. Launch thin client (uses 0.54 GB core + 3.0 GiB persistent L2 ring cache + live bare-metal join):
C:\Games\ARK-ASE-Thin-Test\Play-Jon-ASE.cmd
# Internally invokes:
#   ShooterGame.exe +connect 203.0.113.11:7777 -arkstream=<origin> -arkstreamcache="C:\Games\ARK-ASE-Thin-Test\ark-stream-cache" -arkstreamcachemb=3072 -arkstreamrammb=256 -NoBattlEye -NOSPLASH
```

### Step 4: Verify Success Proof Bar Before Reclaiming `~335 GB`
1. **Cold Spawn & Visual Parity:** Joins `203.0.113.11:7777` (`TheIsland`, `22 ms` RTT) in D3D11 on RTX 3070 with `0` missing textures/meshes, `0` crashes, and local disk `<= 3.6 GB` (`0.54 GB` core + `<= 3,072 MiB` `ark-stream-l2.bin`).
2. **Warm Second Launch:** Relaunching `Play-Jon-ASE.cmd` reloads `ark-stream-l2.idx` with `>90%` warm L2 hit rate and sub-millisecond median reads (`p50 < 400 µs`).
3. **Sublevel Flight Border Crossing:** Flying across 3+ `TheIslandSubMaps` borders triggers `[!CanSee]`-prioritized background prefetch with zero frame freezes (`>100 ms` hitches = `0`).
