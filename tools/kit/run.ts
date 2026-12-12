// run.ts — durable-command kit: live timed steps, loud exec errors, pre/postconditions, no exit 0 without verify(), crash cleanup, event waits.
// Canonical copy: ~/4thwall/tools/cli-kit/run.ts. `new-tool` vendors it into a repo as lib/run.ts. Zero dependencies; Bun only.
// Rescued from asa-render/lib/run.ts into tools/kit/run.ts (E1.1) so ASE tools and CI
// no longer depend on asa-render/. Issue auto-logging is best-effort: it tries the
// optional ../../asa-render/tools/issues.ts recordIssue when present, and silently
// no-ops when asa-render/ is gone (Wave 2 deletes it).
import { AsyncLocalStorage } from "node:async_hooks";
import { appendFileSync, existsSync, mkdirSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import path from "node:path";

export type IssueKind = "exec-fail" | "check-fail" | "crash" | "game-error" | "ui-not-shown" | "ui-overflow" | "ui-truncated" | "ui-console-error";
type RecordIssueFn = (input: { kind: IssueKind; where: string; how: string; why: string }) => unknown;
let cachedRecordIssue: RecordIssueFn | null | undefined;
async function loadRecordIssue(): Promise<RecordIssueFn | null> {
  if (cachedRecordIssue !== undefined) return cachedRecordIssue;
  try {
    const mod = (await import("../../asa-render/tools/issues.ts")) as { recordIssue?: RecordIssueFn };
    cachedRecordIssue = typeof mod.recordIssue === "function" ? mod.recordIssue : null;
  } catch {
    cachedRecordIssue = null;
  }
  return cachedRecordIssue;
}

const T0 = performance.now();
const stamp = () => {
  const s = (performance.now() - T0) / 1000;
  return `[${String(Math.floor(s / 60)).padStart(2, "0")}:${(s % 60).toFixed(1).padStart(4, "0")}]`;
};
const log = (line: string) => process.stderr.write(`${stamp()} ${line}\n`);
const steps: { name: string; s: number; ok: boolean }[] = [];
const cleanups: (() => void | Promise<void>)[] = [];
const loggedErrors = new WeakSet<object>();
let verified = 0;
let runDir = "";
let currentRun = "";
// Per-async-context step name, so steps run side by side (Promise.all) each label their own failures.
const stepCtx = new AsyncLocalStorage<string>();
const stepName = () => stepCtx.getStore() ?? "";

function scriptLabel(): string {
  if (currentRun) return currentRun;
  const entry = process.argv[1];
  if (!entry) return "run";
  const rel = path.relative(process.cwd(), entry).replace(/\\/g, "/");
  return rel.startsWith("..") ? path.basename(entry) : rel;
}

function defaultHow(): string {
  const entry = process.argv[1];
  const args = process.argv.slice(2).join(" ");
  if (!entry) return currentRun ? `bun tools/${currentRun}.ts` : "bun <script>";
  const rel = path.relative(process.cwd(), entry).replace(/\\/g, "/");
  const target = rel.startsWith("..") ? entry : rel;
  return `bun ${target}${args ? ` ${args}` : ""}`;
}

function summarizeWhy(msg: string): string {
  const lines = msg
    .split(/\r?\n/)
    .map((l) => l.trim())
    .filter(Boolean);
  return (lines.slice(0, 3).join(" | ") || msg).slice(0, 320);
}

function autoLogIssue(kind: IssueKind, where: string, how: string, why: string): void {
  if (process.env.OPENARK_NO_ISSUE_LOG === "1" || process.env.ASA_NO_ISSUE_LOG === "1") return;
  try {
    // Best-effort sync path: use the cached loader if it resolved, else kick off
    // the async load without blocking the failure path. Never masks the real error.
    if (cachedRecordIssue) cachedRecordIssue({ kind, where, how, why });
    else void loadRecordIssue().then((fn) => fn?.({ kind, where, how, why })).catch(() => {});
  } catch {
    // Never let issue logging mask or alter the real failure.
  }
}

function isIssueLogged(e: unknown): boolean {
  if (e instanceof Failure && e.issueLogged) return true;
  if (typeof e === "object" && e !== null && loggedErrors.has(e)) return true;
  return false;
}

function markIssueLogged(e: unknown): void {
  if (e instanceof Failure) e.issueLogged = true;
  if (typeof e === "object" && e !== null) loggedErrors.add(e);
}

/** A failure the kit already explains; `code` becomes the exit code (1 step, 2 precondition, 3 postcondition). */
export class Failure extends Error {
  logged = false;
  issueLogged = false;
  constructor(msg: string, public code = 1) {
    super(msg);
  }
}
/** Thrown by exec()/waitFor() when their `signal` aborted (a deadline passed or the caller gave up); never auto-logged as an issue. */
export class Aborted extends Failure {
  constructor(msg: string) {
    super(msg, 1);
    this.issueLogged = true;
  }
}
const message = (e: unknown) => (e instanceof Error ? e.message : String(e));
const shout = (e: unknown, line: string) => {
  if (!(e instanceof Failure && e.logged)) log(line);
  if (e instanceof Failure) e.logged = true;
};

/** A named phase: prints start, then ok/FAIL with elapsed time, and records it for the summary. Never silent. */
export async function step<T>(name: string, fn: () => T | Promise<T>): Promise<T> {
  const t = performance.now();
  log(`-> ${name}`);
  try {
    const v = await stepCtx.run(name, fn);
    const s = (performance.now() - t) / 1000;
    steps.push({ name, s, ok: true });
    log(`ok ${name} (${s.toFixed(1)}s)`);
    return v;
  } catch (e) {
    const s = (performance.now() - t) / 1000;
    steps.push({ name, s, ok: false });
    shout(e, `FAIL ${name} (${s.toFixed(1)}s): ${message(e)}`);
    if (!isIssueLogged(e)) {
      const isCheck = e instanceof Failure && (e.code === 2 || e.code === 3);
      autoLogIssue(
        isCheck ? "check-fail" : "exec-fail",
        `${scriptLabel()} :: ${name}`,
        defaultHow(),
        summarizeWhy(message(e)),
      );
      markIssueLogged(e);
    }
    throw e;
  }
}

/** Runs independent steps side by side and waits for every one (no fail-fast, so each prints its own ok/FAIL and time);
 *  then throws the first failure. Use for checks that share no files, ports or build locks. */
export async function parallel(tasks: Record<string, () => unknown>): Promise<void> {
  const results = await Promise.allSettled(Object.entries(tasks).map(([name, fn]) => step(name, fn)));
  const failed = results.find((r): r is PromiseRejectedResult => r.status === "rejected");
  if (failed) throw failed.reason;
}

export type ExecResult = { code: number; out: string; ms: number };
/** Runs a program from argv (no shell, so no quoting bugs). Streams output live unless `quiet`; on a bad exit throws
 *  with the command, cwd, exit code, elapsed time and the last 40 lines, so `2>/dev/null`, `| tail` and `|| true` have nothing to add. */
export async function exec(
  argv: string[],
  o: { cwd?: string; env?: Record<string, string>; quiet?: boolean; ok?: number[]; signal?: AbortSignal; _noIssueLog?: boolean } = {},
): Promise<ExecResult> {
  const t = performance.now();
  const cwd = o.cwd ?? process.cwd();
  if (o.signal?.aborted) throw new Aborted(`aborted before start: ${argv.join(" ")}`);
  const p = Bun.spawn(argv, { cwd, env: { ...process.env, ...o.env }, stdout: "pipe", stderr: "pipe" });
  const kill = () => {
    try {
      p.kill();
    } catch {}
  };
  cleanups.push(kill);
  o.signal?.addEventListener("abort", kill, { once: true });
  let out = "";
  const pump = async (s: ReadableStream<Uint8Array>, sink: NodeJS.WriteStream) => {
    const dec = new TextDecoder();
    for await (const c of s) {
      const txt = dec.decode(c, { stream: true });
      out = (out + txt).slice(-256_000);
      if (!o.quiet) sink.write(txt);
    }
  };
  await Promise.all([pump(p.stdout, process.stdout), pump(p.stderr, process.stderr)]);
  const code = await p.exited;
  const ms = performance.now() - t;
  cleanups.splice(cleanups.indexOf(kill), 1);
  o.signal?.removeEventListener("abort", kill);
  if (o.signal?.aborted) throw new Aborted(`aborted after ${(ms / 1000).toFixed(1)}s: ${argv.join(" ")}`);
  if (!(o.ok ?? [0]).includes(code)) {
    const tail = out.trimEnd().split("\n").slice(-40).join("\n");
    const f = new Failure(`exit ${code} after ${(ms / 1000).toFixed(1)}s\n  cmd: ${argv.join(" ")}\n  cwd: ${cwd}\n  --- last 40 lines ---\n${tail}`);
    if (!o._noIssueLog) {
      const lastLines = tail
        .split(/\r?\n/)
        .map((l) => l.trim())
        .filter(Boolean)
        .slice(-2)
        .join(" | ");
      autoLogIssue(
        "exec-fail",
        `${scriptLabel()}${stepName() ? ` :: ${stepName()}` : ""} @ ${path.basename(argv[0])}`,
        `${argv.join(" ")} (exit ${code})`,
        (`exit ${code}${lastLines ? `: ${lastLines}` : ""}`).slice(0, 320),
      );
      f.issueLogged = true;
    }
    throw f;
  }
  return { code, out, ms };
}

async function check(kind: string, what: string, fn: () => unknown, code: number) {
  let r: unknown;
  try {
    r = await fn();
  } catch (e) {
    r = message(e);
  }
  if (r === true) {
    log(`${kind} ${what}`);
    return;
  }
  const f = new Failure(`${kind} failed: ${what}${typeof r === "string" ? ` (${r})` : ""}`, code);
  shout(f, `FAIL ${f.message}`);
  autoLogIssue(
    "check-fail",
    `${scriptLabel()}${stepName() ? ` :: ${stepName()}` : ""} (${kind})`,
    `${defaultHow()} # ${kind}: ${what}`,
    summarizeWhy(f.message),
  );
  f.issueLogged = true;
  throw f;
}
/** Before acting: the inputs are what you think they are. `fn` returns true, or false / a reason string. Exit 2 on failure. */
export const need = (what: string, fn: () => unknown) => check("pre", what, fn, 2);
/** After acting: the intended state is real. Exit 3 on failure. A command that never verifies cannot exit 0. */
export const verify = async (what: string, fn: () => unknown) => {
  await check("post", what, fn, 3);
  verified++;
};

/** True when `artifact` exists and is newer than every file under `sources` (directories walked; node_modules, .git, target, .runs skipped).
 *  Otherwise the reason, ready for need(): `need("binary is fresh", () => fresh("out/app.exe", "src"))`. */
export function fresh(artifact: string, ...sources: string[]): true | string {
  if (!existsSync(artifact)) return `${artifact} missing`;
  const a = statSync(artifact).mtimeMs;
  const walk = (p: string): string | null => {
    const st = statSync(p);
    if (!st.isDirectory()) return st.mtimeMs > a ? p : null;
    for (const n of readdirSync(p)) {
      if (/^(node_modules|\.git|target|\.runs)$/.test(n)) continue;
      const hit = walk(path.join(p, n));
      if (hit) return hit;
    }
    return null;
  };
  for (const s of sources) {
    if (!existsSync(s)) return `source ${s} missing`;
    const hit = walk(s);
    if (hit) return `${hit} is newer than ${artifact}; rebuild first`;
  }
  return true;
}

/** The watch-run binary itself, never a .cmd shim: Bun and Node refuse regex arguments holding | when they go through cmd.exe. */
export function watchRun(): string {
  const local = path.join(process.env.USERPROFILE ?? process.env.HOME ?? "", "4thwall", "tools", "watch-run", "watch-run.exe");
  return process.env.WATCH_RUN ?? Bun.which("watch-run.exe") ?? (existsSync(local) ? local : null) ?? Bun.which("watch-run") ?? "watch-run";
}

const WHY: Record<number, string> = {
  1: "fail-on matched",
  124: "no progress (stalled)",
  125: "crash dialog / hung window",
  126: "process died before the event",
};
/** Waits on a real event through watch-run (log line, file, pid, port, http, process exit) with its stall, crash-dialog and
 *  death detection. No sleeps. `signal` is the deadline (`AbortSignal.timeout(ms)`): on abort it throws `Aborted`.
 *  Exit codes listed in `ok` return instead of throwing (e.g. `ok: [0, 126]` to treat "process died first" as an answer). */
export async function waitFor(o: {
  log?: string;
  until?: string;
  failOn?: string;
  fromEnd?: boolean;
  file?: string;
  pid?: number;
  /** With `pid`: wait for that process to finish (0 at once if it is not running). */
  exit?: boolean;
  /** Wait for every process whose command line contains this to finish (0 at once if none). */
  proc?: string;
  port?: string | number;
  http?: string;
  stall?: number;
  ok?: number[];
  signal?: AbortSignal;
}): Promise<ExecResult> {
  const a = [watchRun(), "wait"];
  if (o.log) a.push("--log", o.log);
  if (o.until) a.push("--until", o.until);
  if (o.failOn) a.push("--fail-on", o.failOn);
  if (o.fromEnd) a.push("--from-end");
  if (o.file) a.push("--file", o.file);
  if (o.pid) a.push("--pid", String(o.pid));
  if (o.exit) a.push("--exit");
  if (o.proc) a.push("--proc", o.proc);
  if (o.port) a.push("--port", String(o.port));
  if (o.http) a.push("--http", o.http);
  if (o.stall !== undefined) a.push("--stall", String(o.stall));
  try {
    return await exec(a, { quiet: true, _noIssueLog: true, ok: o.ok, signal: o.signal });
  } catch (e) {
    if (e instanceof Aborted) throw e;
    const code = Number(/^exit (\d+)/.exec(message(e))?.[1]);
    const f = new Failure(`${WHY[code] ?? "wait failed"}: ${message(e)}`);
    autoLogIssue(
      code === 125 ? "crash" : "exec-fail",
      `${scriptLabel()}${stepName() ? ` :: ${stepName()}` : ""} @ waitFor`,
      a.join(" "),
      summarizeWhy(f.message),
    );
    f.issueLogged = true;
    throw f;
  }
}

/** Extra teardown; runs on success, failure and Ctrl-C, in reverse order of registration. */
export const onCleanup = (fn: () => void | Promise<void>) => {
  cleanups.push(fn);
};

/** Starts a long-lived child (server, game, job) with its output in `log`, which is emptied first so a line from an earlier run can
 *  never satisfy this run's wait. Killed on exit, and by the next run's sweep if this run is killed. Call inside main(). */
export function spawn(argv: string[], o: { log: string; cwd?: string; env?: Record<string, string> }) {
  if (!runDir) throw new Failure("spawn() needs main(): it records the child so a killed run's leftovers get swept");
  mkdirSync(path.dirname(path.resolve(o.log)), { recursive: true });
  writeFileSync(o.log, "");
  const p = Bun.spawn(argv, { cwd: o.cwd, env: { ...process.env, ...o.env }, stdout: Bun.file(o.log), stderr: Bun.file(o.log) });
  appendFileSync(path.join(runDir, "children"), `${p.pid}\n`);
  log(`started pid ${p.pid}: ${argv.join(" ").slice(0, 120)} (log ${o.log})`);
  cleanups.push(() => {
    try {
      p.kill();
    } catch {}
  });
  return p;
}

const alive = (pid: number) => {
  try {
    process.kill(pid, 0);
    return true;
  } catch {
    return false;
  }
};

/** Entry point. Sweeps what a killed earlier run left in .runs/<name>/ (its tracked children too), runs `body`, runs cleanups,
 *  prints one `summary` line with every step's time, writes .runs/<name>/last.json, and exits 0 only if at least one verify()
 *  passed (pass { report: true } for read-only reporters). Exit codes: 1 step failed, 2 precondition, 3 postcondition, 130 interrupted. */
export async function main(
  name: string,
  body: (args: string[]) => Promise<void>,
  o: { report?: boolean; sweep?: (dir: string) => void } = {},
): Promise<never> {
  currentRun = name;
  const dir = (runDir = path.join(process.cwd(), ".runs", name));
  const pidFile = path.join(dir, "pid");
  const kidsFile = path.join(dir, "children");
  mkdirSync(dir, { recursive: true });
  if (existsSync(pidFile)) {
    const old = Number(readFileSync(pidFile, "utf8"));
    if (old !== process.pid && alive(old)) {
      log(`FAIL another ${name} is running (pid ${old}); stop it or wait for it`);
      process.exit(2);
    }
    log(`sweep: previous run (pid ${old}) died without cleaning up; clearing ${dir}`);
    const kids = existsSync(kidsFile) ? readFileSync(kidsFile, "utf8").split("\n").filter(Boolean).map(Number) : [];
    for (const k of kids) {
      if (!alive(k)) continue;
      try {
        process.kill(k);
        log(`sweep: killed orphaned child ${k}`);
      } catch {}
    }
    o.sweep?.(dir);
    for (const f of readdirSync(dir)) if (f !== "last.json") rmSync(path.join(dir, f), { recursive: true, force: true });
  }
  writeFileSync(pidFile, String(process.pid));
  let code = 0;
  let done = false;
  const finish = async () => {
    if (done) return;
    done = true;
    for (const fn of cleanups.reverse()) {
      try {
        await fn();
      } catch (e) {
        log(`cleanup error: ${message(e)}`);
      }
    }
    rmSync(pidFile, { force: true });
    rmSync(kidsFile, { force: true });
    const total = (performance.now() - T0) / 1000;
    writeFileSync(path.join(dir, "last.json"), JSON.stringify({ name, code, total, steps, at: new Date().toISOString() }));
    log(`summary ${name}: ${code === 0 ? "ok" : `FAILED (exit ${code})`} in ${total.toFixed(1)}s | ${steps.map((s) => `${s.ok ? "" : "!"}${s.name} ${s.s.toFixed(1)}s`).join(" | ")}`);
  };
  for (const sig of ["SIGINT", "SIGTERM"] as const)
    process.on(sig, async () => {
      code = 130;
      await finish();
      process.exit(130);
    });
  try {
    await body(process.argv.slice(2));
    if (!o.report && verified === 0) throw new Failure("no postcondition was verified; a command that changes things must prove the change with verify()", 3);
  } catch (e) {
    code = e instanceof Failure ? e.code : 1;
    shout(e, `FAIL ${e instanceof Failure ? e.message : e instanceof Error ? (e.stack ?? e.message) : String(e)}`);
    if (!isIssueLogged(e)) {
      const isCheck = e instanceof Failure && (e.code === 2 || e.code === 3);
      autoLogIssue(
        isCheck ? "check-fail" : "exec-fail",
        stepName() ? `${name} :: ${stepName()}` : name,
        defaultHow(),
        summarizeWhy(message(e)),
      );
      markIssueLogged(e);
    }
  }
  await finish();
  process.exit(code);
}
