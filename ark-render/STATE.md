# ark-render State (ASE Adapter & Live 6-Map Cluster)

Updated: 2026-12-10 | Branch: `rust-renderer` (PR #1, `80b869f`)
**Master Phase & Track Board (Single Source of Truth for ASA + ASE):** [`../asa-render/STATE.md`](../asa-render/STATE.md)
Archived ASE history: [`docs/HISTORY.md`](docs/HISTORY.md)

## Role in the Unified Product

`ark-render` owns the **ASE-specific** pieces — UE 4.5 PDB bindings (`arkpdb`/`pdbscan`), DXBC-to-SPIR-V shader translation (`crates/dxbc`), D3D11 client adapter (`crates/ark-loader`, `crates/ark-render`), thin streaming (`crates/ark-stream`), and the live 6-map Linux dedicated server cluster (`crates/arkfix`, `crates/livemods`, `crates/panel`). All shared Vulkan 1.3 renderer execution (`ark-vk-pipeline`), zero-copy swapchain interop (`ark-swapchain-interop`), pixel linting (`ark-render-lint`), and the companion app (`ark-patcher`) live canonically in `../asa-render`.

## Current ASE Status Against Master Board

- **Phase 1 · Track 1 (Done):** `crates/dxbc` translates all `271,200` ASE shaders to Vulkan SPIR-V (`82.2M` GPU values verified identical to D3D11; `287,641/287,641` `enginecheck`).
- **Phase 1 · Track 3 (Done, `ab53b72`):** Synchronized `DirectD3d11BeforeSlate` handoff + explicit `AseFrameReceipt` (`268/268` Wine tests).
- **Phase 2 · Track 4 (Queued — after ASA Phase 2 Track 3):** Plug ASE's D3D11/DXBC path into the shared `ark-vk-pipeline` Vulkan 1.3 pass runner for 1:1 ASE visual parity.
- **Streaming & Server Ready for Phase 4:**
  - All-13-maps streaming (`338.5 -> 0.37 GB`, `0.88 ms` p99 origin, `ark-stream.json` normal-Steam gating).
  - Server Wave 10 GC empty->busy handover (`2,072 -> 143.4 ms`, `14.5×` faster; `ARKFIX_FAST_UDP` kept OFF after 40-bot A/B proved stock UDP faster).
  - Offline checks `bun tools/check.ts` (`1.6 s`, `0` flakes) and `6/6` ASE grind matrix complete.

## Live 6-Map Cluster (`ssh game-server`, bare-metal `203.0.113.11` / `play.ark.noisemakerjon.com`)

- **Host:** Intel Xeon E3-1270 v6 (4c/8t @ 3.8–4.2 GHz), `62 GiB` RAM, `63 GiB` zstd zswap, `227 GiB` free disk, **`22 ms` Detroit RTT** (co-hosts ASA `:7877`).
- **Combined 6-Map Footprint (`0` players, 6 mods/map, `0` stalls):** **`1.39 GiB` total RSS** (`1,086.8 MiB` PSS), **`10.38%` idle CPU** (`3.00 Hz` adaptive idle, `120 Hz` active target):
  - `TheIsland` (`:7777`) `248 MiB` · `Ragnarok` (`:7783`) `298 MiB` · `Aberration_P` (`:7785`) `231 MiB` · `Extinction` (`:7787`) `195 MiB` · `Genesis` (`:7791`) `223 MiB` · `Gen2` (`:7795`) `228 MiB`.
- **Control Plane:** `ark-panel.service` (`:8080`, client `v18` signed hot-reload), `vigild` (`:7780`, shadow mode `enforce=off`), resident `stage-theisland` unit.

## Waiting on Jon's Go (Paused Until Approved)

- Promoting Wave 10 `libarkfix.so` (stock UDP) to live `TheIsland` canary / 6-map cluster via `bun tools/vps.ts ship`.
- Opening public port `:8792` for ASE `ark-stream` origin on `203.0.113.11`.
- Pushing local `rust-renderer` commits (`origin/rust-renderer`), sudo `/etc/needrestart` / `zswap` tweaks, or touching `d3d11.dll` in Jon's playable Steam ASE folder.
