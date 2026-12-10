# ARK 4-Product Architecture (`asa-render` + `ark-render`)

All ARK work across **ARK: Survival Ascended (ASA, UE 5.8.3)** and **ARK: Survival Evolved (ASE, UE 4.5)** is structured as **4 cleanly separated, independently runnable & testable products** sharing one platform, typed SDK generator, and developer toolchain.

> **Core Invariant:** Every product runs and passes its own proof **standalone** (with zero hard dependency on the other 3), and layers cleanly when combined. Zero visual downgrades everywhere (`[!CanSee] -> Zero Work`).

---

## Product Overview

| # | Product | Standalone Guarantee | ASA (`asa-render`) | ASE (`ark-render`) |
| --- | --- | --- | --- | --- |
| **1** | **Client Performance** (`client-perf`) | Runs on a normal full Steam install with **zero streaming** required | `client/crates/asa-client-loader` + `asa-client-prof` (`VERSION.dll` + hot-reload payload) | `crates/ark-loader` + `crates/ark-render` (`d3d11.dll` + hot-reload `ark_payload.dll`, `dxbc`, `vkrhi`) |
| **2** | **Thin-Client Live Streaming** (`live-stream`) | Runs standalone or layered onto Product 1; opt-in gate = `0` overhead when disabled | `client-stream/` (`asa-client-stream`), `client-seed/on-demand-cdn.ts`, `client/crates/asa-iostore`, `asatool lint stream` | `crates/ark-stream`, `crates/ark-texwire`, `crates/ark-render/src/loadfix/stream_file.rs`, `ark_symbols.bin` |
| **3** | **Dedicated Server** (`dedicated-server`) | Runs completely standalone for both stock Steam clients and thin clients | `crates/asa-loader` + `crates/asa-payload` + `crates/asa-abi` + `gcp-node/asa-server.ts` (Wave 9) | `crates/arkfix` + `crates/livemods` + `crates/ark-server-abi` + `crates/panel` (6-map VPS cluster) |
| **4** | **Shared Platform, SDK & Dev Tooling** (`ark-platform`) | Runs completely offline without launching any game binary | `crates/ark-sdk-gen`, `crates/asa-sdk`, `crates/asatool`, `tools/{manifest,check,ship,grind,perf,play,rcon,pulse,issues}.ts` | `crates/arkpdb` (`pdbscan`), `crates/ark-contracts`, `crates/ark-metrics`, `tools/vps.ts`, `tools/bench/run.ts` |

---

## Product 1 — Client Performance (`client-perf`)

Runs on an unmodified full Steam install with **no virtual streaming proxy** required. Delivers Tensor-core DLSS Quality lock, unified `[!CanSee] -> Zero Work` GPU/CPU optimizations, 15 pre-boot RAM cuts, VRAM sawtooth fix (`r.Streaming.LimitPoolSizeToVRAM=0`, `D3D12.AdjustTexturePoolSizeBasedOnBudget=0`), 2 s live payload hot-reload, and per-pass D3D12 GPU profiling — with Clouds, Lumen, VSM, and Nanite 100% ON.

### Standalone Commands & Independence Proof

```bash
# ASA — Build & offline-verify Client Performance standalone (no streaming crates needed)
cargo test --manifest-path client/Cargo.toml -p asa-client-loader -p asa-client-prof
target/release/asatool.exe lint cvar client --table client/crates/asa-client-prof/src/hooks.rs

# ASA — Live hot-reload client payload onto running game (~2 s, zero restart)
bun tools/ship.ts --client

# ASA — Play or benchmark on a normal full install WITHOUT virtual streaming
bun tools/play.ts --no-virtual-ucas --dry-run
bun tools/grind.ts client --tier idle --dry-run   # omits --virtual-ucas -> pure Product 1 proof

# ASE — Build, offline-test (Wine), and live hot-reload standalone (no -arkstream flag)
bun tools/vps.ts test dll
bun tools/vps.ts build dll --release
bun tools/bench/run.ts main-menu                 # stock local install, 0 streaming overhead
```

**Why it is independent:** `asa-client-prof` (`ASA`) and `ark-render` (`ASE`) never require a streaming proxy or custom server. On ASE, `FWindowsPlatformFile` streaming hooks short-circuit on a single relaxed `AtomicBool` load when `-arkstream` / `ARK_STREAM_URL` is unset; on ASA, `asa-client-loader` only mounts the in-process CAS hook when `ASA_VUCAS_PROXY` / `--virtual-ucas` is active.

---

## Product 2 — Thin-Client Live Streaming (`live-stream`)

Shrinks local disk footprint by orders of magnitude (`212.47 GiB -> 25.55 GiB` ASA; `338.54 GB -> 0.54–3.2 GB` ASE with `ark_symbols.bin` + bounded L2 ring) while streaming missing blocks on demand over `$0`-egress SteamPipe / Cloudflare R2 origins, an in-process `MapViewOfFile` local CAS fast-path (`4.7 µs` p50), `>40×` `ark-texwire` texture wire compression, and `<150 ms` static asset closure linting (`0` holes, all 5 critical asset families verified).

### Standalone Commands & Independence Proof

```bash
# ASA — Offline static closure lint (<150 ms, 100.00% block coverage, 0 holes)
target/release/asatool.exe lint stream

# ASA — Offline streaming proxy & on-demand SteamPipe CDN unit proofs
cargo test --manifest-path client-stream/Cargo.toml
bun test client-seed/on-demand-cdn.test.ts client-seed/launch-mp-thin.test.ts client-seed/seed.test.ts

# ASA — Run thin-client streaming standalone (connects to any server, stock or Wave 9)
bun client-seed/launch-mp-thin.ts --mode mp-remote --host <IP:7777> --virtual-ucas --dry-run
bun tools/play.ts --dry-run                      # layers Product 2 + Product 1 safely

# ASE — Offline streaming & compact-symbol proofs (VPS + Wine)
bun tools/vps.ts test ark-stream
bun tools/vps.ts test arkpdb
# ASE — Run standalone read-only origin server + thin client against any ASE install
cargo run --release -p ark-stream -- serve --ark-root "<ARK_STEAM_DIR>"
```

**Why it is independent:** Streaming intercepts storage (`pakchunk99` IoStore / `MapViewOfFile` CAS on ASA; `FWindowsPlatformFile` VFS on ASE) cleanly below gameplay and rendering. A stock client can run with streaming alone, or layer Product 1 performance optimizations on top.

---

## Product 3 — Dedicated Server (`dedicated-server`)

Runs completely standalone for **both unmodified stock Steam clients and thin clients**. On ASA, Wave 9 delivers `1.2 GB` RAM, `4.4%` CPU, `10.7 s` cold boot, `14 ms` `SaveWorld`, `15k` map-wide wild dinos, `1m 44s` cloud golden-image deploy (`e2-standard-4` Spot), and `<5 s` live hot-reload. On ASE, `arkfix` + `livemods` + `panel` run the live 6-map VPS cluster with forked background saves and zero-restart hot-swapping.

### Standalone Commands & Independence Proof

```bash
# ASA — Offline server ABI, prologue & payload proofs (zero client dependency)
cargo test -p asa-abi -p asa-loader -p asa-payload
target/release/asatool.exe verify server
bun test gcp-node/asa-server.test.ts gcp-node/deploy.test.ts

# ASA — Cloud golden-image deploy, live <5 s hot-push, lock-free RCON & 3-tier grind
bun gcp-node/asa-server.ts status
bun gcp-node/asa-server.ts up --deploy-only      # <5 s Wave 9 payload push
bun tools/ship.ts --server                       # 2 s hot-reload server payload
bun tools/rcon.ts ListPlayers                    # <200 ms lock-free Source RCON
bun tools/grind.ts server --tier all --dry-run   # isolated ArkGrind save, 0/30/120 dinos

# ASE — Live 6-map cluster staging, promotion & server proofs
bun tools/vps.ts test arkfix livemods panel
bun tools/vps.ts prove arkfix
bun tools/vps.ts ship --dry-run
```

**Why it is independent:** Server payloads (`asa_payload.dll`, `libarkfix.so`, `liblivemods.so`) speak standard ARK/UE wire protocol — any stock Steam player joins directly with zero client mods installed. Long-term **Layer 3** replaces the C++ server incrementally with a clean-room pure-Rust simulation & replication server behind the same wire contract.

---

## Product 4 — Shared Platform, SDK & Dev Tooling (`ark-platform`)

The developer & automation backbone that makes Products 1–3 **zero-memory-digging**, **sub-second verified**, and **measurably grindable**:

- **Layer 1 Typed SDK (`crates/ark-sdk-gen` + `crates/asa-sdk`):** Reads `target/asatool-index/sdk-server.json` (`12,345` UClasses, `9,173` UScriptStructs, `170,886` FProperties, `36,455` UFunctions) and both `.asaindex` PE indexes (`8,109` client CVars / `7,734` server CVars) to generate zero-dependency, compile-checked Rust in **`<0.4 s`**. Future code writes `PrimalDinoCharacter::targeting_team(ptr)` and `cvars::r_streaming_pool_size()` instead of hand-typed hex offsets. Any game patch triggers one 1-second regeneration and turns field/CVar drift into a compile error.
- **Static Contract Linters (`crates/asatool`):** `asatool verify server`, `asatool lint cvar` (`~6–12 ms`), `asatool lint stream` (`~135 ms`), plus `<50 ms` mmap binary queries (`find`, `fn`, `crash`, `cvar`, `class`, `field`, `ufunc`, `utoc`).
- **Unified Workflow (`manifest -> lint -> ship -> grind`):** `tools/manifest.ts` (`<1 s` warm snapshot), `tools/check.ts` (full offline gate), `tools/ship.ts` (live hot-shipper), `tools/grind.ts` (6-cell `idle/load/heavy × client/server` matrix backed by `history/grind-ledger.jsonl`), `tools/perf.ts`, `tools/play.ts`, `tools/rcon.ts`, `tools/pulse.ts`, `tools/issues.ts`.

### Standalone Commands & Independence Proof

```bash
# Regenerate & byte-verify typed Rust SDK (<0.4 s, zero game launch)
cargo run --release -p ark-sdk-gen
cargo run --release -p ark-sdk-gen -- --check
cargo run --release -p ark-sdk-gen -- --classes PrimalDinoCharacter,ShooterGameUserSettings
cargo test -p ark-sdk-gen -p asa-sdk

# Full offline platform loop (manifest -> lint -> check -> grind report)
bun tools/manifest.ts
bun tools/check.ts --allow-running
bun tools/grind.ts report --diff
bun tools/pulse.ts
```

---

## ASE + ASA Unification Blueprint (Shared-Crate Extraction Roadmap)

Both repos (`ark-render` for ASE and `asa-render` for ASA) solve the exact same 4 problems on UE 4.5 and UE 5.8.3. Rather than duplicating engine-agnostic infrastructure across two repos, shared capabilities extract cleanly into reusable crates:

| Shared Crate | What It Unifies Across ASE & ASA | Current Implementations to Consolidate |
| --- | --- | --- |
| **`ark-sdk-gen`** | Multi-backend typed Rust SDK generator: **PDB backend** (ASE `ShooterGame.pdb` / `arkpdb`) + **UE5 reflection JSON & `.asaindex` backend** (ASA `sdk-server.json` + PE ctors) emitting identical typed field/ufunc/CVar APIs | `asa-render/crates/ark-sdk-gen` + `ark-render/crates/arkpdb` |
| **`ark-hotreload`** | Atomic DLL / `.so` loader, versioned ABI handshake, Ed25519 signature verification, safe quiesce + live 2 s payload swap | `asa-render/crates/asa-loader`, `client/crates/asa-client-loader`, `ark-render/crates/ark-loader` |
| **`ark-cas`** | Bounded persistent single-file L2 ring cache (`ARKL2IDX` SHA-256 index), in-process `MapViewOfFile` zero-IPC fast path (`4.7 µs` p50), coalesced HTTP Range / SteamPipe / R2 origin client, `ark-texwire` codec framing | `asa-render/client-stream` + `client/crates/asa-iostore` + `ark-render/crates/ark-stream` + `ark-texwire` |
| **`ark-telemetry`** | Lock-free 1 Hz JSONL metric snapshots, GPU/CPU pass histograms, VEH/signal crash RVA enrichment, and 6-cell grind ledger schema (`history/grind-ledger.jsonl`) | `asa-render/tools/{grind,perf,issues}.ts` + `ark-render/crates/ark-metrics` |

### Zero-Memory-Digging Roadmap (Layers 1 -> 3)

1. **Layer 1 (Shipped Here) — Typed Generated SDK:** `ark-sdk-gen` -> `asa-sdk` (`classes`, `ufuncs`, `cvars`, build fingerprint). Zero new manual hex offsets in client or server Rust code.
2. **Layer 2 (Next) — Shared Engine-Agnostic Crates + Auto-Generated Detour Specs:** Migrate `asa-client-prof` and `asa-payload` onto `asa-sdk` types, extract `ark-hotreload`, `ark-cas`, and `ark-telemetry`, and add PDB backend to `ark-sdk-gen` for ASE (`crates/ase-sdk`).
3. **Layer 3 (Long-Term) — Clean-Room Rust Dedicated Server:** Incrementally replace UE server subsystems (hibernation, NPC zone simulation, SQLite save/load, replication) with pure-Rust modules validated against the exact same `grind.ts` 6-cell matrix and stock client wire protocol.
