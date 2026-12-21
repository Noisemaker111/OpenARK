// gate/budget.ts — adding a mod takes 10 minutes from the request to landed on trunk with the gate green.
//
//   bun tools/gate/budget.ts [--since <iso>] [--requests <jsonl>] [--json]    exit 1 when any run went over budget
//
// Jon, Dec 21: "adding a mod should be 10 mins not 45". The loop's stages and what each may take (they sum to 10 min;
// the in-game reload after landing is outside it):
//   work        request -> the slice's commit: reading, the edit, its focused offline check (cargo test -p, openark mod)
//   queue       `openark land --queue` -> the land that takes it starts (one land batches every queued slice)
//   gate        that land's gate, once per batch, through compute (gate/compute.ts); 0 when the tree already passed
//   push        gate end -> pushed and the result line written
// Every land writes its stages to target/land-runs.jsonl and its taken queue to target/land/queue-<run>.jsonl, so the
// land-side stages of every real run are measured, never estimated. `work` needs when the request came: --requests
// takes JSONL lines {"sha": "...", "requestedAt": "<iso>"} (the T3 thread's request time for that slice).
// land.ts prints this verdict for its own batch after every land, and `openark land` runs are what this reads.
import { existsSync, readdirSync, readFileSync } from "node:fs";
import path from "node:path";

export const BUDGET_S = { work: 360, queue: 30, gate: 180, push: 30 } as const;
export type Stage = keyof typeof BUDGET_S;
export const TOTAL_S = Object.values(BUDGET_S).reduce((a, b) => a + b, 0);

export interface LoopRun {
  sha: string;
  run: string;
  ok: boolean;
  /** Seconds per stage; undefined when not measured (work without a request time). */
  s: Partial<Record<Stage, number>>;
  totalS: number | null;
  over: { stage: Stage | "total" | "red"; s: number; budget: number }[];
}

interface Ev { run: string; stage: string; event: string; at: string; ms?: number; ok?: boolean; batch?: { landed?: string[]; failed?: string[]; dropped?: { sha: string }[] } }

const secs = (a: string, b: string) => (Date.parse(b) - Date.parse(a)) / 1000;

/** Every SHA a land took, with its stage times, from the ledger lines and the queue archives (run -> entries). */
export function loopRuns(events: Ev[], queues: Map<string, { sha: string; at: string }[]>, requests: Map<string, string>, since = ""): LoopRun[] {
  const out: LoopRun[] = [];
  const byRun = new Map<string, Ev[]>();
  for (const e of events) if (e.run) byRun.set(e.run, [...(byRun.get(e.run) ?? []), e]);
  for (const [run, evs] of byRun) {
    const result = evs.find((e) => e.event === "result");
    const start = evs.find((e) => e.stage === "prepare" && e.event === "start");
    if (!result || !start || result.at < since) continue;
    const taken = queues.get(run) ?? [];
    if (!taken.length) continue; // a land of local main with nothing queued is not a worker's slice
    const checkEnd = evs.find((e) => e.stage === "check" && e.event === "end");
    const checkStart = evs.find((e) => e.stage === "check" && e.event === "start");
    const gateS = checkEnd?.ms != null ? checkEnd.ms / 1000 : 0;
    // The gate ends at the check's end, or (reused pass) where the push starts; push runs from there to the result.
    const pushStart = evs.find((e) => e.stage === "push" && e.event === "start");
    const gateEnd = checkEnd?.at ?? pushStart?.at ?? result.at;
    for (const q of taken) {
      const s: Partial<Record<Stage, number>> = {
        // Waiting in the queue plus the land's prepare (fetch, stack) until its gate starts.
        queue: secs(q.at, checkStart?.at ?? pushStart?.at ?? start.at),
        gate: gateS,
        push: Math.max(0, secs(gateEnd, result.at)),
      };
      const req = requests.get(q.sha);
      if (req) s.work = Math.max(0, secs(req, q.at));
      const over: LoopRun["over"] = [];
      for (const k of Object.keys(s) as Stage[]) if ((s[k] ?? 0) > BUDGET_S[k]) over.push({ stage: k, s: Math.round(s[k]!), budget: BUDGET_S[k] });
      const totalS = req ? secs(req, result.at) : null;
      if (totalS != null && totalS > TOTAL_S) over.push({ stage: "total", s: Math.round(totalS), budget: TOTAL_S });
      if (!result.ok) over.push({ stage: "red", s: Math.round(gateS), budget: 0 }); // a red land never lands: the loop did not finish
      out.push({ sha: q.sha, run, ok: Boolean(result.ok), s, totalS, over });
    }
  }
  return out.sort((a, b) => a.run.localeCompare(b.run));
}

export function readLoopRuns(stateDir: string, opts: { since?: string; requests?: Map<string, string> } = {}): LoopRun[] {
  const ledger = path.join(stateDir, "land-runs.jsonl");
  const events: Ev[] = existsSync(ledger)
    ? readFileSync(ledger, "utf8").split("\n").flatMap((l) => { try { return [JSON.parse(l) as Ev]; } catch { return []; } })
    : [];
  const queues = new Map<string, { sha: string; at: string }[]>();
  const dir = path.join(stateDir, "land");
  for (const f of existsSync(dir) ? readdirSync(dir) : []) {
    const m = /^queue-(.+)\.jsonl$/.exec(f);
    if (!m) continue;
    queues.set(m[1]!, readFileSync(path.join(dir, f), "utf8").split("\n").flatMap((l) => { try { return [JSON.parse(l)]; } catch { return []; } }));
  }
  return loopRuns(events, queues, opts.requests ?? new Map(), opts.since ?? "");
}

export function runLine(r: LoopRun): string {
  const fmt = (k: Stage) => (r.s[k] == null ? `${k} ?` : `${k} ${Math.round(r.s[k]!)}/${BUDGET_S[k]} s`);
  const verdict = r.over.length ? `OVER: ${r.over.map((o) => (o.stage === "red" ? "gate red, nothing landed" : `${o.stage} ${o.s} s > ${o.budget} s`)).join(", ")}` : "within budget";
  return `${r.sha.slice(0, 10)} land ${r.run}  ${(["work", "queue", "gate", "push"] as Stage[]).map(fmt).join(" | ")}${r.totalS != null ? ` | total ${Math.round(r.totalS)}/${TOTAL_S} s` : ""}  ${verdict}`;
}

if (import.meta.main) {
  const args = process.argv.slice(2);
  const val = (f: string) => (args.includes(f) ? args[args.indexOf(f) + 1] : undefined);
  const root = Bun.spawnSync(["git", "worktree", "list", "--porcelain"]).stdout.toString().split("\n")[0]?.replace(/^worktree /, "").trim() || process.cwd();
  const stateDir = process.env.OPENARK_LAND_STATE_DIR ?? path.join(root, "target");
  const requests = new Map<string, string>();
  const reqFile = val("--requests");
  if (reqFile) for (const l of readFileSync(reqFile, "utf8").split("\n").filter(Boolean)) {
    const j = JSON.parse(l) as { sha: string; requestedAt: string };
    requests.set(j.sha, j.requestedAt);
  }
  const runs = readLoopRuns(stateDir, { since: val("--since"), requests });
  if (args.includes("--json")) console.log(JSON.stringify(runs, null, 1));
  else {
    console.log(`add-a-mod budget ${TOTAL_S / 60} min: work ${BUDGET_S.work} s, queue ${BUDGET_S.queue} s, gate ${BUDGET_S.gate} s, push ${BUDGET_S.push} s`);
    for (const r of runs) console.log(runLine(r));
  }
  const over = runs.filter((r) => r.over.length);
  if (!args.includes("--json")) console.log(`${runs.length} run(s), ${over.length} over budget`);
  process.exit(over.length ? 1 : 0);
}
