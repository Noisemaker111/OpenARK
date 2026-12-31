// gate/run.ts — runs gate suites as processes and reads their results (counts + per-test times).
import { existsSync, mkdirSync, readdirSync, readFileSync, rmSync, statSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";

export interface Suite {
  /** Short label printed on the result line, e.g. "ts tools/usage.test.ts" or "rust ark-render/ark-stream (lib)". */
  name: string;
  cmd: string[];
  cwd: string;
  env?: Record<string, string>;
  /** Kill the suite after this long; a hung test fails the gate instead of hanging it. */
  timeoutMs: number;
  /** Reads counts and test times from the finished process. Without it, exit code only. */
  parse?: (out: string) => Counts;
  /** A tool may report an expected finding with a nonzero status. Never overrides failed counts or deadlines. */
  expectedExit?: (code: number, output: string) => boolean;
}

export interface TestTime {
  suite: string;
  test: string;
  ms: number;
}

export interface Counts {
  pass: number;
  fail: number;
  skip: number;
  times: { test: string; ms: number }[];
}

export interface SuiteResult {
  name: string;
  ok: boolean;
  ms: number;
  counts?: Counts;
  output: string;
  timedOut: boolean;
  /** Exact cache hit for unchanged inputs; no process was started. */
  cached?: boolean;
}

/** libtest output (`--report-time`): "test a::b ... ok <0.123s>" lines and the "test result:" totals. */
export function parseLibtest(out: string): Counts {
  const c: Counts = { pass: 0, fail: 0, skip: 0, times: [] };
  for (const m of out.matchAll(/^test result: \w+\. (\d+) passed; (\d+) failed; (\d+) ignored/gm)) {
    c.pass += Number(m[1]);
    c.fail += Number(m[2]);
    c.skip += Number(m[3]);
  }
  for (const m of out.matchAll(/^test (\S+) \.\.\. \w+ <([\d.]+)s>/gm)) c.times.push({ test: m[1]!, ms: Number(m[2]) * 1000 });
  return c;
}

const unescapeXml = (s: string) =>
  s.replace(/&lt;/g, "<").replace(/&gt;/g, ">").replace(/&quot;/g, '"').replace(/&apos;/g, "'").replace(/&amp;/g, "&");

/** bun's JUnit report: one <testcase name time> per test; <failure>/<skipped> children mark the rest. */
export function parseBunJunit(xml: string): Counts {
  const c: Counts = { pass: 0, fail: 0, skip: 0, times: [] };
  for (const m of xml.matchAll(/<testcase\b([^>]*?)(\/>|>([\s\S]*?)<\/testcase>)/g)) {
    const attrs = m[1]!;
    const body = m[3] ?? "";
    const name = unescapeXml(/\bname="([^"]*)"/.exec(attrs)?.[1] ?? "?");
    const cls = unescapeXml(/\bclassname="([^"]*)"/.exec(attrs)?.[1] ?? "");
    const ms = Number(/\btime="([\d.]+)"/.exec(attrs)?.[1] ?? 0) * 1000;
    if (/<failure\b|<error\b/.test(body)) c.fail++;
    else if (/<skipped\b/.test(body)) c.skip++;
    else c.pass++;
    c.times.push({ test: cls ? `${cls} > ${name}` : name, ms });
  }
  return c;
}

/**
 * Bun counts a file that fails to load (syntax/import error) as 0 tests; treat "no report" or an
 * unhandled error as a failure so a broken file never reads as green.
 */
export function bunSuiteCounts(junitPath: string, out: string): Counts {
  const c = existsSync(junitPath) ? parseBunJunit(readFileSync(junitPath, "utf8")) : { pass: 0, fail: 1, skip: 0, times: [] };
  if (/^\s*[1-9]\d* errors?\b/m.test(out) || /Unhandled error between tests/.test(out)) c.fail = Math.max(c.fail, 1);
  return c;
}

export async function runSuite(s: Suite): Promise<SuiteResult> {
  const t0 = performance.now();
  const p = Bun.spawn(s.cmd, {
    cwd: s.cwd,
    stdout: "pipe",
    stderr: "pipe",
    env: { ...process.env, FORCE_COLOR: "0", NO_COLOR: "1", ...s.env },
  });
  let timedOut = false;
  // A deadline, not a wait: the suite's own exit ends it; this only fires on a hang.
  const deadline = setTimeout(() => {
    timedOut = true;
    if (process.platform === "win32") Bun.spawnSync(["taskkill", "/PID", String(p.pid), "/T", "/F"], { stdout: "ignore", stderr: "ignore" });
    else p.kill("SIGKILL");
  }, s.timeoutMs);
  const [out, err, code] = await Promise.all([new Response(p.stdout).text(), new Response(p.stderr).text(), p.exited]);
  clearTimeout(deadline);
  const output = out + err;
  const counts = s.parse?.(output);
  const ok = !timedOut && !counts?.fail && (code === 0 || s.expectedExit?.(code, out) === true);
  return { name: s.name, ok, ms: performance.now() - t0, counts, output: timedOut ? `${output}\n[gate] killed after ${s.timeoutMs / 1000} s` : output, timedOut };
}

/** A pool of `limit` workers; `push` may add suites while it runs (Rust binaries arrive per workspace). */
export class Pool {
  private queue: Suite[] = [];
  private running = 0;
  private idle: (() => void)[] = [];
  readonly results: SuiteResult[] = [];
  constructor(private limit: number, private onDone: (r: SuiteResult) => void) {}

  push(...suites: Suite[]) {
    this.queue.push(...suites);
    this.pump();
  }

  private pump() {
    while (this.running < this.limit && this.queue.length) {
      const s = this.queue.shift()!;
      this.running++;
      runSuite(s).then((r) => {
        this.results.push(r);
        this.onDone(r);
        this.running--;
        this.pump();
      });
    }
    if (!this.running && !this.queue.length) for (const f of this.idle.splice(0)) f();
  }

  /** Resolves once everything pushed so far (and anything pushed meanwhile) has finished. */
  drained(): Promise<void> {
    if (!this.running && !this.queue.length) return Promise.resolve();
    return new Promise((r) => this.idle.push(r));
  }
}

/**
 * Test processes see a private LOCALAPPDATA / APPDATA / TEMP / XDG dirs, so no test can read or write
 * the player's real app data (a workshop test once read Jon's real mod cache) and every temp file a
 * test leaks goes with the sandbox. It lives in the system temp dir, outside any git checkout (a test
 * that runs git in a temp dir must not find the repo around it); a passing run deletes it, and runs
 * older than a day (failed or killed) are swept. HOME/USERPROFILE stay real: git, cargo and bun read
 * their own config from there.
 */
export function sandboxEnv(run: string, base = path.join(tmpdir(), `openark-gate${process.getuid ? `-${process.getuid()}` : ""}`)): { env: Record<string, string>; dir: string } {
  mkdirSync(base, { recursive: true });
  for (const e of readdirSync(base)) {
    const p = path.join(base, e);
    try {
      if (Date.now() - statSync(p).mtimeMs > 24 * 3600_000) rmSync(p, { recursive: true, force: true });
    } catch {
      // Another gate run removed it first.
    }
  }
  const dir = path.join(base, `${run}-${process.pid}`);
  const sub = (n: string) => {
    const d = path.join(dir, n);
    mkdirSync(d, { recursive: true });
    return d;
  };
  const tmp = sub("tmp");
  return {
    dir,
    env: {
      LOCALAPPDATA: sub("localappdata"),
      APPDATA: sub("appdata"),
      TEMP: tmp,
      TMP: tmp,
      TMPDIR: tmp,
      XDG_DATA_HOME: sub("xdg-data"),
      XDG_CONFIG_HOME: sub("xdg-config"),
      XDG_CACHE_HOME: sub("xdg-cache"),
      XDG_STATE_HOME: sub("xdg-state"),
    },
  };
}

/** The `n` slowest tests across every suite, slowest first. */
export function slowest(results: SuiteResult[], n = 10): TestTime[] {
  return results
    .flatMap((r) => (r.counts?.times ?? []).map((t) => ({ suite: r.name, test: t.test, ms: t.ms })))
    .sort((a, b) => b.ms - a.ms)
    .slice(0, n);
}
