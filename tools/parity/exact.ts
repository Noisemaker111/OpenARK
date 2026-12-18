import { isDeepStrictEqual } from "node:util";
import { parseProbe, type ProbeRun } from "./probe.ts";

// Rust against Rust on the same route. Strict sample equality is separate
// from the tolerances used to compare two independent stock simulations.
export function exactProbeDiff(left: string, right: string) {
  function read(text: string, side: string): ProbeRun {
    const run = parseProbe(text);
    const { start, samples, end } = run;
    const seconds = start.empty_secs + start.route_secs;
    const rows = text.split(/\r?\n/).filter(l => l.trim()).map(l => JSON.parse(l));
    if (rows.filter(r => r.kind === "start").length !== 1 || rows[0]?.kind !== "start" ||
        rows.filter(r => r.kind === "end").length !== 1 || rows.at(-1)?.kind !== "end" ||
        !Number.isSafeInteger(seconds) || seconds <= 0 || !start.tick_stasis_ok ||
        run.errors.length || (start.route_secs > 0 && !run.player_ok) ||
        end?.reason !== "done" || end.run !== start.run || end.t !== seconds || samples.length !== seconds)
      throw Error(side + " probe is incomplete or invalid");
    for (const [i, row] of samples.entries()) {
      if (row.t !== i || row.run !== start.run || row.schema !== start.schema ||
          row.phase !== (i < start.empty_secs ? "empty" : "route") ||
          !row.dinos || !row.near || !Number.isFinite(row.world_time) || !(row.frames > 0) ||
          (start.tick != null && row.frames !== start.tick))
        throw Error(side + " invalid sample at second " + i);
    }
    return run;
  }
  const a = read(left, "first"), b = read(right, "second");
  const { unix_ms: _a, ...startA } = a.start;
  const { unix_ms: _b, ...startB } = b.start;
  if (!isDeepStrictEqual(startA, startB)) throw Error("different probe setup, starting world or route");
  const changes = new Map<string, { seconds: number; first: number; before: unknown; after: unknown }>();
  function compare(path: string, x: unknown, y: unknown, t: number) {
    if (isDeepStrictEqual(x, y)) return;
    if (x && y && typeof x === "object" && typeof y === "object" && !Array.isArray(x) && !Array.isArray(y)) {
      const l = x as Record<string, unknown>, r = y as Record<string, unknown>;
      for (const key of new Set([...Object.keys(l), ...Object.keys(r)])) {
        if (!path && (key === "tick_ms" || key === "rss_mb")) continue;
        compare(path ? path + "." + key : key, l[key], r[key], t);
      }
      return;
    }
    const prev = changes.get(path);
    if (prev) prev.seconds++;
    else changes.set(path, { seconds: 1, first: t, before: x, after: y });
  }
  a.samples.forEach((row, t) => compare("", row, b.samples[t], t));
  return { samples: a.samples.length, changes: Object.fromEntries(changes) };
}
