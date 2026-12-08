# ark-render State

Updated: 2026-12-08 | Branch: `rust-renderer` (PR #1) | Lead: single long-lived ARK Lead thread

## Live Cluster (`ssh game-server`, `/srv/ark`, 6 maps)

- **Maps:** The Island, Ragnarok, Aberration, Extinction, Genesis Part 1, Genesis Part 2 (staying on Cloud-box VPS; revisit OVH move around 2026-12-14 per Jon's decision). Resident `stage-theisland` (zswap reclaimed) kept warm for ~2 s `arkswarm` staging.
- **Client (`JonsPatch` `v15`):** One-time signed `d3d11.dll` loader (`v1`) + hot-swappable `ark_payload.dll` (`v15`, `1,050 KB` gzip, ~240 ms zero-disconnect hot-reload):
  - Zero-stutter gameplay GC (5-site incremental 2 ms purge replacing `FORCEGCHEAVY` / `UUI_Hub` / `AHibernationManager` pauses: `CollectGarbage` 25.3% -> 0%, 100 ms+ hitches 18 -> 0, median FPS 37 -> 62.5, p99 158 -> 30 ms), zero-copy `Arc<MapAtlas>`, opt-in `-arkprofile` sampler, and live graphics fixes (Epic native `1.00` res scale, `r.ScreenSpaceReflections >= 1`, real `16x` anisotropic filtering, DXGI auto-sized `4.97 GB` texture pool on 8 GB+ GPUs).
  - Clean visuals: seeded death-beacon timestamps + 25 m bag merge + Liang-Barsky beam clipping (eliminating permanent ghost sky lines/streaks), dead-friend corpses filtered from 3D through-wall ESP (kept on 2D map), stale creature outline cleanup, and post-hotswap clutter proxy seeding.
  - 1:1 client/server dino tail & crowded-base collision fix (`dino_collision.rs`, gated on `speaks || NM_Standalone`): `ClientAdjustPosition` rubberband snaps `265 -> 0` (`12,684 cm -> 0.0 cm`) while preserving weapon/projectile hitboxes, wild torso blocking, rafts/vehicles, and platform saddles.
  - Fixed ARK-native Map/Minimap/HUD/Social/Inspect UI: paired-button input capture (zero auto-punching), Hold-`M` condensed glance map + quick-tap `M` full map, ARK UI conflict gating (`IsAnyUIConsumingInput`), vibrant full-color topographic relief tiles + calibrated `0.0°` `pagesTop` alignment + toggleable 10..90 grid & region labels across all 6 maps.
  - Smooth 60–144 Hz local-pawn + 10 Hz interpolated through-rocks friend dots + names + Steam Friends detection; restrained hairline atmospheric death wisp + multi-death-bag tracking with decay timers; live moving creature pings with species/level/distance & corner brackets; right-click admin Teleport Here + Teleport to Friend + keep-inventory Bed Teleport.
  - Server browser overhaul (bounded Steam UDP feed, unlocked filter/refresh controls, Enter-to-search, paced pinned cluster retry).
  - 10× `LoadGameMods` speedup (12-thread bulk pre-reader + `FMemFileHandle`, inline ASCII `FString::EndsWith`, O(K) `FinishObjects`, O(V+E) `GetDependentFunctions`, 0 s same-mod rejoin cache, `DT_NOPREFIX`, top-20 hitch profiler), `<1 ms` live Workshop mod widget detach, and `hitreg.rs` arrow/instigator filter.
- **`liblivemods.so`:** Zero-restart live Workshop mod add & remove (`AddAndDisable`), dino tail & crowded-base collision fix (`dino_collision.rs`: `ECC_PlayerPawn` added to `SkeletalPhysCustomBodyAdditionalIgnores` + tail/wing `bUsesSkelCustomIgnore` + tamed non-vehicle pawn pass-through), hot-swap inotify fd cleanup, automatic old-item -> stacking-mod `RemapItems` converter (`item_remap.rs`), zero-mod spawn skin stripper + one-time existing-pocket sweep + free Cooking Pot/Smithy virtual `"Owned Skins"` wardrobe (`skin_wardrobe.rs`), live `AllowedCheaterSteamIDs.txt` auto-admin (`bCheatEnabled` + `bIsAdmin` + `ClientNotifyAdmin`), multi-death bags, live creature ping tracking, 0 ms instant hitreg, 0%-overhead background telemetry thread, Ragnarok-style wild dino level curve (avg 104.2 on The Island), and `ark-contracts::map_social` 10 Hz player stream + admin `maptp_xy`.
- **`libarkfix.so`:** 2–5× faster Linux server boot (`BIT_LOADFIX`), Server RAM Waves 1–3 (`ram/{cas,malloc_opt,trim,cold}.rs`: `5,871 MiB` stock -> `633–642 MiB` marginal physical RAM/active map, 9.15× smaller, 98.5% cross-server `ArkCas` dedup, 1.76× faster cold boot `159 -> 90 s`, zero-stall hot-swap), Server Active CPU Waves 10–15 (inline PhysX, exact-time adaptive Matinee + LevelScriptActor, 30 Hz decoupled PhysX rigid-body sim keeping 120 Hz hitreg/queries, stationary dino skip, idle RCON/event poll throttling, stock-30Hz world-loop normalization fixing quadratic `10/dt` `PerformanceThrottledTick`, allocation-free `getdents64` `DirWatch`: **active 30p@120Hz all-thread CPU `112.4%` stock / `73.8%` prev -> `15.3%` (`7.35×` vs stock, `9.86×` fewer insn/tick, `17×` less non-GT CPU, `4.0–6.5 ms` p99, idle `4.1%`)**), sub-1 s binary-diff delta handover (`run_delta_slice_route_init` + forked save + `owning_id` receipt), ~45 ms in-process hot-swap, and Ragnarok crash guard.
- **Website, CLI & Tools (`crates/panel`, `tools/`):** One-click website auto-download + auto-stage + zero-restart live mod add/remove, Food/Water/Oxygen/Crafting per-level multipliers, Lethals Reusables vanilla non-reusable engram hiding, 30 s atomic `ark release`, 12 vibrant 1024×1024 map PNGs at `/maps-art/`, live 60-metric server dashboard + 6-Outcome Performance Explorer, `arkswarm` (100/100 live UDP bots in 4.9 MB RAM), `tools/ark-assets.ts` (134,887 assets), and `pdbscan` / `tools/ark-sdk.ts` (32,671 Linux functions).

## Active & Queued Work

- **Shipping Now (`9ba986c`):** Server Active CPU Waves 10–15 (`112.4% -> 15.3%` active all-thread CPU, `7.35×` vs stock, `9.86×` fewer insn/tick) + `livemods` telemetry/build_rules cuts + allocation-free `DirWatch`.
- **Running Neon Sub-Threads:**
  1. `Server Active CPU Wave 16+ (Neon)`: driving remaining `15.3%` active CPU under `<8%` (10 active servers in 1 core).
  2. `Server RAM Wave 4+ — Zero Drift, PhysX/Harvesting Cuts & Sharing (Neon)`: post-SaveWorld re-reclaim, prod `MALLOC_CONF`, PhysX/harvesting cuts, Zygote/sharing toward <450 MiB/map.
- **Queued Next:**
  1. Optional: apply tested "Smart Beauty" `GameUserSettings.ini` on Jon's PC (awaiting Jon's OK) and multi-cluster panel/VPS support if requested.
  2. Install `/etc/needrestart/conf.d/99-no-ark-restart.conf` + `zswap/exclusive_loads=Y` on VPS (needs root/sudo password from Jon).
  3. Client Tier 3 ~2 s same-map fast reconnect (`UEngine::MovePendingLevel`) + Benchmark Master Plan Waves 2B & 3 (`docs/BENCHMARK_MASTER_PLAN.md`).

## Standing Constraints (Do Not Violate)

- **Compute routing (idle PC first for Windows builds/tests; VPS when gaming or for Linux):** Run native Windows DLL builds & unit tests via `compute run --need cpu` (runs on idle PC with automatic yield if Jon starts a game); route Linux `.so` builds, live proofs, and any builds while Jon is gaming to the VPS (`bun tools/vps.ts test`, `bun tools/vps.ts build dll`).
- **Hold on Jon's live playable Steam ARK `d3d11.dll`:** Do not touch Jon's playable Steam folder directly (he has v1 loader installed; client updates ship via signed `publish-client-dll.ts` hot-reload).
- **Zero stray VPS testmaps or Wine clients:** Always clean up testmaps and Wine clients when done.
- **Keep Lead context clean:** Delegate hands-on execution via `delegate_task` (`isolation: "worktree"`, Gemini 4 Neon `thought_level: "high"` or Opus 5.5 `effort: "high"`).
