// stream-simulation.test.ts — pure-core tests (synthetic inventory, no Steam access).
import { describe, expect, test } from "bun:test";
import {
  ASSUMPTIONS,
  buildReport,
  mapFootprints,
  parseAppManifest,
  parseArgs,
  parseLibraryFolders,
  secondsForBytes,
  simulateSession,
  type MapFootprint,
  type SteamInventory,
} from "./stream-simulation.ts";
import { renderSimulationHtml } from "./stream-simulation-html.ts";

const GIB = 1024 * 1024 * 1024;

function fixtureFootprints(eachGiB = 10): MapFootprint[] {
  const names = ["TheIsland", "ScorchedEarth", "Aberration", "Extinction", "TheCenter", "Ragnarok", "Valguero", "CrystalIsles", "LostIsland", "Fjordur", "Genesis", "Gen2", "Aquatica"];
  return names.map((map) => ({ map, measuredBytes: eachGiB * GIB, footprintBytes: eachGiB * GIB, source: "measured" as const }));
}

function fixtureInventory(): SteamInventory {
  const fps = fixtureFootprints();
  const measuredByMap: Record<string, number> = {};
  for (const f of fps) measuredByMap[f.map] = f.measuredBytes;
  return {
    sizeOnDiskBytes: 200 * GIB,
    buildId: "12345",
    depots: [{ depotId: "346111", sizeBytes: 180 * GIB }],
    measuredByMap,
    sharedBytes: 20 * GIB,
    residualBytes: 200 * GIB - fps.reduce((s, f) => s + f.measuredBytes, 0) - 20 * GIB,
    libraryCount: 1,
  };
}

describe("acf/vdf parsing", () => {
  test("parses libraryfolders paths with escaped backslashes", () => {
    const vdf = '"libraryfolders"\n{\n"0"\n{\n"path"\t\t"D:\\\\SteamLibrary"\n}\n}';
    expect(parseLibraryFolders(vdf)).toEqual(["D:\\SteamLibrary"]);
  });

  test("parses SizeOnDisk, buildid, installdir and depots", () => {
    const acf = [
      '"AppState"', "{",
      '"appid"\t\t"346110"', '"installdir"\t\t"ARK"', '"buildid"\t\t"21291776"',
      '"SizeOnDisk"\t\t"338470726519"',
      '"InstalledDepots"', "{",
      '"346111"', "{", '"manifest"\t\t"111"', '"size"\t\t"177886893644"', "}",
      '"375354"', "{", '"manifest"\t\t"222"', '"size"\t\t"26823559652"', '"dlcappid"\t\t"642250"', "}",
      "}", "}",
    ].join("\n");
    const m = parseAppManifest(acf);
    expect(m.sizeOnDiskBytes).toBe(338470726519);
    expect(m.buildId).toBe("21291776");
    expect(m.installdir).toBe("ARK");
    expect(m.depots).toEqual([
      { depotId: "346111", dlcAppId: undefined, sizeBytes: 177886893644 },
      { depotId: "375354", dlcAppId: "642250", sizeBytes: 26823559652 },
    ]);
  });
});

describe("mapFootprints", () => {
  test("maps below the shared-pool threshold fall back to the median", () => {
    const inv = fixtureInventory();
    inv.measuredByMap["Ragnarok"] = 100 * 1024 * 1024; // bulk lives in shared pools
    const fps = mapFootprints(inv);
    const rag = fps.find((f) => f.map === "Ragnarok");
    expect(rag?.source).toBe("shared-pool median estimate");
    expect(rag?.footprintBytes).toBe(10 * GIB);
    expect(fps.find((f) => f.map === "TheIsland")?.source).toBe("measured");
  });
});

describe("simulateSession", () => {
  test("is deterministic for the same inputs", () => {
    const a = simulateSession(fixtureFootprints(), 3072);
    const b = simulateSession(fixtureFootprints(), 3072);
    expect(a).toEqual(b);
  });

  test("huge cache: return visits are pure cache hits (zero download)", () => {
    const sim = simulateSession(fixtureFootprints(), 1024 * 1024); // 1 TiB cache
    const returns = sim.phases.filter((p) => p.phase === "return");
    expect(returns.length).toBeGreaterThan(0);
    for (const p of returns) expect(p.downloadBytes).toBe(0);
    expect(sim.evictions).toBe(0);
  });

  test("cache occupancy never exceeds core + cache cap", () => {
    const sim = simulateSession(fixtureFootprints(), 3072);
    const cap = Math.round(ASSUMPTIONS.tinyCoreGiB * GIB) + 3072 * 1024 * 1024;
    for (const p of sim.phases) expect(p.diskOccupancyBytes).toBeLessThanOrEqual(cap);
    expect(sim.peakDiskBytes).toBeLessThanOrEqual(cap);
  });

  test("one-block cache forces misses and evictions on every revisit", () => {
    const sim = simulateSession(fixtureFootprints(), 16);
    expect(sim.evictions).toBeGreaterThan(0);
    const second = sim.phases.filter((p) => p.phase === "second-session" && p.map !== null);
    for (const p of second) expect(p.downloadBytes).toBeGreaterThan(0);
  });

  test("tour covers startup, every map travel+base, returns, second session", () => {
    const sim = simulateSession(fixtureFootprints(), 3072);
    expect(sim.phases[0]?.phase).toBe("startup");
    const traveled = new Set(sim.phases.filter((p) => p.phase === "travel").map((p) => p.map));
    expect(traveled.size).toBe(13);
    expect(sim.phases.some((p) => p.phase === "base")).toBe(true);
    expect(sim.phases.some((p) => p.phase === "return")).toBe(true);
    expect(sim.phases.some((p) => p.phase === "second-session")).toBe(true);
    expect(sim.totalDownloadBytes).toBe(sim.firstSessionDownloadBytes + sim.secondSessionDownloadBytes);
    expect(sim.toFirstMapBytes).toBeGreaterThan(0);
    expect(sim.toFirstMapBytes).toBeLessThan(sim.firstSessionDownloadBytes);
  });

  test("larger cache never downloads more than a smaller one", () => {
    const small = simulateSession(fixtureFootprints(), 512);
    const big = simulateSession(fixtureFootprints(), 8192);
    expect(big.totalDownloadBytes).toBeLessThanOrEqual(small.totalDownloadBytes);
  });
});

describe("bandwidth + report", () => {
  test("secondsForBytes applies the efficiency factor", () => {
    // 10 MB at 100 Mbps nominal, 85% useful => 80e6 bits? bytes*8 / (100e6*0.85)
    expect(secondsForBytes(10_000_000, 100)).toBeCloseTo((10_000_000 * 8) / (100e6 * 0.85), 6);
  });

  test("report: stock install equals inventory SizeOnDisk; tiny peak far below stock", () => {
    const report = buildReport(fixtureInventory(), 3072);
    expect(report.stock.installBytes).toBe(200 * GIB);
    expect(report.stock.perSessionDownloadBytes).toBe(0);
    expect(report.tiny.peakDiskBytes).toBeLessThan(report.stock.installBytes / 10);
    expect(report.presets).toHaveLength(6);
    expect(report.presets[0]?.stockInstallSeconds).toBeGreaterThan(report.presets[5]?.stockInstallSeconds ?? 0);
    expect(report.sensitivity.map((s) => s.cacheMiB)).toEqual([1024, 3072, 8192]);
  });

  test("report JSON is reproducible (identical digests for identical inventory)", () => {
    const a = buildReport(fixtureInventory(), 3072);
    const b = buildReport(fixtureInventory(), 3072);
    expect(a.digest).toBe(b.digest);
    expect(JSON.stringify(a)).toBe(JSON.stringify(b));
  });
});

describe("html report", () => {
  test("standalone: no external URLs, no absolute Windows paths, has charts+tables", () => {
    const html = renderSimulationHtml(buildReport(fixtureInventory(), 3072));
    expect(html).toContain("<svg");
    expect(html).toContain("Cumulative download");
    expect(html).toContain("Session phases");
    expect(html).not.toMatch(/https?:\/\//);
    expect(html).not.toMatch(/[A-Za-z]:\\/);
    expect(html).not.toContain("Users\\\\");
  });
});

describe("parseArgs", () => {
  test("defaults and validation", () => {
    expect(parseArgs([]).cacheMiB).toBe(ASSUMPTIONS.defaultCacheMiB);
    expect(parseArgs(["--cache-mb=512"]).cacheMiB).toBe(512);
    expect(() => parseArgs(["--bogus"])).toThrow();
    expect(() => parseArgs(["--cache-mb", "0"])).toThrow();
  });
});
