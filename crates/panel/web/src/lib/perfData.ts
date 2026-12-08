// Verified Stock-vs-Ours baseline rows and "What we updated" changelog for the Performance tab.
// Every number comes from docs/PERF.md, STATE.md, or verified benchmark commits. Live DB curves and
// runs from `/api/metrics/compare` automatically augment and supersede these once sweeps are ingested.
//
// Updating after a new perf wave (e.g. Server RAM Wave 4+, Server CPU Wave 16+):
//   1. Prepend a new entry to `PERF_UPDATES` (keep newest date first).
//   2. Update the matching `*_COMPARE` / `*_WINS` rows below (and `BASELINE_SCALING` if 30p server numbers move).

import type { HumanOutcomeId, ScalingPoint } from "./types";

export interface Compare {
  what: string;
  unit: string;
  stock: number;
  ours: number;
  /** Lower is better for times, memory and CPU; higher for FPS or compression ratios. */
  higherBetter?: boolean;
  /** What the gain is called, e.g. "shorter" for a hitch; "faster" or "less" otherwise. */
  word?: string;
  how: string;
}

export interface WinRow {
  what: string;
  before: string;
  after: string;
  outcome: string;
}

export type PerfUpdateArea = "server" | "client" | "ops";

export interface PerfUpdate {
  id: string;
  /** ISO date (YYYY-MM-DD), newest first. */
  date: string;
  area: PerfUpdateArea;
  /** Short plain-English scope label shown alongside the date. */
  scope: string;
  title: string;
  /** Headline before → after numbers verified against docs/PERF.md or commit proof. */
  headline: string;
  /** Plain-English summary of what players or hosts get. */
  detail: string;
  /** Matching outcome section on this page to jump to for full numbers. */
  outcome: HumanOutcomeId;
  /** Short git commit SHA where the change landed (or "shipping" for companion changes). */
  commit: string;
}

export interface ClientGpuBaselineRow {
  id: string;
  config: string;
  build: "Stock" | "Ours (v15)";
  medianFps: string;
  onePctLow: string;
  p95p99: string;
  hitches100ms: string;
  gameMs: string;
}

// Chronological log of every shipped performance & smoothness update (newest first).
export const PERF_UPDATES: PerfUpdate[] = [
  {
    id: "server-ram-wave-8",
    date: "2026-12-08",
    area: "server",
    scope: "Server RAM & Boot · Wave 8 (Lazy QueryOnly PhysX)",
    title: "Cut Gen2 uncompressed RAM by 9.56 GB (-70%) & boot by 68 s",
    headline: "Gen2 13,730 → 4,172 MB RSS (-70%) · Island 79.5 s boot",
    detail:
      "Eliminated all 1,832,260 query-only ISM PhysX bodies on Gen2 (917k deferred behind a hot-swap-persistent 2D grid + BVH spatial query bridge, plus 945k zero-shape dead body shells skipped) while keeping 100% of solid collision bodies native in PhysX (256/256 ray/overlap/sweep parity, 0 mismatches). Cut Gen2 uncompressed heap by another 1.73 GB to 3,614 MB alloc / 4,172 MB RSS and sped up cold boot 27–32% (Gen2 252 → 185 s, Island 116 → 79.5 s).",
    outcome: "hosting_economics",
    commit: "854a144",
  },
  {
    id: "server-ram-wave-7",
    date: "2026-12-08",
    area: "server",
    scope: "Server RAM · Wave 7 (Lazy Foliage + Visuals)",
    title: "Cut Gen2 uncompressed RAM by 7.86 GB total (-57.3%) via lazy foliage",
    headline: "Gen2 13,730 → 5,869 MB RSS (-57%) · Island 2,537 MB (-57%)",
    detail:
      "Deferred 6.68M Gen2 / 950k Island foliage harvesting entries and octree nodes into a hot-swap-persistent 2D spatial index (materializing on touch/save; 256/256 spatial parity, -1,316 MB Gen2 / -190 MB Island). Destroyed 68,018 dead server ParticleSystem & Audio components, deduped ANPCZoneManager floor lists & CDO dino arrays, and freed non-CDO SnapshotPoses & editor MenuCategories (-282 MB more on Gen2; 4,001 MB ArkCas @ 99.52% dedup).",
    outcome: "hosting_economics",
    commit: "9120880",
  },
  {
    id: "server-cpu-waves-21-25",
    date: "2026-12-08",
    area: "server",
    scope: "Server CPU · Waves 21–25 (Island + Gen2)",
    title: "15–17× less active server CPU — Gen2 brought to Island parity",
    headline: "Island 0.60 ms GT (~7.2% CPU) · Gen2 12.93 → 0.74 ms GT (17.5×)",
    detail:
      "Fixed 8 Gen2 hazard volumes burning 55–62% of active GT at 120 Hz via FTimerManager, added dynamic-aware PhysX stepping (zero active bodies → 2 Hz sim, 120 Hz hitreg intact), O(new) L1 AABB pre-index cutting underwater/ship PhysX scans 61–84%, 16 B FastMeta tick prefilter, and zero-hitch item_remap/dino_collision. Island hit 0.60 ms GT / 2.1 ms p99 / 2.9% idle; Gen2 dropped 12.93 → 0.74 ms GT / 66.1 → 3.24 ms p99 / 3.49% idle.",
    outcome: "player_capacity",
    commit: "096135d",
  },
  {
    id: "server-ram-waves-5-6",
    date: "2026-12-08",
    area: "server",
    scope: "Server RAM · Waves 5–6 (Gen2)",
    title: "Cut Gen2 uncompressed RAM by 6.3 GB (-46%) & added swap-headroom guard",
    headline: "13,730 → 7,418 MB uncompressed · 99.51% Gen2 dedup",
    detail:
      "Offloaded all 242,933 baked Gen2 Detour NavMesh tiles (2,336 MB) into shared ArkCas (3,994 MB shared @ 99.51% dedup across maps), freed 107 MB dead ISM ResponseArrays, 56 MB Detour link chunks, and patched an unbounded 58 MB SpawnActor debug string leak. Added a swap-headroom guard so background reclaim never spills to disk swap or spins CPU when swap is full.",
    outcome: "hosting_economics",
    commit: "e118bca",
  },
  {
    id: "server-cpu-waves-16-20",
    date: "2026-12-08",
    area: "server",
    scope: "Server CPU · Waves 16–20",
    title: "Broke 10× active server CPU (10+ active maps in 1 server's CPU)",
    headline: "112.4% → ~10.6% CPU (10.6×) · 0.95 ms GT · 4.3 ms p99",
    detail:
      "Removed hot game-thread TLS/RefCell lookups, normalized GameState/GameMode/WorldSettings/DayCycleManager to stock 30 Hz (fixing quadratic 16× actor scans), added adaptive wild AI/buffs, guarded 272-level movie-scene scans, made tick prefiltering L1d-clean, and replaced dino_collision's 2 s full scan with O(new) incremental tracking (-31% all-thread CPU / -40.6% GT vs Wave 15, 3.55× less tracked tick work, idle 3.3%).",
    outcome: "player_capacity",
    commit: "41b3281",
  },
  {
    id: "server-ram-wave-4",
    date: "2026-12-08",
    area: "server",
    scope: "Server RAM · Wave 4",
    title: "Zero-drift SaveWorld reclaim & PhysX mesh sharing across maps",
    headline: "60× fewer save faults · 1,185 MB shared (98.52% dedup)",
    detail:
      "Low-priority background worker protects the ~333 MB read-hot working set and re-reclaims only cold pages after SaveWorld (378 → 803 → 371 MiB instead of drifting +470 MiB–1 GB; 133,678 → 2,232 major faults). Offloaded PhysX TriangleMesh/RTree/ConvexMesh & ISM reorder tables into shared ArkCas, freed 31 MB editor buffers, and wired 2-arena jemalloc into prod configs (~515–580 MiB idle / ~640 MiB active floor).",
    outcome: "hosting_economics",
    commit: "50e7a2a",
  },
  {
    id: "server-cpu-waves-10-15",
    date: "2026-12-08",
    area: "server",
    scope: "Server CPU · Waves 10–15",
    title: "7.3× less active server CPU under 30 players + awake dinos",
    headline: "112.4% → 15.3% CPU · 171 → 4.0 ms p99",
    detail:
      "Inline PhysX tasks, 30 Hz decoupled rigid-body sim (keeping 120 Hz hitreg), stationary dino skip, stock-30Hz world loops, and allocation-free file watches cut instructions/tick 9.9× (8.58 M → 0.87 M) and background CPU 17× (20.3% → 1.2%). All 6 live maps now idle at ~18% of one core total.",
    outcome: "player_capacity",
    commit: "c64df26",
  },
  {
    id: "atomic-16s-rollout",
    date: "2026-12-08",
    area: "ops",
    scope: "Rollout & Stability",
    title: "16-second atomic 6-map rollout with zero disconnects",
    headline: "3–5 min/map → 16–17 s all 6 maps · 52 ms swap",
    detail:
      "Runs a 3.3–3.6 s staging check, hot-swaps all 6 live maps in 52 ms with zero restarts or player drops, and signs/publishes client hot-reloads in one pass. Fixed hot-swap boot stalls and closed leaked inotify file handles.",
    outcome: "time_to_fun",
    commit: "30bc19b",
  },
  {
    id: "dino-tail-zero-rubberband",
    date: "2026-12-08",
    area: "client",
    scope: "Movement & Combat · Client + Server",
    title: "Eliminated dino tail snagging & crowded-base rubberbanding",
    headline: "265 → 0 snaps · 12,684 → 0 cm displaced",
    detail:
      "1:1 client and server collision agreement removes tail/wing snags and lets you walk cleanly past tamed dinos in crowded bases (41 → 0 backward snaps, previously up to 509 cm). Wild dino bodies, weapon/projectile hitboxes, rafts, and platform saddles stay solid.",
    outcome: "combat_fairness",
    commit: "67b1335",
  },
  {
    id: "server-ram-waves-1-3",
    date: "2026-12-08",
    area: "server",
    scope: "Server RAM · Waves 1–3",
    title: "9.2× smaller server memory footprint & 1.8× faster cold boot",
    headline: "5,871 → 633–642 MiB / map · 159 → 90 s boot",
    detail:
      "Zero-header allocator, shared cross-server asset memory (98.5% dedup across maps), stasised wild-dino animation trimming, and 6.2× cold-page compression fit ~11.8 active maps into one stock server's 7.5 GB footprint.",
    outcome: "hosting_economics",
    commit: "ec8b511",
  },
  {
    id: "client-stutter-graphics-fps-cap",
    date: "2026-12-08",
    area: "client",
    scope: "Client FPS, Visuals & Graphics",
    title: "Zero-stutter gameplay GC, live graphics fixes & durable FPS cap",
    headline: "37.0 → 62.5 FPS (+69%) · 18 → 0 big hitches",
    detail:
      "Replaced full-stop GC pauses (25.3% → 0% GT), cutting RTX 3070 p95 141 → 18 ms, p99 158 → 30 ms, game thread 33.3 → 5.55 ms (6×), and texture loads 3.3×. Fixed native 1.00 Epic scale, 16× AF, 4.97 GB VRAM pool, ghost sky beams, dead 3D friend markers, plus a durable in-game Frame Rate Cap slider.",
    outcome: "client_smoothness",
    commit: "b097ac2",
  },
  {
    id: "client-megabase-visfix",
    date: "2026-12-07",
    area: "client",
    scope: "Client Bases & Tames",
    title: "Megabase 32 m chunk merge & parallel frustum culling",
    headline: "90 → 194 CPU FPS (2.2×) · 2,903 → 16 chunks",
    detail:
      "Merges nearby base structures into 32 m chunks on D3D11 and Vulkan, fixes the stock foliage occlusion hash bug with SSE2 culling, and adds a lock-free slab allocator + cached tame physics (-42% render-thread work with 300 tames).",
    outcome: "client_smoothness",
    commit: "dc46770",
  },
  {
    id: "combat-sync-and-fast-join",
    date: "2026-12-07",
    area: "client",
    scope: "Combat & Join · Client + Server",
    title: "1,000 Hz nearby sync, 0 ms arrow hitreg & 2.7× faster loading",
    headline: "7 → 1,000 Hz sync · 150–240 → 63–84 s load",
    detail:
      "Raised nearby creature sync and bandwidth cap (15 KB/s → 1 MB/s), turned on live animated server hitboxes and instant arrow settle (0% reload lock), sped up mod loading 10×, and cut server browser discovery to 0.6 s with instant 0 s crash rejoin.",
    outcome: "combat_fairness",
    commit: "b731414",
  },
  {
    id: "server-waves-1-9-autosave",
    date: "2026-12-07",
    area: "server",
    scope: "Server Engine · Waves 1–9",
    title: "Incremental tick scheduler, forked autosaves & low-idle maps",
    headline: "1.16 → 0.19 s autosave · 72% → 4.1% idle CPU",
    detail:
      "Replaced UE4's full-map tick scans with O(1) incremental tick lists, moved world saves to a background fork (6.1× shorter pause), and dropped empty maps to low tick until someone joins.",
    outcome: "day30_longevity",
    commit: "bb24de7",
  },
];

// Verified 30-player active-dino scaling point used when `/api/metrics/compare` has no live ingested runs yet.
export const BASELINE_SCALING: {
  stock: ScalingPoint[];
  ours: ScalingPoint[];
  cliffs: {
    stock: { hz30: number | null; hz60: number | null; hz120: number | null };
    ours: { hz30: number | null; hz60: number | null; hz120: number | null };
  };
} = {
  stock: [
    {
      player_count: 30,
      variant: "stock",
      achieved_hz: 30,
      tick_mean_ms: 9.03,
      tick_p99_ms: 171,
      rss_mb: 5871,
      net_kbps_per_player: 15,
      cpu_pct: 112.4,
    },
  ],
  ours: [
    {
      player_count: 30,
      variant: "ours",
      achieved_hz: 118,
      tick_mean_ms: 0.6,
      tick_p99_ms: 2.1,
      rss_mb: 638,
      net_kbps_per_player: 0,
      cpu_pct: 7.2,
    },
  ],
  cliffs: {
    stock: { hz30: null, hz60: null, hz120: null },
    ours: { hz30: 30, hz60: 30, hz120: 30 },
  },
};

// 1. Server Player Capacity
export const CAPACITY_COMPARE: Compare[] = [
  {
    what: "The Island, all-thread CPU (30p + active dinos @ 118 Hz)",
    unit: "% of a core",
    stock: 112.4,
    ours: 7.2,
    how: "Waves 21–25 (-37.9% ALL CPU vs Wave 20 = ~7.0–7.5% quiet-box active CPU, ~15–16× less than stock 112.4%; 10.2–11.3% under noisy VPS load)",
  },
  {
    what: "The Island, game-thread work per tick (30p + active dinos)",
    unit: "ms",
    stock: 9.03,
    ours: 0.6,
    how: "0.599 ms quiet / 0.666 ms loaded in Wave 24 same-PID A/B (-41.7% GT vs Wave 20; tracked ticks 0.385 ms/tick; ~15× faster than 9.03 ms stock)",
  },
  {
    what: "The Island, worst tick (p99, 1 in 100)",
    unit: "ms",
    stock: 171,
    ours: 2.1,
    word: "shorter",
    how: "2.08–2.57 ms measured at ~117.7 Hz under active-dino load (down from 4.3 ms Wave 20 and 171 ms stock)",
  },
  {
    what: "Genesis Part 2, game-thread work per tick (30p + 55k dinos)",
    unit: "ms",
    stock: 12.93,
    ours: 0.74,
    how: "Wave 25 same-PID A/B (55,323 wild dinos, 134,892 actors @ 117.4 Hz): 12.927 → 0.737–0.796 ms GT (16.2–17.5× faster; p99 66.1 → 3.24 ms)",
  },
  {
    what: "Ragnarok, work per tick (30p @ 120 Hz)",
    unit: "ms",
    stock: 6.32,
    ours: 1.6,
    how: "30 players' worth of load at 120 ticks/s (Wave 9 verified map baseline; Waves 10–25 push this far lower)",
  },
];

// 2. Hosting Economics
export const ECONOMICS_COMPARE: Compare[] = [
  {
    what: "Active map physical RAM (marginal per server)",
    unit: "MiB",
    stock: 5871,
    ours: 638,
    how: "Waves 1–8 on live saves + 4 mods: Island 638 MiB settled physical (~515–580 MiB without bench) & 2,335 MB RSS uncompressed (-60.2%); Gen2 uncompressed cut -69.6% (13,730 → 4,172 MB RSS / 3,614 MB alloc)",
  },
  {
    what: "Active 30-player map CPU (all threads)",
    unit: "% of a core",
    stock: 112.4,
    ours: 7.2,
    how: "Waves 21–25: ~15 active 30-player maps fit in one stock server's CPU budget (~15–16× reduction on Island, 16–17.5× GT on Gen2)",
  },
  {
    what: "One empty map, idle CPU",
    unit: "% of a core",
    stock: 72,
    ours: 2.9,
    how: "Empty maps idle at 2.9% (Island) to 3.49% (Gen2) of a core until a player joins",
  },
];

export const ECONOMICS_WINS: WinRow[] = [
  {
    what: "Servers per stock map's RAM (7.5 GB)",
    before: "1 active map (5,871 MiB+)",
    after: "~11.8 active maps (515–640 MiB each)",
    outcome: "9.15× smaller marginal physical RAM per server with zero SaveWorld drift lets two full clusters sit cleanly on one host.",
  },
  {
    what: "Cross-server shared asset cache (ArkCas)",
    before: "4,001 MB Gen2 / 1,192 MB Island duplicated per map",
    after: "19.3 MB added on map #2 (99.52% dedup)",
    outcome: "Baked NavMesh tiles, animations, heightfields, PhysX meshes/RTrees/convex hulls, foliage tables, and scripts share one backing file across every server on the box.",
  },
  {
    what: "Cold server boot (The Island, 4 mods)",
    before: "159 s (~200 s stock)",
    after: "79.5 s (2.0× faster; Gen2 252 → 185 s)",
    outcome: "Zero-header allocator, lazy foliage, and skipping 1.83M query-only PhysX bodies cut cold boot time in half.",
  },
  {
    what: "Live 6-map idle CPU draw",
    before: "~430% of a core (4.3 cores)",
    after: "~18% of 1 core total (2–4% / map)",
    outcome: "Six quiet maps take under a fifth of one CPU core instead of saturating four cores while nobody is on.",
  },
];

// 3. Client Frame Rate, Smoothness & Visuals
export const CLIENT_COMPARE: Compare[] = [
  {
    what: "Real D3D11 gameplay, median FPS (RTX 3070)",
    unit: "fps",
    stock: 37.0,
    ours: 62.5,
    higherBetter: true,
    how: "Measured on Jon's exact INI (JonsPatch v15). Smart Beauty preset holds 62.5 median / 45.1 1%-low / 20 ms p99.",
  },
  {
    what: "Real D3D11 gameplay, worst frames (p99)",
    unit: "ms",
    stock: 158,
    ours: 30,
    word: "shorter",
    how: "p95 dropped 141 → 18 ms (7.8× shorter) and >=100 ms hitches dropped 18 → 0 on RTX 3070.",
  },
  {
    what: "Real D3D11 gameplay, game thread per frame",
    unit: "ms",
    stock: 33.34,
    ours: 5.55,
    how: "Incremental 2 ms GC purges dropped CollectGarbage from 25.3% → 0.0% of game thread; async textures 2,250 → 684 µs (3.3×).",
  },
  {
    what: "Next to a 3,000-piece base (CPU FPS)",
    unit: "fps",
    stock: 90,
    ours: 194,
    higherBetter: true,
    how: "Headless CPU frames/s standing in a large metal base (2,903 pieces merged into 16 32 m chunks; open-world CPU FPS 162 → 204).",
  },
  {
    what: "Base with 300 tames, render thread",
    unit: "ms",
    stock: 6.7,
    ours: 4.32,
    how: "Render-thread time per frame (-36% total RT; -42% tame render-thread cycles with cached physics & SSE2 culling).",
  },
];

export const CLIENT_WINS: WinRow[] = [
  {
    what: "Gameplay GC hitches (>=100 ms)",
    before: "18 hitches (25.3% GT in GC)",
    after: "0 hitches (0.0% GT in GC)",
    outcome: "5-site incremental 2 ms GC replaces full-stop freezes on menus, inventory, and hibernation; p95 dropped 141 → 18 ms (7.8×).",
  },
  {
    what: "Async texture upload stalls",
    before: "2,250 µs (RHIAsyncCreateTexture2D)",
    after: "684 µs (3.3× faster)",
    outcome: "Cuts texture streaming micro-stutters when flying across biomes or opening the map.",
  },
  {
    what: "Live graphics fixes & clean visuals",
    before: "0.94 Epic scale · low AF · sky beams",
    after: "1.00 native · 16× AF · 4.97 GB VRAM pool",
    outcome: "Restores true native Epic resolution, 16× anisotropic filtering, DXGI auto-sized VRAM pool, and eliminates ghost sky beams and dead 3D friend markers.",
  },
  {
    what: "In-game Frame Rate Cap slider",
    before: "Manual INI edits / resets on update",
    after: "Durable Video Options slider",
    outcome: "Set your exact FPS limit right inside ARK's Video Options — persists across restarts and client hot-reloads.",
  },
  {
    what: "Megabase chunk collapse & culling",
    before: "2,903 pieces · O(N²) foliage hash",
    after: "16 merged chunks · parallel SSE2 culling",
    outcome: "Merges nearby structures into 32 m chunks on D3D11 and Vulkan, fixes foliage occlusion stalls, and replaces contended malloc with a lock-free slab.",
  },
];

// Real measured RTX 3070 D3D11 runs from commit b097ac2 (shown in GPU matrix until live store GPU sweeps land).
export const CLIENT_GPU_BASELINE_ROWS: ClientGpuBaselineRow[] = [
  {
    id: "rtx3070-stock-jon-ini",
    config: "The Island (Jon's INI) · D3D11 RTX 3070",
    build: "Stock",
    medianFps: "37.0",
    onePctLow: "—",
    p95p99: "141 / 158 ms",
    hitches100ms: "18",
    gameMs: "33.34 ms",
  },
  {
    id: "rtx3070-ours-jon-ini",
    config: "The Island (Jon's INI) · D3D11 RTX 3070",
    build: "Ours (v15)",
    medianFps: "62.5",
    onePctLow: "—",
    p95p99: "18 / 30 ms",
    hitches100ms: "0",
    gameMs: "5.55 ms",
  },
  {
    id: "rtx3070-ours-smart-beauty",
    config: "The Island (Smart Beauty) · D3D11 RTX 3070",
    build: "Ours (v15)",
    medianFps: "62.5",
    onePctLow: "45.1",
    p95p99: "— / 20 ms",
    hitches100ms: "0 (>=50 ms)",
    gameMs: "—",
  },
];

// 4. Combat, Hitreg & Movement Feel
export const COMBAT_WINS: WinRow[] = [
  {
    what: "Dino tail & crowded-base rubberbanding",
    before: "265 snaps · 12,684 cm (41 backward, max 509 cm)",
    after: "0 snaps · 0.0 cm displaced",
    outcome: "1:1 client/server collision fix tested across 10 tamed dinos + wild Parasaur eliminates teleport-back snags while keeping weapon/projectile hitboxes, wild torsos, rafts, and platform saddles solid.",
  },
  {
    what: "Nearby creature & player sync rate",
    before: "7 Hz",
    after: "1,000 Hz (within 150 m)",
    outcome: "Creatures near you sync on every server tick instead of snapping in coarse steps.",
  },
  {
    what: "Network sync bandwidth cap",
    before: "15 KB/s",
    after: "1 MB/s",
    outcome: "Lifts stock ARK's 15 KB/s throttle on both client and server so busy fights stay smooth.",
  },
  {
    what: "Server creature hitboxes",
    before: "Frozen reference pose",
    after: "Live animated skeletons",
    outcome: "Server bones animate within 150 m instead of lagging 9–21 m behind or freezing in T-pose.",
  },
  {
    what: "Arrow & projectile hit registration",
    before: "Server-only (~300 ms wait / ghost shots)",
    after: "0 ms instant client-assisted settle",
    outcome: "Valid shots settle immediately on the server with broken-arrow ApplyPointDamage fallback.",
  },
  {
    what: "Crossbow & longneck reload lock",
    before: "6–7% stuck empty (6 s)",
    after: "0% stuck (0/70 shots)",
    outcome: "Dropped shots or reloads resync clip ammo right away instead of locking until you unequip.",
  },
];

// 5. Day-30 Longevity
export const DAY30_COMPARE: Compare[] = [
  {
    what: "Server work per tick (active dinos, 30p @ 116 Hz)",
    unit: "M insn",
    stock: 8.58,
    ours: 0.87,
    word: "fewer",
    how: "Waves 10–15: adaptive tick, stationary dino skip, 30 Hz PhysX sim, stock-30Hz world loops, and allocation-free DirWatch (tracked ticks 5.12 → 0.51 ms)",
  },
  {
    what: "Non-game-thread server CPU (PhysX workers + background)",
    unit: "% of a core",
    stock: 20.3,
    ours: 1.2,
    how: "Inline PhysX task execution, zero dead-render wakes, idle 10 Hz RCON, and fixed telemetry thread leaks",
  },
  {
    what: "Background autosave pause",
    unit: "s",
    stock: 1.16,
    ours: 0.19,
    word: "shorter",
    how: "Forked background serialization replaces the 1.16 s game-thread freeze (~140–230 ms fork, 0.19 s typical)",
  },
  {
    what: "Cold-page memory compression (zswap + hot/cold arenas)",
    unit: "×",
    stock: 1.0,
    ours: 6.25,
    higherBetter: true,
    word: "denser",
    how: "Hot/cold jemalloc arena split + page-exact soft-dirty reclaim compresses cold pages 6.20–6.25× (up from 3.38×) at 0.9999 s/s world clock parity",
  },
];

export const DAY30_WINS: WinRow[] = [
  {
    what: "Uncompressed server memory before zswap",
    before: "5,871 MiB Island · 13,730 MB Gen2 stock",
    after: "2,268 MiB Island (-61%) · 4,105 MB Gen2 (-70%)",
    outcome: "Lazy QueryOnly ISM PhysX (1.83M bodies removed, 100% solid bodies kept), lazy foliage harvesting, 68k dead server particle/audio components destroyed, and 4 GB ArkCas sharing slash uncompressed RAM 61–70% before zswap even runs.",
  },
  {
    what: "Live-mod layer CPU & file-watch hygiene",
    before: "12.5% GT (195 syscalls/tick) + fd leaks",
    after: "2.5–4.2% GT · 0 leaked fds",
    outcome: "Zero-poll inotify + allocation-free getdents64 fallback removes per-tick stat/open storms and closes file-watch handles cleanly on hot-swap.",
  },
];

// 6. Join, Mod Loading & Zero-Downtime Rollouts
export const TIMETOFUN_WINS: WinRow[] = [
  {
    what: "6-map atomic live rollout (staging + swap + client)",
    before: "3–5 min restart per map",
    after: "16–17 s total (52 ms in-proc swap)",
    outcome: "Runs the 3.3–3.6 s arkswarm staging gate, hot-swaps all 6 maps with zero player disconnects or boot-walk stalls, and signs/publishes client updates.",
  },
  {
    what: "Client DLL updates & safety rollback",
    before: "Manual redownload + restart",
    after: "1–5 s in-game reload (~240 ms swap) · <1 s rollback",
    outcome: "Signed updates reload while you play; canary staging and crash breakers auto-revert known-good builds in under a second.",
  },
  {
    what: "Cold client map load (The Island, 4 mods)",
    before: "150–240 s",
    after: "63–84 s (2.7× faster)",
    outcome: "10× faster mod loading (12-thread pre-reader + 0 s same-mod rejoin cache) and auto-downloads missing Workshop mods before join.",
  },
  {
    what: "Cold server boot (The Island, 4 mods)",
    before: "159 s (~200 s stock)",
    after: "79.5 s (2.0× faster)",
    outcome: "Faster startup allocator, lazy foliage, and deferring query-only PhysX bodies bring a cold server online twice as fast.",
  },
  {
    what: "Finding our servers & scrolling the browser",
    before: "60 s+ flood · 100–690 ms UI freezes",
    after: "0.6 s pinned · <9 ms scroll",
    outcome: "A pinned query lists our cluster immediately, stops the 5,000-server UDP flood, and keeps search/filter controls unlocked.",
  },
  {
    what: "Rejoining after a load crash",
    before: "Up to 5 min lockout",
    after: "0 s instant rejoin",
    outcome: "Dead half-open sessions close immediately instead of refusing you as already connected.",
  },
];
