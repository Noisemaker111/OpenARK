// Did the route exercise anything? Every record before Stage 105 had a route moving share of 0 on
// both sides and 0 awake dinos near the route (E21): the stand-in pawn never counted as a player, so
// the server kept every wild dino around it in stasis (ark_server_abi::sim::WILD_AI_WAKE). Such a
// pass says the world matched stock where nothing moved, and proves nothing about movement, speed or
// AI throttles. Since the route's stand-in wakes wild AI (livemods parity_probe/stand_in.rs), a stock
// route below the floor is INVALID (diff.ts `compare()`), not a pass.
import { type ProbeRun, summarize } from "./probe.ts";

/** Dino-seconds moving near the route that stock's route must reach. Measured with the stand-in
 *  (tools/parity/wake.ts, TheIsland, 2026-12-14): ~50 of ~60 dinos within 250 m move each second,
 *  ~10,000 a 240 s route; the frozen negative control and every pre-Stage-105 record: 0. */
export const MIN_ROUTE_NEAR_MOVING = 300;

/** Moving dino-seconds on the whole map; diff.ts judges `speed` only above 20 of them. */
export const MIN_ROUTE_MOVING = 20;

export interface Exercised { ok: boolean; moving_s: number; awake_s: number; near_awake_s: number; near_moving_s?: number }

/** The stock side's route against the floor (only A: a change that freezes dinos must FAIL on its
 *  own numbers); null when the run had no route phase or too few samples to say. */
export function movementFloor(a: ProbeRun): Exercised | null {
  if (a.start.route_secs <= 0) return null;
  const s = summarize(a, "route");
  if (!s) return null;
  return {
    ok: s.near_moving_total >= MIN_ROUTE_NEAR_MOVING && s.moving_total >= MIN_ROUTE_MOVING,
    moving_s: s.moving_total,
    awake_s: s.awake_total,
    near_awake_s: s.near_awake_total,
    near_moving_s: s.near_moving_total,
  };
}

export const floorText = (e: Exercised) =>
  `route moved ${e.near_moving_s ?? 0} dino-seconds near the route on stock (floor ${MIN_ROUTE_NEAR_MOVING}; ${e.moving_s} on the map, awake ${e.awake_s}, awake near the route ${e.near_awake_s}): movement and AI were not exercised`;

/** A record's exercise: its own field, or for records from before the field, its route moving share
 *  (0 on both sides means nothing moved). */
export function recordExercised(r: { exercised?: Exercised | null; metrics: { phase: string; metric: string; a: number; b: number }[] }): boolean | null {
  if (r.exercised) return r.exercised.ok;
  const m = r.metrics.find((x) => x.phase === "route" && x.metric === "moving_frac");
  return m ? m.a > 0 || m.b > 0 : null;
}
