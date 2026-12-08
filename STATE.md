# ark-render State

Updated: 2026-12-08 | Branch: `rust-renderer` (PR #1) | Lead: single long-lived ARK Lead thread

## Live Cluster (`ssh game-server`, `/srv/ark`, 6 maps)

- **Maps:** The Island, Ragnarok, Aberration, Extinction, Genesis Part 1, Genesis Part 2 (staying on Cloud-box VPS; revisit OVH move around 2026-12-14 per Jon's decision). Resident `stage-theisland` (zswap reclaimed) kept warm for ~2 s `arkswarm` staging.
- **Client (`JonsPatch` `v10`):** One-time signed `d3d11.dll` loader (`v1`) + hot-swappable `ark_payload.dll` (`v10`, `971 KB` gzip, ~240 ms zero-disconnect hot-reload):
  - Fixed ARK-native Map/Minimap/HUD/Social/Inspect UI: paired-button input capture (zero auto-punching), Hold-`M` condensed glance map + quick-tap `M` full map, ARK UI conflict gating (`IsAnyUIConsumingInput`), vibrant full-color topographic relief tiles + calibrated `0.0°` `pagesTop` alignment + toggleable 10..90 grid & region labels across all 6 maps.
  - Smooth 60–144 Hz local-pawn + 10 Hz interpolated through-rocks friend dots + names + Steam Friends detection; restrained hairline atmospheric death wisp + multi-death-bag tracking with decay timers; live moving creature pings with species/level/distance & corner brackets; right-click admin Teleport Here + Teleport to Friend + keep-inventory Bed Teleport.
  - Server browser overhaul (bounded Steam UDP feed, unlocked filter/refresh controls, Enter-to-search, paced pinned cluster retry).
  - 10× `LoadGameMods` speedup (12-thread bulk pre-reader + `FMemFileHandle`, inline ASCII `FString::EndsWith`, O(K) `FinishObjects`, O(V+E) `GetDependentFunctions`, 0 s same-mod rejoin cache, `DT_NOPREFIX`, top-20 hitch profiler), `<1 ms` live Workshop mod widget detach, and `hitreg.rs` arrow/instigator filter.
- **`liblivemods.so`:** Zero-restart live Workshop mod add & remove (`AddAndDisable`), automatic old-item -> stacking-mod `RemapItems` converter (`item_remap.rs`), zero-mod spawn skin stripper + one-time existing-pocket sweep + free Cooking Pot/Smithy virtual `"Owned Skins"` wardrobe (`skin_wardrobe.rs`), live `AllowedCheaterSteamIDs.txt` auto-admin (`bCheatEnabled` + `bIsAdmin` + `ClientNotifyAdmin`), multi-death bags, live creature ping tracking, 0 ms instant hitreg, 0%-overhead background telemetry thread, Ragnarok-style wild dino level curve (avg 104.2 on The Island), and `ark-contracts::map_social` 10 Hz player stream + admin `maptp_xy`.
- **`libarkfix.so`:** 2–5× faster Linux server boot (`BIT_LOADFIX`), sub-1 s binary-diff delta handover (`run_delta_slice_route_init` + forked save + `owning_id` receipt), ~40% fewer game-thread instructions/tick, ~45 ms in-process hot-swap, and Ragnarok crash guard.
- **Website, CLI & Tools (`crates/panel`, `tools/`):** One-click website auto-download + auto-stage + zero-restart live mod add/remove, Food/Water/Oxygen/Crafting per-level multipliers, Lethals Reusables vanilla non-reusable engram hiding, 30 s atomic `ark release`, 12 vibrant 1024×1024 map PNGs at `/maps-art/`, live 60-metric server dashboard + 6-Outcome Performance Explorer, `arkswarm` (100/100 live UDP bots in 4.9 MB RAM), `tools/ark-assets.ts` (134,887 assets), and `pdbscan` / `tools/ark-sdk.ts` (32,671 Linux functions).

## Active & Queued Work

- **Shipping Now:** Atomic zero-disconnect rollout `v10` (`915294b`) across website, all 6 maps, and live clients; immediately followed by live zero-restart removal of Better Map (`2863707757`) + live add of Meat Spoiler (`569786012`) & Ultra Stacks (`761535755`) + automatic Raw Prime Meat stack conversion.
- **Queued Next:**
  1. Install `/etc/needrestart/conf.d/99-no-ark-restart.conf` + player-safe `/usr/local/sbin/ark-reclaim-cold` on VPS (needs root/sudo password from Jon or root SSH before Wed Dec 9 12:30 AM EST).
  2. Client Tier 3 ~2 s same-map fast reconnect (`UEngine::MovePendingLevel`) + `mimalloc` behind `mallocfix.rs`.
  3. Benchmark Master Plan Waves 2B & 3 (`docs/BENCHMARK_MASTER_PLAN.md`): world scenario seeder + 1→100 Stock-vs-Ours scaling curve + D3D11 vs Vulkan client GPU/VRAM/1%-low matrix (on idle PC / cloud GPU).

## Standing Constraints (Do Not Violate)

- **Compute routing (idle PC first for Windows builds/tests; VPS when gaming or for Linux):** Run native Windows DLL builds & unit tests via `compute run --need cpu` (runs on idle PC with automatic yield if Jon starts a game); route Linux `.so` builds, live proofs, and any builds while Jon is gaming to the VPS (`bun tools/vps.ts test`, `bun tools/vps.ts build dll`).
- **Hold on Jon's live playable Steam ARK `d3d11.dll`:** Do not touch Jon's playable Steam folder directly (he has v1 loader installed; client updates ship via signed `publish-client-dll.ts` hot-reload).
- **Zero stray VPS testmaps or Wine clients:** Always clean up testmaps and Wine clients when done.
- **Keep Lead context clean:** Delegate hands-on execution via `delegate_task` (`isolation: "worktree"`, Gemini 4 Neon `thought_level: "high"` or Opus 5.5 `effort: "high"`).
