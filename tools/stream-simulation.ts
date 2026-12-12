#!/usr/bin/env bun
// stream-simulation.ts — reproducible all-map ASE session download + disk-timeline
// simulator: stock Steam install ("before") vs ASE Tiny Streaming ("after").
//
// Reads the real local Steam ASE inventory read-only (libraryfolders.vdf +
// appmanifest_346110.acf + per-directory byte counts under the game folder).
// Nothing under Steam is ever written. Outputs contain no absolute paths.
//
// The session model is deterministic: fixed itinerary, fixed working-set
// fractions, an explicit LRU block cache. Same inventory + assumptions =>
// byte-identical simulation output (verified by tests).
//
// Usage: bun tools/stream-simulation.ts [--out DIR] [--cache-mb N] [--steam-root PATH]
// Default out dir: %TEMP%/OpenARK-review-v14 (simulation.json + simulation.html).
import { existsSync, mkdirSync, readdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import path from "node:path";
import { renderSimulationHtml } from "./stream-simulation-html.ts";

export const ASE_STEAM_APP_ID = 346110;

// ---- explicit model assumptions (see also emitted JSON "assumptions") ----
// Runtime truth this mirrors (ark-render/crates/ark-stream):
// - Origin blocks are 64 KiB raw (ORIGIN_BLOCK_SIZE, origin.rs); the client
//   BlockLruCache keeps decompressed raw blocks in L1 RAM and wire (Zstd)
//   blocks in a single-file L2 ring (ark-stream-l2.bin) with a hard byte cap.
// - Measured ASE Zstd ratio is 2.56x (ASE_MEASURED_ZSTD_RATIO, maps.rs), so
//   wire bytes = raw bytes / 2.56. L1 stores raw, L2 stores wire — the
//   simulator keeps those units separate (hits are raw bytes served,
//   downloads/disk-ring occupancy are wire bytes).
// - New launcher defaults (oa5 handoff; passed as -arkstreamcachemb /
//   -arkstreamrammb, overriding ark-stream's own 3072/256 fallbacks):
//   128 MiB L2 disk, 512 MiB L1 RAM; optional larger L2 disks are 512/3072.
export const ASSUMPTIONS = {
  /** Tiny Streaming wire bytes per raw footprint byte (Zstd, measured 2.56x). */
  wireRatio: 1 / 2.56,
  /** Fraction of a map footprint fetched on first travel arrival. */
  travelFraction: 0.16,
  /** Additional disjoint fraction fetched while roaming the home base area. */
  baseFraction: 0.05,
  /** Shared engine/menu/first-load raw working set touched at every startup. */
  startupWorkingSetMiB: 480,
  /** Real origin block size: 64 KiB raw (ORIGIN_BLOCK_SIZE). */
  blockMiB: 64 / 1024,
  originBlockKiB: 64,
  /** Simulation accounting superblock = 16 origin blocks (1 MiB raw). Scoring
   *  the tour at 64 KiB granularity would need ~10^6 block touches and large
   *  id arrays for no material accuracy gain at GiB scale; 1 MiB superblocks
   *  keep memory/time bounded while capacities are still applied in bytes. */
  accountingBlockMiB: 1,
  /** Useful-throughput factor applied to nominal bandwidth presets. */
  efficiency: 0.85,
  /** Measured Tiny starter footprint on disk, bytes. This replaces the old
   *  0.54 GiB estimate. It is installed bytes on disk, NOT a measurement of
   *  actual Steam/origin wire-transfer bytes (which may differ). */
  tinyCoreBytes: 324138512,
  /** Default persistent L2 disk (ring) cache: new launcher default, MiB wire. */
  defaultCacheMiB: 128,
  /** L1 RAM cache: new launcher default, MiB raw decompressed (not on disk). */
  ramCacheMiB: 512,
  /** Optional larger L2 disk sizes offered by the new launcher, MiB wire. */
  optionalCacheMiB: [512, 3072],
  /** Cache sizes used for the sensitivity table: default + optional disks. */
  sensitivityCacheMiB: [128, 512, 3072],
  /** Maps whose measured footprint is below this share of the median are
   *  treated as shared-pool maps and estimated at the median (bulk lives in
   *  the shared PrimalEarth pools, not in a per-map folder). */
  sharedPoolThresholdShare: 0.25,
  seed: 20261212,
} as const;

export const BANDWIDTH_PRESETS_MBPS = [10, 25, 50, 100, 300, 1000] as const;

/**
 * Real measured before/after benchmarks (NOT simulator output). Kept here so
 * the standalone report and JSON carry the same numbers in one place.
 * VPS: synthetic bench-http loopback on a 62 MiB corpus, same 181 files for
 * both variants, output parity 223/223. Local PC: real Steam hydration over
 * the same 1,753 files / 316,274,414 bytes on local disk (not network).
 * "Before" is the first value/range in each pair; "after" is the second.
 */
export const MEASURED_BENCHMARKS = {
  vpsBenchHttpLoopback: {
    label: "VPS synthetic bench-http loopback (measured, loopback only — not WAN, not gameplay)",
    corpusMiB: 62,
    files: 181,
    parity: "223/223",
    dynamic: { label: "Dynamic (before)", reqPerSec: 8063, p95Ms: 4.79, rssMiB: 57.2 },
    prepacked: { label: "Prepacked (after)", reqPerSec: 40146, p95Ms: 0.38, rssMiB: 9.9, packMs: 694 },
  },
  localSteamHydration: {
    label: "Local Windows PC real Steam hydration (measured local disk copy/plan — not network download)",
    files: 1753,
    bytes: 316274414,
    planSeconds: { before: [1.47, 2.61] as const, after: [0.31, 0.37] as const },
    freshCopySeconds: { before: [6.22, 6.22] as const, after: [1.35, 1.71] as const },
    repeatSeconds: { before: [1.71, 1.71] as const, after: [0.54, 0.57] as const },
  },
} as const;

const MIB = 1024 * 1024;
const GIB = 1024 * MIB;

/** Canonical ASE maps (mirrors canonicalize_map_name in games/evolved/arkpdb). */
export interface MapSpec {
  map: string;
  /** Game-relative directories whose bytes attribute to this map. */
  dirs: string[];
  /** Steam DLC AppID (UVictoryCore::OwnsDLC); undefined for base-game TheIsland. */
  dlcAppId?: number;
}

/**
 * Per-map directories mirror ALL_13_MAPS path_prefixes in
 * ark-render/crates/ark-stream/src/maps.rs (verified against the real install):
 * story maps live under Maps/<Map> and <Map>/ in both Content and
 * SeekFreeContent; the six free custom maps (TheCenter, Ragnarok, Valguero,
 * CrystalIsles, LostIsland, Fjordur) live under Mods/<Dir> — Fjordur's folder
 * is FjordurOfficial. Numeric Workshop-mod folders under Mods/ are NOT map
 * content and stay in the residual (see workshopModsBytes).
 */
export const MAP_SPECS: readonly MapSpec[] = [
  { map: "TheIsland", dirs: ["SeekFreeContent/Maps/TheIslandSubMaps", "Content/Maps/TheIslandSubMaps", "Content/Maps/TheIsland_sharedassets"] },
  { map: "ScorchedEarth", dlcAppId: 512540, dirs: ["Content/Maps/ScorchedEarth", "SeekFreeContent/Maps/ScorchedEarth", "Content/ScorchedEarth", "SeekFreeContent/ScorchedEarth"] },
  { map: "Aberration", dlcAppId: 708770, dirs: ["SeekFreeContent/Maps/Aberration", "Content/Aberration", "Content/Maps/Aberration", "SeekFreeContent/Aberration"] },
  { map: "Extinction", dlcAppId: 887380, dirs: ["SeekFreeContent/Maps/Extinction", "Content/Extinction", "Content/Maps/Extinction", "SeekFreeContent/Extinction"] },
  { map: "TheCenter", dlcAppId: 473850, dirs: ["Content/Mods/TheCenter", "SeekFreeContent/Mods/TheCenter"] },
  { map: "Ragnarok", dlcAppId: 642250, dirs: ["Content/Mods/Ragnarok", "SeekFreeContent/Mods/Ragnarok"] },
  { map: "Valguero", dlcAppId: 1100810, dirs: ["Content/Mods/Valguero", "SeekFreeContent/Mods/Valguero", "Content/Valguero", "SeekFreeContent/Valguero"] },
  { map: "CrystalIsles", dlcAppId: 1270830, dirs: ["Content/Mods/CrystalIsles", "SeekFreeContent/Mods/CrystalIsles", "Content/CrystalIsles", "SeekFreeContent/CrystalIsles"] },
  { map: "LostIsland", dlcAppId: 1691800, dirs: ["Content/Mods/LostIsland", "SeekFreeContent/Mods/LostIsland", "Content/LostIsland", "SeekFreeContent/LostIsland"] },
  { map: "Fjordur", dlcAppId: 1887560, dirs: ["Content/Mods/FjordurOfficial", "SeekFreeContent/Mods/FjordurOfficial", "Content/Fjordur", "SeekFreeContent/Fjordur"] },
  { map: "Genesis", dlcAppId: 1112810, dirs: ["SeekFreeContent/Maps/Genesis", "Content/Genesis", "Content/Maps/Genesis", "SeekFreeContent/Genesis"] },
  { map: "Gen2", dlcAppId: 1113410, dirs: ["SeekFreeContent/Maps/Genesis2", "Content/Genesis2", "Content/Maps/Genesis2", "SeekFreeContent/Genesis2"] },
  { map: "Aquatica", dlcAppId: 3537070, dirs: ["SeekFreeContent/Maps/Abyss", "Content/Abyss", "Content/Maps/Abyss", "SeekFreeContent/Abyss"] },
];

/** Shared (non-map-specific) directories under ShooterGame/ walked for stock. */
export const SHARED_DIRS: readonly string[] = [
  "Binaries",
  "SeekFreeContent/PrimalEarth",
  "Content/PrimalEarth",
  "Content/Movies",
  "Content/Localization",
  "Content/ReflectionCaptures",
  "Plugins",
];

/** Shared directories relative to the game root (outside ShooterGame/). */
export const SHARED_ROOT_DIRS: readonly string[] = [
  "Engine/Content",
  "Engine/SeekFreeContent",
  "Engine/Plugins",
];

// ---------- inventory ----------

export interface DepotInfo {
  depotId: string;
  dlcAppId?: string;
  sizeBytes: number;
}

export interface SteamInventory {
  sizeOnDiskBytes: number;
  buildId: string;
  depots: DepotInfo[];
  /** Per-map measured bytes (0 when no per-map folder exists in this install). */
  measuredByMap: Record<string, number>;
  sharedBytes: number;
  /** Numeric Workshop-mod folders under Content/Mods + SeekFreeContent/Mods
   *  (not official map content; broken out of the residual for attribution). */
  workshopModsBytes?: number;
  /** sizeOnDiskBytes - attributed - shared (workshop mods, saves, unlisted). */
  residualBytes: number;
  libraryCount: number;
}

export interface MapFootprint {
  map: string;
  measuredBytes: number;
  footprintBytes: number;
  source: "measured" | "shared-pool median estimate";
  dlcAppId?: number;
}

export function parseLibraryFolders(vdf: string): string[] {
  const out: string[] = [];
  for (const m of vdf.matchAll(/"path"\s+"((?:[^"\\]|\\.)+)"/g)) {
    out.push((m[1] ?? "").replace(/\\\\/g, "\\"));
  }
  return out;
}

export function parseAppManifest(acf: string): { sizeOnDiskBytes: number; buildId: string; installdir: string; depots: DepotInfo[] } {
  const grab = (key: string) => new RegExp(`"${key}"\\s+"([^"]*)"`).exec(acf)?.[1] ?? "";
  const depots: DepotInfo[] = [];
  const depotsStart = acf.indexOf('"InstalledDepots"');
  const depotsEnd = acf.indexOf('"SharedDepots"', depotsStart);
  const block = depotsStart >= 0 ? acf.slice(depotsStart, depotsEnd > depotsStart ? depotsEnd : undefined) : "";
  for (const m of block.matchAll(/"(\d+)"\s*\{([^}]*)\}/g)) {
    const body = m[2] ?? "";
    depots.push({
      depotId: m[1] ?? "",
      dlcAppId: /"dlcappid"\s+"(\d+)"/.exec(body)?.[1],
      sizeBytes: Number(/"size"\s+"(\d+)"/.exec(body)?.[1] ?? 0),
    });
  }
  depots.sort((a, b) => Number(a.depotId) - Number(b.depotId));
  return {
    sizeOnDiskBytes: Number(grab("SizeOnDisk") || 0),
    buildId: grab("buildid"),
    installdir: grab("installdir"),
    depots,
  };
}

/** Sum file sizes under a directory, read-only. Missing dir => 0. */
export function dirSizeBytes(root: string): number {
  if (!existsSync(root)) return 0;
  let total = 0;
  const stack = [root];
  while (stack.length) {
    const dir = stack.pop() as string;
    let entries: import("node:fs").Dirent[];
    try {
      entries = readdirSync(dir, { withFileTypes: true });
    } catch {
      continue;
    }
    for (const e of entries) {
      const full = path.join(dir, e.name);
      if (e.isDirectory()) stack.push(full);
      else if (e.isFile()) {
        try {
          total += statSync(full).size;
        } catch {
          // vanished mid-walk; read-only inventory tolerates it
        }
      }
    }
  }
  return total;
}

function regSteamPath(): string | null {
  if (process.platform !== "win32") return null;
  const spots: Array<[string, string]> = [
    ["HKCU\\Software\\Valve\\Steam", "SteamPath"],
    ["HKLM\\SOFTWARE\\WOW6432Node\\Valve\\Steam", "InstallPath"],
    ["HKLM\\SOFTWARE\\Valve\\Steam", "InstallPath"],
  ];
  for (const [key, value] of spots) {
    const r = Bun.spawnSync(["reg", "query", key, "/v", value], { stdout: "pipe", stderr: "ignore" });
    const out = r.stdout?.toString() ?? "";
    const m = new RegExp(`${value}\\s+REG_SZ\\s+(.+)`).exec(out);
    if (m?.[1]?.trim()) return m[1].trim();
  }
  return null;
}

export function discoverSteamLibraries(explicitRoot?: string): string[] {
  const roots = new Set<string>();
  if (explicitRoot) roots.add(explicitRoot);
  if (process.env.OPENARK_STEAM_ROOT) roots.add(process.env.OPENARK_STEAM_ROOT);
  const fromReg = regSteamPath();
  if (fromReg) roots.add(fromReg);
  if (process.platform === "win32") roots.add("C:\\Program Files (x86)\\Steam");
  const libraries = new Set<string>();
  for (const root of roots) {
    if (!root || !existsSync(root)) continue;
    libraries.add(root);
    const vdf = path.join(root, "steamapps", "libraryfolders.vdf");
    if (existsSync(vdf)) {
      for (const lib of parseLibraryFolders(readFileSync(vdf, "utf8"))) libraries.add(lib);
    }
  }
  return [...libraries];
}

/** Read the local ASE inventory. Read-only; throws when ASE is not installed. */
export function readSteamInventory(explicitRoot?: string): SteamInventory {
  const libraries = discoverSteamLibraries(explicitRoot);
  for (const lib of libraries) {
    const manifestPath = path.join(lib, "steamapps", `appmanifest_${ASE_STEAM_APP_ID}.acf`);
    if (!existsSync(manifestPath)) continue;
    const manifest = parseAppManifest(readFileSync(manifestPath, "utf8"));
    if (!manifest.sizeOnDiskBytes) throw new Error(`appmanifest_${ASE_STEAM_APP_ID}.acf has no SizeOnDisk`);
    const gameRoot = path.join(lib, "steamapps", "common", manifest.installdir || "ARK");
    if (!existsSync(gameRoot)) throw new Error("ASE install directory not found next to its appmanifest");
    const measuredByMap: Record<string, number> = {};
    let attributed = 0;
    for (const spec of MAP_SPECS) {
      let sum = 0;
      for (const rel of spec.dirs) sum += dirSizeBytes(path.join(gameRoot, "ShooterGame", ...rel.split("/")));
      measuredByMap[spec.map] = sum;
      attributed += sum;
    }
    let sharedBytes = 0;
    for (const rel of SHARED_DIRS) sharedBytes += dirSizeBytes(path.join(gameRoot, "ShooterGame", ...rel.split("/")));
    for (const rel of SHARED_ROOT_DIRS) sharedBytes += dirSizeBytes(path.join(gameRoot, ...rel.split("/")));
    // Numeric Workshop mods (Content/Mods/<id>[.mod]) are user content, not
    // official map bytes even though free DLC maps also sit under Mods/.
    let workshopModsBytes = 0;
    for (const modsRel of ["Content/Mods", "SeekFreeContent/Mods"]) {
      const modsRoot = path.join(gameRoot, "ShooterGame", ...modsRel.split("/"));
      if (!existsSync(modsRoot)) continue;
      for (const e of readdirSync(modsRoot, { withFileTypes: true })) {
        const id = e.name.replace(/\.mod$/i, "");
        if (/^\d+$/.test(id)) workshopModsBytes += dirSizeBytes(path.join(modsRoot, e.name));
      }
    }
    // Content/Maps loose files (MainMenu.umap etc.) count as shared, not per-map.
    const mapsRoot = path.join(gameRoot, "ShooterGame", "Content", "Maps");
    if (existsSync(mapsRoot)) {
      for (const e of readdirSync(mapsRoot, { withFileTypes: true })) {
        if (e.isFile()) {
          try {
            sharedBytes += statSync(path.join(mapsRoot, e.name)).size;
          } catch { /* tolerate */ }
        }
      }
    }
    return {
      sizeOnDiskBytes: manifest.sizeOnDiskBytes,
      buildId: manifest.buildId,
      depots: manifest.depots,
      measuredByMap,
      sharedBytes,
      workshopModsBytes,
      residualBytes: Math.max(0, manifest.sizeOnDiskBytes - attributed - sharedBytes),
      libraryCount: libraries.length,
    };
  }
  throw new Error(`Steam app ${ASE_STEAM_APP_ID} (ARK: Survival Evolved) not found in any library`);
}

/** Per-map footprints: measured where the folder exists; shared-pool maps
 *  (measured < threshold x median) fall back to the median attributed map. */
export function mapFootprints(inv: SteamInventory): MapFootprint[] {
  const measured = MAP_SPECS.map((s) => inv.measuredByMap[s.map] ?? 0);
  const positives = measured.filter((n) => n > 0).sort((a, b) => a - b);
  const median = positives.length ? positives[Math.floor(positives.length / 2)] : 0;
  const threshold = median * ASSUMPTIONS.sharedPoolThresholdShare;
  return MAP_SPECS.map((s, i) => {
    const m = measured[i] ?? 0;
    return m >= threshold && m > 0
      ? { map: s.map, measuredBytes: m, footprintBytes: m, source: "measured" as const, dlcAppId: s.dlcAppId }
      : { map: s.map, measuredBytes: m, footprintBytes: median, source: "shared-pool median estimate" as const, dlcAppId: s.dlcAppId };
  });
}

// ---------- session simulation ----------

export interface PhaseResult {
  step: number;
  phase: "startup" | "travel" | "base" | "return" | "second-session";
  map: string | null;
  /** Wire (Zstd) bytes downloaded from the origin this phase. */
  downloadBytes: number;
  /** Raw bytes served from cache (L1+L2 hits); never downloads. */
  cacheHitBytes: number;
  /** Raw bytes served from L1 RAM. */
  ramHitBytes: number;
  /** Raw bytes served from L2 disk (promoted into L1 on hit, as at runtime). */
  l2HitBytes: number;
  /** Wire bytes evicted from the L2 ring this phase. */
  evictedBytes: number;
  /** L2 ring evictions this phase (the churn that forces re-downloads). */
  evictions: number;
  l1Evictions: number;
  l2Evictions: number;
  cumulativeDownloadBytes: number;
  /** Tiny footprint on disk after this phase: core + L2 ring file bytes. */
  diskOccupancyBytes: number;
  /** L2 ring file bytes on disk (high-water of the single ring file, <= cap). */
  cacheOccupancyBytes: number;
  /** Live L2 entry wire bytes (<= ring file bytes; dead ring space excluded). */
  l2LiveBytes: number;
  /** L1 RAM occupancy after this phase (raw; not disk). */
  ramOccupancyBytes: number;
}

export interface SessionResult {
  /** L2 disk (ring) cap for this run, MiB wire. */
  cacheMiB: number;
  /** L1 RAM cap for this run, MiB raw. */
  ramCacheMiB: number;
  phases: PhaseResult[];
  /** Total wire bytes downloaded across both sessions. */
  totalDownloadBytes: number;
  firstSessionDownloadBytes: number;
  secondSessionDownloadBytes: number;
  /** L2 ring evictions across both sessions. */
  evictions: number;
  l1Evictions: number;
  l2Evictions: number;
  evictedBytes: number;
  ramHitBytes: number;
  l2HitBytes: number;
  /** Raw bytes fetched over the network (= misses; wire = this x wireRatio). */
  rawFetchedBytes: number;
  peakDiskBytes: number;
  peakRamBytes: number;
  /** Wire bytes to first playable map (startup + first travel). */
  toFirstMapBytes: number;
}

const ACCOUNTING_BYTES = ASSUMPTIONS.accountingBlockMiB * MIB; // 1 MiB raw
const WIRE_PER_ACCOUNTING_BLOCK = Math.round(ACCOUNTING_BYTES * ASSUMPTIONS.wireRatio);

/** L1 RAM: true LRU over raw blocks (runtime BlockLruCache ram tier). */
class RamLru {
  readonly #map = new Map<number, true>(); // insertion order = LRU order
  constructor(readonly capacityBlocks: number) {}
  get size() { return this.#map.size; }
  has(id: number): boolean { return this.#map.has(id); }
  clear(): void { this.#map.clear(); }
  /** Touch/insert one block; returns number evicted to make room. */
  touch(id: number): number {
    if (this.capacityBlocks <= 0) return 0;
    if (this.#map.has(id)) {
      this.#map.delete(id);
      this.#map.set(id, true);
      return 0;
    }
    let evicted = 0;
    while (this.#map.size >= this.capacityBlocks) {
      const oldest = this.#map.keys().next().value as number;
      this.#map.delete(oldest);
      evicted++;
    }
    this.#map.set(id, true);
    return evicted;
  }
}

/**
 * L2 disk: single-file FIFO ring over wire blocks (runtime BlockLruCache
 * disk tier). Hits do NOT refresh ring order — eviction always takes the
 * oldest ring entry (evict_ring_front), wrapping the write position at the
 * cap. The ring file's on-disk length is the high-water write position, so
 * it can exceed live entry bytes once the ring has wrapped.
 */
class RingL2 {
  readonly #live = new Map<number, number>(); // key -> ring offset
  #order: Array<{ key: number; offset: number; wireLen: number }> = [];
  #head = 0;
  #liveBytes = 0;
  #writePos = 0;
  #fileBytes = 0;
  constructor(readonly capBytes: number) {}
  get liveBytes() { return this.#liveBytes; }
  get fileBytes() { return this.#fileBytes; }
  has(id: number): boolean { return this.#live.has(id); }
  #evictFront(): number {
    while (this.#head < this.#order.length) {
      const front = this.#order[this.#head] as { key: number; offset: number; wireLen: number };
      this.#head++;
      if (this.#live.get(front.key) === front.offset) {
        this.#live.delete(front.key);
        this.#liveBytes -= front.wireLen;
        return front.wireLen;
      }
      // stale queue entry (already removed/replaced): skip without counting
    }
    if (this.#head > 1024) { this.#order = this.#order.slice(this.#head); this.#head = 0; }
    return 0;
  }
  /** Insert one wire block; returns {evictions, evictedBytes}. */
  insert(id: number, wireLen: number): { evictions: number; evictedBytes: number } {
    let evictions = 0;
    let evictedBytes = 0;
    if (this.capBytes <= 0 || wireLen > this.capBytes) return { evictions, evictedBytes };
    const prev = this.#live.get(id);
    if (prev !== undefined) {
      // Re-insert of a live key: drop old live bytes (queue entry goes stale).
      this.#live.delete(id);
      this.#liveBytes -= wireLen;
    }
    if (this.#writePos + wireLen > this.capBytes) {
      const prevPos = this.#writePos;
      for (;;) {
        const front = this.#order[this.#head];
        if (!front) break;
        const stale = this.#live.get(front.key) !== front.offset;
        if (stale || front.offset >= prevPos) {
          const w = this.#evictFront();
          if (w > 0) { evictions++; evictedBytes += w; }
        } else break;
      }
      this.#writePos = 0;
    }
    const start = this.#writePos;
    const end = start + wireLen;
    for (;;) {
      const front = this.#order[this.#head];
      if (!front) break;
      const stale = this.#live.get(front.key) !== front.offset;
      const overlaps = front.offset < end && front.offset + front.wireLen > start;
      if (stale || overlaps || this.#liveBytes + wireLen > this.capBytes) {
        const w = this.#evictFront();
        if (w > 0) { evictions++; evictedBytes += w; }
      } else break;
    }
    this.#fileBytes = Math.max(this.#fileBytes, end);
    this.#writePos = end;
    this.#liveBytes += wireLen;
    this.#live.set(id, start);
    this.#order.push({ key: id, offset: start, wireLen });
    return { evictions, evictedBytes };
  }
}

function blocksFor(rawBytes: number): number {
  return Math.max(1, Math.ceil(rawBytes / ACCOUNTING_BYTES));
}

/**
 * One scripted session set: startup, tour every map (travel + base), return
 * to the first three maps, then a second session (startup + home map).
 * Block ids are namespaced per map+segment so revisits hit the same blocks.
 *
 * Two-tier lookup mirrors the runtime BlockLruCache (origin.rs):
 * L1 RAM (raw, LRU) -> L2 ring (wire, FIFO; hit promotes into L1) -> network
 * (wire download, then inserted into both tiers). Between sessions L1 is
 * cleared (process restart) while the L2 ring persists on disk.
 * `cacheMiB` is the L2 wire cap; `ramMiB` is the L1 raw cap.
 */
export function simulateSession(footprints: MapFootprint[], cacheMiB: number, ramMiB: number = ASSUMPTIONS.ramCacheMiB): SessionResult {
  const ram = new RamLru(Math.floor(ramMiB / ASSUMPTIONS.accountingBlockMiB));
  const disk = new RingL2(Math.floor(cacheMiB * MIB));
  const coreBytes: number = ASSUMPTIONS.tinyCoreBytes;
  const phases: PhaseResult[] = [];
  let cumulative = 0;
  let l2EvictionsTotal = 0;
  let l1EvictionsTotal = 0;
  let evictedBytesTotal = 0;
  let ramHitTotal = 0;
  let l2HitTotal = 0;
  let rawFetchedTotal = 0;
  let peakDisk = coreBytes;
  let peakRam = 0;
  let firstSessionBytes = 0;
  let secondSessionBytes = 0;
  let toFirstMapBytes = 0;
  let step = 0;

  const runPhase = (phase: PhaseResult["phase"], map: string | null, blockIds: number[], session: 1 | 2) => {
    let download = 0; // wire bytes
    let ramHit = 0; // raw bytes
    let l2Hit = 0; // raw bytes
    let l1Evictions = 0;
    let l2Evictions = 0;
    let evicted = 0; // wire bytes evicted from L2
    for (const id of blockIds) {
      if (ram.has(id)) {
        ram.touch(id);
        ramHit += ACCOUNTING_BYTES;
      } else if (disk.has(id)) {
        l2Hit += ACCOUNTING_BYTES;
        l1Evictions += ram.touch(id); // promote into L1
      } else {
        download += WIRE_PER_ACCOUNTING_BLOCK;
        rawFetchedTotal += ACCOUNTING_BYTES;
        const r = disk.insert(id, WIRE_PER_ACCOUNTING_BLOCK);
        l2Evictions += r.evictions;
        evicted += r.evictedBytes;
        l1Evictions += ram.touch(id);
      }
    }
    cumulative += download;
    l2EvictionsTotal += l2Evictions;
    l1EvictionsTotal += l1Evictions;
    evictedBytesTotal += evicted;
    ramHitTotal += ramHit;
    l2HitTotal += l2Hit;
    if (session === 1) firstSessionBytes += download;
    else secondSessionBytes += download;
    const ramBytes = ram.size * ACCOUNTING_BYTES;
    peakRam = Math.max(peakRam, ramBytes);
    const diskOccupancy = coreBytes + disk.fileBytes;
    peakDisk = Math.max(peakDisk, diskOccupancy);
    phases.push({
      step: ++step, phase, map, downloadBytes: download,
      cacheHitBytes: ramHit + l2Hit, ramHitBytes: ramHit, l2HitBytes: l2Hit,
      evictedBytes: evicted, evictions: l2Evictions,
      l1Evictions, l2Evictions,
      cumulativeDownloadBytes: cumulative, diskOccupancyBytes: diskOccupancy,
      cacheOccupancyBytes: disk.fileBytes, l2LiveBytes: disk.liveBytes,
      ramOccupancyBytes: ramBytes,
    });
    return download;
  };

  const range = (base: number, count: number) => Array.from({ length: count }, (_, i) => base + i);
  // Block-id namespaces: shared=0..., per map i: travel at 1e6*(i+1), base at +500k.
  // Working sets are RAW bytes; wire conversion happens only on download/disk.
  const startupIds = range(0, blocksFor(ASSUMPTIONS.startupWorkingSetMiB * MIB));
  const travelIds = footprints.map((f, i) =>
    range(1_000_000 * (i + 1), blocksFor(f.footprintBytes * ASSUMPTIONS.travelFraction)));
  const baseIds = footprints.map((f, i) =>
    range(1_000_000 * (i + 1) + 500_000, blocksFor(f.footprintBytes * ASSUMPTIONS.baseFraction)));

  const s1 = runPhase("startup", null, startupIds, 1);
  let firstTravel = 0;
  footprints.forEach((f, i) => {
    const t = runPhase("travel", f.map, travelIds[i] as number[], 1);
    if (i === 0) firstTravel = t;
    runPhase("base", f.map, baseIds[i] as number[], 1);
  });
  toFirstMapBytes = s1 + firstTravel;

  for (let i = 0; i < Math.min(3, footprints.length); i++) {
    runPhase("return", footprints[i]?.map ?? null, travelIds[i] as number[], 1);
    runPhase("return", footprints[i]?.map ?? null, baseIds[i] as number[], 1);
  }
  // Second session = new process: L1 RAM starts empty, L2 ring persists.
  ram.clear();
  runPhase("second-session", null, startupIds, 2);
  runPhase("second-session", footprints[0]?.map ?? null, travelIds[0] as number[], 2);
  runPhase("second-session", footprints[0]?.map ?? null, baseIds[0] as number[], 2);

  return {
    cacheMiB, ramCacheMiB: ramMiB, phases, totalDownloadBytes: cumulative,
    firstSessionDownloadBytes: firstSessionBytes,
    secondSessionDownloadBytes: secondSessionBytes,
    evictions: l2EvictionsTotal, l1Evictions: l1EvictionsTotal, l2Evictions: l2EvictionsTotal,
    evictedBytes: evictedBytesTotal,
    ramHitBytes: ramHitTotal, l2HitBytes: l2HitTotal, rawFetchedBytes: rawFetchedTotal,
    peakDiskBytes: peakDisk, peakRamBytes: peakRam, toFirstMapBytes,
  };
}

// ---------- stock ("before") model + bandwidth ----------

export function secondsForBytes(bytes: number, mbps: number): number {
  const effectiveBps = mbps * 1e6 * ASSUMPTIONS.efficiency;
  return effectiveBps > 0 ? (bytes * 8) / effectiveBps : Infinity;
}

export interface PresetRow {
  mbps: number;
  stockInstallSeconds: number;
  tinyCoreInstallSeconds: number;
  tinyToFirstMapSeconds: number;
  tinyFullTourSeconds: number;
  tinyTwoSessionsSeconds: number;
}

export function presetRows(inv: SteamInventory, sim: SessionResult): PresetRow[] {
  const coreBytes: number = ASSUMPTIONS.tinyCoreBytes;
  return BANDWIDTH_PRESETS_MBPS.map((mbps) => ({
    mbps,
    stockInstallSeconds: secondsForBytes(inv.sizeOnDiskBytes, mbps),
    tinyCoreInstallSeconds: secondsForBytes(coreBytes, mbps),
    tinyToFirstMapSeconds: secondsForBytes(sim.toFirstMapBytes, mbps),
    tinyFullTourSeconds: secondsForBytes(sim.firstSessionDownloadBytes, mbps),
    tinyTwoSessionsSeconds: secondsForBytes(sim.totalDownloadBytes, mbps),
  }));
}

export function inventoryDigest(inv: SteamInventory, footprints: MapFootprint[]): string {
  const hasher = new Bun.CryptoHasher("sha256");
  hasher.update(JSON.stringify({
    size: inv.sizeOnDiskBytes, build: inv.buildId,
    depots: inv.depots, maps: footprints.map((f) => [f.map, f.footprintBytes]),
  }));
  return hasher.digest("hex").slice(0, 16);
}

export function buildReport(inv: SteamInventory, cacheMiB: number, ramMiB: number = ASSUMPTIONS.ramCacheMiB) {
  const footprints = mapFootprints(inv);
  const sim = simulateSession(footprints, cacheMiB, ramMiB);
  const sensitivity = ASSUMPTIONS.sensitivityCacheMiB.map((m) => {
    const s = simulateSession(footprints, m, ramMiB);
    return {
      cacheMiB: m, ramCacheMiB: ramMiB, totalDownloadBytes: s.totalDownloadBytes,
      firstSessionDownloadBytes: s.firstSessionDownloadBytes,
      secondSessionDownloadBytes: s.secondSessionDownloadBytes,
      evictions: s.evictions, peakDiskBytes: s.peakDiskBytes,
    };
  });
  return {
    schemaVersion: 2,
    title: "ASE session download and disk timeline: stock Steam install vs Tiny Streaming",
    inventory: {
      steamAppId: ASE_STEAM_APP_ID,
      buildId: inv.buildId,
      sizeOnDiskBytes: inv.sizeOnDiskBytes,
      libraryCount: inv.libraryCount,
      depots: inv.depots,
      sharedBytes: inv.sharedBytes,
      workshopModsBytes: inv.workshopModsBytes ?? 0,
      residualBytes: inv.residualBytes,
      maps: footprints,
    },
    assumptions: { ...ASSUMPTIONS },
    bandwidthPresetsMbps: [...BANDWIDTH_PRESETS_MBPS],
    stock: {
      installBytes: inv.sizeOnDiskBytes,
      diskBytesHeld: inv.sizeOnDiskBytes,
      perSessionDownloadBytes: 0,
      note: "Steam downloads the full install up front; every later session downloads 0 because all maps already occupy disk.",
    },
    tiny: {
      coreInstallBytes: ASSUMPTIONS.tinyCoreBytes,
      ...sim,
    },
    sensitivity,
    presets: presetRows(inv, sim),
    measuredBenchmarks: MEASURED_BENCHMARKS,
    digest: inventoryDigest(inv, footprints),
  };
}

export type SimulationReport = ReturnType<typeof buildReport>;

// ---------- CLI ----------

const USAGE = `Usage: bun tools/stream-simulation.ts [--out DIR] [--cache-mb N] [--ram-mb N] [--steam-root PATH] [--json-only]
Reads the local Steam ASE inventory read-only and simulates stock vs Tiny Streaming
session downloads + disk timelines for all maps. Defaults: L2 disk cache 128 MiB,
L1 RAM cache 512 MiB (new launcher). Writes simulation.json and simulation.html
(default out: %TEMP%/OpenARK-review-v14).`;

export function parseArgs(argv: string[]): { out?: string; cacheMiB: number; ramMiB: number; steamRoot?: string; jsonOnly: boolean; help: boolean } {
  let out: string | undefined;
  let cacheMiB = ASSUMPTIONS.defaultCacheMiB;
  let ramMiB = ASSUMPTIONS.ramCacheMiB;
  let steamRoot: string | undefined;
  let jsonOnly = false;
  let help = false;
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i] as string;
    const valued = (flag: string) => {
      if (a === flag) return argv[++i] ?? "";
      if (a.startsWith(`${flag}=`)) return a.slice(flag.length + 1);
      return null;
    };
    const vOut = valued("--out");
    const vCache = valued("--cache-mb");
    const vRam = valued("--ram-mb");
    const vSteam = valued("--steam-root");
    if (vOut !== null) out = vOut;
    else if (vCache !== null) cacheMiB = Number(vCache);
    else if (vRam !== null) ramMiB = Number(vRam);
    else if (vSteam !== null) steamRoot = vSteam;
    else if (a === "--json-only") jsonOnly = true;
    else if (a === "--help" || a === "-h") help = true;
    else throw new Error(`unknown argument "${a}"\n${USAGE}`);
  }
  if (!Number.isFinite(cacheMiB) || cacheMiB <= 0) throw new Error(`--cache-mb must be a positive number\n${USAGE}`);
  if (!Number.isFinite(ramMiB) || ramMiB <= 0) throw new Error(`--ram-mb must be a positive number\n${USAGE}`);
  return { out, cacheMiB, ramMiB, steamRoot, jsonOnly, help };
}

export const gib = (bytes: number) => bytes / GIB;
export const fmtGiB = (bytes: number) => `${gib(bytes).toFixed(2)} GiB`;
export const fmtSeconds = (s: number) =>
  !Number.isFinite(s) ? "∞" : s < 60 ? `${s.toFixed(1)} s` : s < 3600 ? `${(s / 60).toFixed(1)} min` : `${(s / 3600).toFixed(2)} h`;

if (import.meta.main) {
  try {
    const args = parseArgs(process.argv.slice(2));
    if (args.help) {
      console.log(USAGE);
      process.exit(0);
    }
    const inv = readSteamInventory(args.steamRoot);
    const report = buildReport(inv, args.cacheMiB, args.ramMiB);
    const outDir = args.out ?? path.join(process.env.TEMP ?? ".", "OpenARK-review-v14");
    mkdirSync(outDir, { recursive: true });
    const jsonPath = path.join(outDir, "simulation.json");
    writeFileSync(jsonPath, `${JSON.stringify(report, null, 2)}\n`);
    let htmlPath: string | null = null;
    if (!args.jsonOnly) {
      htmlPath = path.join(outDir, "simulation.html");
      writeFileSync(htmlPath, renderSimulationHtml(report));
    }
    console.log(`inventory: stock ${fmtGiB(report.stock.installBytes)} on disk (${report.inventory.maps.length} maps, ${report.inventory.depots.length} depots)`);
    console.log(`tiny: core ${fmtGiB(report.tiny.coreInstallBytes)} + ${report.tiny.cacheMiB} MiB L2 ring (wire) + ${report.tiny.ramCacheMiB} MiB L1 RAM; tour wire download ${fmtGiB(report.tiny.firstSessionDownloadBytes)}, peak disk ${fmtGiB(report.tiny.peakDiskBytes)}, L2 evictions ${report.tiny.evictions}`);
    console.log(`wrote ${jsonPath}${htmlPath ? ` and ${htmlPath}` : ""}`);
  } catch (e) {
    console.error(`stream-simulation: ${e instanceof Error ? e.message : String(e)}`);
    process.exit(1);
  }
}
