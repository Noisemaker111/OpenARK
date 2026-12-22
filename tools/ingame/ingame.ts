#!/usr/bin/env bun
// `openark ingame`: the release proof harness the train requires (tools/ingame/proof.ts; ask 75: no separate ARK test
// host). Non-smoke probes run purely in code, simulation or recorded server replay (`code <id>`); only
// `client-join` runs once per candidate sha in an isolated slot on Jon's own PC whenever measured CPU/RAM/GPU room holds (`pc-smoke client-join`, no idle wait).
// Records live in the canonical checkout's target/ingame/<key>/<probe>/.
//
//   openark ingame verify [<rev>]                       exit 0 when <rev> (default origin/main) carries its release's proof
//   openark ingame plan [<rev>]                         the probes its release needs, with the commits each one proves
//   openark ingame run [<rev>] [--probe <id>[,<id>]] [--worktree]   run them (default: every needed probe not yet passed)
//                                                       and record; --worktree runs from target/ingame-worktree, never here
//   openark ingame show [<rev>]                         the record: per probe, assertions with the line that proved them, captures
//   openark ingame host                                 the test host (hosts.json `ingame`, else `offbox`) and the live host it refuses
//   openark ingame score [<rev>]                        how many release-gate probes need ARK's real programs; exit 1 until only
//                                                       the smoke probes do (everything else becomes code or simulation)
//   openark ingame panel                                a probe step: this tree's ark serves its API and website, sandboxed
//   openark ingame server [--testmap <n>] [--bots N]    a probe step: this tree's server libraries hot-swap on an isolated
//                                                       prod-gate testmap while arkswarm bots play (vps reload-check)
//   openark ingame sim <scenario> [--testmap <name>]    a probe step (ARK_SSH_HOST = the test host): this tree's livemods behind
//                                                       modharness on an isolated testmap, then `openark sim run <scenario>`
//   openark ingame installer-join                       a probe step: this tree's OpenARK.exe on a plain Steam ARK in Wine
//                                                       installs the patch on the full game (never Tiny), installer tests under Wine
//   openark ingame update-button                        a probe step: an ark-patcher stamped v0.1.0 offers the newest release
import { spawn } from "node:child_process";
import { cpSync, createWriteStream, existsSync, mkdirSync, readdirSync, readFileSync, rmSync, statSync } from "node:fs";
import { join, relative, resolve } from "node:path";
import { isLiveHost } from "../../ark-render/tools/lib/env.ts";
import { offboxHost } from "../../ark-render/tools/lib/ssh.ts";
import { ingameVerdict, waiting } from "../train.ts";
import { LANES, lanePaths } from "../ship-inputs.ts";
import {
  type Assertion,
  formatNeedsScore,
  formatVerdict,
  liveHosts,
  loadProbes,
  loadRolloutCovered,
  mainRoot,
  need,
  needsOf,
  needsScore,
  type Probe,
  laneKey,
  probeDef,
  PROBES_FILE,
  proofsAt,
  recordDir,
  resolveHost,
  testHostViolations,
  usesRemoteTestHost,
  writeResult,
} from "./proof.ts";

const here = resolve(import.meta.dir, "../..");
const main = mainRoot(here);

function git(args: string[], cwd = here, ok = false): string {
  const p = Bun.spawnSync(["git", ...args], { cwd, stdout: "pipe", stderr: "pipe" });
  if (p.exitCode !== 0) {
    if (ok) return "";
    throw new Error(`git ${args.join(" ")}: ${p.stderr.toString().trim()}`);
  }
  return p.stdout.toString().trim();
}

function revOf(args: string[]): string {
  const rev = args.find((a, i) => !a.startsWith("--") && args[i - 1] !== "--probe") ?? "origin/main";
  if (rev === "origin/main") git(["fetch", "-q", "origin", "main"], here, true);
  return git(["rev-parse", `${rev}^{commit}`]);
}

function probesAt(sha: string): Probe[] {
  const text = git(["show", `${sha}:${PROBES_FILE}`], here, true);
  if (!text) throw new Error(`${sha.slice(0, 10)} has no ${PROBES_FILE}`);
  return loadProbes(text);
}

function rolloutCoveredAt(sha: string) {
  const text = git(["show", `${sha}:${PROBES_FILE}`], here, true);
  return text ? loadRolloutCovered(text) : {};
}

/** The release `sha` ships: what waits on the train, every lane. */
function release(sha: string) {
  const w = waiting(sha);
  return { w, lanes: w.lanes };
}

function cmdVerify(args: string[]): number {
  const sha = revOf(args);
  const { w, lanes } = release(sha);
  const v = ingameVerdict(sha, w, lanes);
  console.log(formatVerdict(sha, v));
  return v.ok ? 0 : 1;
}

function cmdPlan(args: string[]): number {
  const sha = revOf(args);
  const probes = probesAt(sha);
  const { w, lanes } = release(sha);
  const n = need([...w.hotfixes, ...w.playerFacing], lanePaths(here), probes, lanes, rolloutCoveredAt(sha));
  const keys = LANES.map((l) => `${l} ${laneKey(sha, [l], here).slice(0, 12)}`).join(", ");
  console.log(`release at ${sha.slice(0, 10)}: ${w.playerFacing.length + w.hotfixes.length} player-facing commit(s), lanes ${lanes.join(", ") || "none"}; proof keys ${keys}`);
  for (const [id, files] of n.probes) {
    const p = probes.find((x) => x.id === id)!;
    const commits = [...new Map(files.map((f) => [f.sha, f.subject])).entries()];
    console.log(`\n${id}${p.run.length ? "" : " (NO RUNNER YET)"}: ${p.what}`);
    console.log(`  proves ${commits.length} commit(s), ${files.length} file(s); e.g.`);
    for (const [s, subj] of commits.slice(0, 5)) console.log(`    ${s.slice(0, 10)} ${subj.slice(0, 100)}`);
  }
  for (const u of n.uncovered.slice(0, 30)) console.log(`UNCOVERED ${u.file} (${u.sha.slice(0, 10)} ${u.subject.slice(0, 70)})`);
  return 0;
}

function cmdShow(args: string[]): number {
  const sha = revOf(args);
  const at = proofsAt(sha, here, main);
  const probes = probesAt(sha);
  let found = 0;
  for (const key of [...new Set(probes.map((p) => at(p).key))]) {
    const p0 = probes.find((p) => at(p).key === key)!;
    const r = at(p0).record;
    if (!r) {
      console.log(`no ${p0.lanes.join("+")} record for ${sha.slice(0, 10)} (key ${key.slice(0, 12)})`);
      continue;
    }
    found++;
    const dir = recordDir(key, main);
    console.log(`${p0.lanes.join("+")} record ${dir} (ran at ${r.sha.slice(0, 10)})`);
    for (const p of r.probes) {
      console.log(`\n${p.ok ? "ok  " : "FAIL"} ${p.id} on ${p.host} at ${p.at} in ${(p.ms / 1000).toFixed(0)} s${p.why ? ` (${p.why})` : ""}`);
      for (const a of p.assertions) console.log(`  ${a.ok ? "held" : "FAILED"}: ${a.what}${a.saw ? `\n      saw: ${a.saw.slice(0, 200)}` : ""}`);
      for (const c of p.captures.slice(0, 12)) console.log(`  capture: ${join(dir, c)}`);
      if (p.captures.length > 12) console.log(`  ... ${p.captures.length - 12} more captures`);
    }
    console.log("");
  }
  return found ? 0 : 1;
}

/** Every test target, in-game and parity/coverage (offbox), off the live game host: exit 1 when one is on it or unset. */
function cmdScore(args: string[]): number {
  const sha = revOf(args);
  const probes = probesAt(sha);
  const s = needsScore(probes);
  console.log(`in-game probe needs at ${sha.slice(0, 10)}:`);
  for (const p of probes) console.log(`  ${needsOf(p).padEnd(4)} ${p.id}`);
  console.log(formatNeedsScore(s));
  return s.ok ? 0 : 1;
}

function cmdHost(): number {
  let code = 0;
  const probes = probesAt(revOf([]));
  const bad = testHostViolations(probes);
  if (bad.length) {
    for (const b of bad) console.log(`FAIL: ${b}`);
    code = 1;
  } else {
    console.log("ok: no separate ARK test host in the release gate (smoke runs on local-pc when room holds, no idle wait; non-smoke probes are code)");
  }
  const offbox = offboxHost();
  if (isLiveHost(offbox)) {
    console.log(`refusing parity and coverage host ${offbox}: it is the live game host (${resolveHost(offbox)})`);
    code = 1;
  } else console.log(`parity and coverage host: ${offbox} (${resolveHost(offbox)}): not the live game host`);
  return code;
}

// ---------- run ----------

/** A checkout that ships what `sha` ships: this one when clean with the same lane trees, else target/ingame-worktree at sha. */
function checkoutFor(sha: string, say: (s: string) => void, own = false): string {
  const dirty = git(["status", "--porcelain", "--untracked-files=no"], here, true);
  if (!own && !dirty && laneKey("HEAD", LANES, here) === laneKey(sha, LANES, here)) return here;
  const wt = join(main, "target", "ingame-worktree");
  if (existsSync(join(wt, ".git"))) {
    git(["reset", "--hard", "-q", sha], wt);
    git(["clean", "-fdq", "-e", "target/", "-e", "node_modules"], wt, true);
  } else {
    git(["worktree", "prune"], main, true);
    say(`creating ${wt} at ${sha.slice(0, 10)}`);
    git(["worktree", "add", "--detach", "-q", wt, sha], main);
  }
  return wt;
}

/** Files under `dir` changed after `since` (ms), relative to `dir`. */
function newFiles(dir: string, since: number): string[] {
  if (!existsSync(dir)) return [];
  const out: string[] = [];
  const walk = (d: string) => {
    for (const e of readdirSync(d, { withFileTypes: true })) {
      const p = join(d, e.name);
      if (e.isDirectory()) walk(p);
      else if (statSync(p).mtimeMs >= since) out.push(relative(dir, p));
    }
  };
  walk(dir);
  return out;
}

const TEXT = /\.(log|txt|json|jsonl|csv|out)$/i;

/** Each expectation's matching lines (at least `min`) and each rejection's absence, over the run log and text captures. */
export function assertAll(expect: Probe["expect"], texts: string[], exitCode: number | null, reject: Probe["expect"] = [], same: NonNullable<Probe["same"]> = []): Assertion[] {
  const lines = texts.flatMap((t) => t.split(/\r?\n/));
  const reOf = (e: Probe["expect"][number]) => new RegExp(e.re.replace(/^\(\?i\)/, ""), e.re.startsWith("(?i)") ? "i" : "");
  return [
    { what: "the probe's command exited 0", ok: exitCode === 0, saw: `exit ${exitCode}` },
    ...expect.map((e) => {
      const re = reOf(e);
      const hits = lines.filter((l) => re.test(l));
      const min = e.min ?? 1;
      return { what: e.what, ok: hits.length >= min, ...(hits.length ? { saw: `${min > 1 ? `${hits.length} lines, first: ` : ""}${hits[0]!.trim().slice(0, 300)}` } : {}) };
    }),
    ...reject.map((e) => {
      const re = reOf(e);
      const bad = lines.find((l) => re.test(l));
      return { what: e.what, ok: bad === undefined, saw: bad ? `seen: ${bad.trim().slice(0, 300)}` : "none seen" };
    }),
    ...same.map((e) => {
      const first = (src: string) => {
        const re = new RegExp(src);
        for (const l of lines) {
          const m = re.exec(l);
          if (m?.[1]) return m[1];
        }
        return null;
      };
      const [a, b] = [first(e.a), first(e.b)];
      return { what: e.what, ok: a !== null && a === b, saw: `${a ?? "(no line)"} = ${b ?? "(no line)"}` };
    }),
  ];
}

async function runProbe(p: Probe, sha: string, host: string, wt: string, say: (s: string) => void): Promise<boolean> {
  const key = laneKey(sha, p.lanes, here);
  const dir = join(recordDir(key, main), p.id);
  rmSync(dir, { recursive: true, force: true });
  mkdirSync(dir, { recursive: true });
  const testmap = `ig-${p.id}`.slice(0, 24);
  const argv = p.run.map((a) => (a === "{testmap}" ? testmap : a.startsWith("tools/ingame/") ? join(wt, a) : a));
  const t0 = Date.now();
  say(`[${p.id}] on ${host}: openark ${p.run.map((a) => (a === "{testmap}" ? testmap : a)).join(" ")}`);
  const log = createWriteStream(join(dir, "run.log"));
  const child = spawn(process.execPath, [join(wt, "tools", "openark.ts"), ...argv], { cwd: wt, env: { ...process.env, ...(p.env ?? {}) }, stdio: ["ignore", "pipe", "pipe"] });
  let last = "";
  const tee = (s: NodeJS.ReadableStream | null) =>
    s?.on("data", (d: Buffer) => {
      log.write(d);
      const lines = d.toString("utf8").split(/\r?\n/).filter((l) => l.trim());
      if (lines.length) last = lines[lines.length - 1]!;
    });
  tee(child.stdout);
  tee(child.stderr);
  const beat = setInterval(() => say(`[${p.id}] ${Math.round((Date.now() - t0) / 1000)} s: ${last.slice(0, 160)}`), 60_000); // watch-run: ok (a heartbeat for a long probe, not a wait)
  const timeout = setTimeout(() => child.kill(), (p.timeoutMin ?? 30) * 60_000);
  const code = await new Promise<number | null>((done) => child.on("exit", (c) => done(c)));
  clearInterval(beat);
  clearTimeout(timeout);
  await new Promise<void>((done) => log.end(done));
  // The client's run folder (vps client copies it to target/bench/<stamp>-<script>/offpc), other bench output, and the
  // proofs commands keep under target/proof (reload-check).
  const copied: string[] = [];
  for (const sub of ["bench", "proof"]) {
    const from = join(wt, "target", sub);
    for (const f of newFiles(from, t0)) {
      cpSync(join(from, f), join(dir, "captures", sub, f), { recursive: true });
      copied.push(join(sub, f));
    }
  }
  // A UI dump the payload wrote (`ui-dump <name>`: the frame's DrawLists as JSON) becomes a PNG with ARK's own textures.
  const pngs: string[] = [];
  for (const f of copied.filter((f) => /(^|[\\/])ui[\\/][^\\/]+\.json$/.test(f))) {
    const json = join(dir, "captures", f);
    const png = json.replace(/\.json$/, ".png");
    const r = Bun.spawnSync([process.execPath, join(wt, "tools", "openark.ts"), "mod", "ui", "--dump", json, "--out", png], { cwd: wt, stdout: "pipe", stderr: "pipe" });
    if (r.exitCode === 0 && existsSync(png)) pngs.push(relative(dir, png));
    else say(`[${p.id}] could not render ${f}: ${r.stderr.toString().trim().split("\n").pop()}`);
  }
  const captures = ["run.log", ...copied.map((f) => join("captures", f)), ...pngs].map((c) => join(p.id, c).replace(/\\/g, "/"));
  const texts = [readFileSync(join(dir, "run.log"), "utf8"), ...copied.filter((f) => TEXT.test(f)).map((f) => readFileSync(join(dir, "captures", f), "utf8"))];
  const assertions = assertAll(p.expect, texts, code, p.reject, p.same);
  const ok = assertions.every((a) => a.ok);
  const why = ok ? undefined : assertions.filter((a) => !a.ok).map((a) => a.what).join("; ");
  const def = probeDef(p, (f) => readFileSync(join(wt, f), "utf8"));
  writeResult(key, sha, { id: p.id, ok, at: new Date(t0).toISOString(), host, ms: Date.now() - t0, assertions, captures, def, ...(why ? { why } : {}) }, main);
  say(`[${p.id}] ${ok ? "passed" : `FAILED (${why})`} in ${Math.round((Date.now() - t0) / 1000)} s; ${captures.length} capture(s) in ${dir}`);
  return ok;
}

async function cmdRun(args: string[]): Promise<number> {
  const t0 = performance.now();
  const say = (s: string) => console.log(`[${((performance.now() - t0) / 1000).toFixed(0).padStart(5)}s] ${s}`);
  const sha = revOf(args);
  const probes = probesAt(sha);
  const at = proofsAt(sha, here, main);
  const pi = args.indexOf("--probe");
  let ids: string[];
  if (pi >= 0) ids = (args[pi + 1] ?? "").split(",").filter(Boolean);
  else {
    const { w, lanes } = release(sha);
    const n = need([...w.hotfixes, ...w.playerFacing], lanePaths(here), probes, lanes, rolloutCoveredAt(sha));
    const passed = (id: string) => {
      const p = probes.find((x) => x.id === id)!;
      const def = probeDef(p, (f) => git(["show", `${sha}:${f}`], here, true));
      return at(p).record?.probes.some((r) => r.id === id && r.ok && r.def === def) ?? false;
    };
    ids = [...n.probes.keys()].filter((id) => !passed(id));
  }
  const unknown = ids.filter((id) => !probes.some((p) => p.id === id));
  if (unknown.length) throw new Error(`unknown probe(s): ${unknown.join(", ")}`);
  const runnable = ids.map((id) => probes.find((p) => p.id === id)!).filter((p) => p.run.length);
  for (const id of ids.filter((id) => !runnable.some((p) => p.id === id))) say(`[${id}] has no runner yet; the train stays refused until it does`);
  if (!runnable.length) {
    say("nothing to run");
    return cmdVerify([sha]);
  }
  const remote = runnable.filter(usesRemoteTestHost);
  if (remote.length) {
    throw new Error(`refusing remote ARK test host probe(s): ${remote.map((p) => p.id).join(", ")} (ask 75: no separate ARK test host in the gate)`);
  }
  const wt = checkoutFor(sha, say, args.includes("--worktree"));
  say(`proving ${sha.slice(0, 10)} from ${wt}: ${runnable.map((p) => `${p.id} (${p.lanes.join("+")} ${at(p).key.slice(0, 12)})`).join(", ")}`);
  let ok = true;
  for (const p of runnable) {
    const host = needsOf(p) === "code" ? "code" : "local-pc";
    ok = (await runProbe(p, sha, host, wt, say)) && ok;
  }
  const v = ingameVerdict(sha, release(sha).w, release(sha).lanes);
  console.log(formatVerdict(sha, v));
  return ok && v.ok ? 0 : 1;
}

async function main_(args: string[]): Promise<number> {
  const sub = args[0];
  const rest = args.slice(1);
  switch (sub) {
    case "verify":
      return cmdVerify(rest);
    case "plan":
      return cmdPlan(rest);
    case "show":
      return cmdShow(rest);
    case "host":
      return cmdHost();
    case "score":
      return cmdScore(rest);
    case "run":
      return cmdRun(rest);
    case "code":
      return (await import("./code-step.ts")).codeStep(rest);
    case "pc-smoke":
      return (await import("./pc-smoke.ts")).pcSmokeStep(rest);
    case "sim":
      return (await import("./sim-step.ts")).simStep(rest);
    case "panel":
      return (await import("./panel-step.ts")).panelStep(rest);
    case "server":
      return (await import("./server-step.ts")).serverStep(rest);
    case "installer-join":
      return (await import("./installer-join.ts")).installerJoinStep(rest);
    case "update-button":
      return (await import("./update-button.ts")).updateButtonStep(rest);
    default:
      console.log(readFileSync(import.meta.path, "utf8").split("\n").slice(1, 11).map((l) => l.replace(/^\/\/ ?/, "")).join("\n"));
      return sub && sub !== "help" && sub !== "--help" ? 2 : 0;
  }
}

if (import.meta.main) {
  try {
    process.exit(await main_(process.argv.slice(2)));
  } catch (e) {
    console.error(String((e as Error).message ?? e));
    process.exit(1);
  }
}
