// The PC side of a box parity run: bundle box.ts, pick the off-box test host (never the live game host, which runs
// the live maps: refuseLiveHost), copy the driver + plan to the host and start it directly under
// systemd-run (no global flock lease queue). The run lives on the host, so closing this process
// never stops or orphans one.
import { spawn } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { hostname } from "node:os";
import { resolve } from "node:path";
import { cachedSshHostname, isLiveHost, refuseLiveHost } from "../../ark-render/tools/lib/env.ts";
import { offboxHost, shQuote, SSH_HOST, SSH_OPTS, sshRun, withCargoPath } from "../../ark-render/tools/lib/ssh.ts";
import { ROOT } from "./cases.ts";
import { type ParityRecord, writeRecord } from "./ledger.ts";
import {
  BOX_ROOT,
  CPU_CLAIMS_DIR,
  hostBusy,
  hostScript,
  type HostSnap,
  parseHost,
  ramSlots,
  releaseCpusScript,
  runDir,
  type RunPlan,
  testmapPrefix,
  unitOf,
} from "./steps.ts";
import type { RunStatus } from "./wave.ts";
import type { BoxResult } from "./box.ts";
import type { ParityRunPlan } from "./rust-engine.ts";

export const OUT = resolve(ROOT, "target/parity");
const COLLECTED = resolve(OUT, "collected");
const HOSTS = resolve(OUT, "hosts");

export function saveRunHost(id: string, host: string) {
  if (!host || host === SSH_HOST) return;
  mkdirSync(HOSTS, { recursive: true });
  writeFileSync(resolve(HOSTS, id), `${host}\n`);
}

export function runHost(id: string): string | undefined {
  const f = resolve(HOSTS, id);
  if (!existsSync(f)) return undefined;
  return readFileSync(f, "utf8").trim() || undefined;
}

/** A run's host: the one it launched on, else the off-box parity host (a run with no record ran before records, or on the
 *  live game host, where nothing is ever looked at or cleaned up now). */
const hostOfRun = (id?: string) => (id ? runHost(id) : undefined) ?? defaultParityHost();

/** Runs bash on `host` (SSH_HOST via persistent mux; other hosts via direct ssh). The live game host is refused: no
 *  parity launch, status or cleanup ever reaches the live maps' host. */
async function ssh(cmd: string, o: { host?: string; input?: string; onLine?: (l: string) => void } = {}): Promise<string> {
  const host = refuseLiveHost(o.host || SSH_HOST, "parity work");
  const target = host !== SSH_HOST ? host : undefined;
  let partial = "";
  const emit = o.onLine
    ? (chunk: Buffer) => {
        const lines = (partial + chunk.toString("utf8")).split("\n");
        partial = lines.pop() ?? "";
        for (const l of lines) o.onLine!(l);
      }
    : undefined;
  if (!target) {
    const r = await sshRun(`bash -c ${shQuote(cmd)} 2>&1`, { capture: true, onOutput: emit, ...(o.input !== undefined ? { input: o.input } : {}) });
    const out = String(r.stdout);
    if (r.status !== 0) throw new Error(`remote step failed (exit ${r.status}):\n${out.trim().split("\n").slice(-20).join("\n")}`);
    return out;
  }
  return await new Promise<string>((ok, fail) => {
    const p = spawn("ssh", [...SSH_OPTS, target, withCargoPath(`bash -c ${shQuote(cmd)} 2>&1`)], {
      stdio: [o.input !== undefined ? "pipe" : "ignore", "pipe", "pipe"],
      windowsHide: true,
    });
    const chunks: Buffer[] = [];
    const take = (d: Buffer) => {
      chunks.push(d);
      emit?.(d);
    };
    p.stdout!.on("data", take);
    p.stderr!.on("data", take);
    if (o.input !== undefined) {
      p.stdin!.write(o.input);
      p.stdin!.end();
    }
    p.on("error", (e) => fail(new Error(`ssh ${target} failed: ${e.message}`)));
    p.on("close", (code) => {
      const out = Buffer.concat(chunks).toString("utf8");
      if (code !== 0) fail(new Error(`remote step on ${target} failed (exit ${code}):\n${out.trim().split("\n").slice(-20).join("\n")}`));
      else ok(out);
    });
  });
}

export const owner = (): RunPlan["owner"] => ({ host: hostname(), root: ROOT });

/** Default dedicated off-box parity/measurement host so live maps on the game host stay cool. */
export const DEFAULT_PARITY_OFFBOX_HOSTS = offboxHost();

/** Configured off-box SSH hosts (`ARK_PARITY_OVERFLOW_HOSTS=host1,host2`; defaults to `offboxHost()`), the live game
 *  host and anything resolving to it dropped. */
export function overflowHosts(env: Record<string, string | undefined> = process.env, resolve: (h: string) => string = cachedSshHostname): string[] {
  const raw = env.ARK_PARITY_OVERFLOW_HOSTS ?? DEFAULT_PARITY_OFFBOX_HOSTS;
  return raw
    .split(",")
    .map((s) => s.trim())
    .filter((s) => Boolean(s) && !isLiveHost(s, resolve));
}

export const NO_PARITY_HOST = "no off-box parity host: set \"offbox\" in ~/.openark/hosts.json (or ARK_PARITY_OVERFLOW_HOSTS); the live game host is never used";

/** First dedicated off-box parity host (`offboxHost()` by default). None configured: a throw, never the game host.
 *  2026-12-21: this returned `SSH_HOST`, so with off-box hosts disabled a parity run landed on the live maps' host. */
export function defaultParityHost(env: Record<string, string | undefined> = process.env, resolve: (h: string) => string = cachedSshHostname): string {
  const h = overflowHosts(env, resolve)[0];
  if (!h) throw new Error(NO_PARITY_HOST);
  return h;
}

/** Resolved parity host: explicit `--host` (refused when it is the live game host), else `defaultParityHost()`. */
export function resolveParityHost(explicitHost?: string, env: Record<string, string | undefined> = process.env, resolve: (h: string) => string = cachedSshHostname): string {
  const h = explicitHost?.trim();
  return h ? refuseLiveHost(h, "a parity run", resolve) : defaultParityHost(env, resolve);
}

/** Env for every build/stage subprocess of a parity run: forces `ARK_SSH_HOST` (read by ssh.ts at import) to the parity host,
 *  so `vps build`/stage/upload never leak to the game host (`SSH_HOST`) unless the parity host IS the game host. Pure: never mutates `base`. */
export function parityBuildEnv(host: string, base: Record<string, string | undefined> = process.env): Record<string, string | undefined> {
  return { ...base, ARK_SSH_HOST: host };
}

export interface HostCapacity {
  host: string;
  snap: HostSnap;
  busy: string[];
  ramMaps: number;
  freeCpus: number;
}

/** Pure capacity check: does this host need to spill a run needing `neededMaps` off-box right now? */
export function needsSpillover(cap: Pick<HostCapacity, "busy" | "ramMaps" | "freeCpus">, neededMaps: number): { spill: boolean; reasons: string[] } {
  const minWave = Math.min(Math.max(2, neededMaps), 2);
  const reasons: string[] = [...cap.busy];
  if (cap.ramMaps < minWave) reasons.push(`only ${cap.ramMaps} RAM slot(s) free (need >=${minWave})`);
  if (cap.freeCpus < minWave) reasons.push(`only ${cap.freeCpus} unpinned CPU(s) free (need >=${minWave})`);
  return { spill: reasons.length > 0, reasons };
}

/** `compute run` command line for off-box spillover onto Boat / GCP / fleet when an overflow image has `/srv/ark/server`. */
export function computeSpilloverArgs(runDirOnTarget: string, neededMaps: number): string[] {
  const ramGb = Math.max(16, neededMaps * 5 + 4);
  const cores = Math.max(4, Math.min(16, neededMaps * 2));
  return ["compute", "run", "--need", `quiet,os=linux,ram=${ramGb}g,cores=${cores}`, "--", "bun", `${runDirOnTarget}/box.js`, runDirOnTarget];
}

export async function probeHostCapacity(host?: string): Promise<HostCapacity> {
  const snap = parseHost(await ssh(hostScript(1), { host }));
  const busy = hostBusy(snap, "");
  const ramMaps = ramSlots(snap.mem_available_mb);
  const freeCpus = Math.max(0, snap.cores - (snap.pinned_cpus?.length ?? 0));
  return { host: host ?? SSH_HOST, snap, busy, ramMaps, freeCpus };
}

/** Picks the off-box parity host: the first with room, else the first that answered, where the run waits for room
 *  (kernel event wait), queued on the test host. None answered or none configured: a throw. Never the live game host,
 *  which runs the live maps (2026-12-21: this fell back to it when the off-box hosts were full or unreachable). */
export async function selectParityHost(
  neededMaps: number,
  explicitHost?: string,
  say?: (s: string) => void,
  o: { env?: Record<string, string | undefined>; resolve?: (h: string) => string; probe?: (h: string) => Promise<HostCapacity> } = {},
): Promise<{ host: string; spilled: boolean; reasons: string[]; cap?: HostCapacity }> {
  const resolveH = o.resolve ?? cachedSshHostname;
  const probe = o.probe ?? probeHostCapacity;
  if (explicitHost?.trim()) return { host: refuseLiveHost(explicitHost.trim(), "a parity run", resolveH), spilled: true, reasons: [] };

  const extras = overflowHosts(o.env ?? process.env, resolveH);
  if (!extras.length) throw new Error(NO_PARITY_HOST);
  let queued: { host: string; cap: HostCapacity; reasons: string[] } | undefined;
  for (const h of extras) {
    try {
      const cap = await probe(h);
      if (!needsSpillover(cap, neededMaps).spill) {
        say?.(`using dedicated off-box parity host ${h} (${cap.ramMaps} RAM slots, ${cap.freeCpus} CPUs free; keeping the live game host cool)`);
        return { host: h, spilled: true, reasons: ["prefer dedicated off-box parity host"], cap };
      }
      const reasons = needsSpillover(cap, neededMaps).reasons;
      say?.(`off-box host ${h} busy (${reasons.join("; ")})`);
      queued ??= { host: h, cap, reasons };
    } catch (e) {
      say?.(`off-box host ${h} unreachable: ${e instanceof Error ? e.message.split("\n")[0] : e}`);
    }
  }
  if (queued) {
    say?.(`queueing on ${queued.host}: the run waits there for room (kernel event wait); the live game host is never used`);
    return { host: queued.host, spilled: true, reasons: queued.reasons, cap: queued.cap };
  }
  throw new Error(`no off-box parity host answered (${extras.join(", ")}): refusing to fall back to the live game host; rerun when it is up`);
}

/** box.ts and what it imports as one file for the host's bun. */
export async function bundleBox(): Promise<string> {
  const r = await Bun.build({ entrypoints: [resolve(import.meta.dir, "box.ts")], target: "bun" });
  if (!r.success) throw new Error(`bundling tools/parity/box.ts failed:\n${r.logs.join("\n")}`);
  return r.outputs[0]!.text();
}

/** Bash that tears down every testmap (and any Rust-side systemd unit) of run `id` and frees its CPU claims (ExecStopPost & `parity down`). */
export function downScript(id: string): string {
  return `#!/bin/bash
for n in $(ark testmap list 2>/dev/null | awk 'NR > 1 && index($1, "${testmapPrefix(id)}") == 1 {print $1}'); do ark testmap down "$n" --purge; done
for u in $(systemctl --user list-units --type=service --all 'ark-test-${testmapPrefix(id)}*.service' --no-legend --plain 2>/dev/null | awk '{print $1}'); do systemctl --user stop "$u" 2>/dev/null || true; systemctl --user reset-failed "$u" 2>/dev/null || true; done
${releaseCpusScript(id)}
`;
}

/** Bash that starts the uploaded run directly under systemd-run (no flock queue: 0 s lease wait). */
export function launchScript(plan: RunPlan): string {
  const d = runDir(plan.id);
  const initial: RunStatus = {
    id: plan.id,
    state: "starting",
    step: "starting on host (lockless concurrent)",
    wave: 0,
    cases: plan.cases.map((c) => c.id),
    testmaps: [],
    owner: plan.owner,
    started: plan.at,
    updated: plan.at,
    summary: [],
  };
  const props = ["-p", `WorkingDirectory=${d}`, "-p", "TimeoutStopSec=240", ...(plan.keep ? [] : ["-p", `ExecStopPost=/bin/bash ${d}/down.sh`])];
  return `set -eu
d=${d}
test -s $d/box.js && test -s $d/plan.json
mkdir -p ${CPU_CLAIMS_DIR}
printf '%s' ${shQuote(downScript(plan.id))} > $d/down.sh
printf '%s' ${shQuote(JSON.stringify(initial, null, 2))} > $d/status.json
systemd-run --user --quiet --collect --unit=${unitOf(plan.id)} ${props.map(shQuote).join(" ")} --setenv=PATH="$PATH" bun $d/box.js $d
echo "STARTED ${unitOf(plan.id)}"
`;
}

/** Uploads the driver and the plan, pins local copies of the built .so files inside the run dir
 *  (so VPS workspace pruning can never delete them mid-run), and starts immediately; returns at once. */
export async function launch(plan: ParityRunPlan, host?: string): Promise<void> {
  const d = runDir(plan.id);
  if (host) saveRunHost(plan.id, host);
  await ssh(
    `mkdir -p ${d}/records ${d}/files ${d}/libs ${d}/reports && cp -f ${shQuote(plan.build.arkfix)} ${d}/libs/libarkfix.so && cp -f ${shQuote(plan.build.livemods)} ${d}/libs/liblivemods.so && cat > ${d}/box.js`,
    { host, input: await bundleBox() },
  );
  const pinned: ParityRunPlan = {
    ...plan,
    build: { ...plan.build, arkfix: `${d}/libs/libarkfix.so`, livemods: `${d}/libs/liblivemods.so` },
  };
  await ssh(`cat > ${d}/plan.json`, { host, input: JSON.stringify(pinned, null, 2) });
  const out = await ssh(launchScript(pinned), { host });
  if (!out.includes(`STARTED ${unitOf(plan.id)}`)) throw new Error(`systemd-run did not start ${unitOf(plan.id)}:\n${out}`);
}

/** Bash: the run's log from the start, following it until the unit's main process exits, then its status. */
export function followScript(id: string): string {
  const d = runDir(id);
  return `p=$(systemctl --user show -p MainPID --value ${unitOf(id)} 2>/dev/null); p=\${p:-0}
if [ "$p" != 0 ]; then touch ${d}/log; tail -n +1 -F --pid=$p ${d}/log 2>/dev/null; else cat ${d}/log 2>/dev/null; fi
echo "@@STATUS"; cat ${d}/status.json 2>/dev/null; echo; echo "@@END"`;
}

/** Prints the run's log as it grows until it ends, then collects it. */
export async function follow(id: string, print: (l: string) => void = (l) => console.log(`  ${l}`), host = hostOfRun(id)): Promise<CollectResult> {
  let tail = true;
  await ssh(followScript(id), {
    host,
    onLine: (l) => {
      if (l === "@@STATUS") tail = false;
      else if (tail) print(l);
    },
  });
  return collect(id, host);
}

export interface CollectResult { result: BoxResult | null; records: string[]; files: string[]; reports?: string[]; status: RunStatus | null }

/** Splits `@@FILE <name>` sections. */
export function sections(out: string): Record<string, string> {
  const files: Record<string, string> = {};
  const parts = out.split(/^@@(?:FILE (\S+)|END)\n?/m);
  for (let i = 1; i + 1 < parts.length; i += 2) if (parts[i]) files[parts[i]!] = parts[i + 1]!;
  return files;
}

/** Copies a finished run's records into tools/parity/records/ (their usual files) and its probe rows
 *  to target/parity/run-<id>-<wave><side>.jsonl. Safe to repeat: a record file that exists is kept. */
export async function collect(id: string, host = hostOfRun(id)): Promise<CollectResult> {
  const d = runDir(id);
  const out = await ssh(
    `cd ${d} 2>/dev/null || { echo "no run ${id} on the host"; exit 3; }
for f in records/*.json files/*.jsonl reports/* status.json result.json; do [ -f "$f" ] && { echo "@@FILE $f"; cat "$f"; echo; }; done; echo "@@END"`,
    { host },
  );
  const files = sections(out);
  const parse = <T>(name: string): T | null => (files[name]?.trim() ? (JSON.parse(files[name]!) as T) : null);
  const result = parse<BoxResult>("result.json");
  const status = parse<RunStatus>("status.json");
  const records: string[] = [];
  const probe: string[] = [];
  const reports: string[] = [];
  if (result) {
    mkdirSync(OUT, { recursive: true });
    for (const [name, body] of Object.entries(files)) {
      if (name.startsWith("records/")) {
        const rec = JSON.parse(body) as ParityRecord;
        const isRust = rec.case === "rust-vs-stock" || (rec.b as { engine?: string } | undefined)?.engine === "rust";
        if (isRust) {
          const f = resolve(OUT, `run-${id}-${rec.case}.json`);
          writeFileSync(f, `${JSON.stringify(rec, null, 2)}\n`);
          records.push(f);
        } else {
          records.push(writeRecord(rec));
        }
      } else if (name.startsWith("files/")) {
        const f = resolve(OUT, `run-${id}-${name.slice(6)}`);
        writeFileSync(f, body);
        probe.push(f);
      } else if (name.startsWith("reports/")) {
        const base = name.slice(8);
        const fRun = resolve(OUT, `run-${id}-${base}`);
        const fLatest = resolve(OUT, base);
        writeFileSync(fRun, body);
        writeFileSync(fLatest, body);
        reports.push(fLatest);
      }
    }
  }
  if (result || status?.state === "stopped") {
    mkdirSync(COLLECTED, { recursive: true });
    writeFileSync(resolve(COLLECTED, id), `${result?.line ?? status?.step ?? ""}\n`);
  }
  return { result, records, files: probe, ...(reports.length ? { reports } : {}), status };
}

export const collected = (id: string) => existsSync(resolve(COLLECTED, id));

export interface BoxRun { id: string; active: string; status: RunStatus | null; log: string[] }
export interface CpuClaim { cpu: string; run: string; testmap: string }

/** Bash: active CPU claims and the newest runs (status + last log lines). */
export function statusScript(id?: string, newest = 8): string {
  const list = id ? `echo ${shQuote(id)}` : `ls -1t ${BOX_ROOT}/runs 2>/dev/null | head -${newest}`;
  return `echo "@@FILE cpus"
for f in ${CPU_CLAIMS_DIR}/cpu-*.claim; do
  [ -f "$f" ] || continue
  c=\${f##*/cpu-}; c=\${c%.claim}
  read -r rid tm < "$f" 2>/dev/null || continue
  echo "$c $rid $tm"
done
for r in $(${list}); do
  echo "@@FILE run/$r/$(systemctl --user is-active ${unitOf("")}$r 2>/dev/null || true)"; cat ${BOX_ROOT}/runs/$r/status.json 2>/dev/null; echo
  echo "@@FILE log/$r"; tail -n 3 ${BOX_ROOT}/runs/$r/log 2>/dev/null
done; echo "@@END"`;
}

export function parseStatus(out: string): { cpus: CpuClaim[]; runs: BoxRun[] } {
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
  const cpus: CpuClaim[] = [];
  for (const line of (f.cpus ?? "").split("\n").map((l) => l.trim()).filter(Boolean)) {
    const [cpu, run, testmap] = line.split(/\s+/);
    if (cpu && run && testmap) cpus.push({ cpu, run, testmap });
  }
  return { cpus, runs };
}

export async function boxStatus(id?: string, host = hostOfRun(id)) {
  return parseStatus(await ssh(statusScript(id), { host }));
}

/** Stops run `id` (the driver tears its testmaps down), removes any testmap left up, and releases its CPU claims. */
export async function down(id: string, host = hostOfRun(id)): Promise<string> {
  return ssh(
    `systemctl --user stop ${unitOf(id)} 2>/dev/null || true
${downScript(id)}
echo "down: ${unitOf(id)} $(systemctl --user is-active ${unitOf(id)} 2>/dev/null || true); testmaps left: $(ark testmap list 2>/dev/null | awk 'index($1, "${testmapPrefix(id)}") == 1' | wc -l)"`,
    { host },
  );
}
