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
export const ASSUMPTIONS = {
  /** Tiny Streaming wire bytes per raw footprint byte (Zstd chunks). */
  wireRatio: 0.62,
  /** Fraction of a map footprint fetched on first travel arrival. */
  travelFraction: 0.16,
  /** Additional disjoint fraction fetched while roaming the home base area. */
  baseFraction: 0.05,
  /** Shared engine/menu/first-load working set fetched at every startup. */
  startupWorkingSetMiB: 480,
  /** Cache accounting block size. */
  blockMiB: 16,
  /** Useful-throughput factor applied to nominal bandwidth presets. */
  efficiency: 0.85,
  /** Tiny core install size (matches ASE_THIN_CORE_GIB in install-ase-thin.ts). */
  tinyCoreGiB: 0.54,
  /** Default persistent L2 disk cache (matches ASE_DEFAULT_CACHE_MB). */
  defaultCacheMiB: 3072,
  ramCacheMiB: 256,
  /** Cache sizes used for the sensitivity table. */
  sensitivityCacheMiB: [1024, 3072, 8192],
  /** Maps whose measured footprint is below this share of the median are
   *  treated as shared-pool maps and estimated at the median (bulk lives in
   *  the shared PrimalEarth pools, not in a per-map folder). */
  sharedPoolThresholdShare: 0.25,
  seed: 20261212,
} as const;

export const BANDWIDTH_PRESETS_MBPS = [10, 25, 50, 100, 300, 1000] as const;

const MIB = 1024 * 1024;
const GIB = 1024 * MIB;

/** Canonical ASE maps (mirrors canonicalize_map_name in games/evolved/arkpdb). */
export interface MapSpec {
  map: string;
  /** Game-relative directories whose bytes attribute to this map. */
  dirs: string[];
}

export const MAP_SPECS: readonly MapSpec[] = [
  { map: "TheIsland", dirs: ["SeekFreeContent/Maps/TheIslandSubMaps", "Content/Maps/TheIslandSubMaps", "Content/Maps/TheIsland_sharedassets"] },
  { map: "ScorchedEarth", dirs: ["Content/ScorchedEarth"] },
  { map: "Aberration", dirs: ["SeekFreeContent/Maps/Aberration", "Content/Aberration", "Content/Maps/Aberration"] },
  { map: "Extinction", dirs: ["SeekFreeContent/Maps/Extinction", "Content/Extinction", "Content/Maps/Extinction"] },
  { map: "TheCenter", dirs: ["Content/TheCenter"] },
  { map: "Ragnarok", dirs: ["Content/Ragnarok"] },
  { map: "Valguero", dirs: ["Content/Valguero"] },
  { map: "CrystalIsles", dirs: ["Content/CrystalIsles"] },
  { map: "LostIsland", dirs: ["Content/LostIsland"] },
  { map: "Fjordur", dirs: ["Content/Fjordur"] },
  { map: "Genesis", dirs: ["SeekFreeContent/Maps/Genesis", "Content/Genesis", "Content/Maps/Genesis"] },
  { map: "Gen2", dirs: ["SeekFreeContent/Maps/Genesis2", "Content/Genesis2", "Content/Maps/Genesis2"] },
  { map: "Aquatica", dirs: ["SeekFreeContent/Maps/Abyss", "Content/Abyss", "Content/Maps/Abyss"] },
];

/** Shared (non-map-specific) directories walked for the stock inventory. */
export const SHARED_DIRS: readonly string[] = [
  "Binaries",
  "SeekFreeContent/PrimalEarth",
  "Content/PrimalEarth",
  "Content/Movies",
  "Content/Localization",
  "Content/ReflectionCaptures",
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
  /** sizeOnDiskBytes - attributed - shared (mods, saves, unlisted content). */
  residualBytes: number;
  libraryCount: number;
}

export interface MapFootprint {
  map: string;
  measuredBytes: number;
  footprintBytes: number;
  source: "measured" | "shared-pool median estimate";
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
      ? { map: s.map, measuredBytes: m, footprintBytes: m, source: "measured" as const }
      : { map: s.map, measuredBytes: m, footprintBytes: median, source: "shared-pool median estimate" as const };
  });
}

// ---------- session simulation ----------

export interface PhaseResult {
  step: number;
  phase: "startup" | "travel" | "base" | "return" | "second-session";
  map: string | null;
  downloadBytes: number;
  cacheHitBytes: number;
  evictedBytes: number;
  evictions: number;
  cumulativeDownloadBytes: number;
  /** Tiny footprint on disk after this phase: core + occupied L2 cache. */
  diskOccupancyBytes: number;
  cacheOccupancyBytes: number;
}

export interface SessionResult {
  cacheMiB: number;
  phases: PhaseResult[];
  totalDownloadBytes: number;
  firstSessionDownloadBytes: number;
  secondSessionDownloadBytes: number;
  evictions: number;
  evictedBytes: number;
  peakDiskBytes: number;
  /** Bytes to first playable map (startup + first travel). */
  toFirstMapBytes: number;
}

class LruBlocks {
  readonly #map = new Map<number, true>(); // insertion order = LRU order
  constructor(readonly capacityBlocks: number) {}
  get size() { return this.#map.size; }
  /** Touch one block; returns {hit, evicted}. */
  touch(id: number): { hit: boolean; evicted: boolean } {
    if (this.#map.has(id)) {
      this.#map.delete(id);
      this.#map.set(id, true);
      return { hit: true, evicted: false };
    }
    let evicted = false;
    if (this.capacityBlocks > 0) {
      while (this.#map.size >= this.capacityBlocks) {
        const oldest = this.#map.keys().next().value as number;
        this.#map.delete(oldest);
        evicted = true;
      }
      this.#map.set(id, true);
    }
    return { hit: false, evicted };
  }
}

function blocksFor(bytes: number): number {
  return Math.max(1, Math.ceil(bytes / (ASSUMPTIONS.blockMiB * MIB)));
}

/**
 * One scripted session set: startup, tour every map (travel + base), return
 * to the first three maps, then a second session (startup + home map).
 * Block ids are namespaced per map+segment so revisits hit the same blocks.
 */
export function simulateSession(footprints: MapFootprint[], cacheMiB: number): SessionResult {
  const blockBytes = ASSUMPTIONS.blockMiB * MIB;
  const cache = new LruBlocks(Math.floor((cacheMiB * MIB) / blockBytes));
  const coreBytes = Math.round(ASSUMPTIONS.tinyCoreGiB * GIB);
  const phases: PhaseResult[] = [];
  let cumulative = 0;
  let evictions = 0;
  let evictedBytes = 0;
  let peakDisk = coreBytes;
  let firstSessionBytes = 0;
  let secondSessionBytes = 0;
  let toFirstMapBytes = 0;
  let step = 0;

  const runPhase = (phase: PhaseResult["phase"], map: string | null, blockIds: number[], session: 1 | 2) => {
    let download = 0;
    let hit = 0;
    let phaseEvictions = 0;
    let phaseEvicted = 0;
    for (const id of blockIds) {
      const r = cache.touch(id);
      if (r.hit) hit += blockBytes;
      else download += blockBytes;
      if (r.evicted) {
        phaseEvictions++;
        phaseEvicted += blockBytes;
      }
    }
    cumulative += download;
    evictions += phaseEvictions;
    evictedBytes += phaseEvicted;
    if (session === 1) firstSessionBytes += download;
    else secondSessionBytes += download;
    const cacheBytes = cache.size * blockBytes;
    const disk = coreBytes + cacheBytes;
    peakDisk = Math.max(peakDisk, disk);
    phases.push({
      step: ++step, phase, map, downloadBytes: download, cacheHitBytes: hit,
      evictedBytes: phaseEvicted, evictions: phaseEvictions,
      cumulativeDownloadBytes: cumulative, diskOccupancyBytes: disk,
      cacheOccupancyBytes: cacheBytes,
    });
    return download;
  };

  const range = (base: number, count: number) => Array.from({ length: count }, (_, i) => base + i);
  // Block-id namespaces: shared=0..., per map i: travel at 1e6*(i+1), base at +500k.
  const startupIds = range(0, blocksFor(ASSUMPTIONS.startupWorkingSetMiB * MIB));
  const travelIds = footprints.map((f, i) =>
    range(1_000_000 * (i + 1), blocksFor(f.footprintBytes * ASSUMPTIONS.wireRatio * ASSUMPTIONS.travelFraction)));
  const baseIds = footprints.map((f, i) =>
    range(1_000_000 * (i + 1) + 500_000, blocksFor(f.footprintBytes * ASSUMPTIONS.wireRatio * ASSUMPTIONS.baseFraction)));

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
  // Second session: persistent disk cache survives; startup + home map revisit.
  runPhase("second-session", null, startupIds, 2);
  runPhase("second-session", footprints[0]?.map ?? null, travelIds[0] as number[], 2);
  runPhase("second-session", footprints[0]?.map ?? null, baseIds[0] as number[], 2);

  return {
    cacheMiB, phases, totalDownloadBytes: cumulative,
    firstSessionDownloadBytes: firstSessionBytes,
    secondSessionDownloadBytes: secondSessionBytes,
    evictions, evictedBytes, peakDiskBytes: peakDisk, toFirstMapBytes,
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
  const coreBytes = Math.round(ASSUMPTIONS.tinyCoreGiB * GIB);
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

export function buildReport(inv: SteamInventory, cacheMiB: number) {
  const footprints = mapFootprints(inv);
  const sim = simulateSession(footprints, cacheMiB);
  const sensitivity = ASSUMPTIONS.sensitivityCacheMiB.map((m) => {
    const s = simulateSession(footprints, m);
    return {
      cacheMiB: m, totalDownloadBytes: s.totalDownloadBytes,
      firstSessionDownloadBytes: s.firstSessionDownloadBytes,
      evictions: s.evictions, peakDiskBytes: s.peakDiskBytes,
    };
  });
  return {
    schemaVersion: 1,
    title: "ASE session download and disk timeline: stock Steam install vs Tiny Streaming",
    inventory: {
      steamAppId: ASE_STEAM_APP_ID,
      buildId: inv.buildId,
      sizeOnDiskBytes: inv.sizeOnDiskBytes,
      libraryCount: inv.libraryCount,
      depots: inv.depots,
      sharedBytes: inv.sharedBytes,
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
      coreInstallBytes: Math.round(ASSUMPTIONS.tinyCoreGiB * GIB),
      ...sim,
    },
    sensitivity,
    presets: presetRows(inv, sim),
    digest: inventoryDigest(inv, footprints),
  };
}

export type SimulationReport = ReturnType<typeof buildReport>;

// ---------- CLI ----------

const USAGE = `Usage: bun tools/stream-simulation.ts [--out DIR] [--cache-mb N] [--steam-root PATH] [--json-only]
Reads the local Steam ASE inventory read-only and simulates stock vs Tiny Streaming
session downloads + disk timelines for all maps. Writes simulation.json and
simulation.html (default out: %TEMP%/OpenARK-review-v14).`;

export function parseArgs(argv: string[]): { out?: string; cacheMiB: number; steamRoot?: string; jsonOnly: boolean; help: boolean } {
  let out: string | undefined;
  let cacheMiB = ASSUMPTIONS.defaultCacheMiB;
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
    const vSteam = valued("--steam-root");
    if (vOut !== null) out = vOut;
    else if (vCache !== null) cacheMiB = Number(vCache);
    else if (vSteam !== null) steamRoot = vSteam;
    else if (a === "--json-only") jsonOnly = true;
    else if (a === "--help" || a === "-h") help = true;
    else throw new Error(`unknown argument "${a}"\n${USAGE}`);
  }
  if (!Number.isFinite(cacheMiB) || cacheMiB <= 0) throw new Error(`--cache-mb must be a positive number\n${USAGE}`);
  return { out, cacheMiB, steamRoot, jsonOnly, help };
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
    const report = buildReport(inv, args.cacheMiB);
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
    console.log(`tiny: core ${fmtGiB(report.tiny.coreInstallBytes)} + ${report.tiny.cacheMiB} MiB cache; tour download ${fmtGiB(report.tiny.firstSessionDownloadBytes)}, peak disk ${fmtGiB(report.tiny.peakDiskBytes)}, evictions ${report.tiny.evictions}`);
    console.log(`wrote ${jsonPath}${htmlPath ? ` and ${htmlPath}` : ""}`);
  } catch (e) {
    console.error(`stream-simulation: ${e instanceof Error ? e.message : String(e)}`);
    process.exit(1);
  }
}
