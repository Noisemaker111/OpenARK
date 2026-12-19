# OpenARK — Live Ground Truth (ASE-Only)

Scope: ARK: Survival Evolved (UE 4.5) only. Capability map and commands live in [README.md](README.md); stage history lives in `git log`.

## Live Cluster & Pure-Rust Boundary

- Live 6-map production cluster (`TheIsland`, `Ragnarok`, `Aberration`, `Extinction`, `Genesis`, `Gen2` on `203.0.113.11`) runs Stock C++ `ShooterGameServer` + `arkfix`/`livemods` permanently (never swap live maps to pure-Rust; Jon, Dec 16). Offsite backups copy every 3 h to `gs://noisemaker-ark-backups`.
- Pure-Rust `ark-server` runs strictly on isolated cloned testmaps (`--from-save`) on separate ports. Measure live PDB RPC and replicated-field completeness directly with `openark server-ledger` and live wire parity with `ark-wire-tool` / `tools/play-proof.ts --scenario full-play` — never track completeness by hand in markdown.

## Computed State Commands

- Live RPC/field completeness: `bun tools/openark.ts server-ledger`
- Queued ships waiting for train: `bun tools/openark.ts train status`
- Active test gate: `bun.exe tools/check.ts`
- Presence check (excludes agent rig): `presence ark --exclude-path openark-accept`

## Rust server continuity

Goal: a survivor can return after a server restart and find the same identity, tribe, possessions and world. Only isolated copies are eligible. Keep evidence under ignored target/ and keep private saves out of Git.

1. Run `cargo test --manifest-path games/evolved/ark-server/Cargo.toml --test save_roundtrip_e2e continuity -- --nocapture`. Require two fresh copies of an unchanged world/profile/tribe fixture, one transfer, process exit, cold rejoin, exact stack identity, count and owner, unrelated state and a rejected wrong expectation. This headless storage test leaves client input, authorization, dedicated server shutdown and client-visible recovery unverified.
2. Work offline from original game behavior, APIs and existing captures. Use `openark stock-compare effects <stock.decoded.jsonl>` for weapon switches. The hydrated container test in `survival_loop_craft_build_e2e` checks Rust deposits and withdrawals, rejected transfers, decoded messages and the saved deposit owner. A corresponding original transfer trace is still missing. Keep this separate from a stock match. Require a deliberately missing effect to fail. Derive checks from the original behavior and reuse them across callers. Measure repeat time. Reserve isolated game runs for specific missing runtime evidence or final validation.
   Run `openark stock-compare offline <raw.jsonl> --save <world.ark> --physics <physnav.bin> --supplement <Content-directory>` for a fresh decode and five comparisons. The Island clone uses the missing Magenta parent, Oviraptor and Troodon actors and status components, and the stone door and frame from the installed Steam manifest. Validate package paths and GUIDs and index the supplement behind installed content. Keep the standalone weapon check separate from the restore replay. The latter follows the same survivor through both inventory responses, holstering the saved crossbow, inventory viewing and three switches without creating items. Save order comes from InventoryItems and EquippedItems. Restore expired stacks against saved world time before joining. The remaining creation-time differences repeat the preceding timed item's value. Windows GetItemNetInfo conditionally writes that field and its constructor leaves it unset. Keep comparing it and seek independent evidence before reproducing incidental memory. The S+ multi-tool settings also differ.
   Initial world comparison retains repeated sightings separately and distinguishes stacked beds by saved BedID. Count only transmitted creature values. In the Island recording 93 maximum health and 68 maximum torpor values agree, with 25 torpor values omitted by both sides. Three links point to thatch pieces never observed in the original capture. Do not assign them by proximity. Water volumes, airborne AI and later actor updates remain unverified. The door test checks access, both swing directions, decoded packets and saved state. Initial door lock flags still differ from the recording. Movement replay applies the pending reply per replication pass. The strict stationary replay has 21 extra replies. Grouping inputs by the first packet acknowledging them leaves nine. Transport receipts cannot establish server tick timing, and this recording contains no travel.
3. Before attributing a difference to an engine, require independent fixture fingerprints, settings, scenario, build identities, clock samples at corresponding input receipts and same-engine repeats. Preserve raw differences. Missing provenance means unverified. Separate control timing variance from reproducible failures. Legacy captures with a reused reference cannot establish alignment.
4. Check concurrent ownership changes, disconnects and interrupted saves against the same evidence. Require one owner and conserved totals. Extend elapsed world time, then vary settings, mods and maps individually. Record CPU, memory and soak failures with world parity. Never reduce simulation work to pass.

Keep one decision active. Stop on source mutation, unsafe isolation or loss. After two identical failures test another explanation. Reuse unchanged builds. Advance only on reproducible observations and record remaining risk.
