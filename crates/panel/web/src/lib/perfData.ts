// Measured before/after numbers the Performance page shows. Every row comes from docs/PERF.md
// (repo root), docs/server.md, or verified benchmark commits; change them there first, then here.

export interface Compare {
  what: string;
  unit: string;
  stock: number;
  ours: number;
  /** Lower is better for times, memory and CPU; higher for frames per second. */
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

export const SERVER_COMPARE: Compare[] = [
  {
    what: "The Island, work per tick",
    unit: "ms",
    stock: 5.44,
    ours: 1.05,
    how: "30 players' worth of load at 120 ticks/s, same map alternating stock and ours",
  },
  {
    what: "The Island, game-thread work (adaptive tick + 10 Hz repop)",
    unit: "M insn",
    stock: 1.3,
    ours: 0.78,
    how: "30 players @ 120 Hz (~40% less work; ~44% less with active dinos; worst-tick spikes cut from 67–442 ms to 25–93 ms)",
  },
  {
    what: "Ragnarok, work per tick",
    unit: "ms",
    stock: 6.32,
    ours: 1.6,
    how: "30 players' worth of load at 120 ticks/s",
  },
  {
    what: "Genesis Part 2, work per tick",
    unit: "ms",
    stock: 6.43,
    ours: 2.45,
    how: "30 players' worth of load at 120 ticks/s",
  },
  {
    what: "The Island, worst tick (1 in 100)",
    unit: "ms",
    stock: 171,
    ours: 13.6,
    word: "shorter",
    how: "The hitch players feel as rubber-banding",
  },
  {
    what: "Background autosave pause",
    unit: "s",
    stock: 1.16,
    ours: 0.2,
    word: "shorter",
    how: "Autosaves run in a forked copy (~140–230 ms fork) instead of a 1.16 s game-thread freeze",
  },
  {
    what: "Mod-layer CPU share (live-mod updates)",
    unit: "% GT",
    stock: 12.5,
    ours: 2.5,
    how: "Zero-poll inotify file watches replace per-tick polling (5× less mod-layer CPU)",
  },
  {
    what: "All 6 maps running, memory",
    unit: "GB",
    stock: 45.1,
    ours: 21.5,
    how: "Every map loaded at once on the 47 GB VPS (jemalloc5 + zswap cold-page compression)",
  },
  {
    what: "One empty map, CPU",
    unit: "% of a core",
    stock: 72,
    ours: 5,
    how: "Nobody connected; the map sleeps at 3 ticks/s until someone joins",
  },
];

export const SERVER_CHANGES: Array<[string, string]> = [
  [
    "150 m adaptive tick & 10 Hz resource repopulation",
    "Everything within 150 m of a player ticks at full 120 Hz while distant idle actors step down with exact time deltas; resource repop runs at 10 Hz instead of 6,000 octree queries/s, cutting worst-tick spikes from 67–442 ms to 25–93 ms.",
  ],
  [
    "~0.2 s background autosaves",
    "World autosaves serialize in a forked process instead of freezing the map for 1.16 s on the game thread.",
  ],
  [
    "Zero-poll live-mod layer",
    "Event-driven file watches replace per-tick file polling, cutting mod-layer game-thread CPU by 5×.",
  ],
  [
    "Ticks only what's alive & skips headless waste",
    "Incremental dense tick lists replace per-frame 272-sublevel scans, and unused cameras, visuals, and empty async physics scenes are skipped.",
  ],
  [
    "Half the memory, same world clock",
    "jemalloc5 and zswap compress cold load-time pages 3.4× so all 6 maps fit in 21.5 GB while world and day clocks stay identical to stock (0.9999 s/s).",
  ],
];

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
    what: "Crossbow & longneck reload lock",
    before: "6–7% stuck empty (6 s)",
    after: "0% stuck (0/70 shots)",
    outcome: "Dropped shots or reloads resync clip ammo right away instead of locking until you unequip.",
  },
  {
    what: "Arrow hit registration",
    before: "Server-only check",
    after: "Client-assisted hit judge",
    outcome: "Arrows that visibly land on your screen are checked and applied cleanly on the server.",
  },
];

export const JOIN_WINS: WinRow[] = [
  {
    what: "Finding our servers in the list",
    before: "Never in 60 s (5,000+ flood)",
    after: "~0.6 s",
    outcome: "A pinned query lists our cluster right away and stops the 5,000-server flood that choked routers.",
  },
  {
    what: "Scrolling the server browser",
    before: "100–690 ms UI freezes",
    after: "Zero UI freezes (<9 ms)",
    outcome: "Router-safe on-demand scrolling builds rows off the network lock so menus stay responsive.",
  },
  {
    what: "Rejoining after a load crash",
    before: "Up to 5 min lockout",
    after: "Instant rejoin",
    outcome: "The server closes the dead half-open login immediately instead of refusing you as already connected.",
  },
  {
    what: "Missing Workshop mods",
    before: "Manual Steam subscribing",
    after: "Auto-installed before join",
    outcome: "1-click Join downloads and mounts the server's mods automatically before connecting.",
  },
  {
    what: "Cold map load (The Island, 4 mods)",
    before: "150–240 s",
    after: "63–84 s",
    outcome: "Removes quadratic file and export scans during startup (2.4–3× faster cold join).",
  },
];

export const LIVE_UPDATE_WINS: WinRow[] = [
  {
    what: "Server engine patches (arkfix)",
    before: "3–5 min map restart",
    after: "~36 ms hot-swap",
    outcome: "Engine hooks swap between ticks with zero disconnect or restart; 6-map rollouts finish in under 10 s.",
  },
  {
    what: "Client DLL updates (JonsPatch)",
    before: "Manual redownload + restart",
    after: "~1–5 s in-game reload",
    outcome: "Signed updates reload automatically while you play with zero disconnect and automatic rollback on error.",
  },
  {
    what: "Workshop mod installs",
    before: "Full cluster restart",
    after: "Zero-restart live mount",
    outcome: "New mods pass staging on a test copy first, then mount live into running maps and connected clients.",
  },
  {
    what: "Safety gate & rollback",
    before: "Manual file recovery",
    after: "<1 s hot-swap rollback",
    outcome: "Populated maps save first, empty maps canary first, and crashes within 10 min auto-revert to known-good.",
  },
];

export const CLIENT_COMPARE: Compare[] = [
  {
    what: "Open world",
    unit: "fps",
    stock: 162,
    ours: 204,
    higherBetter: true,
    how: "Frames the CPU can prepare per second, graphics card left out (headless run)",
  },
  {
    what: "Next to a 3,000-piece base",
    unit: "fps",
    stock: 90,
    ours: 194,
    higherBetter: true,
    how: "Same, standing in a large metal base (2,903 pieces merged into 16 chunks)",
  },
  {
    what: "Base with 300 tames, render thread",
    unit: "ms",
    stock: 6.7,
    ours: 4.32,
    how: "Time the render thread needs per frame",
  },
];

export const CLIENT_CHANGES: Array<[string, string]> = [
  [
    "Bases draw as chunks",
    "Nearby walls and foundations merge into 32 m chunks: 2,903 base pieces became 16 chunks, cutting draws by a third and visibility queries by more than half.",
  ],
  [
    "Faster frame bookkeeping",
    "A lock-free per-thread slab allocator, incremental tick lists, and UI widgets that only update when something changed.",
  ],
  [
    "Parallel visibility checks",
    "Frustum culling runs in parallel with SSE2 and fixes a hash bug that slowed foliage occlusion checks quadratically.",
  ],
];
