# Unlanded work worth keeping (Historical Archive — 2026-12-20, pre-Blood stack)

> **Archived reference:** This triage predates the active Blood (`v0.0.19`) stack (`openark-blood-ui/`, `blood/`, `openark-blood-studio/`, `blood-ark-*`). Read these branches only as reverse-engineering references or for narrow fixes to frozen stock-game shims — do not build new Rust features on them.

Branch triage, 2026-12-20. 247 local branches were checked against `main` by patch-id, by
whether their added lines exist on `main`, and (for 74 unclear ones) by reading the code.
232 were already landed, replaced, duplicated or noise and were deleted. Everything deleted
is recoverable: `git for-each-ref refs/archive/2026-12-20` (one ref per old branch, plus
`dirty/<branch>` snapshots of uncommitted worktree edits) and the bundle
`~/.openark/branch-archive/openark-branches-2026-12-20.bundle`.

Before starting work in one of these areas, check the branch below first. Port what you need
onto current `main` (most targets were split or moved since), then delete the branch.

| Area | Branch | What `main` still lacks | Port |
|---|---|---|---|
| Handover | `t3/handover-loses-nothing-2` (fullest), `lead/stack-2026-12-14` | Supply crates survive a handover (bPreventSaving cleared, volumes relinked), delta save, before/after world census. Stopped mid-way (Stage 106 WIP) | medium |
| VPS tooling | `t3/fix-testmap-vps-verbs` (also in `lead/stack-2026-12-14`) | `vps testmap` status/swap/remask/reclaim/fleet, `vps put`/`logs` | medium |
| Sim player | `lead/stack-2026-12-14` | Stage 100 sim player (`tools/sim/{player,runner,harness}.ts`) | hard |
| Tiny storage | `t3/tiny-storage-dedupe-per-map`, `t3/tiny-storage-rig-stream` | Stage 95 per-block mirror that stores each byte once, parallel read-set prefetch, `tiny-joins` cold-join measurement (~3.4k lines) | hard |
| Tiny caps | `t3/streamfix-integration-check` | `ARK_STREAM_L2_MB` disk cap, `ARK_TEXTURE_POOL_MB` RAM cap, FindPackage index detour (may have been dropped on purpose) | easy |
| Client resources | `t3/client-resources-first-principles` + `refs/archive/2026-12-20/dirty/t3/client-resources-first-principles` | Equal-work client scene measurement (`diag/render_work.rs`, `tools/client-work*.ts`); uncommitted small allocator and compact stream block index | easy / hard |
| Agent client | `t3/agent-fps-cap` | 30 fps cap for agent-launched ARK (`-arkfpscap`, `--fps`) | easy |
| Agent client | `wip/pc-clean-2026-12-16/t3-c0a53c28-…` | Station craft and MapTames agent verbs, phantom-player sweep, RPC parameter copy fix (Stage 68) | medium |
| Play commands | `wip/pc-clean-2026-12-16/t3-433aabc2-…` | Stage 71 `openark launch/play/stop/doctor` (may overlap `accept/rig.ts`) | medium |
| Accept rig | `t3/third-rig-slot-room-check` | Third rig slot (`rig-3`), room check for N slots | easy |
| Accept rig | `wip/pc-clean-2026-12-16/t3-e962bbe0-…` | Dino-walk rig driver, `launch --switches` (may be one-off proof tooling) | easy |
| Join debugging | `refs/archive/2026-12-20/dirty/t3/join-wedge-root-cause` | join-loop tool: repeated rig joins, wedge rate, minidump on hang | easy |
| World kit | `refs/archive/2026-12-20/dirty/stage72-world-kit` (worktree `OpenARK-w72`) | `openark world`: give/dino/tp/time/god/level/snapshot/presets for a testmap or rig | easy |
| Movement parity | `wip/falling-zero-time-hit` | Stock `PhysFalling` zero-time hit handling (flag the hit penetrating, one `ResolvePenetration`, no retry, impact gated on `Time < 1`; `IsValidLandingSpot` re-tests `IsWalkable` on the hit). Correct against the client at island-config-volumes 5.16 s, but that capture goes 72 → 87 differing replies on its own: at 5.16 s and 23.10 s the stock server never touches the seabed slope after a swim slide, while Rust ends the swim tick ~0.03 units from it. Fix that gap first (`moves --at 23.09 island-config-volumes` shows the swim and fall sweep hits), then land both | medium |
| Gate | `lead/tooling-dec18` | At most 2 concurrent `check.ts` runs on this PC (gate slot lock) | easy |

Restore a deleted branch: `git branch <name> refs/archive/2026-12-20/<name>`.
