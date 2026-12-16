# OpenARK — Live Ground Truth (ASE-Only)

Scope: ARK: Survival Evolved (UE 4.5) only. Capability map and commands live in [README.md](README.md); stage history lives in `git log`.

## Live Cluster & Pure-Rust Boundary

- Live 6-map production cluster (`TheIsland`, `Ragnarok`, `Aberration`, `Extinction`, `Genesis`, `Gen2` on `147.135.6.166`) runs Stock C++ `ShooterGameServer` + `arkfix`/`livemods` permanently (never swap live maps to pure-Rust; Jon, Dec 16). Offsite backups copy every 3 h to `gs://noisemaker-ark-backups`.
- Pure-Rust `ark-server` runs strictly on isolated cloned testmaps (`--from-save`) on separate ports. Measure live PDB RPC and replicated-field completeness directly with `openark server-ledger` and live wire parity with `ark-wire-tool` / `tools/play-proof.ts --scenario full-play` — never track completeness by hand in markdown.

## Computed State Commands

- Live RPC/field completeness: `bun tools/openark.ts server-ledger`
- Queued ships waiting for train: `bun tools/openark.ts train status`
- Active test gate: `bun.exe tools/check.ts`
- Presence check (excludes agent rig): `presence ark --exclude-path openark-accept`
