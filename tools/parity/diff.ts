// A (stock) vs B (the change): every world number per phase within its tolerance, or the change fails.
// Tolerances are the noise between two stock runs from one save (wild AI is random), measured by the
// `stock-vs-stock` case and kept in this one table. Frames per second is the speed number, not parity.
import type { PhaseSummary, ProbeRun } from "./probe.ts";
import { summarize } from "./probe.ts";

export interface Tolerance { abs: number; rel: number; why: string }

export const TOLERANCE: Record<
  Exclude<keyof PhaseSummary, "seconds" | "fps" | "moving_total" | "near_moving_total" | "crates_moving_total">,
  Tolerance
> = {
  world_rate: { abs: 0.02, rel: 0, why: "world clock seconds per wall second; a skipped tick slows it" },
  awake: { abs: 5, rel: 0.1, why: "dinos out of stasis; stasis shortcuts park them" },
  moving_frac: { abs: 0.05, rel: 0, why: "share of awake dinos that moved in the last second; frozen dinos" },
  speed: { abs: 20, rel: 0.15, why: "cm/s of moving dinos; throttled movement ticks" },
  near_awake: { abs: 3, rel: 0.15, why: "awake within 250 m of the route; what a flying player sees" },
  near_moving_frac: { abs: 0.08, rel: 0, why: "dinos moving around the route" },
  near_speed: { abs: 20, rel: 0.15, why: "speed around the route" },
  tamed_food_rate: { abs: 0.5, rel: 0.25, why: "tamed food per second, a timer that stasis shortcuts stop" },
  crates: { abs: 4, rel: 0, why: "supply drops present (stock-vs-stock empty-phase spawn noise measured 2.7)" },
  crates_moving_frac: { abs: 0.15, rel: 0, why: "supply drops falling; frozen supply drops" },
  crate_fall_rate: { abs: 20, rel: 0.25, why: "cm/s a falling supply drop comes down" },
  dinos_end: { abs: 10, rel: 0.02, why: "dinos alive at the end (spawns, repopulation)" },
  structures_end: { abs: 10, rel: 0.01, why: "structures at the end (decay, crates; stock-vs-stock empty-phase noise measured 7)" },
};

/** Numbers that need the route viewer; an empty map has none. */
const ROUTE_ONLY = new Set(["near_awake", "near_moving_frac", "near_speed"]);

/** Ratio metrics and the summed count behind them: a speed over 3 moving dino-seconds (measured
 *  stock-vs-stock: A 3, B 0) is noise, not a freeze. Below the floor on both sides, skip judging. */
const RATIO_DENOM: Record<string, "moving_total" | "near_moving_total" | "crates_moving_total"> = {
  speed: "moving_total",
  near_speed: "near_moving_total",
  crate_fall_rate: "crates_moving_total",
};
const RATIO_MIN = 20;

export interface MetricDiff { phase: string; metric: string; a: number; b: number; ok: boolean; why: string }

export interface ParityVerdict {
  pass: boolean;
  problems: string[];
  metrics: MetricDiff[];
  phases: Record<string, { a: PhaseSummary; b: PhaseSummary } | null>;
}

export function within(a: number, b: number, t: Tolerance): boolean {
  const d = Math.abs(b - a);
  return d <= t.abs || (t.rel > 0 && d <= t.rel * Math.max(Math.abs(a), Math.abs(b)));
}

/** Same save and same route in both runs, or the comparison means nothing. */
export function sameWorld(a: ProbeRun, b: ProbeRun): string[] {
  const p: string[] = [];
  if (a.start.wild_spots !== b.start.wild_spots) p.push(`different saves: ${a.start.wild_spots} vs ${b.start.wild_spots} wild dinos at start`);
  if (JSON.stringify(a.start.waypoints) !== JSON.stringify(b.start.waypoints)) p.push("different routes (save or seed differ)");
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
      const denom = RATIO_DENOM[metric];
      const judged = !denom || sa[denom] >= RATIO_MIN || sb[denom] >= RATIO_MIN;
      metrics.push({ phase, metric, a: va, b: vb, ok: !judged || within(va, vb, t), why: judged ? t.why : `${t.why} (not judged: almost nothing moved on either side)` });
    }
  }
  return { pass: problems.length === 0 && metrics.length > 0 && metrics.every((m) => m.ok), problems, metrics, phases };
}

export function verdictTable(v: ParityVerdict): string {
  const f = (n: number) => (Math.abs(n) >= 100 ? n.toFixed(0) : n.toFixed(3));
  const rows = v.metrics.map((m) => `${m.ok ? "ok  " : "FAIL"} ${m.phase.padEnd(6)} ${m.metric.padEnd(18)} A ${f(m.a).padStart(9)}  B ${f(m.b).padStart(9)}  ${m.ok ? "" : m.why}`);
  for (const [phase, s] of Object.entries(v.phases)) if (s) rows.push(`info ${phase.padEnd(6)} ${"fps".padEnd(18)} A ${f(s.a.fps).padStart(9)}  B ${f(s.b.fps).padStart(9)}  (speed, not parity)`);
  return [...v.problems.map((p) => `INVALID ${p}`), ...rows, v.pass ? "PASS: the world behaves like stock" : "FAIL: the world does not behave like stock"].join("\n");
}
