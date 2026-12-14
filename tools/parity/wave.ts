// Runs a parity plan's waves with the steps in steps.ts through `exec` (local bash on the box, where
// box.ts calls it under systemd-run). One wave: one stock A map and one map per case, all from one
// save copy, booted with their masks, checked for what they booted, settled, started at one world
// time and measured at once; then torn down. Cases beyond a wave's room run in the next wave.
import { compare, verdictTable } from "./diff.ts";
import { floorText, movementFloor } from "./floor.ts";
import type { ParityRecord } from "./ledger.ts";
import { parseProbe } from "./probe.ts";
import {
  bootText,
  bootScript,
  bootVerdict,
  type HostSnap,
  hostBusy,
  hostScript,
  hostText,
  KEEP_FREE_MB,
  MAP_MB,
  MAX_MAPS,
  measureScript,
  parseHost,
  parseMeasure,
  parseSettle,
  peekScript,
  planStart,
  type PlanCase,
  PROGRESS_LINE,
  recordSide,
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
  waveRoom,
} from "./steps.ts";
import { shQuote } from "../../ark-render/tools/lib/ssh.ts";

/** Runs bash; lines matching `show` are progress. Throws on a non-zero exit. */
export type Exec = (cmd: string, show?: RegExp) => Promise<string>;

export type RunState = "queued" | "waiting-host" | "booting" | "settling" | "measuring" | "done" | "failed" | "stopped";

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
}

export interface PlanResult { records: ParityRecord[]; summary: string[]; unexpected: string[]; files: Record<string, string> }

/** How long a wave waits for a host that can't measure before the run gives up, and how often it looks.
 *  A run waits on the box, so a long wait blocks nobody (a kept testmap lives up to its 2 h TTL). */
export const HOST_WAIT_S = 60 * 60;
const HOST_RECHECK_S = 25;

/** The host as it is now, waiting (on the box) until it can measure or HOST_WAIT_S passes. */
async function quietHost(exec: Exec, own: string, h: WaveHooks): Promise<HostSnap> {
  const until = Date.now() + HOST_WAIT_S * 1000;
  for (;;) {
    const snap = parseHost(await exec(hostScript()));
    const why = hostBusy(snap, own);
    if (!why.length) return snap;
    if (Date.now() > until || h.stopping()) throw new Error(`the host could not measure for ${HOST_WAIT_S / 60} min: ${why.join("; ")} (${hostText(snap)})`);
    h.status({ state: "waiting-host", step: `host busy: ${why.join("; ")}` });
    h.say(`host busy, waiting (up to ${HOST_WAIT_S / 60} min): ${why.join("; ")}`);
    await exec(`sleep ${HOST_RECHECK_S}`);
  }
}

/** Every case of the plan, in as few waves as the host's RAM allows; the host is read before each. */
export async function runPlan(plan: RunPlan, exec: Exec, h: WaveHooks): Promise<PlanResult> {
  const out: PlanResult = { records: [], summary: [], unexpected: [], files: {} };
  for (let i = 0, wave = 1; i < plan.cases.length; wave++) {
    if (h.stopping()) throw new Error("stopped");
    const host = await quietHost(exec, testmapPrefix(plan.id), h);
    const room = waveRoom(host.mem_available_mb);
    if (!room) throw new Error(`the host has ${host.mem_available_mb} MB available; a wave needs ${KEEP_FREE_MB} MB free and room for 2 testmaps (${2 * MAP_MB + SLACK_MB} MB). Not run: ${plan.cases.slice(i).map((c) => c.id).join(" ")}`);
    const next = plan.cases.slice(i, i + room);
    // Cases with a different A side start the next wave.
    const k = next.findIndex((c) => !samePlanSide(c.a, next[0]!.a));
    const take = k < 0 ? next : next.slice(0, k);
    h.say(`wave ${wave}: ${take.map((c) => c.id).join(", ")} (${hostText(host)})`);
    const r = await runWave(plan, take, wave, host, exec, h);
    out.records.push(...r.records);
    out.summary.push(...r.summary);
    out.unexpected.push(...r.unexpected);
    Object.assign(out.files, r.files);
    h.status({ summary: out.summary });
    i += take.length;
  }
  return out;
}

async function runWave(plan: RunPlan, list: PlanCase[], wave: number, host: HostSnap, exec: Exec, h: WaveHooks): Promise<PlanResult> {
  if (list.length + 1 > MAX_MAPS) throw new Error(`${list.length + 1} testmaps in one wave; at most ${MAX_MAPS}`);
  const map = plan.map;
  const o = { empty: plan.empty, route: plan.route, seed: plan.seed };
  const a = list[0]!.a;
  const names = [`${testmapPrefix(plan.id)}${wave}a`, ...list.map((_, i) => `${testmapPrefix(plan.id)}${wave}${sideLabel(i + 1).toLowerCase()}`)];
  const sides = [a, ...list.map((c) => c.b)];
  for (const c of list) if (!samePlanSide(c.a, a)) throw new Error(`${c.id}: its A side differs from ${list[0]!.id}'s; run it on its own`);
  const tick = (s: PlanCase["a"]) => (s.tick ? ` tick ${s.tick}` : "");
  for (const [i, c] of list.entries()) h.say(`parity ${c.id}: ${c.says} | A mask ${c.a.mask} idle ${c.a.idle}${tick(c.a)} | ${sideLabel(i + 1)} mask ${c.b.mask} idle ${c.b.idle}${tick(c.b)} | code ${c.code_hash}`);
  h.say(`${map}, ${o.empty} s empty + ${o.route} s route, seed ${o.seed}; ${names.length} testmaps; arkfix ${plan.build.hashes.arkfix.slice(0, 12)} livemods ${plan.build.hashes.livemods.slice(0, 12)}`);
  // Every side boots with its mask in effect (ARKFIX_MASK env at preload).
  const up = (i: number) => {
    const masked = upWithMask(names[i]!, `--owner parity --map ${map} --from-save ${map} --arkfix ${shQuote(plan.build.arkfix)} --livemods ${shQuote(plan.build.livemods)}`, sides[i]!.mask);
    const t = sides[i]!.tick;
    return t ? `${masked} && ${tickAtBoot(names[i]!, t)}` : masked;
  };
  const hashes = async () => (await exec(names.map((n) => `sha256sum /srv/ark/server/ShooterGame/Saved/TestMap_${n}/${map}.ark | cut -c1-64`).join("; "))).trim().split(/\s+/);
  h.status({ state: "booting", wave, testmaps: names, step: `starting ${names.join(", ")}` });
  try {
    h.say(`starting ${names.join(", ")}`);
    await exec(names.map((_, i) => up(i)).join(" && "), PROGRESS_LINE);
    let saves = await hashes();
    const off = names.map((_, i) => i).filter((i) => saves[i] !== saves[0]);
    if (off.length) {
      // The live map saved between copies: copy the odd ones again.
      await exec(off.map((i) => `ark testmap down ${names[i]} --purge; ${up(i)}`).join(" && "));
      saves = await hashes();
      const still = names.filter((_, i) => saves[i] !== saves[0]);
      if (still.length) throw new Error(`testmaps loaded different saves: ${still.join(", ")} differ from ${names[0]} (${saves[0]})`);
    }
    h.say(`testmaps up from one save (${saves[0]!.slice(0, 12)}); waiting for all to be ready`);
    await exec(names.map((n) => `ark wait ${n} ready`).join(" && "), PROGRESS_LINE);
    // Every side must run this checkout's build with its own mask, or the A/B means nothing.
    const boot = bootVerdict(await exec(bootScript(names)), names.map((n, i) => ({ name: n, label: sideLabel(i), mask: sides[i]!.mask })), plan.build.hashes);
    for (const l of boot.lines) h.say(l);
    if (boot.errors.length) throw new Error(`testmaps did not boot what this run asked for; nothing measured:\n  ${boot.errors.join("\n  ")}`);
    // Boot cost apart from steady state: the empty window starts once every side has settled.
    const reclaims = sides.map((s) => s.reclaims);
    h.status({ state: "settling", step: reclaims.some(Boolean) ? `boot reclaim on ${names.filter((_, i) => reclaims[i]).join(", ")} (up to ${plan.waitS} s)` : "settling" });
    const boots = parseSettle(await exec(settleScript(names, reclaims, plan.waitS), PROGRESS_LINE));
    for (const [i, n] of names.entries()) h.say(`boot ${sideLabel(i)} ${n}: ${bootText(boots[sideLabel(i)])}`);
    const peekFiles = parseMeasure(await exec(peekScript(names, o.seed), PROGRESS_LINE)).files;
    const at = planStart(names.map((_, i) => JSON.parse(peekFiles[sideLabel(i)]?.trim() || "{}")));
    h.say(`START_WORLD ${at.startWorld.toFixed(3)}; route of ${at.route.length} dinos on every side`);
    const reqs = [requestText(`${list[0]!.id}-a`, sideOfPlan(a), o, at), ...list.map((c) => requestText(`${c.id}-b`, sideOfPlan(c.b), o, at))];
    h.status({ state: "measuring", step: `${o.empty + o.route} s of world time on ${names.length} sides` });
    h.say(`running all ${names.length} (${o.empty + o.route} s of world time)`);
    const m = parseMeasure(await exec(measureScript(names, reqs, o), PROGRESS_LINE));
    const end = parseHost(await exec(hostScript(2)));
    const out: PlanResult = { records: [], summary: [], unexpected: [], files: {} };
    for (const [lb, body] of Object.entries(m.files)) out.files[`w${wave}-${lb.toLowerCase()}`] = body;
    const pa = parseProbe(m.files.A ?? "");
    const ra = resources(m, "A");
    const exercised = movementFloor(pa);
    if (exercised && !exercised.ok) h.say(`UNEXERCISED: ${floorText(exercised)}`);
    for (const [i, c] of list.entries()) {
      const lb = sideLabel(i + 1);
      const v = compare(pa, parseProbe(m.files[lb] ?? ""));
      if (m.notes.length) v.problems.push(`probe rows missing: ${m.notes.join(", ")}`), (v.pass = false);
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
        resources: { a: { ...ra, boot: boots.A }, b: { ...resources(m, lb), boot: boots[lb] } },
        host: { start: host, end },
        exercised,
        problems: v.problems,
        failed: v.metrics.filter((x) => !x.ok),
        metrics: v.metrics,
      };
      out.records.push(rec);
      const rb = rec.resources.b;
      h.say(`== ${c.id} (A vs ${lb})\n${verdictTable(v)}`);
      h.say(`CPU % empty/route  A ${ra.cpu_pct_empty}/${ra.cpu_pct_route}  B ${rb.cpu_pct_empty}/${rb.cpu_pct_route} | RSS MB A ${ra.rss_mb} B ${rb.rss_mb} | save MB A ${ra.save_mb} B ${rb.save_mb}`);
      h.say(`boot A ${bootText(boots.A)} | ${lb} ${bootText(rb.boot)}`);
      const unexpected = c.expect !== "measure" && (c.expect === "pass") !== v.pass;
      if (unexpected) out.unexpected.push(`${c.id} should ${c.expect}`);
      const fails = rec.failed.map((x) => `${x.phase} ${x.metric} ${+x.a.toFixed(2)}->${+x.b.toFixed(2)}`);
      const verdict = v.problems.length ? "INVALID" : v.pass ? "PASS" : "FAIL";
      out.summary.push(`${verdict} ${c.id}${unexpected ? " (UNEXPECTED)" : ""}${exercised && !exercised.ok ? ` (UNEXERCISED: route moved ${exercised.moving_s} dino-seconds)` : ""}${fails.length || v.problems.length ? `: ${[...v.problems, ...fails].join(", ")}` : ""} | CPU A ${ra.cpu_pct_empty}/${ra.cpu_pct_route} B ${rb.cpu_pct_empty}/${rb.cpu_pct_route} RSS A ${ra.rss_mb} B ${rb.rss_mb}`);
    }
    return out;
  } finally {
    if (!plan.keep) await exec(names.map((n) => `ark testmap down ${n} --purge`).join("; ")).catch((e) => h.say(`testmap down: ${e}`));
  }
}
