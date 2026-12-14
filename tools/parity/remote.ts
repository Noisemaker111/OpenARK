// The PC side of a box parity run: bundle box.ts, copy it with the plan to the host, start it under
// systemd-run (in the measurement lease), follow it, collect its records, stop it. Nothing here
// measures; the run lives on the box, so closing this process never stops or orphans one.
import { existsSync, mkdirSync, writeFileSync } from "node:fs";
import { hostname } from "node:os";
import { resolve } from "node:path";
import { shQuote, sshRun } from "../../ark-render/tools/lib/ssh.ts";
import { ROOT } from "./cases.ts";
import { type ParityRecord, writeRecord } from "./ledger.ts";
import { BOX_ROOT, LEASE_FILE, runDir, type RunPlan, testmapPrefix, unitOf } from "./steps.ts";
import type { RunStatus } from "./wave.ts";
import type { BoxResult } from "./box.ts";

export const OUT = resolve(ROOT, "target/parity");
const COLLECTED = resolve(OUT, "collected");

async function ssh(cmd: string, o: { input?: string; onLine?: (l: string) => void } = {}): Promise<string> {
  let partial = "";
  const onOutput = o.onLine
    ? (chunk: Buffer) => {
        const lines = (partial + chunk.toString("utf8")).split("\n");
        partial = lines.pop() ?? "";
        for (const l of lines) o.onLine!(l);
      }
    : undefined;
  const r = await sshRun(`bash -c ${shQuote(cmd)} 2>&1`, { capture: true, onOutput, ...(o.input !== undefined ? { input: o.input } : {}) });
  const out = String(r.stdout);
  if (r.status !== 0) throw new Error(`remote step failed (exit ${r.status}):\n${out.trim().split("\n").slice(-20).join("\n")}`);
  return out;
}

export const owner = (): RunPlan["owner"] => ({ host: hostname(), root: ROOT });

/** box.ts and what it imports as one file for the host's bun. */
export async function bundleBox(): Promise<string> {
  const r = await Bun.build({ entrypoints: [resolve(import.meta.dir, "box.ts")], target: "bun" });
  if (!r.success) throw new Error(`bundling tools/parity/box.ts failed:\n${r.logs.join("\n")}`);
  return r.outputs[0]!.text();
}

/** Bash that tears down every testmap of run `id` (the unit's ExecStopPost and `parity down`). */
export function downScript(id: string): string {
  return `#!/bin/bash
for n in $(ark testmap list 2>/dev/null | awk 'NR > 1 && index($1, "${testmapPrefix(id)}") == 1 {print $1}'); do ark testmap down "$n" --purge; done
`;
}

/** Bash that starts the uploaded run under systemd-run, inside the measurement lease. A queued run
 *  (another holds the lease) waits in flock; its status says so. */
export function launchScript(plan: RunPlan): string {
  const d = runDir(plan.id);
  const queued: RunStatus = { id: plan.id, state: "queued", step: "waiting for the measurement lease", wave: 0, cases: plan.cases.map((c) => c.id), testmaps: [], owner: plan.owner, started: plan.at, updated: plan.at, summary: [] };
  const props = ["-p", `WorkingDirectory=${d}`, "-p", "TimeoutStopSec=240", ...(plan.keep ? [] : ["-p", `ExecStopPost=/bin/bash ${d}/down.sh`])];
  return `set -eu
d=${d}
test -s $d/box.js && test -s $d/plan.json
printf '%s' ${shQuote(downScript(plan.id))} > $d/down.sh
printf '%s' ${shQuote(JSON.stringify(queued, null, 2))} > $d/status.json
touch ${LEASE_FILE}
systemd-run --user --quiet --collect --unit=${unitOf(plan.id)} ${props.map(shQuote).join(" ")} --setenv=PATH="$PATH" flock ${LEASE_FILE} bun $d/box.js $d
echo "STARTED ${unitOf(plan.id)}"
`;
}

/** Uploads the driver and the plan and starts the run; returns at once. */
export async function launch(plan: RunPlan): Promise<void> {
  const d = runDir(plan.id);
  await ssh(`mkdir -p ${d}/records ${d}/files && cat > ${d}/box.js`, { input: await bundleBox() });
  await ssh(`cat > ${d}/plan.json`, { input: JSON.stringify(plan, null, 2) });
  const out = await ssh(launchScript(plan));
  if (!out.includes(`STARTED ${unitOf(plan.id)}`)) throw new Error(`systemd-run did not start ${unitOf(plan.id)}:\n${out}`);
}

/** Bash: the run's log from the start, following it until the driver (the unit's flock) exits, then its status. */
export function followScript(id: string): string {
  const d = runDir(id);
  return `p=$(systemctl --user show -p MainPID --value ${unitOf(id)} 2>/dev/null); p=\${p:-0}
if [ "$p" != 0 ]; then touch ${d}/log; tail -n +1 -F --pid=$p ${d}/log 2>/dev/null; else cat ${d}/log 2>/dev/null; fi
echo "@@STATUS"; cat ${d}/status.json 2>/dev/null; echo; echo "@@END"`;
}

/** Prints the run's log as it grows until it ends, then collects it. */
export async function follow(id: string, print: (l: string) => void = (l) => console.log(`  ${l}`)): Promise<CollectResult> {
  let tail = true;
  await ssh(followScript(id), {
    onLine: (l) => {
      if (l === "@@STATUS") tail = false;
      else if (tail) print(l);
    },
  });
  return collect(id);
}

export interface CollectResult { result: BoxResult | null; records: string[]; files: string[]; status: RunStatus | null }

/** Splits `@@FILE <name>` sections. */
export function sections(out: string): Record<string, string> {
  const files: Record<string, string> = {};
  const parts = out.split(/^@@(?:FILE (\S+)|END)\n?/m);
  for (let i = 1; i + 1 < parts.length; i += 2) if (parts[i]) files[parts[i]!] = parts[i + 1]!;
  return files;
}

/** Copies a finished run's records into tools/parity/records/ (their usual files) and its probe rows
 *  to target/parity/run-<id>-<wave><side>.jsonl. Safe to repeat: a record file that exists is kept. */
export async function collect(id: string): Promise<CollectResult> {
  const d = runDir(id);
  const out = await ssh(`cd ${d} 2>/dev/null || { echo "no run ${id} on the host"; exit 3; }
for f in records/*.json files/*.jsonl status.json result.json; do [ -f "$f" ] && { echo "@@FILE $f"; cat "$f"; echo; }; done; echo "@@END"`);
  const files = sections(out);
  const parse = <T>(name: string): T | null => (files[name]?.trim() ? (JSON.parse(files[name]!) as T) : null);
  const result = parse<BoxResult>("result.json");
  const status = parse<RunStatus>("status.json");
  const records: string[] = [];
  const probe: string[] = [];
  if (result) {
    mkdirSync(OUT, { recursive: true });
    for (const [name, body] of Object.entries(files)) {
      if (name.startsWith("records/")) {
        const rec = JSON.parse(body) as ParityRecord;
        records.push(writeRecord(rec));
      } else if (name.startsWith("files/")) {
        const f = resolve(OUT, `run-${id}-${name.slice(6)}`);
        writeFileSync(f, body);
        probe.push(f);
      }
    }
  }
  // Finished (a run stopped while queued has no result): never collected again.
  if (result || status?.state === "stopped") {
    mkdirSync(COLLECTED, { recursive: true });
    writeFileSync(resolve(COLLECTED, id), `${result?.line ?? status?.step ?? ""}\n`);
  }
  return { result, records, files: probe, status };
}

export const collected = (id: string) => existsSync(resolve(COLLECTED, id));

export interface BoxRun { id: string; active: string; status: RunStatus | null; log: string[] }

/** Bash: the lease holder and the newest runs (status + last log lines). */
export function statusScript(id?: string, newest = 8): string {
  const list = id ? `echo ${shQuote(id)}` : `ls -1t ${BOX_ROOT}/runs 2>/dev/null | head -${newest}`;
  return `echo "@@FILE lease"; cat ${BOX_ROOT}/lease.json 2>/dev/null; echo
for r in $(${list}); do
  echo "@@FILE run/$r/$(systemctl --user is-active ${unitOf("")}$r 2>/dev/null || true)"; cat ${BOX_ROOT}/runs/$r/status.json 2>/dev/null; echo
  echo "@@FILE log/$r"; tail -n 3 ${BOX_ROOT}/runs/$r/log 2>/dev/null
done; echo "@@END"`;
}

export function parseStatus(out: string): { lease: { id: string; since: string; owner: RunPlan["owner"] } | null; runs: BoxRun[] } {
  const f = sections(out);
  const runs: BoxRun[] = [];
  for (const [k, body] of Object.entries(f)) {
    const m = /^run\/([^/]+)\/(.*)$/.exec(k);
    if (!m) continue;
    let status: RunStatus | null = null;
    try {
      status = body.trim() ? (JSON.parse(body) as RunStatus) : null;
    } catch {}
    runs.push({ id: m[1]!, active: m[2] || "inactive", status, log: (f[`log/${m[1]}`] ?? "").split("\n").filter(Boolean) });
  }
  let lease = null;
  try {
    lease = f.lease?.trim() ? JSON.parse(f.lease) : null;
  } catch {}
  return { lease, runs };
}

export async function boxStatus(id?: string) {
  return parseStatus(await ssh(statusScript(id)));
}

/** Stops run `id` (the driver tears its testmaps down) and removes any testmap of it still up. */
export async function down(id: string): Promise<string> {
  // A run stopped while queued never ran its driver: its status says so, not "queued" forever.
  const st = `${runDir(id)}/status.json`;
  return ssh(`systemctl --user stop ${unitOf(id)} 2>/dev/null || true
${downScript(id)}
if grep -q '"state": "queued"' ${st} 2>/dev/null; then sed -i 's/"state": "queued"/"state": "stopped"/; s/"step": "waiting for the measurement lease"/"step": "stopped before it got the measurement lease"/' ${st}; fi
echo "down: ${unitOf(id)} $(systemctl --user is-active ${unitOf(id)} 2>/dev/null || true); testmaps left: $(ark testmap list 2>/dev/null | awk 'index($1, "${testmapPrefix(id)}") == 1' | wc -l)"`);
}

/** Who holds the measurement lease; with `wait`, blocks until it is free (flock, no polling). */
export async function lease(wait: boolean): Promise<string> {
  if (wait) await ssh(`touch ${LEASE_FILE}; flock ${LEASE_FILE} true`);
  return (await ssh(`cat ${BOX_ROOT}/lease.json 2>/dev/null || echo free`)).trim();
}
