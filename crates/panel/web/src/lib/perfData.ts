// Measured before/after numbers the Performance page shows. Every row comes from docs/PERF.md
// (repo root) or docs/server.md, where each run, its command and its commit are listed;
// change them there first, then here.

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

export const SERVER_COMPARE: Compare[] = [
  { what: "The Island, work per tick", unit: "ms", stock: 5.44, ours: 1.05, how: "30 players' worth of load, 120 ticks/s, same map alternating stock and ours (fixes-ab.sh)" },
  { what: "Ragnarok, work per tick", unit: "ms", stock: 6.32, ours: 1.6, how: "30 players' worth of load, 120 ticks/s" },
  { what: "Genesis Part 2, work per tick", unit: "ms", stock: 6.43, ours: 2.45, how: "30 players' worth of load, 120 ticks/s" },
  { what: "The Island, worst tick (1 in 100)", unit: "ms", stock: 171, ours: 13.6, word: "shorter", how: "The hitch players feel as rubber-banding" },
  { what: "Ragnarok, worst tick (1 in 100)", unit: "ms", stock: 178, ours: 10.3, word: "shorter", how: "The hitch players feel as rubber-banding" },
  { what: "All 6 maps running, memory", unit: "GB", stock: 45.1, ours: 21.5, how: "Every map loaded at once on the 47 GB VPS" },
  { what: "One empty map, CPU", unit: "% of a core", stock: 72, ours: 5, how: "Nobody connected; the map sleeps at 3 ticks/s until someone joins" },
];

export const SERVER_CHANGES: Array<[string, string]> = [
  ["Ticks only what's alive", "Stock ARK walks all 272 sub-levels and rebuilds its list of things to tick every frame. Ours keeps the list and updates it only when something spawns or leaves."],
  ["Skips work nobody sees", "A dedicated server has no screen, yet stock ARK still runs cameras, visuals and an always-empty physics scene each tick. Those are skipped."],
  ["Lets idle creatures rest", "Creatures far from every player stop re-running Blueprint loops each frame, and the check for what's near a player only re-runs when the player moves."],
  ["Half the memory", "A modern memory allocator hands freed load-time memory back, and memory nothing touches after loading is kept compressed (3.4×)."],
  ["Sleeps when empty", "A map nobody is on drops to 3 ticks a second and wakes when someone joins."],
  ["Same game", "World time and the day cycle were read from the server's memory at 30 and 120 ticks/s: identical to the stock clock."],
];

export const CLIENT_COMPARE: Compare[] = [
  { what: "Open world", unit: "fps", stock: 162, ours: 204, higherBetter: true, how: "Frames the CPU can prepare per second, graphics card left out (headless run)" },
  { what: "Next to a 3,000-piece base", unit: "fps", stock: 90, ours: 194, higherBetter: true, how: "Same, standing in a large metal base" },
  { what: "Base with 300 tames, render thread", unit: "ms", stock: 6.7, ours: 4.32, how: "Time the render thread needs per frame" },
];

export const CLIENT_CHANGES: Array<[string, string]> = [
  ["Bases draw as chunks", "Every wall and foundation used to be its own draw. Nearby pieces are merged into chunks: 2,903 base pieces became 16 chunks, the frame's draws fell by a third and its visibility checks by more than half."],
  ["Faster frame bookkeeping", "Its own memory allocator, a ticking list that isn't rebuilt each frame, and UI widgets that only update when something changed."],
  ["Faster visibility checks", "Working out what's on screen runs on several cores at once and fixes a hash bug that made foliage checks slow down quadratically."],
  ["Gets you in", "Join from the website in one click, the server's mods download before connecting, and F1 opens the console."],
];
