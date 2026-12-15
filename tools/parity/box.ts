// The parity driver on the box: `remote.ts` bundles this file, copies it with the run's plan to
// /srv/ark/parity/runs/<id>/ and starts it directly under `systemd-run --user` (no global flock
// lease queue), so a run survives the PC, the agent shell and an interrupted session, and multiple
// runs + waves measure concurrently on disjoint pinned CPU cores.
//
//   bun box.js <run dir>
//
// Writes, in the run dir: log (every progress line), status.json (state and step, for `parity status`),
// records/<n>-<case>.json (one per case; `parity collect` files them under tools/parity/records/),
// files/w<wave>-<side>.jsonl (probe rows), result.json at the end.
// SIGTERM/SIGINT (`openark parity down <id>`, `systemctl --user stop`) kills all active step processes
// and tears the testmaps down; a SIGKILL is covered by the unit's ExecStopPost (down.sh).
import { appendFileSync, existsSync, mkdirSync, readdirSync, readFileSync, renameSync, rmSync, statSync, watch, writeFileSync } from "node:fs";
import { join } from "node:path";
import type { Subprocess } from "bun";
import { hasRustSide, type ParityRunPlan, runRustParityPlan } from "./rust-engine.ts";
import { BOX_ROOT, CPU_CLAIMS_DIR } from "./steps.ts";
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

/** Event-driven wait via kernel inotify on CPU claims and testmap registry (wakes in <5 ms when any
 *  run releases a CPU or tears down a testmap; bounded by timeoutMs, zero sleep polling). */
function waitBoxEvent(timeoutMs: number, stopping: () => boolean): Promise<void> {
  if (stopping()) return Promise.resolve();
  mkdirSync(CPU_CLAIMS_DIR, { recursive: true });
  return new Promise<void>((resolve) => {
    const watchers: ReturnType<typeof watch>[] = [];
    let settled = false;
    const done = () => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      for (const w of watchers) {
        try {
          w.close();
        } catch {}
      }
      resolve();
    };
    const timer = setTimeout(done, Math.max(250, timeoutMs));
    for (const dir of [CPU_CLAIMS_DIR, "/srv/ark/testmaps"]) {
      if (!existsSync(dir)) continue;
      try {
        watchers.push(watch(dir, () => done()));
      } catch {}
    }
  });
}

async function main(dir: string) {
  const plan = JSON.parse(readFileSync(join(dir, "plan.json"), "utf8")) as ParityRunPlan;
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
  const activeTestmaps = new Set<string>();
  let cur: RunStatus = { id: plan.id, state: "starting", step: "host preflight", wave: 0, cases: plan.cases.map((c) => c.id), testmaps: [], owner: plan.owner, started: new Date().toISOString(), updated: "", summary: [] };
  const status = (patch: Partial<RunStatus>) => {
    cur = { ...cur, ...patch, testmaps: [...activeTestmaps].sort(), updated: new Date().toISOString() };
    const tmp = join(dir, `.status.${process.pid}.${Math.random().toString(36).slice(2, 6)}.json`);
    writeFileSync(tmp, JSON.stringify(cur, null, 2));
    renameSync(tmp, join(dir, "status.json"));
  };
  const onTestmaps = (add: string[], remove: string[]) => {
    for (const n of add) activeTestmaps.add(n);
    for (const n of remove) activeTestmaps.delete(n);
    status({});
  };
  setInterval(() => {
    if (performance.now() - lastSay >= HEARTBEAT_S * 1000) say(`still ${cur.state}: ${cur.step}`);
  }, 5000).unref();
  const children = new Set<Subprocess>();
  let stopping = false;
  let stoppedBy = "";
  const stop = (sig: string) => {
    if (stopping) return;
    stopping = true;
    stoppedBy = `${sig} while ${cur.state}: ${cur.step}`;
    say(`${sig}: stopping; tearing the testmaps down`);
    for (const p of children) {
      try {
        p.kill();
      } catch {}
    }
  };
  process.on("SIGTERM", () => stop("SIGTERM"));
  process.on("SIGINT", () => stop("SIGINT"));
  const exec: Exec = async (cmd, show) => {
    const p = Bun.spawn(["bash", "-c", `exec 2>&1\n${cmd}`], { stdout: "pipe", stderr: "ignore" });
    children.add(p);
    let out = "";
    let partial = "";
    const dec = new TextDecoder();
    try {
      for await (const chunk of p.stdout) {
        const text = dec.decode(chunk, { stream: true });
        out += text;
        if (!show) continue;
        const lines = (partial + text).split("\n");
        partial = lines.pop() ?? "";
        for (const l of lines) if (show.test(l)) say(l.trim());
      }
      const code = await p.exited;
      if (code !== 0) throw new Error(`step failed (exit ${code}):\n${out.trim().split("\n").slice(-20).join("\n")}`);
      return out;
    } finally {
      children.delete(p);
    }
  };

  pruneRuns(join(BOX_ROOT, "runs"), plan.id);
  say(`run ${plan.id}: ${cur.cases.join(", ")} from ${plan.owner.host}:${plan.owner.root} (commit ${plan.commit}); concurrent lockless mode (0s queue wait)`);
  status({ state: "starting", step: "host preflight" });
  let result: BoxResult;
  try {
    const hooks = {
      say,
      status,
      stopping: () => stopping,
      waitEvent: (ms: number) => waitBoxEvent(ms, () => stopping),
      onTestmaps,
    };
    const r = hasRustSide(plan)
      ? await runRustParityPlan(plan, dir, exec, hooks)
      : await runPlan(plan, exec, hooks);
    mkdirSync(join(dir, "records"), { recursive: true });
    mkdirSync(join(dir, "files"), { recursive: true });
    for (const [i, rec] of r.records.entries()) writeFileSync(join(dir, "records", `${i}-${rec.case}.json`), `${JSON.stringify(rec, null, 2)}\n`);
    for (const [k, body] of Object.entries(r.files)) writeFileSync(join(dir, "files", `${k}.jsonl`), body);
    if ("reports" in r && r.reports) {
      mkdirSync(join(dir, "reports"), { recursive: true });
      for (const [name, body] of Object.entries(r.reports)) writeFileSync(join(dir, "reports", name), body);
    }
    result = { state: stopping ? "stopped" : "done", summary: r.summary, unexpected: r.unexpected, line: finalLine(plan.id, stopping ? "stopped" : "done", r) };
  } catch (e) {
    // A stop kills the running step; say what was stopped, not the killed step's exit 143.
    const error = stopping ? `stopped by ${stoppedBy}` : (e instanceof Error ? e.message : String(e)).trim();
    const state = stopping ? "stopped" : "failed";
    result = { state, summary: cur.summary, unexpected: [], error, line: finalLine(plan.id, state, null, error.split("\n")[0]) };
    say(error);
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
