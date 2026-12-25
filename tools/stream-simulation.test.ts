// stream-simulation.test.ts — pure-core tests (synthetic inventory, no Steam access).
import { describe, expect, test } from "bun:test";
import { ASSUMPTIONS, buildReport, mapFootprints, parseAppManifest, parseLibraryFolders, simulateSession, type MapFootprint, type SteamInventory } from "./stream-simulation.ts";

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
    workshopModsBytes: 0,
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

  test("downloads are wire bytes, hits are raw bytes (startup = 480 MiB raw)", () => {
    const sim = simulateSession(fixtureFootprints(), 3072);
    const startup = sim.phases[0];
    const wirePerBlock = Math.round(1024 * 1024 * ASSUMPTIONS.wireRatio);
    expect(startup?.downloadBytes).toBe(ASSUMPTIONS.startupWorkingSetMiB * wirePerBlock);
    expect(startup?.cacheHitBytes).toBe(0);
    expect(sim.rawFetchedBytes).toBeGreaterThan(sim.totalDownloadBytes);
    expect(sim.rawFetchedBytes).toBeCloseTo(sim.totalDownloadBytes / ASSUMPTIONS.wireRatio, -3);
  });

  test("huge cache: return visits are pure cache hits (zero download)", () => {
    const sim = simulateSession(fixtureFootprints(), 1024 * 1024); // 1 TiB L2
    const returns = sim.phases.filter((p) => p.phase === "return");
    expect(returns.length).toBeGreaterThan(0);
    for (const p of returns) expect(p.downloadBytes).toBe(0);
    expect(sim.evictions).toBe(0);
  });

  test("disk grows with downloads and RAM stays bounded", () => {
    const sim = simulateSession(fixtureFootprints(), ASSUMPTIONS.defaultCacheMiB);
    const cap = ASSUMPTIONS.tinyCoreBytes + sim.totalDownloadBytes;
    const ramCap = ASSUMPTIONS.ramCacheMiB * 1024 * 1024;
    for (const p of sim.phases) {
      expect(p.diskOccupancyBytes).toBeLessThanOrEqual(cap);
      expect(p.cacheOccupancyBytes).toBeLessThanOrEqual(sim.totalDownloadBytes);
      expect(p.l2LiveBytes).toBeLessThanOrEqual(p.cacheOccupancyBytes);
      expect(p.ramOccupancyBytes).toBeLessThanOrEqual(ramCap);
    }
    expect(sim.peakDiskBytes).toBe(cap);
    expect(sim.peakRamBytes).toBeLessThanOrEqual(ramCap);
  });

  test("second session: L1 clears but L2 persists (zero wire with a huge L2)", () => {
    const sim = simulateSession(fixtureFootprints(), 1024 * 1024, 1); // 1 MiB L1, 1 TiB L2
    const second = sim.phases.filter((p) => p.phase === "second-session");
    for (const p of second) {
      expect(p.downloadBytes).toBe(0);
      expect(p.ramHitBytes).toBe(0); // L1 was cleared between sessions
      expect(p.cacheHitBytes).toBeGreaterThan(0); // served from persistent L2
    }
  });

  test("one-accounting-block tiers force misses and evictions on every revisit", () => {
    const sim = simulateSession(fixtureFootprints(), 1, 1);
    expect(sim.evictions).toBeGreaterThan(0);
    const second = sim.phases.filter((p) => p.phase === "second-session" && p.map !== null);
    for (const p of second) expect(p.downloadBytes).toBeGreaterThan(0);
  });

  test("tour covers startup, every map travel+base, returns, second session", () => {
    const sim = simulateSession(fixtureFootprints(), ASSUMPTIONS.defaultCacheMiB);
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

  test("larger L2 disk never downloads more than a smaller one on this tour", () => {
    const small = simulateSession(fixtureFootprints(), 128);
    const big = simulateSession(fixtureFootprints(), 8192);
    expect(big.totalDownloadBytes).toBeLessThanOrEqual(small.totalDownloadBytes);
  });
});

describe("bandwidth + report", () => {

  test("report: stock install equals inventory SizeOnDisk; tiny peak far below stock", () => {
    const report = buildReport(fixtureInventory(), ASSUMPTIONS.defaultCacheMiB);
    expect(report.stock.installBytes).toBe(200 * GIB);
    expect(report.stock.perSessionDownloadBytes).toBe(0);
    expect(report.tiny.peakDiskBytes).toBeLessThan(report.stock.installBytes / 10);
    expect(report.tiny.peakDiskBytes).toBeLessThanOrEqual(
      report.tiny.coreInstallBytes + report.tiny.totalDownloadBytes,
    );
    expect(report.tiny.ramCacheMiB).toBe(512);
    expect(ASSUMPTIONS.tinyCoreBytes).toBe(324138512);
    expect(report.tiny.coreInstallBytes).toBe(324138512);
    expect(report.measuredBenchmarks.vpsBenchHttpLoopback.dynamic.reqPerSec).toBe(8063);
    expect(report.measuredBenchmarks.vpsBenchHttpLoopback.prepacked.reqPerSec).toBe(40146);
    expect(report.measuredBenchmarks.vpsBenchHttpLoopback.prepacked.packMs).toBe(694);
    expect(report.measuredBenchmarks.localSteamHydration.bytes).toBe(316274414);
    expect(report.measuredBenchmarks.localSteamHydration.freshCopySeconds.before).toEqual([6.22, 6.22]);
    expect(report.presets).toHaveLength(6);
    expect(report.presets[0]?.stockInstallSeconds).toBeGreaterThan(report.presets[5]?.stockInstallSeconds ?? 0);
  });

});

