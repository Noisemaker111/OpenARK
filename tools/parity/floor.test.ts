import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { compare, verdictTable } from "./diff.ts";
import { floorText, MIN_ROUTE_NEAR_MOVING, movementFloor, recordExercised } from "./floor.ts";
import { type ProbeRun, parseProbe, type SampleRow } from "./probe.ts";

const fixture = readFileSync(resolve(import.meta.dir, "fixture.jsonl"), "utf8");

/** A 60 s run whose route moves `near` dinos near the route (and `near + 5` on the map) each second. */
function run(near: number): ProbeRun {
  const r = parseProbe(fixture);
  const s0 = r.samples[0]!;
  const samples: SampleRow[] = [];
  for (let t = 0; t < 60; t++) {
    const route = t >= 20;
    const g = { total: 1000, tamed: 50, awake: 100, moving: route ? near + 5 : 5, speed_sum: (near + 5) * 300 };
    const n = { total: 60, tamed: 0, awake: route ? 60 : 0, moving: route ? near : 0, speed_sum: near * 300 };
    samples.push({ ...s0, t, phase: route ? "route" : "empty", world_time: 1000 + t, frames: 30, dinos: g, near: n });
  }
  return { ...r, start: { ...r.start, empty_secs: 20, route_secs: 40 }, samples, player_ok: true };
}

describe("a route that moves nothing proves nothing about movement", () => {
  test("stock moving no dinos near its route is unexercised, and says why", () => {
    const e = movementFloor(run(0))!;
    expect(e.ok).toBe(false);
    expect(floorText(e)).toMatch(new RegExp(`^route moved 0 dino-seconds near the route on stock \\(floor ${MIN_ROUTE_NEAR_MOVING}; \\d+ on the map`));
  });
  test("a route the stand-in wakes (~50 of 60 near dinos moving, measured) is exercised", () => {
    expect(movementFloor(run(50))?.ok).toBe(true);
    expect(movementFloor(run(5))?.ok).toBe(false);
  });
  test("an unexercised stock route is INVALID, not a pass", () => {
    const v = compare(run(0), run(0));
    expect(v.pass).toBe(false);
    expect(verdictTable(v)).toMatch(/^INVALID route moved 0 dino-seconds near the route on stock/m);
  });
  test("a frozen side against a moving stock route FAILS on its numbers (the negative control), and the moved dino-seconds print", () => {
    const v = compare(run(50), run(0));
    expect(v.problems).toEqual([]);
    expect(v.pass).toBe(false);
    expect(v.metrics.filter((m) => !m.ok).map((m) => m.metric)).toContain("near_moving_frac");
    expect(verdictTable(v)).toMatch(/info route  moved dino-s +A +1925 +B +175 +\(near the route: A 1750, B 0\)/);
    expect(compare(run(50), run(50)).pass).toBe(true);
  });
  test("records before the field read their route moving share", () => {
    const m = (a: number, b: number) => ({ metrics: [{ phase: "route", metric: "moving_frac", a, b }] });
    expect(recordExercised(m(0, 0))).toBe(false);
    expect(recordExercised(m(0.07, 0))).toBe(true);
    expect(recordExercised({ metrics: [] })).toBe(null);
    expect(recordExercised({ ...m(0, 0), exercised: { ok: true, moving_s: 30, awake_s: 900, near_awake_s: 40 } })).toBe(true);
  });
});
