# ark-render State

Updated: 2026-12-07 | Branch: `rust-renderer` (PR #1) | Lead: single long-lived ARK Lead thread

## Live Cluster (`ssh game-server`, `/srv/ark`, 6 maps)

- **Maps:** The Island, Ragnarok, Aberration, Extinction, Genesis Part 1, Genesis Part 2 (staying on Cloud-box VPS; revisit OVH move around 2026-12-14 per Jon's decision).
- **Client (`JonsPatch`):** One-time signed `d3d11.dll` loader (`v1`, `fcabdfa68d0e`) + hot-swappable `ark_payload.dll` (`v7` live; v8 ready on `rust-renderer` with `OpenRead` fast-miss, HUD update toast, downward-arrow crosshair/flyer pings, and native custom map/minimap/HUD/drawings/spawn explorer). Product decision (Jon 2026-12-07): keep map & pings in the auto-updating DLL (no 500 GB ARK Dev Kit).
- **`liblivemods.so`:** `9330de751f78` live on 5/6 maps (`102a346f6d98` on Ragnarok); `rust-renderer` adds instant 0 ms hitreg (no 300 ms delay, `TornOffLifeSpan` keep-alive + `ApplyPointDamage` fallback), tribe/friend map waypoint & drawing relay, and live dino/resource spawn atlas (`map-atlas.json`).
- **`libarkfix.so`:** Ready on `rust-renderer`: ~40% fewer game-thread instructions/tick (150 m adaptive tick + Matinees full rate + 10 Hz repopulation), 36 ms in-process hot-swap host, instant post-crash rejoin, and the `AWorldSettings::Tick` (`0x299f5a7`) split-save handover unstasis crash guard.
- **Website, CLI & Tools (`crates/panel`, `tools/`):** Fully untangled onto shared typed `crates/ark-contracts` and `crates/ark-server-abi`, zero poll loops (`inotify`/`pidfd`/`watch-run`), typed Bun `tools/bench/winclient.ts` running natively on VPS (`bun 1.4.5`), `ark env` / `bun tools/vps.ts info` (<300 ms), `/api/map/{map}/atlas.json` + `/maps-art/{file}`, and unified `bun tools/vps.ts ship`.

## Active & Queued Work

- **Active — Track M-v2-Server (`crates/livemods/`):** `arkmods suicide` (`HurtMe`/`Suicide` on survivor), O(1) `AL_BEDS` streaming & bed wake-up, server-controlled player/friendly stream (`map_players_visible`), live player loadout/shoulder-pet/mount inspect, and admin teleport.
- **Active — Track M-v2-Client (`crates/ark-render/`):** Pure `DrawCmd` pipeline + offline HTML5 UI preview sandbox (visually inspectable without launching ARK), death skull waypoint + per-waypoint light beams/guiding arrows, 4-click skull suicide modal, clickable bed wake-up modal, distance-scaled through-walls friendly overhead ESP, and right-click player inspect with live animated 3D `UPreviewImage` character/pet/mount preview.
- **Next (immediately after M-v2 merges):**
  1. Visually inspect the offline HTML UI preview sandbox and show Jon via `html_render`.
  2. Fresh Neon `$untangle-codebase` Step 5 verification audit across the refactored repo.
  3. Run unified `bun tools/vps.ts ship` once Jon is off live maps (or hot-swap safely on empty maps + live client payload publish).
- **Queued Backlog:**
  1. Investigate remaining 124 s join freeze (`HITCH #37`) and Alt-Tab focus issue from Jon's live session log.
  2. Server RAM reduction toward 6–9 GB floor and post-Track-2 busy-server CPU hotspots.

## Standing Constraints (Do Not Violate)

- **No local `cargo build` / `cargo test` or agent GPU tests on Jon's PC:** Route all builds and tests to the VPS (`bun tools/vps.ts test`, `bun tools/vps.ts build dll`, or `compute run --need cpu`).
- **Hold on Jon's live playable Steam ARK `d3d11.dll`:** Do not touch Jon's playable Steam folder directly (he has v1 loader installed; client updates ship via signed `publish-client-dll.ts` hot-reload).
- **Zero stray VPS testmaps or Wine clients:** Always clean up testmaps and Wine clients when done.
- **Keep Lead context clean:** Delegate hands-on execution via `delegate_task` (`isolation: "worktree"`, Gemini 4 Neon `thought_level: "high"` or Opus 5.5 `effort: "high"`).
