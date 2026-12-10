# ARK 4-Product Architecture — ASE Map (`ark-render` <-> `asa-render`)

All ARK work across **ARK: Survival Evolved (ASE, UE 4.5, this repo)** and **ARK: Survival Ascended (ASA, UE 5.8.3, `../asa-render`)** is structured as **4 cleanly separated, independently runnable & testable products** sharing one unified platform & developer toolchain.

> **Canonical Cross-Repo Spec:** See [`asa-render/docs/PRODUCTS.md`](../../asa-render/docs/PRODUCTS.md) for the full ASE + ASA architecture, Layer 1–3 zero-memory-digging SDK roadmap (`ark-sdk-gen` / `asa-sdk`), and shared-crate extraction plan (`ark-hotreload`, `ark-cas`, `ark-telemetry`, `ark-sdk-gen`).

---

## How ASE (`ark-render`) Maps to the 4 Independent Products

| # | Product | Standalone Guarantee | ASE Crates & Tools (`ark-render`) | Standalone Proof Commands |
| --- | --- | --- | --- | --- |
| **1** | **Client Performance** (`client-perf`) | Runs on a normal full Steam install with **zero streaming** (`-arkstream` unset -> single `AtomicBool` skip, `0` overhead) | `crates/ark-loader` (`d3d11.dll`), `crates/ark-render` (`ark_payload.dll`: `cpufix`, `visfix`, `chunkmerge`, `browserfix`, `hitreg`, `vulkan`), `crates/dxbc`, `crates/vkrhi`, `crates/vkcheck`, `crates/difftest` | `bun tools/vps.ts test dll`<br>`bun tools/vps.ts build dll --release`<br>`bun tools/bench/run.ts main-menu` |
| **2** | **Thin-Client Live Streaming** (`live-stream`) | Runs standalone (`338.54 GB -> 0.54–3.2 GB`, `0` local `SeekFreeContent`) or layered onto Product 1; opt-in via `-arkstream=<url>` / `ARK_STREAM_URL` | `crates/ark-stream` (TCP + HTTP/R2 `206` Range origin, persistent L2 ring `ARKL2IDX`), `crates/ark-texwire` (`>40×` texture wire codecs), `crates/ark-render/src/loadfix/{stream_file,file_index}.rs`, `crates/arkpdb/src/compact_symbols.rs` (`22.8 KiB` `ark_symbols.bin`) | `bun tools/vps.ts test ark-stream`<br>`bun tools/vps.ts test arkpdb`<br>`cargo run --release -p ark-stream -- serve --ark-root "<ARK>"` |
| **3** | **Dedicated Server** (`dedicated-server`) | Runs completely standalone on the 6-map VPS cluster (`ssh game-server`) for **both stock Steam clients and thin clients** | `crates/arkfix` (`libarkfix.so`: forked saves, adaptive tick, perf patches), `crates/livemods` (`liblivemods.so`: live mod mount, high-rate sync, hit judge), `crates/ark-server-abi`, `crates/panel` (`ark` CLI + cluster web) | `bun tools/vps.ts test arkfix livemods panel`<br>`bun tools/vps.ts prove arkfix`<br>`bun tools/vps.ts ship --dry-run` |
| **4** | **Shared Platform, SDK & Dev Tooling** (`ark-platform`) | Runs offline without launching the game; unifies PDB/reflection codegen, contract checks & benchmarks across ASE and ASA | `crates/arkpdb` (`pdbscan` + PDB layout codegen), `crates/ark-contracts`, `crates/ark-metrics`, `crates/arkrcon`, `tools/vps.ts`, `tools/bench/run.ts` (pairs with ASA `crates/ark-sdk-gen` + `crates/asa-sdk` + `crates/asatool`) | `bun tools/vps.ts test arkpdb ark-contracts ark-metrics`<br>`bun test tools/vps.test.ts`<br>`target/release/pdbscan.exe client find ...` |

---

## Product Independence Rules (ASE)

1. **Product 1 (`client-perf`) without Product 2:** Launching `ShooterGame.exe` on a full Steam install without `-arkstream` / `ARK_STREAM_URL` executes zero streaming allocations or network I/O.
2. **Product 2 (`live-stream`) standalone or layered:** `ark-stream serve` + `ark_symbols.bin` boots `ShooterGame.exe` to `TheIsland` in `0.54–1.95 GB` local disk (`docs/ASE_THIN_CLIENT_PROOF.md`) against any ASE server (stock or `arkfix`).
3. **Product 3 (`dedicated-server`) for any client:** `arkfix` + `livemods` speak stock ASE wire protocol; players on unmodified Steam installs join live cluster maps seamlessly (`docs/server.md`).
4. **Product 4 (`ark-platform`) shared extraction path:** `arkpdb` (PDB layout extraction) + `asa-render/crates/ark-sdk-gen` (UE5 reflection + `.asaindex` codegen) converge into one multi-backend typed SDK generator (`ark-sdk-gen` -> `asa-sdk` / `ase-sdk`), alongside shared `ark-hotreload`, `ark-cas`, and `ark-telemetry` crates.
