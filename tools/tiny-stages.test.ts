// tiny-stages.test.ts — stage-model invariants (synthetic footprints, no Steam).
import { describe, expect, test } from "bun:test";
import { ASSUMPTIONS, type MapFootprint } from "./stream-simulation.ts";
import { SLOW_LINK_MBPS, STAGE_WINDOWS_SECONDS, stages, type Stage } from "./tiny-stages.ts";

const MIB = 1024 * 1024;
const GIB = 1024 * MIB;

function footprint(map: string, gib: number, source: MapFootprint["source"] = "measured"): MapFootprint {
  return { map, measuredBytes: gib * GIB, footprintBytes: gib * GIB, source };
}

const STAGE_ORDER = ["cold menu", "arrival", "look around", "flight to 60%", "remaining to 100%"];

/** Rows for one map at one link speed, in stage order. */
function atLink(rows: Stage[], map: string, mbps: number): Stage[] {
  return rows.filter((r) => r.map === map && r.mbps === mbps);
}

describe("tiny-stages shape", () => {
  test("every map x stage x slow link, in map/stage/link order", () => {
    const rows = stages([footprint("TheIsland", 10), footprint("Ragnarok", 20)], 128);
    expect(rows).toHaveLength(2 * STAGE_ORDER.length * SLOW_LINK_MBPS.length);
    expect([...SLOW_LINK_MBPS]).toEqual([1, 3, 5, 10, 25, 50, 100, 300, 1000]);
    expect([...STAGE_WINDOWS_SECONDS]).toEqual([60, 120, 60, 600, 1800]);
    for (let m = 0; m < 2; m++) {
      for (let s = 0; s < STAGE_ORDER.length; s++) {
        const block = rows.slice(m * 45 + s * 9, m * 45 + s * 9 + 9);
        expect(block.map((r) => r.stage)).toEqual(Array(9).fill(STAGE_ORDER[s]));
        expect(block.map((r) => r.mbps)).toEqual([...SLOW_LINK_MBPS]);
        expect(block.map((r) => r.windowSeconds)).toEqual(Array(9).fill(STAGE_WINDOWS_SECONDS[s]));
      }
    }
  });

  test("empty input yields no rows; output is deterministic and pure", () => {
    expect(stages([], 128)).toEqual([]);
    const fps = [footprint("TheIsland", 10)];
    const before = JSON.stringify(fps);
    expect(stages(fps, 128)).toEqual(stages(fps, 128));
    expect(JSON.stringify(fps)).toBe(before);
  });

  test("source passes through per footprint", () => {
    const rows = stages([footprint("Genesis", 10, "shared-pool median estimate")], 128);
    expect(rows.every((r) => r.source === "shared-pool median estimate")).toBe(true);
  });
});

describe("tiny-stages byte model", () => {
  test("cold menu is the startup working set at the wire ratio, reset per map", () => {
    const rows = stages([footprint("TheIsland", 10), footprint("Ragnarok", 1)], 128);
    const menuWire = Math.round(ASSUMPTIONS.startupWorkingSetMiB * MIB * ASSUMPTIONS.wireRatio);
    for (const map of ["TheIsland", "Ragnarok"]) {
      const menu = atLink(rows, map, 100)[0];
      expect(menu?.stage).toBe("cold menu");
      expect(menu?.downloadBytes).toBe(menuWire);
      expect(menu?.totalBytes).toBe(menuWire);
    }
  });

  test("distinct footprint fetched once: increments sum to the final total", () => {
    const fps = [footprint("TheIsland", 10), footprint("Valguero", 7)];
    const rows = stages(fps, 512);
    for (const f of fps) {
      const seq = atLink(rows, f.map, 25);
      const sum = seq.reduce((s, r) => s + r.downloadBytes, 0);
      const menuWire = Math.round(ASSUMPTIONS.startupWorkingSetMiB * MIB * ASSUMPTIONS.wireRatio);
      const footprintWire = Math.round(f.footprintBytes * ASSUMPTIONS.wireRatio);
      expect(sum).toBe(menuWire + footprintWire);
      expect(seq.at(-1)?.totalBytes).toBe(sum);
      // Cumulative total walks the running sum stage by stage.
      let running = 0;
      for (const r of seq) {
        running += r.downloadBytes;
        expect(r.totalBytes).toBe(running);
      }
      // Totals never decrease within a map.
      for (let i = 1; i < seq.length; i++) {
        expect(seq[i]!.totalBytes).toBeGreaterThanOrEqual(seq[i - 1]!.totalBytes);
      }
    }
  });

  test("cumulative footprint shares hit 16% / 21% / 60% / 100%", () => {
    const f = footprint("TheIsland", 16);
    const seq = atLink(stages([f], 3072), "TheIsland", 100);
    const menuWire = Math.round(ASSUMPTIONS.startupWorkingSetMiB * MIB * ASSUMPTIONS.wireRatio);
    for (const [i, share] of [0.16, 0.21, 0.6, 1].entries()) {
      const got = (seq[i + 1]!.totalBytes - menuWire) / (seq.at(-1)!.totalBytes - menuWire);
      expect(got).toBeCloseTo(share, 6);
    }
  });

  test("core install wire is excluded: zero footprint downloads menu wire only", () => {
    const rows = stages([footprint("Empty", 0)], 128);
    const seq = atLink(rows, "Empty", 100);
    const menuWire = Math.round(ASSUMPTIONS.startupWorkingSetMiB * MIB * ASSUMPTIONS.wireRatio);
    expect(seq.at(-1)?.totalBytes).toBe(menuWire);
    expect(seq.slice(1).every((r) => r.downloadBytes === 0)).toBe(true);
  });

  test("diskBytes is L2 occupancy bounded by the cache cap, monotonic per map", () => {
    const fps = [footprint("TheIsland", 10)];
    const cap = 128 * MIB;
    for (const r of stages(fps, 128)) {
      expect(r.diskBytes).toBeLessThanOrEqual(cap);
      expect(r.diskBytes).toBe(Math.min(r.totalBytes, cap));
    }
    const seq = atLink(stages(fps, 128), "TheIsland", 10);
    for (let i = 1; i < seq.length; i++) {
      expect(seq[i]!.diskBytes).toBeGreaterThanOrEqual(seq[i - 1]!.diskBytes);
    }
    // Huge cache: everything downloaded fits on the L2 ring.
    for (const r of stages(fps, 1024 * 1024)) expect(r.diskBytes).toBe(r.totalBytes);
    // Zero cache: nothing is retained.
    for (const r of stages(fps, 0)) expect(r.diskBytes).toBe(0);
    // Larger cache never retains less at the final stage.
    const diskAt = (cacheMiB: number) => atLink(stages(fps, cacheMiB), "TheIsland", 100).at(-1)!.diskBytes;
    expect(diskAt(3072)).toBeGreaterThanOrEqual(diskAt(512));
    expect(diskAt(512)).toBeGreaterThanOrEqual(diskAt(128));
  });
});

describe("tiny-stages timing", () => {
  test("seconds are incremental wire transfer at the efficiency factor", () => {
    const rows = stages([footprint("TheIsland", 10)], 128);
    for (const r of rows) {
      const expected = (r.downloadBytes * 8) / (r.mbps * 1e6 * ASSUMPTIONS.efficiency);
      expect(r.seconds).toBeCloseTo(expected, 9);
      expect(Number.isFinite(r.seconds)).toBe(true);
    }
    // Faster link => strictly less time for a nonzero stage.
    const menu = (mbps: number) => rows.find((r) => r.stage === "cold menu" && r.mbps === mbps)!;
    expect(menu(1000).seconds).toBeLessThan(menu(100).seconds);
    expect(menu(100).seconds).toBeLessThan(menu(1).seconds);
  });

  test("requiredMbps is the nominal speed fitting the window at efficiency", () => {
    const rows = stages([footprint("TheIsland", 10), footprint("Empty", 0)], 128);
    for (const r of rows) {
      const expected = (r.downloadBytes * 8) / (r.windowSeconds * ASSUMPTIONS.efficiency * 1e6);
      expect(r.requiredMbps).toBeCloseTo(expected, 9);
      // Fits the window exactly iff the row's link meets the requirement.
      const fits = r.seconds <= r.windowSeconds + 1e-9;
      expect(fits).toBe(r.mbps + 1e-9 >= r.requiredMbps);
    }
    // Same stage+map implies the same requirement across link rows.
    const at = (map: string, stage: string) =>
      new Set(rows.filter((r) => r.map === map && r.stage === stage).map((r) => r.requiredMbps));
    expect(at("TheIsland", "arrival").size).toBe(1);
    expect(at("Empty", "arrival")).toEqual(new Set([0]));
  });

  test("non-finite cache / footprint inputs stay finite", () => {
    const rows = stages([{ map: "Odd", measuredBytes: 0, footprintBytes: Number.NaN, source: "measured" }], Number.NaN);
    for (const r of rows) {
      expect(Number.isFinite(r.downloadBytes)).toBe(true);
      expect(Number.isFinite(r.requiredMbps)).toBe(true);
      expect(r.diskBytes).toBe(0);
    }
  });
});
