// Runs a parity plan's waves through `exec` (local bash on the box, where box.ts calls it under
// systemd-run). Cases sharing an identical stock baseline (A side) share one stock testmap, and
// independent waves run CONCURRENTLY with disjoint pinned CPU cores (`AllowedCPUs=`), per-process
// CPU-s and per-testmap cgroup PSI — no single-slot lease queue, no MAX_MAPS=3 cap, no `sleep 25` poll.
import { compare, verdictTable } from "./diff.ts";
import { floorText, movementFloor } from "./floor.ts";
import type { ParityRecord } from "./ledger.ts";
import { parseProbe } from "./probe.ts";
import {
  bootScript,
  bootText,
  bootVerdict,
  claimCpusScript,
  groupByBaseline,
  hostBusy,
  hostScript,
  type HostSnap,
  hostText,
  KEEP_FREE_MB,
  MAP_MB,
  measureScript,
  parseClaimCpus,
  parseHost,
  parseMeasure,
  parseSettle,
  peekScript,
  pinCpuScript,
  type PlanCase,
  planStart,
  PROGRESS_LINE,
  ramSlots,
  recordSide,
  releaseCpusScript,
  requestText,
  resources,
  type RunPlan,
  samePlanSide,
  settleScript,
  sideLabel,
  sideOfPlan,
  SLACK_MB,
  testmapPrefix,
  tickAtBoot,
  upWithMask,
  waitHostEventScript,
} from "./steps.ts";
import { shQuote } from "../../ark-render/tools/lib/ssh.ts";

/** Runs bash; lines matching `show` are progress. Throws on a non-zero exit. */
export type Exec = (cmd: string, show?: RegExp) => Promise<string>;

export type RunState = "starting" | "waiting-host" | "booting" | "settling" | "measuring" | "done" | "failed" | "stopped";

/** status.json in the run's box dir: what `openark parity status` shows. */
export interface RunStatus {
  id: string;
  state: RunState;
  step: string;
  wave: number;
  cases: string[];
  testmaps: string[];
  owner: RunPlan["owner"];
  started: string;
  updated: string;
  /** One line per case once measured: PASS/FAIL, CPU, RSS. */
  summary: string[];
  error?: string;
}

export interface WaveHooks {
  say(msg: string): void;
  status(patch: Partial<RunStatus>): void;
  /** True once a stop was asked for (SIGTERM): no new wave starts. */
  stopping(): boolean;
  /** Event-driven wait for a CPU claim release or testmap teardown (kernel inotify in box.ts). */
  waitEvent?: (timeoutMs: number) => Promise<void>;
  /** Tracks live testmaps across concurrent waves for status.json. */
  onTestmaps?: (add: string[], remove: string[]) => void;
}

export interface PlanResult { records: ParityRecord[]; summary: string[]; unexpected: string[]; files: Record<string, string> }

/** How long a wave waits on host events (inotify / systemd stop) before giving up when no spillover exists. */
export const HOST_WAIT_S = 60 * 60;
/** Max wait per event cycle so transient paging/PSI drops are re-checked even if no unit exits. */
const EVENT_SLICE_S = 30;
/** Warn when a testmap's own cgroup waited more than this % of the route window for CPU. */
export const PSI_WARN_PCT = 15;

interface WaveSpec {
  wave: number;
  cases: PlanCase[];
  names: string[];
}

function makeWaveNames(runId: string, wave: number, count: number): string[] {
  return [
    `${testmapPrefix(runId)}${wave}a`,
    ...Array.from({ length: count }, (_, i) => `${testmapPrefix(runId)}${wave}${sideLabel(i + 1).toLowerCase()}`),
  ];
}

/** Runs every case of the plan, grouping shared stock baselines and executing independent waves
 *  concurrently on disjoint pinned CPUs as host RAM and CPUs allow. */
export async function runPlan(plan: RunPlan, exec: Exec, h: WaveHooks): Promise<PlanResult> {
  if (h.stopping()) throw new Error("stopped");
  const pending: PlanCase[][] = groupByBaseline(plan.cases).map((g) => [...g]);
  const resultsByCase = new Map<string, { record: ParityRecord; summary: string; unexpected?: string }>();
  const allFiles: Record<string, string> = {};
  const active = new Map<number, { maps: number; settledBoot: boolean; promise: Promise<{ wave: number; res: PlanResult }> }>();
  const until = Date.now() + HOST_WAIT_S * 1000;
  let nextWave = 1;

  const waitForEvent = async (ms: number) => {
    if (h.waitEvent) await h.waitEvent(ms);
    else await exec(waitHostEventScript(Math.max(1, Math.ceil(ms / 1000))));
  };

  while (pending.length > 0 || active.size > 0) {
    if (h.stopping() && active.size === 0) throw new Error("stopped");

    let waitReason = "";
    if (!h.stopping() && pending.length > 0) {
      const host = parseHost(await exec(hostScript(active.size ? 1 : 5)));
      const busy = hostBusy(host, testmapPrefix(plan.id));
      // Waves launched moments ago may not yet have faulted in their full RSS; reserve MAP_MB until ready.
      const bootingMaps = [...active.values()].filter((a) => !a.settledBoot).reduce((s, a) => s + a.maps, 0);
      let ramMapsLeft = Math.max(0, ramSlots(host.mem_available_mb) - bootingMaps);
      const topology = host.cpu_topology ?? Array.from({ length: host.cores }, (_, i) => [i]);

      if (busy.length) {
        waitReason = `host busy: ${busy.join("; ")} (${hostText(host)})`;
      } else if (ramMapsLeft < 2) {
        waitReason = `host has ${host.mem_available_mb} MB available (${ramMapsLeft} RAM slot(s) left; a wave needs ${KEEP_FREE_MB} MB free and room for 2 testmaps, ${2 * MAP_MB + SLACK_MB} MB)`;
      } else {
        while (pending.length > 0 && ramMapsLeft >= 2 && !h.stopping()) {
          const group = pending[0]!;
          const maxCases = Math.min(group.length, ramMapsLeft - 1);
          const take = group.slice(0, maxCases);
          const waveNum = nextWave;
          const names = makeWaveNames(plan.id, waveNum, take.length);
          const pins = parseClaimCpus(await exec(claimCpusScript(plan.id, names, topology)));
          if (!pins) {
            // Try a smaller slice of this group if >= 2 CPUs are free.
            if (take.length > 1) {
              const smaller = take.slice(0, 1);
              const smallNames = makeWaveNames(plan.id, waveNum, 1);
              const smallPins = parseClaimCpus(await exec(claimCpusScript(plan.id, smallNames, topology)));
              if (smallPins) {
                nextWave++;
                pending[0] = group.slice(1);
                ramMapsLeft -= smallNames.length;
                const spec: WaveSpec = { wave: waveNum, cases: smaller, names: smallNames };
                launchWave(plan, spec, host, smallPins, exec, h, active);
                continue;
              }
            }
            waitReason = `all ${host.cores} CPUs claimed by active parity testmaps (${hostText(host)})`;
            break;
          }
          nextWave++;
          if (take.length === group.length) pending.shift();
          else pending[0] = group.slice(take.length);
          ramMapsLeft -= names.length;
          const spec: WaveSpec = { wave: waveNum, cases: take, names };
          launchWave(plan, spec, host, pins, exec, h, active);
        }
      }
    }

    if (active.size > 0) {
      let finished: { wave: number; res: PlanResult };
      try {
        finished = await Promise.race([...active.values()].map((a) => a.promise));
      } catch (err) {
        // Wait for sibling concurrent waves to unwind their finally blocks (teardown + CPU release).
        await Promise.allSettled([...active.values()].map((a) => a.promise));
        throw err;
      }
      active.delete(finished.wave);
      for (const [idx, rec] of finished.res.records.entries()) {
        const unexp = finished.res.unexpected.find((u) => u.startsWith(`${rec.case} `));
        resultsByCase.set(rec.case, { record: rec, summary: finished.res.summary[idx]!, ...(unexp ? { unexpected: unexp } : {}) });
      }
      Object.assign(allFiles, finished.res.files);
      const summary = plan.cases.map((c) => resultsByCase.get(c.id)?.summary).filter((x): x is string => Boolean(x));
      h.status({ summary });
      continue;
    }

    // Nothing active and work remains: fail fast on impossible RAM or wait on a kernel event (no sleep poll).
    if (pending.length > 0) {
      if (Date.now() > until || h.stopping()) {
        throw new Error(`the host could not start remaining cases (${pending.flat().map((c) => c.id).join(" ")}): ${waitReason}`);
      }
      h.status({ state: "waiting-host", step: waitReason });
      h.say(`waiting on host event (no poll): ${waitReason}`);
      await waitForEvent(Math.min(EVENT_SLICE_S * 1000, Math.max(1000, until - Date.now())));
    }
  }

  const out: PlanResult = { records: [], summary: [], unexpected: [], files: allFiles };
  for (const c of plan.cases) {
    const r = resultsByCase.get(c.id);
    if (!r) continue;
    out.records.push(r.record);
    out.summary.push(r.summary);
    if (r.unexpected) out.unexpected.push(r.unexpected);
  }
  return out;
}

function launchWave(
  plan: RunPlan,
  spec: WaveSpec,
  host: HostSnap,
  cpuPins: Record<string, string>,
  exec: Exec,
  h: WaveHooks,
  active: Map<number, { maps: number; settledBoot: boolean; promise: Promise<{ wave: number; res: PlanResult }> }>,
) {
  const entry = {
    maps: spec.names.length,
    settledBoot: false,
    promise: null as unknown as Promise<{ wave: number; res: PlanResult }>,
  };
  const pinSummary = spec.names.map((n) => `${n}=cpu${cpuPins[n]}`).join(" ");
  h.say(`wave ${spec.wave}: ${spec.cases.map((c) => c.id).join(", ")} [pins: ${pinSummary}] (${hostText(host)})`);
  entry.promise = runWave(plan, spec, host, cpuPins, exec, h, () => {
    entry.settledBoot = true;
  }).then((res) => ({ wave: spec.wave, res }));
  active.set(spec.wave, entry);
}

async function runWave(
  plan: RunPlan,
  spec: WaveSpec,
  host: HostSnap,
  cpuPins: Record<string, string>,
  exec: Exec,
  h: WaveHooks,
  onBooted: () => void,
): Promise<PlanResult> {
  const { wave, cases: list, names } = spec;
  const tag = `[w${wave}] `;
  const say = (msg: string) => h.say(`${tag}${msg}`);
  const map = plan.map;
  const o = { empty: plan.empty, route: plan.route, seed: plan.seed };
  const a = list[0]!.a;
  const sides = [a, ...list.map((c) => c.b)];
  for (const c of list) if (!samePlanSide(c.a, a)) throw new Error(`${c.id}: its A side differs from ${list[0]!.id}'s; run it on its own`);
  const tick = (s: PlanCase["a"]) => (s.tick ? ` tick ${s.tick}` : "");
  for (const [i, c] of list.entries()) say(`parity ${c.id}: ${c.says} | A mask ${c.a.mask} idle ${c.a.idle}${tick(c.a)} | ${sideLabel(i + 1)} mask ${c.b.mask} idle ${c.b.idle}${tick(c.b)} | code ${c.code_hash}`);
  say(`${map}, ${o.empty} s empty + ${o.route} s route, seed ${o.seed}; ${names.length} testmaps; arkfix ${plan.build.hashes.arkfix.slice(0, 12)} livemods ${plan.build.hashes.livemods.slice(0, 12)}`);

  // Every side boots with its mask in effect (ARKFIX_MASK env at preload) and gets pinned to its disjoint CPU.
  const up = (i: number) => {
    const masked = upWithMask(names[i]!, `--owner parity --map ${map} --from-save ${map} --arkfix ${shQuote(plan.build.arkfix)} --livemods ${shQuote(plan.build.livemods)}`, sides[i]!.mask);
    const t = sides[i]!.tick;
    const pinned = pinCpuScript(names[i]!, cpuPins[names[i]!]!);
    return t ? `${masked} && ${tickAtBoot(names[i]!, t)} && ${pinned}` : `${masked} && ${pinned}`;
  };
  const hashes = async () => (await exec(names.map((n) => `sha256sum /srv/ark/server/ShooterGame/Saved/TestMap_${n}/${map}.ark | cut -c1-64`).join("; "))).trim().split(/\s+/);
  h.onTestmaps?.(names, []);
  h.status({ state: "booting", wave, step: `starting ${names.join(", ")}` });
  try {
    say(`starting ${names.join(", ")}`);
    await exec(names.map((_, i) => up(i)).join(" && "), PROGRESS_LINE);
    let saves = await hashes();
    const off = names.map((_, i) => i).filter((i) => saves[i] !== saves[0]);
    if (off.length) {
      // The live map saved between copies: copy the odd ones again and re-apply their CPU pins.
      await exec(off.map((i) => `ark testmap down ${names[i]} --purge; ${up(i)}`).join(" && "));
      saves = await hashes();
      const still = names.filter((_, i) => saves[i] !== saves[0]);
      if (still.length) throw new Error(`testmaps loaded different saves: ${still.join(", ")} differ from ${names[0]} (${saves[0]})`);
    }
    say(`testmaps up from one save (${saves[0]!.slice(0, 12)}); waiting for all to be ready`);
    await exec(names.map((n) => `ark wait ${n} ready`).join(" && "), PROGRESS_LINE);
    onBooted();
    // Every side must run this checkout's build with its own mask, or the A/B means nothing.
    const boot = bootVerdict(await exec(bootScript(names)), names.map((n, i) => ({ name: n, label: sideLabel(i), mask: sides[i]!.mask })), plan.build.hashes);
    for (const l of boot.lines) say(l);
    if (boot.errors.length) throw new Error(`testmaps did not boot what this run asked for; nothing measured:\n  ${boot.errors.join("\n  ")}`);
    // Boot cost apart from steady state: the empty window starts once every side has settled.
    const reclaims = sides.map((s) => s.reclaims);
    h.status({ state: "settling", wave, step: reclaims.some(Boolean) ? `boot reclaim on ${names.filter((_, i) => reclaims[i]).join(", ")} (up to ${plan.waitS} s)` : "settling" });
    const boots = parseSettle(await exec(settleScript(names, reclaims, plan.waitS), PROGRESS_LINE));
    for (const [i, n] of names.entries()) say(`boot ${sideLabel(i)} ${n}: ${bootText(boots[sideLabel(i)])}`);
    const peekFiles = parseMeasure(await exec(peekScript(names, o.seed), PROGRESS_LINE)).files;
    const at = planStart(names.map((_, i) => JSON.parse(peekFiles[sideLabel(i)]?.trim() || "{}")));
    say(`START_WORLD ${at.startWorld.toFixed(3)}; route of ${at.route.length} dinos on every side`);
    const reqs = [requestText(`${list[0]!.id}-a`, sideOfPlan(a), o, at), ...list.map((c) => requestText(`${c.id}-b`, sideOfPlan(c.b), o, at))];
    h.status({ state: "measuring", wave, step: `${o.empty + o.route} s of world time on ${names.length} sides` });
    say(`running all ${names.length} (${o.empty + o.route} s of world time)`);
    const m = parseMeasure(await exec(measureScript(names, reqs, o), PROGRESS_LINE));
    const end = parseHost(await exec(hostScript(1)));
    const out: PlanResult = { records: [], summary: [], unexpected: [], files: {} };
    for (const [lb, body] of Object.entries(m.files)) out.files[`w${wave}-${lb.toLowerCase()}`] = body;
    const pa = parseProbe(m.files.A ?? "");
    const ra = resources(m, "A");
    const exercised = movementFloor(pa);
    if (exercised && !exercised.ok) say(`UNEXERCISED: ${floorText(exercised)}`);
    for (const [i, c] of list.entries()) {
      const lb = sideLabel(i + 1);
      const v = compare(pa, parseProbe(m.files[lb] ?? ""));
      if (m.notes.length) v.problems.push(`probe rows missing: ${m.notes.join(", ")}`), (v.pass = false);
      const rb = resources(m, lb);
      const rec: ParityRecord = {
        case: c.id,
        at: new Date().toISOString(),
        commit: plan.commit,
        code_hash: c.code_hash,
        hash_v: plan.hash_v,
        pass: v.pass,
        expect: c.expect,
        a: recordSide(c.a),
        b: recordSide(c.b),
        ...(c.bits ? { bits: c.bits } : {}),
        map,
        save_sha256: saves[0]!,
        seconds: { empty: o.empty, route: o.route },
        resources: { a: { ...ra, boot: boots.A }, b: { ...rb, boot: boots[lb] } },
        host: { start: host, end },
        exercised,
        problems: v.problems,
        failed: v.metrics.filter((x) => !x.ok),
        metrics: v.metrics,
      };
      out.records.push(rec);
      const fmtRes = (r: typeof ra) =>
        `${r.cpu_pct_empty}/${r.cpu_pct_route}% (${r.cpu_s_empty ?? "?"}/${r.cpu_s_route ?? "?"} CPU-s, PSI ${r.cpu_psi_some_pct_empty ?? "?"}/${r.cpu_psi_some_pct_route ?? "?"}%, cpu ${r.cpu_pin ?? "?"})`;
      say(`== ${c.id} (A vs ${lb})\n${verdictTable(v)}`);
      say(`CPU empty/route  A ${fmtRes(ra)}  B ${fmtRes(rb)} | RSS MB A ${ra.rss_mb} B ${rb.rss_mb} | save MB A ${ra.save_mb} B ${rb.save_mb}`);
      if ((ra.cpu_psi_some_pct_route ?? 0) > PSI_WARN_PCT || (rb.cpu_psi_some_pct_route ?? 0) > PSI_WARN_PCT) {
        say(`WARNING: high per-testmap CPU PSI during route (A ${ra.cpu_psi_some_pct_route ?? "?"}%, ${lb} ${rb.cpu_psi_some_pct_route ?? "?"}% > ${PSI_WARN_PCT}%)`);
      }
      say(`boot A ${bootText(boots.A)} | ${lb} ${bootText(boots[lb])}`);
      const unexpected = c.expect !== "measure" && (c.expect === "pass") !== v.pass;
      if (unexpected) out.unexpected.push(`${c.id} should ${c.expect}`);
      const fails = rec.failed.map((x) => `${x.phase} ${x.metric} ${+x.a.toFixed(2)}->${+x.b.toFixed(2)}`);
      const verdict = v.problems.length ? "INVALID" : v.pass ? "PASS" : "FAIL";
      out.summary.push(
        `${verdict} ${c.id}${unexpected ? " (UNEXPECTED)" : ""}${exercised && !exercised.ok ? ` (UNEXERCISED: route moved ${exercised.moving_s} dino-seconds)` : ""}${fails.length || v.problems.length ? `: ${[...v.problems, ...fails].join(", ")}` : ""} | CPU A ${ra.cpu_pct_empty}/${ra.cpu_pct_route} B ${rb.cpu_pct_empty}/${rb.cpu_pct_route} (${ra.cpu_s_route ?? "?"}->${rb.cpu_s_route ?? "?"} CPU-s, PSI ${ra.cpu_psi_some_pct_route ?? "?"}/${rb.cpu_psi_some_pct_route ?? "?"}%) RSS A ${ra.rss_mb} B ${rb.rss_mb}`,
      );
    }
    return out;
  } finally {
    if (!plan.keep) await exec(names.map((n) => `ark testmap down ${n} --purge`).join("; ")).catch((e) => say(`testmap down: ${e}`));
    await exec(releaseCpusScript(plan.id, names)).catch((e) => say(`release cpus: ${e}`));
    h.onTestmaps?.([], names);
  }
}
