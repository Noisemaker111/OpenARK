// A (stock) vs B (the change): every world number per phase within its tolerance, or the change fails.
// Tolerances are the noise between two stock runs from one save (wild AI is random), measured by the
// `stock-vs-stock` case and kept in this one table. Frames per second is the speed number, not parity.
import { floorText, movementFloor } from "./floor.ts";
import type { PhaseSummary, ProbeRun } from "./probe.ts";
import { summarize } from "./probe.ts";

/** `slowerOnly`: only B below A (or below real time) counts; a stalled stock side is not a change. */
export interface Tolerance { abs: number; rel: number; why: string; slowerOnly?: boolean }

export const TOLERANCE: Record<
  Exclude<keyof PhaseSummary, "seconds" | "fps" | "moving_total" | "near_moving_total" | "crates_moving_total" | "awake_total" | "near_awake_total" | "wild_spawns_total" | "wild_gone_total" | "crate_spawns_total" | "stuck_total">,
  Tolerance
> = {
  world_rate: { abs: 0.02, rel: 0, slowerOnly: true, why: "world clock seconds per wall second; a skipped tick slows it" },
  awake: { abs: 5, rel: 0.1, why: "dinos out of stasis; stasis shortcuts park them" },
  moving_frac: { abs: 0.05, rel: 0, why: "share of awake dinos that moved in the last second; frozen dinos" },
  speed: { abs: 20, rel: 0.15, why: "cm/s of moving dinos; throttled movement ticks" },
  near_awake: { abs: 3, rel: 0.15, why: "awake within 250 m of the route; what a flying player sees" },
  near_moving_frac: { abs: 0.08, rel: 0, why: "dinos moving around the route" },
  near_speed: { abs: 20, rel: 0.15, why: "speed around the route" },
  tamed_food_rate: { abs: 0.5, rel: 0.25, why: "tamed food per second, a timer that stasis shortcuts stop" },
  // Supply drops: ~11 land in the 60 s empty window, so both crate numbers are 3 sigma of measured noise
  // (noise.ts, the wider phase); a band this wide barely catches a change: a longer window is the fix.
  crates: { abs: 6.5, rel: 0, why: "supply drops present (3 sigma of measured noise, empty phase)" },
  crates_moving_frac: { abs: 0.15, rel: 0, why: "supply drops falling; frozen supply drops" },
  crate_fall_rate: { abs: 20, rel: 0.25, why: "cm/s a falling supply drop comes down" },
  // Was rel 0.02 (~540 of 27,000 dinos), which hid RAM_OPT ending routes 101-124 dinos short;
  // stock-vs-stock |diff| <= 3 over 8 runs, every other single bit within 24 (2026-12-14 ledger).
  dinos_end: { abs: 30, rel: 0, why: "wild dinos alive at the end (spawns, repopulation; stock-vs-stock noise measured 3)" },
  structures_end: { abs: 10, rel: 0.01, why: "structures at the end (decay, crates; stock-vs-stock empty-phase noise measured 7)" },
  // Stage 96: frame-counted stock rules (zone refill once per frame per zone, stuck-in-floor after 11
  // frames) at a faster tick spawn and remove more per world minute. A route counts ~50 spawns, so
  // these are 3 sigma of measured noise (9 identical-code pairs, Dec 21), derived by noise.ts and held
  // to it by noise.test.ts: re-derive with `bun tools/parity/noise.ts`, never edit by hand.
  wild_spawns_per_min: { abs: 5.3, rel: 0, why: "wild dinos spawned per world minute (zone managers' refill; 3 sigma of measured noise)" },
  wild_gone_per_min: { abs: 1.7, rel: 0, why: "wild dinos gone per world minute (deaths, despawns, auto-kills; 3 sigma of measured noise)" },
  crate_spawns_per_min: { abs: 4.8, rel: 0, why: "supply drops appearing per world minute (3 sigma of measured noise, empty phase)" },
  stuck_per_min: { abs: 0.5, rel: 0.5, why: "wild dinos destroyed as stuck in their floor per world minute" },
};

/** Numbers that need the route viewer; an empty map has none. */
const ROUTE_ONLY = new Set(["near_awake", "near_moving_frac", "near_speed"]);

type Denom = "moving_total" | "near_moving_total" | "crates_moving_total" | "awake_total" | "near_awake_total" | "wild_spawns_total" | "wild_gone_total" | "crate_spawns_total" | "stuck_total";

/** Ratio metrics, the summed count behind each and the count below which (on both sides) it is not
 *  judged: a speed over 3 moving dino-seconds (stock-vs-stock: A 3, B 0) is noise, not a freeze. A
 *  moving share is a yes/no per awake dino-second, so its 0.05 tolerance needs ~150 of them to be
 *  two standard errors (stock-vs-stock 2026-12-14: 0 vs 0.065 over ~25 awake dino-seconds, empty map). */
const RATIO_DENOM: Record<string, { denom: Denom; min: number }> = {
  moving_frac: { denom: "awake_total", min: 150 },
  near_moving_frac: { denom: "near_awake_total", min: 150 },
  speed: { denom: "moving_total", min: 20 },
  near_speed: { denom: "near_moving_total", min: 20 },
  crate_fall_rate: { denom: "crates_moving_total", min: 20 },
  wild_spawns_per_min: { denom: "wild_spawns_total", min: 20 },
  wild_gone_per_min: { denom: "wild_gone_total", min: 20 },
  // A supply drop lands every few world minutes and a stuck spawn is rarer: a rate over one or two
  // of them is noise (Dec 14: one drop in a 55 s empty window read as 1.1 a minute against 0).
  crate_spawns_per_min: { denom: "crate_spawns_total", min: 5 },
  stuck_per_min: { denom: "stuck_total", min: 5 },
};

export interface MetricDiff { phase: string; metric: string; a: number; b: number; ok: boolean; why: string }

export interface ParityVerdict {
  pass: boolean;
  problems: string[];
  metrics: MetricDiff[];
  phases: Record<string, { a: PhaseSummary; b: PhaseSummary } | null>;
}

export function within(a: number, b: number, t: Tolerance): boolean {
  // A busy host can stall stock (A 0.98, B 1.01 on Dec 14); a skipped tick can only make B slower.
  if (t.slowerOnly) return b >= Math.min(a, 1) - t.abs;
  const d = Math.abs(b - a);
  return d <= t.abs || (t.rel > 0 && d <= t.rel * Math.max(Math.abs(a), Math.abs(b)));
}

/** World seconds two sides may start apart: one frame at the 3 Hz empty-map rate, plus slack. */
export const MAX_START_SKEW_S = 1;

/** How far one route waypoint may sit from the other side's: the same picked dino after the
 *  wait for the start world time (awake ones wander; a different pick is kilometres away). */
export const WAYPOINT_CM = 5_000;

const far = (x: number[], y: number[]) => Math.hypot(x[0]! - y[0]!, x[1]! - y[1]!, x[2]! - y[2]!) > WAYPOINT_CM;

/** Same save and same route in both runs, or the comparison means nothing. Both sides wait for one
 *  world time, so a few random spawns apart is stock noise (stock-vs-stock 26993 vs 26998 wild dinos). */
export function sameWorld(a: ProbeRun, b: ProbeRun): string[] {
  const p: string[] = [];
  const ws = Math.abs(a.start.wild_spots - b.start.wild_spots);
  if (ws > TOLERANCE.dinos_end.abs) p.push(`different worlds at start: ${a.start.wild_spots} vs ${b.start.wild_spots} wild dinos (a boot-time change or a different save)`);
  const wa0 = a.start.waypoints;
  const wb0 = b.start.waypoints;
  if (wa0.length !== wb0.length || wa0.some((w, i) => far(w, wb0[i]!))) p.push("different routes (save, seed or wild dinos differ)");
  // A side that booted sooner has simulated longer at the same wall time (load-time fixes: +22-33 s
  // world time, more supply drops at t=0, measured Dec 14). Compare at one world time or not at all.
  const wa = a.start.world_time;
  const wb = b.start.world_time;
  if (wa !== undefined && wb !== undefined && Math.abs(wa - wb) > MAX_START_SKEW_S) {
    p.push(`sides started ${Math.abs(wa - wb).toFixed(1)} s of world time apart (boot speed differs; the run must start them at one world time)`);
  }
  for (const [n, r] of [["A", a], ["B", b]] as const) {
    if (!r.start.tick_stasis_ok) p.push(`${n}: TickStasisForCharacter not found, the route woke nothing`);
    if (r.start.route_secs > 0 && !r.player_ok) p.push(`${n}: test player pawn did not spawn, dinos wake but do not move for a bare viewer`);
    if (!r.start.idle_ok) p.push(`${n}: the empty-map switch address is wrong for this build`);
    if (!r.end || r.end.reason !== "done") p.push(`${n}: run did not finish (${r.end?.reason ?? "no end row"})`);
    if (r.errors.length) p.push(`${n}: ${r.errors.join("; ")}`);
  }
  return p;
}

export function compare(a: ProbeRun, b: ProbeRun): ParityVerdict {
  const problems = sameWorld(a, b);
  // A stock route that moved no dinos proves nothing about AI or movement (floor.ts).
  const exercised = movementFloor(a);
  if (exercised && !exercised.ok) problems.push(floorText(exercised));
  const metrics: MetricDiff[] = [];
  const phases: ParityVerdict["phases"] = {};
  for (const phase of ["empty", "route"] as const) {
    const sa = summarize(a, phase);
    const sb = summarize(b, phase);
    const wanted = phase === "empty" ? a.start.empty_secs : a.start.route_secs;
    if (!sa || !sb) {
      phases[phase] = null;
      if (wanted > 0) problems.push(`${phase}: too few samples (A ${sa ? "ok" : "short"}, B ${sb ? "ok" : "short"})`);
      continue;
    }
    phases[phase] = { a: sa, b: sb };
    for (const [metric, t] of Object.entries(TOLERANCE)) {
      if (phase === "empty" && ROUTE_ONLY.has(metric)) continue;
      const va = sa[metric as keyof PhaseSummary] as number;
      const vb = sb[metric as keyof PhaseSummary] as number;
      const r = RATIO_DENOM[metric];
      const judged = !r || sa[r.denom] >= r.min || sb[r.denom] >= r.min;
      metrics.push({ phase, metric, a: va, b: vb, ok: !judged || within(va, vb, t), why: judged ? t.why : `${t.why} (not judged: too few samples on either side)` });
    }
  }
  return { pass: problems.length === 0 && metrics.length > 0 && metrics.every((m) => m.ok), problems, metrics, phases };
}

export function verdictTable(v: ParityVerdict): string {
  const f = (n: number) => (Math.abs(n) >= 100 ? n.toFixed(0) : n.toFixed(3));
  const rows = v.metrics.map((m) => `${m.ok ? "ok  " : "FAIL"} ${m.phase.padEnd(6)} ${m.metric.padEnd(18)} A ${f(m.a).padStart(9)}  B ${f(m.b).padStart(9)}  ${m.ok ? "" : m.why}`);
  for (const [phase, s] of Object.entries(v.phases)) if (s) rows.push(`info ${phase.padEnd(6)} ${"fps".padEnd(18)} A ${f(s.a.fps).padStart(9)}  B ${f(s.b.fps).padStart(9)}  (speed, not parity)`);
  const r = v.phases.route;
  if (r) rows.push(`info route  ${"moved dino-s".padEnd(18)} A ${String(r.a.moving_total).padStart(9)}  B ${String(r.b.moving_total).padStart(9)}  (near the route: A ${r.a.near_moving_total}, B ${r.b.near_moving_total})`);
  return [...v.problems.map((p) => `INVALID ${p}`), ...rows, v.pass ? "PASS: the world behaves like stock" : "FAIL: the world does not behave like stock"].join("\n");
}
