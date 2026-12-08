# ark-render State

Updated: 2026-12-07 | Branch: `rust-renderer` (PR #1) | Lead: single long-lived ARK Lead thread

## Live Cluster (`ssh game-server`, `/srv/ark`, 6 maps)

- **Maps:** The Island, Ragnarok, Aberration, Extinction, Genesis Part 1, Genesis Part 2 (staying on Cloud-box VPS; revisit OVH move around 2026-12-14 per Jon's decision).
- **Client (`JonsPatch`):** One-time signed `d3d11.dll` loader (`v1`, `fcabdfa68d0e`) + hot-swappable `ark_payload.dll` (`v8` shipping now: `4.4x` smaller wire download at `830 KB` gzip / `1,986 KB` raw, cold-asset parallel pre-warmer + `OpenRead`/`FileSize`/`GetTimeStamp` fast-miss, Alt-Tab/click-to-focus fix, live off-thread 8-phase Join Progress Overlay, downward-arrow flyer-safe pings, top-right update HUD toast, and deep GPU/VRAM/1%-low telemetry). Unfinished custom map/minimap/HUD/inspect UI is gated OFF by default (`ARK_CUSTOM_MAP_UI=1` opt-in) while rebuilding to 100% native ARK UI assets.
- **`liblivemods.so`:** Instant 0 ms hitreg (keep-alive + `ApplyPointDamage` fallback), zero-poll inotify, 60-metric continuous live server telemetry (`telemetry-latest.json` + daily JSONL), tribe/friend map sharing relay, spawn atlas (`map-atlas.json`), survivor suicide, O(1) `AL_BEDS` & bed wake-up, player stream, and loadout/pet/mount inspect.
- **`libarkfix.so`:** ~40% fewer game-thread instructions/tick (150 m adaptive tick + Matinees full rate + 10 Hz repopulation), 36 ms in-process hot-swap host, instant post-crash rejoin, and the `AWorldSettings::Tick` (`0x299f5a7`) split-save handover unstasis crash guard.
- **Website, CLI & Tools (`crates/panel`, `tools/`):** Fully untangled onto compiler-checked `ark-contracts`, `ark-metrics` (158 metrics + store + CLI), and `ark-server-abi`, zero poll loops, live 60-metric per-map server dashboard (`/ark#system`), 6-Outcome Performance Explorer (`/ark#performance`), gzipped payload/atlas routes, 12 official 1024×1024 map PNGs live at `/maps-art/`, instant 134,887-asset catalog (`tools/ark-assets.ts`, 65 ms search), and 55-class auto-generated PDB SDK (`pdbscan sdk`, 136 ms dump/diff/search).

## Active & Queued Work

- **Shipping Now:** Unified `bun tools/vps.ts ship` rolling out panel + all 6 maps (`libarkfix.so` + `liblivemods.so`) + shrunk signed client payload `v8`.
- **Active — Benchmark Wave 2A (`crates/arkswarm/`):** Real-protocol 1–1,000 player UDP bot swarm for real capacity-cliff curves (`docs/BENCHMARK_MASTER_PLAN.md`).
- **Active — `$reflect` Subagent Detour Audit:** Measuring where today's subagents drove 4x distance so we eliminate every recurring detour (starting with shared VPS `sccache` + `vps.ts test dll`).
- **Queued Next:**
  1. Rebuild custom Map/Minimap/HUD/Inspect UI using ARK's real cooked `UTexture2D` panels, 11 stat icons, `UPrimalItem::ItemIcon`, 6 rarity colors, and Pteranodon/mount stats (`ark-native-ui-blueprint.md`), preview offline over a real ARK screenshot for Jon's approval.
  2. Client GPU + Frame-Pacing matrix (D3D11 vs Vulkan) and 1→1,000 player capacity optimization (`docs/BENCHMARK_MASTER_PLAN.md`).

## Standing Constraints (Do Not Violate)

- **Compute routing (idle PC first for Windows builds/tests; VPS when gaming or for Linux):** Run native Windows DLL builds & unit tests via `compute run --need cpu` (runs on idle PC with automatic yield if Jon starts a game); route Linux `.so` builds, live proofs, and any builds while Jon is gaming to the VPS (`bun tools/vps.ts test`, `bun tools/vps.ts build dll`).
- **Hold on Jon's live playable Steam ARK `d3d11.dll`:** Do not touch Jon's playable Steam folder directly (he has v1 loader installed; client updates ship via signed `publish-client-dll.ts` hot-reload).
- **Zero stray VPS testmaps or Wine clients:** Always clean up testmaps and Wine clients when done.
- **Keep Lead context clean:** Delegate hands-on execution via `delegate_task` (`isolation: "worktree"`, Gemini 4 Neon `thought_level: "high"` or Opus 5.5 `effort: "high"`).
