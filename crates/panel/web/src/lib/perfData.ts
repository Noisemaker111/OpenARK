// Verified Stock-vs-Ours baseline rows grouped by the 6 Human Outcomes from docs/BENCHMARK_MASTER_PLAN.md.
// Every number comes from docs/PERF.md, docs/server.md, or verified benchmark commits. Live DB curves and
// runs from `/api/metrics/compare` automatically augment and supersede these as sweeps are ingested.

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

// 1. Server Player Capacity
export const CAPACITY_COMPARE: Compare[] = [
  {
    what: "The Island, work per tick (30p @ 120 Hz)",
    unit: "ms",
    stock: 5.44,
    ours: 1.05,
    how: "30 players' worth of load at 120 ticks/s, same map alternating stock and ours",
  },
  {
    what: "Ragnarok, work per tick (30p @ 120 Hz)",
    unit: "ms",
    stock: 6.32,
    ours: 1.6,
    how: "30 players' worth of load at 120 ticks/s",
  },
  {
    what: "Genesis Part 2, work per tick (30p @ 120 Hz)",
    unit: "ms",
    stock: 6.43,
    ours: 2.45,
    how: "30 players' worth of load at 120 ticks/s",
  },
  {
    what: "The Island, worst tick (p99, 1 in 100)",
    unit: "ms",
    stock: 171,
    ours: 13.6,
    word: "shorter",
    how: "The hitch players feel as rubber-banding under load",
  },
];

// 2. Hosting Economics
export const ECONOMICS_COMPARE: Compare[] = [
  {
    what: "All 6 maps running, total memory",
    unit: "GB",
    stock: 45.1,
    ours: 21.5,
    how: "All 6 maps loaded simultaneously on the 47 GB VPS (jemalloc5 + zswap cold-page compression)",
  },
  {
    what: "One empty map, idle CPU",
    unit: "% of a core",
    stock: 72,
    ours: 5,
    how: "2–6% idle at 3 ticks/s until a player joins, freeing cores for populated maps",
  },
];

export const ECONOMICS_WINS: WinRow[] = [
  {
    what: "6-map cluster footprint",
    before: "45.1 GB (barely fits 64 GB)",
    after: "21.5 GB (2.1× less RAM)",
    outcome: "All 6 maps run comfortably on one 47 GB host with 20+ GB headroom for spikes and testmaps.",
  },
  {
    what: "Empty map idle draw",
    before: "72% of a core each",
    after: "2–6% of a core each",
    outcome: "Six quiet maps take ~0.3 cores total instead of saturating 4.3 cores while nobody is on.",
  },
  {
    what: "Players per vCPU core (30p baseline)",
    before: "~5–6 players / core @ 30 Hz",
    after: "5.2× lower GT ms/tick",
    outcome: "Live $/player/month and players/vCPU numbers populate automatically as Wave 2 arkswarm curves land.",
  },
];

// 3. Client Smoothness & Bases
export const CLIENT_COMPARE: Compare[] = [
  {
    what: "Next to a 3,000-piece base (CPU FPS)",
    unit: "fps",
    stock: 90,
    ours: 194,
    higherBetter: true,
    how: "Headless CPU frames/s standing in a large metal base (2,903 pieces merged into 16 chunks)",
  },
  {
    what: "Open world (CPU FPS)",
    unit: "fps",
    stock: 162,
    ours: 204,
    higherBetter: true,
    how: "Frames the CPU can prepare per second with the graphics card left out",
  },
  {
    what: "Base with 300 tames, render thread",
    unit: "ms",
    stock: 6.7,
    ours: 4.32,
    how: "Render-thread time per frame (-36% total RT; up to -42% tame render-thread cost)",
  },
];

export const CLIENT_WINS: WinRow[] = [
  {
    what: "Megabase draw-call collapse",
    before: "2,903 individual pieces",
    after: "16 merged 32 m chunks",
    outcome: "Nearby walls and foundations merge into chunks, cutting draws by a third and visibility queries in half.",
  },
  {
    what: "Foliage & frustum culling",
    before: "Quadratic occlusion hash stalls",
    after: "Parallel SSE2 culling + O(1) hash",
    outcome: "Fixes the stock foliage occlusion hash bug and runs frustum visibility in parallel.",
  },
  {
    what: "Frame allocator & UI bookkeeping",
    before: "Contended malloc + full widget ticks",
    after: "Lock-free slab + dirty-only UI",
    outcome: "Per-thread slab allocator, incremental tick lists, and UI widgets that only redraw when values change.",
  },
];

// 4. Combat & Hitreg Fairness
export const COMBAT_WINS: WinRow[] = [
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
    what: "Background autosave pause",
    unit: "s",
    stock: 1.16,
    ours: 0.19,
    word: "shorter",
    how: "Forked background serialization replaces the 1.16 s game-thread freeze (~140–230 ms fork, 0.19 s typical)",
  },
  {
    what: "Game-thread work (adaptive tick + 10 Hz repop)",
    unit: "M insn",
    stock: 1.3,
    ours: 0.78,
    how: "40–44% less game-thread work with active dinos; worst-tick spikes cut from 67–442 ms to 25–93 ms",
  },
  {
    what: "Live-mod layer CPU share",
    unit: "% GT",
    stock: 12.5,
    ours: 2.5,
    how: "Zero-poll inotify file watches replace per-tick polling (-80% / 5× less mod-layer CPU)",
  },
  {
    what: "Cold-page memory compression (zswap)",
    unit: "×",
    stock: 1.0,
    ours: 3.38,
    higherBetter: true,
    word: "denser",
    how: "Cold UE4 load-time pages compress 3.38× in kernel zswap while world clocks stay at 0.9999 s/s parity",
  },
];

// 6. Time-to-Fun & Zero-Downtime Ops
export const TIMETOFUN_WINS: WinRow[] = [
  {
    what: "Finding our servers in the list",
    before: "60 s+ (5,000-server UDP flood)",
    after: "0.6 s",
    outcome: "A pinned query lists our cluster immediately and stops the 5,000-server flood that choked routers.",
  },
  {
    what: "Scrolling the server browser",
    before: "100–690 ms UI freezes",
    after: "<9 ms (zero freezes)",
    outcome: "On-demand scrolling builds rows off the network lock so menus stay responsive.",
  },
  {
    what: "Rejoining after a load crash",
    before: "Up to 5 min lockout",
    after: "0 s instant rejoin",
    outcome: "The server closes dead half-open sessions immediately instead of refusing you as already connected.",
  },
  {
    what: "Cold map load (The Island, 4 mods)",
    before: "150–240 s",
    after: "63–84 s (2.7× faster)",
    outcome: "Removes quadratic file/export scans during startup and auto-downloads missing Workshop mods before join.",
  },
  {
    what: "6-map live server patch rollout",
    before: "3–5 min restart per map",
    after: "9.7 s total (36 ms in-proc swap)",
    outcome: "Engine hooks hot-swap between ticks across all 6 maps with zero player disconnects.",
  },
  {
    what: "Client DLL updates & safety rollback",
    before: "Manual redownload + restart",
    after: "1–5 s in-game reload · <1 s rollback",
    outcome: "Signed updates reload while you play; canary staging and crash breakers auto-revert known-good builds.",
  },
];
