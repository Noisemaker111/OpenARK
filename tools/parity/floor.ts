// Did the route exercise anything? Every record before Dec 14 evening had a route moving share of 0
// on both sides and 0 awake dinos near the route (E21): such a pass says the world matched stock
// where nothing moved, and proves nothing about movement, speed or AI throttles. A record says so
// (`exercised`), its summary says UNEXERCISED and the gate warns. It is not INVALID yet: no run
// today clears the floor, so INVALID would block every perf default; once the probe's route wakes
// dinos, the floor moves into diff.ts `compare()` as a problem (which re-opens every record).
import { type ProbeRun, summarize } from "./probe.ts";

/** Moving dino-seconds stock's route must reach: diff.ts judges `speed` only above 20 of them. */
export const MIN_ROUTE_MOVING = 20;

export interface Exercised { ok: boolean; moving_s: number; awake_s: number; near_awake_s: number }

/** The stock side's route against the floor (only A: a change that freezes dinos must FAIL on its
 *  own numbers); null when the run had no route phase or too few samples to say. */
export function movementFloor(a: ProbeRun): Exercised | null {
  if (a.start.route_secs <= 0) return null;
  const s = summarize(a, "route");
  if (!s) return null;
  return { ok: s.moving_total >= MIN_ROUTE_MOVING, moving_s: s.moving_total, awake_s: s.awake_total, near_awake_s: s.near_awake_total };
}

export const floorText = (e: Exercised) =>
  `route moved ${e.moving_s} dino-seconds on stock (floor ${MIN_ROUTE_MOVING}; awake ${e.awake_s}, near the route ${e.near_awake_s}): movement and AI were not exercised`;

/** A record's exercise: its own field, or for records from before the field, its route moving share
 *  (0 on both sides means nothing moved). */
export function recordExercised(r: { exercised?: Exercised | null; metrics: { phase: string; metric: string; a: number; b: number }[] }): boolean | null {
  if (r.exercised) return r.exercised.ok;
  const m = r.metrics.find((x) => x.phase === "route" && x.metric === "moving_frac");
  return m ? m.a > 0 || m.b > 0 : null;
}
