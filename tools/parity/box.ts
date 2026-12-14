// The parity driver on the box: `remote.ts` bundles this file, copies it with the run's plan to
// /srv/ark/parity/runs/<id>/ and starts it under `systemd-run --user` inside `flock measure.lock`, so a
// run survives the PC, the agent shell and an interrupted session (C-77: an accidental interrupt killed
// the PC-side driver and left 3 testmaps running), and only one run measures at a time (A51).
//
//   bun box.js <run dir>
//
// Writes, in the run dir: log (every progress line), status.json (state and step, for `parity status`),
// records/<n>-<case>.json (one per case; `parity collect` files them under tools/parity/records/), files/w<wave>-<side>.jsonl (probe rows), result.json at the end.
// SIGTERM/SIGINT (`openark parity down <id>`, `systemctl --user stop`) kills the running step and tears
// the testmaps down; a SIGKILL is covered by the unit's ExecStopPost (down.sh).
import { appendFileSync, existsSync, mkdirSync, readdirSync, readFileSync, renameSync, rmSync, statSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import type { Subprocess } from "bun";
import { BOX_ROOT, type RunPlan } from "./steps.ts";
import { type Exec, type PlanResult, runPlan, type RunStatus } from "./wave.ts";

/** Seconds a quiet step may go without a log line: `parity wait` then shows a heartbeat, never silence. */
export const HEARTBEAT_S = 30;

/** Run dirs kept on the host; older ones are removed when a run starts. */
export const KEEP_RUNS = 30;

/** The final line a run prints (log, journal, `parity wait`). */
export function finalLine(id: string, state: RunStatus["state"], r: Pick<PlanResult, "summary" | "unexpected"> | null, error?: string): string {
  if (state === "done") return `PARITY ${id} DONE${r?.unexpected.length ? ` (UNEXPECTED: ${r.unexpected.join(", ")})` : ""}: ${r?.summary.join(" || ") ?? ""}`;
  return `PARITY ${id} ${state.toUpperCase()}: ${error ?? ""}`.trim();
}

export interface BoxResult { state: RunStatus["state"]; summary: string[]; unexpected: string[]; error?: string; line: string }

async function main(dir: string) {
  const plan = JSON.parse(readFileSync(join(dir, "plan.json"), "utf8")) as RunPlan;
  const t0 = performance.now();
  let lastSay = performance.now();
  const say = (msg: string) => {
    lastSay = performance.now();
    const line = msg
      .split("\n")
      .map((l) => `[${Math.round((performance.now() - t0) / 1000)}s] ${l}`)
      .join("\n");
    console.log(line);
    appendFileSync(join(dir, "log"), `${line}\n`);
  };
  let cur: RunStatus = { id: plan.id, state: "queued", step: "", wave: 0, cases: plan.cases.map((c) => c.id), testmaps: [], owner: plan.owner, started: new Date().toISOString(), updated: "", summary: [] };
  const status = (patch: Partial<RunStatus>) => {
    cur = { ...cur, ...patch, updated: new Date().toISOString() };
    writeFileSync(join(dir, ".status.json"), JSON.stringify(cur, null, 2));
    renameSync(join(dir, ".status.json"), join(dir, "status.json"));
  };
  setInterval(() => {
    if (performance.now() - lastSay >= HEARTBEAT_S * 1000) say(`still ${cur.state}: ${cur.step}`);
  }, 5000).unref();
  let child: Subprocess | null = null;
  let stopping = false;
  let stoppedBy = "";
  const stop = (sig: string) => {
    if (stopping) return;
    stopping = true;
    stoppedBy = `${sig} while ${cur.state}: ${cur.step}`;
    say(`${sig}: stopping; tearing the testmaps down`);
    child?.kill();
  };
  process.on("SIGTERM", () => stop("SIGTERM"));
  process.on("SIGINT", () => stop("SIGINT"));
  const exec: Exec = async (cmd, show) => {
    const p = Bun.spawn(["bash", "-c", `exec 2>&1\n${cmd}`], { stdout: "pipe", stderr: "ignore" });
    child = p;
    let out = "";
    let partial = "";
    const dec = new TextDecoder();
    for await (const chunk of p.stdout) {
      const text = dec.decode(chunk, { stream: true });
      out += text;
      if (!show) continue;
      const lines = (partial + text).split("\n");
      partial = lines.pop() ?? "";
      for (const l of lines) if (show.test(l)) say(l.trim());
    }
    const code = await p.exited;
    child = null;
    if (code !== 0) throw new Error(`step failed (exit ${code}):\n${out.trim().split("\n").slice(-20).join("\n")}`);
    return out;
  };

  // The lease is ours (flock); say whose it is for `parity status` and `parity lease`.
  const lease = join(BOX_ROOT, "lease.json");
  writeFileSync(lease, JSON.stringify({ id: plan.id, since: new Date().toISOString(), owner: plan.owner, cases: cur.cases }));
  pruneRuns(join(BOX_ROOT, "runs"), plan.id);
  say(`run ${plan.id}: ${cur.cases.join(", ")} from ${plan.owner.host}:${plan.owner.root} (commit ${plan.commit}); holding the measurement lease`);
  status({ state: "waiting-host", step: "host preflight" });
  let result: BoxResult;
  try {
    const r = await runPlan(plan, exec, { say, status, stopping: () => stopping });
    mkdirSync(join(dir, "records"), { recursive: true });
    mkdirSync(join(dir, "files"), { recursive: true });
    for (const [i, rec] of r.records.entries()) writeFileSync(join(dir, "records", `${i}-${rec.case}.json`), `${JSON.stringify(rec, null, 2)}\n`);
    for (const [k, body] of Object.entries(r.files)) writeFileSync(join(dir, "files", `${k}.jsonl`), body);
    result = { state: stopping ? "stopped" : "done", summary: r.summary, unexpected: r.unexpected, line: finalLine(plan.id, stopping ? "stopped" : "done", r) };
  } catch (e) {
    // A stop kills the running step; say what was stopped, not the killed step's exit 143.
    const error = stopping ? `stopped by ${stoppedBy}` : (e instanceof Error ? e.message : String(e)).trim();
    const state = stopping ? "stopped" : "failed";
    result = { state, summary: cur.summary, unexpected: [], error, line: finalLine(plan.id, state, null, error.split("\n")[0]) };
    say(error);
  } finally {
    try {
      if (JSON.parse(readFileSync(lease, "utf8")).id === plan.id) rmSync(lease);
    } catch {}
  }
  writeFileSync(join(dir, "result.json"), JSON.stringify(result, null, 2));
  status({ state: result.state, step: result.line, summary: result.summary, ...(result.error ? { error: result.error } : {}) });
  say(result.line);
  process.exit(result.state === "done" ? 0 : 1);
}

/** Removes all but the newest KEEP_RUNS run dirs (never `keep`). */
function pruneRuns(root: string, keep: string) {
  if (!existsSync(root)) return;
  const dirs = readdirSync(root)
    .filter((d) => d !== keep)
    .map((d) => ({ d, t: statSync(join(root, d)).mtimeMs }))
    .sort((x, y) => y.t - x.t);
  for (const { d } of dirs.slice(KEEP_RUNS - 1)) rmSync(join(root, d), { recursive: true, force: true });
}

if (import.meta.main) {
  const dir = process.argv[2];
  if (!dir) {
    console.error("usage: bun box.js <run dir>");
    process.exit(2);
  }
  await main(dir);
}
