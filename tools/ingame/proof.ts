#!/usr/bin/env bun
// The in-game proof `openark train` requires (Jon, Dec 21 19:35Z: "we should be able to find a way to be able to try
// everything a hundred percent without anyone needing a launcher, even a server being up"). Every player-facing file in
// a release is proven by the probes in probes.json whose `covers` path matches it most specifically; each probe runs the
// real ARK client or server code on the test host (never Jon's game, never a live map) and records an assertion plus a
// capture (a screenshot or a state dump). `train` refuses a sha until every probe its release needs passed at that tree.
//
//   openark ingame verify [<rev>]          exit 0 when <rev> (default origin/main) carries the proof its release needs
//   openark ingame plan [<rev>]            which probes the release needs, and why (the commits and files per probe)
//   openark ingame run [<rev>] [--probe <id>[,<id>]]   run the needed probes (or the named ones) on the test host and record them
//   openark ingame show [<rev>]            the recorded probes for <rev>'s tree: assertions and capture paths
//   openark ingame host                    the test host the probes run on, and why it is not the live game host
//
// A probe's result is keyed by the tree of its own lanes' paths (laneKey), not the commit: a tools-only landing keeps every
// proof, and a payload landing re-proves the client probes but keeps the server and panel ones. What the probe runs and
// asserts (its script included) is its `def`; a changed def makes the result stale. Records live in the canonical
// checkout's target/ingame/<key>/ (proof.json for the probes sharing those lanes, one folder of captures per probe). The test host comes from ~/.openark/hosts.json `ingame` (else `offbox`), so moving the
// harness to the next box is a config change; the live game host is refused by name and by address.
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { basename, dirname, join, resolve } from "node:path";
import { cachedSshHostname, isLiveHost } from "../../ark-render/tools/lib/env.ts";
import { type Lane, LANES, lanePaths, under } from "../ship-inputs.ts";

export const PROBES_FILE = "tools/ingame/probes.json";
/** Files a probe's run names (its client script) live here; their content is part of the probe's definition. */
export const PROBE_FILES = "tools/ingame/";

export interface Expect {
  what: string;
  re: string;
  /** At least this many lines must match (default 1). */
  min?: number;
}
export interface Probe {
  id: string;
  what: string;
  /** The lanes whose files this probe proves: a server lane file is proven only by a server probe, and so on. */
  lanes: Lane[];
  covers: string[];
  /** openark argv run from a checkout at the proven sha with ARK_SSH_HOST=<test host>; empty: no runner yet. */
  run: string[];
  expect: Expect[];
  /** Lines that must NOT appear (a hook that failed to attach, a symbol missing); the first one seen fails the probe. */
  reject?: Expect[];
  /** Two lines whose first capture group must be equal (the hash a build printed and the hash the run loaded). */
  same?: { what: string; a: string; b: string }[];
  timeoutMin?: number;
  /** Extra env for the run (e.g. the Wine client's phase budgets, WINCLIENT_BOOT_BUDGET_S). */
  env?: Record<string, string>;
  /** Needed by every release that ships one of its lanes, whatever files changed (a cold boot players always do). */
  always?: boolean;
  /** The retired PC accept-rig scenarios (accept.json ids) this probe proves instead. */
  replaces?: string[];
}
export interface Assertion {
  what: string;
  ok: boolean;
  /** The output line that matched, as evidence. */
  saw?: string;
}
export interface ProbeResult {
  id: string;
  ok: boolean;
  at: string;
  host: string;
  ms: number;
  assertions: Assertion[];
  /** Capture files relative to the record folder (target/ingame/<key>/). */
  captures: string[];
  why?: string;
  /** probeDef() of the probe that ran: a probe or script changed since makes this result stale. */
  def?: string;
}
export interface ProofRecord {
  version: 1;
  key: string;
  /** The sha the probes ran at (any sha with the same key carries the proof). */
  sha: string;
  probes: ProbeResult[];
}

export function loadProbes(text: string): Probe[] {
  const m = JSON.parse(text) as { probes: Probe[] };
  const ids = new Set<string>();
  for (const p of m.probes) {
    if (ids.has(p.id)) throw new Error(`probes.json: duplicate probe id ${p.id}`);
    ids.add(p.id);
    if (!p.covers.length) throw new Error(`probes.json: ${p.id} covers nothing`);
    if (!p.lanes?.length || p.lanes.some((l) => !LANES.includes(l))) throw new Error(`probes.json: ${p.id} needs lanes from ${LANES.join(", ")}`);
    if (p.run.length && !p.expect.length) throw new Error(`probes.json: ${p.id} runs with no assertion`);
  }
  return m.probes;
}

/**
 * The hash of what a probe runs and asserts: its run, env and expect, and the content of every tools/ingame/ file its run
 * names (`read` returns it at the proven sha). Covers and wording are not in it: they change what a release needs, not
 * what a past run proved.
 */
export function probeDef(p: Probe, read: (path: string) => string): string {
  const h = createHash("sha256").update(JSON.stringify({ run: p.run, env: p.env ?? {}, expect: p.expect, ...(p.reject?.length ? { reject: p.reject } : {}), ...(p.same?.length ? { same: p.same } : {}) }));
  for (const a of p.run.filter((a) => a.startsWith(PROBE_FILES))) h.update(`\0${a}\0${read(a)}`);
  return h.digest("hex");
}

/** The probes of `lane` (any lane when omitted) that prove `file`: the ones whose covers path matching it is the longest. */
export function probesFor(file: string, probes: Probe[], lane?: Lane): string[] {
  let best = -1;
  let ids: string[] = [];
  for (const p of probes) {
    if (lane && !p.lanes.includes(lane)) continue;
    for (const c of p.covers) {
      if (!under(file, c)) continue;
      if (c.length > best) {
        best = c.length;
        ids = [p.id];
      } else if (c.length === best && !ids.includes(p.id)) ids.push(p.id);
    }
  }
  return ids;
}

export interface ReleaseCommit {
  sha: string;
  subject: string;
  files: string[];
  lanes: Lane[];
}

export interface Need {
  /** probe id -> the release commits and files it proves. */
  probes: Map<string, { sha: string; subject: string; file: string }[]>;
  /** Player-facing files no probe covers. */
  uncovered: { sha: string; subject: string; file: string }[];
}

export function loadRolloutCovered(text: string): Partial<Record<Lane, string[]>> {
  const m = JSON.parse(text) as { rolloutCovered?: Partial<Record<Lane, string[]>> };
  return m.rolloutCovered ?? {};
}

/** What a release of `commits` needs proven: each shipped file, per lane it ships in, maps to that lane's most specific probes. */
export function need(
  commits: ReleaseCommit[],
  paths: Record<Lane, string[]>,
  probes: Probe[],
  lanes: Lane[] = LANES,
  rolloutCovered: Partial<Record<Lane, string[]>> = {},
): Need {
  const out: Need = { probes: new Map(), uncovered: [] };
  for (const p of probes.filter((p) => p.always)) {
    const shipped = p.lanes.filter((l) => lanes.includes(l) && commits.some((c) => c.lanes.includes(l)));
    if (shipped.length) out.probes.set(p.id, [{ sha: "(every release)", subject: `every ${shipped.join(", ")} release`, file: `(every ${shipped.join(", ")} release)` }]);
  }
  for (const c of commits) {
    for (const file of c.files) {
      for (const lane of lanes.filter((l) => c.lanes.includes(l) && paths[l].some((p) => under(file, p)))) {
        const ids = probesFor(file, probes, lane);
        const byRollout = rolloutCovered[lane]?.some((p) => under(file, p)) ?? false;
        if (!ids.length && !byRollout) out.uncovered.push({ sha: c.sha, subject: c.subject, file: `${file} (${lane})` });
        for (const id of ids) {
          if (!out.probes.has(id)) out.probes.set(id, []);
          if (!out.probes.get(id)!.some((f) => f.sha === c.sha && f.file === file)) out.probes.get(id)!.push({ sha: c.sha, subject: c.subject, file });
        }
      }
    }
  }
  return out;
}

// ---------- what a probe needs (Jon, Dec 21 22:08Z: "Every single thing that we test in ARK should be able to be done
// through some type of code, physics, or simulations") ----------

/**
 * What a probe needs to run: ARK's real game or server program (`game`: the Wine client, a testmap server), the test
 * host without ARK (`host`: Wine or the host's tools only), or nothing but code (`code`: any door runner, seconds).
 */
export type Needs = "game" | "host" | "code";

/** Runs that start ShooterGame.exe (under Wine or in an isolated room-gated PC slot) or ShooterGameServer. */
const GAME_RUNS = [["vps", "client"], ["ingame", "sim"], ["ingame", "server"], ["ingame", "installer-join"], ["ingame", "pc-smoke"]];
/** Runs on the test host that start no ARK program. */
const HOST_RUNS = [["ingame", "panel"], ["ingame", "update-button"]];
/** Runs that are code only: offline mod checks/renders, Rust tests, recorded replays, and local panel checks. */
const CODE_RUNS = [["mod", "check"], ["mod", "ui"], ["rust-loop", "check"], ["ingame", "code"]];
/** Runs that point at a separate remote ARK test host (disallowed by ask 75). */
const REMOTE_TEST_HOST_RUNS = [["vps", "client"], ["ingame", "sim"], ["ingame", "server"], ["ingame", "installer-join"], ["ingame", "panel"], ["ingame", "update-button"]];

/** A run no list names counts as `game`, so a new runner is never scored as code by omission. */
export function needsOf(p: Probe): Needs {
  const starts = (runs: string[][]) => runs.some((r) => r.every((w, i) => p.run[i] === w));
  if (starts(CODE_RUNS)) return "code";
  if (starts(HOST_RUNS)) return "host";
  return "game";
}

/** True when a probe's argv targets a separate ARK test host instead of code or Jon's PC smoke. */
export function usesRemoteTestHost(p: Probe): boolean {
  return REMOTE_TEST_HOST_RUNS.some((r) => r.every((w, i) => p.run[i] === w));
}

/**
 * Checks Jon's ask 75 rule: no release probe, `openark ingame` target, or hosts.json `ingame` role may point at a
 * separate ARK test host.
 */
export function testHostViolations(probes: Probe[], hostsFile = join(homedir(), ".openark", "hosts.json")): string[] {
  const bad: string[] = [];
  for (const p of probes) {
    if (usesRemoteTestHost(p)) bad.push(`probe ${p.id} still targets a separate ARK test host (${p.run.join(" ")})`);
  }
  try {
    const h = JSON.parse(readFileSync(hostsFile, "utf8")) as Record<string, unknown>;
    if (typeof h.ingame === "string" && h.ingame.trim()) {
      bad.push(`${hostsFile} still sets "ingame": "${h.ingame.trim()}" (remove the ARK test host role)`);
    }
  } catch {}
  return bad;
}

/**
 * The real-binary smoke that stays (ask 75 + Jon's Dec 21 lighter gate + 00:57Z room-based rule): only `client-join`
 * runs once per release candidate in an isolated slot on Jon's PC whenever measured CPU/RAM/GPU room holds (no idle
 * waiting; hidden desktop, muted, Goldberg identity, aborting only if RAM/VRAM drops below the safety floor).
 * `server-reload` is dropped because the release's own canary hot-swap covers it (one empty map first, logged,
 * auto-rollback if wrong, then the rest). Every other probe is code.
 */
export const SMOKE_PROBES = ["client-join"];

export interface NeedsScore {
  total: number;
  game: string[];
  host: string[];
  code: string[];
  /** Probes outside the smoke that still need ARK's real programs or the test host. */
  toMove: string[];
  /** Ask 75 violations: probes or hosts.json `ingame` still pointing at a separate ARK test host. */
  testHostIssues: string[];
  ok: boolean;
}

export function needsScore(probes: Probe[], hostsFile = join(homedir(), ".openark", "hosts.json")): NeedsScore {
  const by = (n: Needs) => probes.filter((p) => needsOf(p) === n).map((p) => p.id);
  const toMove = probes.filter((p) => needsOf(p) !== "code" && !SMOKE_PROBES.includes(p.id)).map((p) => p.id);
  const testHostIssues = testHostViolations(probes, hostsFile);
  return { total: probes.length, game: by("game"), host: by("host"), code: by("code"), toMove, testHostIssues, ok: toMove.length === 0 && testHostIssues.length === 0 };
}

export function formatNeedsScore(s: NeedsScore): string {
  const remoteCount = s.game.filter((id) => !SMOKE_PROBES.includes(id)).length + s.host.length;
  return [
    `real ARK programs: ${s.game.length}/${s.total} release-gate probes need the real game or server (target: only the ${SMOKE_PROBES.length} smoke probe${SMOKE_PROBES.length === 1 ? "" : "s"}, ${SMOKE_PROBES.join(", ")})`,
    `test host: ${remoteCount}/${s.total} outside the PC smoke; code only: ${s.code.length}/${s.total}`,
    ...(s.toMove.length ? [`to move to code or simulation (${s.toMove.length}): ${s.toMove.join(", ")}`] : ["every non-smoke probe is code: ok"]),
    ...(s.testHostIssues.length ? s.testHostIssues.map((x) => `TEST HOST VIOLATION: ${x}`) : ["no separate ARK test host in the gate: ok"]),
  ].join("\n");
}

export interface Verdict {
  ok: boolean;
  /** One line per refusal reason (empty when ok). */
  refusals: string[];
  /** One line per needed probe: id, passed or not, what proves it. */
  lines: string[];
}

/** Where a probe's result lives: the key of its lanes' tree, the record at that key, and whether a capture exists there. */
export interface ProofAt {
  key: string;
  record: ProofRecord | null;
  exists: (rel: string) => boolean;
}

/** Whether the records `at(probe)` finds prove the release `n` needs. */
export function verdict(n: Need, probes: Probe[], at: (p: Probe) => ProofAt, liveHosts: string[], defs: Map<string, string> = new Map()): Verdict {
  const refusals: string[] = [];
  const lines: string[] = [];
  for (const u of n.uncovered.slice(0, 20)) refusals.push(`no probe covers ${u.file} (${u.sha.slice(0, 10)} ${u.subject.slice(0, 70)})`);
  if (n.uncovered.length > 20) refusals.push(`... and ${n.uncovered.length - 20} more uncovered file(s)`);
  if (!n.probes.size && !n.uncovered.length) return { ok: true, refusals, lines: ["nothing player-facing to prove"] };
  for (const [id, files] of n.probes) {
    const probe = probes.find((p) => p.id === id)!;
    const commits = new Set(files.map((f) => f.sha)).size;
    const { key, record, exists } = at(probe);
    const r = record?.probes.find((p) => p.id === id);
    let state: string;
    if (!probe.run.length) state = "NO RUNNER (this probe cannot run yet)";
    else if (!r) state = `not run at this ${probe.lanes.join("+")} tree (key ${key.slice(0, 12)}): \`openark ingame run\` proves it on the test host`;
    else if (liveHosts.includes(r.host)) state = `REFUSED: ran on the live game host ${r.host}`;
    else if (defs.has(id) && r.def !== defs.get(id)) state = "STALE: the probe or its script changed since it ran";
    else if (!r.ok) state = `FAILED${r.why ? `: ${r.why}` : ""}`;
    else if (!r.assertions.length || r.assertions.some((a) => !a.ok)) state = "FAILED: an assertion did not hold";
    else if (!r.captures.length || r.captures.some((c) => !exists(c))) state = "FAILED: a capture is missing";
    else state = "passed";
    lines.push(`  ${state === "passed" ? "ok  " : "MISS"} ${id.padEnd(19)} ${state === "passed" ? "passed" : state.split(":")[0]}; proves ${commits} commit(s), ${files.length} file(s)${r?.at ? `; ran ${r.at} on ${r.host}` : ""}`);
    if (state !== "passed") refusals.push(`probe ${id}: ${state} (${probe.what})`);
  }
  return { ok: refusals.length === 0, refusals, lines };
}

export function formatVerdict(sha: string, v: Verdict): string {
  const head = v.ok ? `in-game proof: ok for ${sha.slice(0, 10)}` : `in-game proof: REFUSED for ${sha.slice(0, 10)}`;
  return [head, ...v.lines, ...v.refusals.map((r) => `  refused: ${r}`)].join("\n");
}

// ---------- git, records, hosts ----------

const callerRoot = resolve(import.meta.dir, "../..");

function gitIn(cwd: string, args: string[], ok = false): string {
  const p = spawnSync("git", args, { cwd, encoding: "utf8", maxBuffer: 1 << 28 });
  if (p.status !== 0) {
    if (ok) return "";
    throw new Error(`git ${args.join(" ")} failed (${p.status}): ${String(p.stderr).trim()}`);
  }
  return String(p.stdout).trim();
}

/** The primary checkout (holds target/ingame and target/train.jsonl for every worktree). */
export function mainRoot(cwd = callerRoot): string {
  const common = gitIn(cwd, ["rev-parse", "--path-format=absolute", "--git-common-dir"], true);
  if (common && basename(common) === ".git") return dirname(common);
  return cwd;
}

/** The key of `lanes`' tree: sha256 over the lane names and `lsTree` of the union of their paths (what those lanes ship). */
export function laneKeyOf(lanes: Lane[], paths: Record<Lane, string[]>, lsTree: (paths: string[]) => string): string {
  const ls = [...new Set(lanes.flatMap((l) => paths[l]))].sort();
  return createHash("sha256").update(`${[...lanes].sort().join("+")}\0${lsTree(ls)}`).digest("hex");
}

/** The key a probe of `lanes` records its result under at `sha`: the tree of those lanes' paths, nothing else. */
export function laneKey(sha: string, lanes: Lane[], cwd = callerRoot): string {
  return laneKeyOf(lanes, lanePaths(cwd), (ps) => gitIn(cwd, ["ls-tree", "-r", sha, "--", ...ps]));
}

/** The lookup `verdict` takes at `sha`: each probe's record by its lanes' key, read once per key. */
export function proofsAt(sha: string, cwd = callerRoot, root = mainRoot(cwd)): (p: Probe) => ProofAt {
  const seen = new Map<string, ProofAt>();
  return (p) => {
    const lanes = [...p.lanes].sort().join("+");
    if (!seen.has(lanes)) {
      const key = laneKey(sha, p.lanes, cwd);
      seen.set(lanes, { key, record: readRecord(key, root), exists: fileExists(recordDir(key, root)) });
    }
    return seen.get(lanes)!;
  };
}

export const recordDir = (key: string, root = mainRoot()) => join(root, "target", "ingame", key);

export function readRecord(key: string, root = mainRoot()): ProofRecord | null {
  const f = join(recordDir(key, root), "proof.json");
  if (!existsSync(f)) return null;
  try {
    const r = JSON.parse(readFileSync(f, "utf8")) as ProofRecord;
    return r.version === 1 && r.key === key ? r : null;
  } catch {
    return null;
  }
}

/** Merges `result` into the key's record (a probe run again replaces its older result). */
export function writeResult(key: string, sha: string, result: ProbeResult, root = mainRoot()): ProofRecord {
  const dir = recordDir(key, root);
  mkdirSync(dir, { recursive: true });
  const r = readRecord(key, root) ?? { version: 1 as const, key, sha, probes: [] };
  r.sha = sha;
  r.probes = [...r.probes.filter((p) => p.id !== result.id), result];
  writeFileSync(join(dir, "proof.json"), JSON.stringify(r, null, 2) + "\n");
  return r;
}

/** `ssh -G <alias>`'s resolved hostname, or the alias when ssh cannot say. */
export function resolveHost(alias: string): string {
  const p = spawnSync("ssh", ["-G", alias], { encoding: "utf8" });
  return String(p.stdout).match(/^hostname (\S+)/m)?.[1] ?? alias;
}

/** The live game host: the alias every vps verb defaults to, by name and by address. */
export function liveHosts(): string[] {
  const names = ["ark", "vps"];
  return [...new Set([...names, ...names.map(resolveHost)])];
}

/** The test host: `ingame` in ~/.openark/hosts.json, else `offbox` there, else ARK_INGAME_HOST. */
export function testHost(env = process.env, file = join(homedir(), ".openark", "hosts.json")): string {
  if (env.ARK_INGAME_HOST?.trim()) return env.ARK_INGAME_HOST.trim();
  try {
    const h = JSON.parse(readFileSync(file, "utf8")) as Record<string, unknown>;
    for (const k of ["ingame", "offbox"]) if (typeof h[k] === "string" && (h[k] as string).trim()) return (h[k] as string).trim();
  } catch {}
  throw new Error(`no in-game test host: set "ingame" (or "offbox") in ${file}`);
}

/** The test host, refused when it is (or resolves to) the live game host: its aliases, public names or address. */
export function safeTestHost(env = process.env, file = join(homedir(), ".openark", "hosts.json"), resolveH: (h: string) => string = cachedSshHostname): string {
  const host = testHost(env, file);
  if (isLiveHost(host, resolveH)) throw new Error(`refusing in-game test host ${host}: it is the live game host (${resolveH(host)})`);
  return host;
}

export const fileExists = (dir: string) => (rel: string) => {
  try {
    return statSync(join(dir, rel)).size > 0;
  } catch {
    return false;
  }
};
