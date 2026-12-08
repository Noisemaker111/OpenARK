# ark-render State

Updated: 2026-12-07 | Branch: `rust-renderer` (PR #1) | Lead: single long-lived ARK Lead thread

## Live Cluster (`ssh game-server`, `/srv/ark`, 6 maps)

- **Maps:** The Island, Ragnarok, Aberration, Extinction, Genesis Part 1, Genesis Part 2 (staying on Cloud-box VPS; revisit OVH move around 2026-12-14 per Jon's decision).
- **Client (`JonsPatch`):** One-time signed `d3d11.dll` loader (`v1`, `fcabdfa68d0e`) + hot-swappable `ark_payload.dll` (`v7`, `f5ac05790a7f`) with hardened mid-game hot-swap, 1 MB/s client upload rate, 0.6 s server listing, and router-safe joins.
- **`liblivemods.so`:** `9330de751f78` live on 5/6 maps (`102a346f6d98` on Ragnarok after supervisor rollback; next unified `ship` aligns all 6) — zero-poll inotify, 1 MB/s & 1000 Hz sync within 150 m, live animated server hitboxes, crossbow/longneck reload-stuck fix, client-assisted arrow hit judge, and live ~1–5 s in-server client DLL hot-reload broadcast.
- **`libarkfix.so`:** Ready on `rust-renderer` (`0162059`), awaiting the first unified `bun tools/vps.ts ship` after Track E lands: ~40% fewer game-thread instructions/tick (150 m adaptive tick + Matinees full rate + 10 Hz repopulation), 36 ms in-process hot-swap host, instant post-crash rejoin, and the `AWorldSettings::Tick` (`0x299f5a7`) split-save handover unstasis crash guard.
- **Website & CLI (`crates/panel`):** Upgraded Performance, Guide, Cluster, and System views (desktop & mobile verified), rotated `<Map>_2.log` + `.ark` disk-mtime canary proof, cross-generation rollback, combined-promote multi-hash blocking, unified `ark stage all` / `ark promote all` (parallel post-canary rollout), and one-call `bun tools/vps.ts test` (1.1 s warm across all 3 Linux crates).

## Active & Queued Work

- **Active — Track E (`t3/preflight-watchdog`):** Millisecond preflight contract (dynamic installed-map check, free slot, free RAM, DLL presence) and real phase-progress watchdog (hitches/heartbeats never reset deadlines; <1 s abort on travel failure or menu bounce) in `tools/bench/winclient.sh` and `tools/vps.ts`.
- **Next (immediately after Track E merges):** Run `bun tools/vps.ts ship --skip-client` to roll out the upgraded website, unified CLI, `libarkfix.so` (with Ragnarok unstasis guard + 40% CPU cut), and `liblivemods.so` across all 6 maps in one proven pass.
- **Queued Backlog:**
  1. Loop-ROI `watch-run` upgrade across `tools/vps.ts` and `tools/bench/` (eliminate remaining poll loops and bare `tail -f` / `pgrep` waits using `watch-run` on `ssh game-server`).
  2. Server RAM reduction toward the 6–9 GB floor and post-Track-2 busy-server CPU hotspots.
  3. Real root prevention of duplicate live actor replacement in `arksplit.rs` / `handover.rs` (once Jon approves world-state handover semantics; currently safely guarded by `unstasis.rs`).

## Standing Constraints (Do Not Violate)

- **No local `cargo build` / `cargo test` or agent GPU tests on Jon's PC:** Route all builds and tests to the VPS (`bun tools/vps.ts test`, `bun tools/vps.ts build dll`, or `compute run --need cpu`).
- **Hold on Jon's live playable Steam ARK `d3d11.dll`:** Do not install or modify `d3d11.dll` in Jon's playable Steam folder while 4th Wall aligns with Jon on isolation.
- **Zero stray VPS testmaps or Wine clients:** Always clean up testmaps (`ark testmap down <name> --purge`) and Wine clients when done.
- **Keep Lead context clean:** Delegate hands-on execution via `delegate_task` (`isolation: "worktree"`, Opus 5.5 `effort: "high"` or Gemini 4 Neon `thought_level: "high"`).
