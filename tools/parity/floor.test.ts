import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { floorText, MIN_ROUTE_MOVING, movementFloor, recordExercised } from "./floor.ts";
import { type ProbeRun, parseProbe, type SampleRow } from "./probe.ts";

const fixture = readFileSync(resolve(import.meta.dir, "fixture.jsonl"), "utf8");

/** A 60 s run whose route moves `moving` dinos each second. */
function run(moving: number): ProbeRun {
  const r = parseProbe(fixture);
  const s0 = r.samples[0]!;
  const samples: SampleRow[] = [];
  for (let t = 0; t < 60; t++) {
    const g = { total: 1000, tamed: 50, awake: 44, moving, speed_sum: moving * 300 };
    samples.push({ ...s0, t, phase: t < 20 ? "empty" : "route", world_time: 1000 + t, frames: 30, dinos: g, near: { ...g, awake: 0, moving: 0, speed_sum: 0 } });
  }
  return { ...r, start: { ...r.start, empty_secs: 20, route_secs: 40 }, samples, player_ok: true };
}

describe("a route that moves nothing proves nothing about movement", () => {
  test("stock moving 0 dinos on its route is unexercised, and says why", () => {
    const e = movementFloor(run(0))!;
    expect(e.ok).toBe(false);
    expect(floorText(e)).toMatch(/^route moved 0 dino-seconds on stock \(floor 20; awake \d+, near the route 0\)/);
  });
  test("a route above the floor is exercised", () => {
    expect(MIN_ROUTE_MOVING).toBe(20);
    expect(movementFloor(run(3))?.ok).toBe(true);
  });
  test("records before the field read their route moving share", () => {
    const m = (a: number, b: number) => ({ metrics: [{ phase: "route", metric: "moving_frac", a, b }] });
    expect(recordExercised(m(0, 0))).toBe(false);
    expect(recordExercised(m(0.07, 0))).toBe(true);
    expect(recordExercised({ metrics: [] })).toBe(null);
    expect(recordExercised({ ...m(0, 0), exercised: { ok: true, moving_s: 30, awake_s: 900, near_awake_s: 40 } })).toBe(true);
  });
});
