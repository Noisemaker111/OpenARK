// bun tools/command-perf.ts [checkout] — read local timings without running a
// build, a game, or a land. Nested stages overlap and must not be added to wall time.
import { appendFileSync, existsSync, mkdirSync, readFileSync, statSync } from "node:fs";
import { join, resolve } from "node:path";
import { isDeepStrictEqual } from "node:util";
import { readPasses } from "./gate/pass.ts";

type Sample = { stage: string; ms: number; at: number };

// Keep only timings. Exclude compiler output, arguments, private paths and test data.
export function recordBuilds(root: string, os: string, results: {name: string; ok: boolean; ms: number}[]) {
  const at = Date.now();
  const lines = results.filter(r => r.ok && r.name.startsWith("build ")).map(r =>
    JSON.stringify({stage: os + " / " + r.name, ms: r.ms, at}));
  if (!lines.length) return;
  mkdirSync(join(root, "target"), {recursive: true});
  appendFileSync(join(root, "target", "build-times.jsonl"), lines.join("\n") + "\n");
}

export function summarize(samples: Sample[]) {
  const groups = new Map<string, Sample[]>();
  for (const s of samples) {
    if (!Number.isFinite(s.ms) || s.ms < 0 || !Number.isFinite(s.at)) continue;
    if (!groups.has(s.stage)) groups.set(s.stage, []);
    groups.get(s.stage)!.push(s);
  }
  return Array.from(groups, ([stage, rows]) => {
    rows.sort((a, b) => a.at - b.at);
    const times = rows.map(r => r.ms).sort((a, b) => a - b);
    const n = times.length;
    const median = (times[Math.floor((n - 1) / 2)] + times[Math.floor(n / 2)]) / 2;
    const last = rows[n - 1].ms;
    return { stage, n, median, last, delta: n > 1 ? last - rows[n - 2].ms : null };
  }).sort((a, b) => b.median - a.median);
}

export function samples(root: string): Sample[] {
  const out = readPasses(root).map(p => ({
    stage: "check " + p.os, ms: p.wallS * 1000, at: Date.parse(p.at),
  }));
  for (const source of ["build-times", "land-runs"]) {
    const file = join(root, "target", source + ".jsonl");
    if (!existsSync(file)) continue;
    for (const line of readFileSync(file, "utf8").split("\n")) {
      if (!line.trim()) continue;
      let row;
      try { row = JSON.parse(line); } catch { continue; } // append in progress
      if (typeof row?.stage !== "string") continue;
      if (source === "build-times") {
        out.push({stage: row.stage, ms: row.ms, at: row.at});
        continue;
      }
      if (!row.ok || !["end", "result"].includes(row.event)) continue;
      out.push({stage: row.stage === "land" ? "land" : "land / " + row.stage,
        ms: row.ms, at: Date.parse(row.at)});
    }
  }
  const glob = new Bun.Glob("target/offline-effects/run-*/report.json");
  for (const file of glob.scanSync({cwd: root, absolute: true})) {
    let report;
    try { report = JSON.parse(readFileSync(file, "utf8")); } catch { continue; }
    if (!report?.timesMs) continue;
    const name = report.save ? "inventory" : report.expectedReplies
      ? report.geometry?.cache ? "movement cached" : report.geometry?.source ? "movement content" : "movement flat"
      : report.steps ? "effects" : undefined;
    if (!name) continue;
    const at = statSync(file).mtimeMs;
    // Older captures record stages only. Do not invent a wall time by
    // adding them, or rank a nested boot measurement as a separate command.
    if (typeof report.totalMs === "number") out.push({stage:name, ms:report.totalMs, at});
    if (name === "inventory") {
      for (const [phase,ms] of Object.entries(report.bootMs ?? {})) {
        if (typeof ms === "number" && /^\w+$/.test(phase))
          out.push({stage:"inventory / boot / " + phase, ms, at});
      }
    }
    for (const key of ["extract", "build", "replay"]) {
      out.push({stage: name + " / " + key, ms: report.timesMs[key], at});
    }
  }
  return out;
}

export function slowestCommands(rows: ReturnType<typeof summarize>) {
  return rows.filter(r => !r.stage.includes(" / ")).slice(0,5);
}

// Require explicit pairs. The latest run might use another save, map or build.
export function compareReports(root: string, before: string, after: string) {
  if (before === after) throw Error("Supply two distinct replay runs");
  const load = (id: string) => {
    if (!/^run-[a-zA-Z0-9]+$/.test(id)) throw Error("Expected run-... from an offline replay");
    const path = join(root, "target", "offline-effects", id, "report.json");
    const {adapter, bootMs, timesMs, totalMs, ...result} = JSON.parse(readFileSync(path, "utf8"));
    if (!adapter || !result.capture || !result.scope || !result.status || !Number.isFinite(timesMs?.replay))
      throw Error("Incomplete replay report for " + id);
    return {result, replay: Math.round(timesMs.replay), total: Number.isFinite(totalMs) ? Math.round(totalMs) : null};
  };
  const a = load(before), b = load(after);
  const changed = Object.keys({...a.result, ...b.result}).filter(key => !isDeepStrictEqual(a.result[key], b.result[key]));
  return {before, after, changed, status: b.result.status, replayMs:[a.replay,b.replay], totalMs:[a.total,b.total]};
}

if (import.meta.main && process.argv[2] === "--compare") {
  const ids = process.argv.slice(3);
  if (!ids.length || ids.length % 2) throw Error("Use --compare run-BEFORE run-AFTER [...more pairs]");
  console.log("Comparing reports except timings and build ID. Unchanged differences still count against game parity.");
  for (let i = 0; i < ids.length; i += 2) {
    const pair = compareReports(process.cwd(), ids[i], ids[i+1]);
    console.log(JSON.stringify(pair));
    if (pair.changed.length) process.exitCode = 1;
  }
} else if (import.meta.main) {
  const rows = summarize(samples(resolve(process.argv[2] ?? ".")));
  console.log("Successful checks and lands, completed replay stages (including differences). All times in ms.");
  const show = (group: typeof rows) => console.table(group.map(r => ({...r, median: Math.round(r.median),
    last: Math.round(r.last), delta: r.delta === null ? "-" : Math.round(r.delta)})));
  console.log("Five slowest recorded commands by median elapsed time");
  show(slowestCommands(rows));
  console.log("All recorded commands and their overlapping stages");
  show(rows);
}
