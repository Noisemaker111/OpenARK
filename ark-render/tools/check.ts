#!/usr/bin/env bun
// One offline check for tools/: every tools/**/*.test.ts in its own parallel `bun test`, TypeScript 7 `tsc`, and `repo-check` (doc drift, dumb waits, LF) — `bun tools/check.ts [--json] [--list]`.
//
// Each test file is its own process: files run in parallel (wall time = the slowest file, not the sum),
// and the Win32 FFI suite (tools/bench/hidden-launch.test.ts) can never take another file down with it.
// No timers or sleeps: every step ends when its process exits; bun's own per-test timeout bounds a hung test.
import { existsSync, readdirSync, statSync } from "node:fs";
import { availableParallelism } from "node:os";
import { join, relative, resolve } from "node:path";

const REPO = resolve(import.meta.dir, "..");
const TOOLS = join(REPO, "tools");
const args = process.argv.slice(2);
const asJson = args.includes("--json");

export interface Step {
  name: string;
  cmd: string[];
  /** Skipped (with this reason) instead of run, e.g. a tool missing on this machine. */
  skip?: string;
  /** Parse a pass/fail summary out of the output. */
  summarize?: (out: string) => string;
  /** Pass/fail from the output instead of the exit code. */
  judge?: (out: string, code: number) => boolean;
}

export interface StepResult {
  name: string;
  ok: boolean;
  ms: number;
  summary: string;
  output: string;
  skipped?: string;
}

/** Every `*.test.ts` under tools/, repo-relative with forward slashes, sorted. */
export function findTestFiles(dir = TOOLS): string[] {
  const out: string[] = [];
  const walk = (d: string) => {
    for (const e of readdirSync(d, { withFileTypes: true })) {
      if (e.name === "node_modules") continue;
      const p = join(d, e.name);
      if (e.isDirectory()) walk(p);
      else if (e.name.endsWith(".test.ts")) out.push(relative(REPO, p).replace(/\\/g, "/"));
    }
  };
  walk(dir);
  return out.sort();
}

/** "12 pass / 0 fail" from bun test output (it prints the summary on stderr). */
export function summarizeBunTest(out: string): string {
  const pass = /^\s*(\d+) pass\b/m.exec(out)?.[1] ?? "?";
  const fail = /^\s*(\d+) fail\b/m.exec(out)?.[1] ?? "?";
  return `${pass} pass / ${fail} fail`;
}

/**
 * repo-check findings that are about the code in this commit (fail the check) vs the state of this
 * machine's checkout (unmerged branches, extra worktrees, dirty files, lost T3 work: reported only, so
 * the same commit passes in any worktree).
 */
const CODE_FINDING = /^(doc drift|dumb wait|no LF line endings|missing repeatable check command)/;

function parseTrailingJson(out: string): Record<string, any> | null {
  const start = out.indexOf("{");
  const end = out.lastIndexOf("}");
  if (start === -1 || end < start) return null;
  try {
    return JSON.parse(out.slice(start, end + 1));
  } catch {
    return null;
  }
}

export function repoCheckFindings(out: string): { code: string[]; hygiene: string[] } | null {
  const j = parseTrailingJson(out);
  if (!j) return null;
  const all: string[] = [...(j.errors ?? []), ...(j.warnings ?? [])];
  return { code: all.filter((m) => CODE_FINDING.test(m)), hygiene: (j.errors ?? []).filter((m: string) => !CODE_FINDING.test(m)) };
}

/** "0 code findings, 0 dumb waits" from `repo-check --json`. */
export function summarizeRepoCheck(out: string): string {
  const f = repoCheckFindings(out);
  const j = parseTrailingJson(out);
  if (!f || !j) return "unparsed output";
  const hyg = f.hygiene.length ? `; ${f.hygiene.length} checkout-hygiene errors not failing: ${f.hygiene.join("; ")}` : "";
  return `${f.code.length} code findings, ${j.dumbWaits ?? "?"} dumb waits, ${j.docsBroken ?? "?"} broken doc refs${hyg}`;
}

const onPath = (bin: string) => Bun.which(bin) !== null;

export function planSteps(): Step[] {
  const tsc = join(REPO, "node_modules", ".bin", process.platform === "win32" ? "tsc.exe" : "tsc");
  const tests: Step[] = findTestFiles().map((f) => ({
    name: f.replace(/^tools\//, ""),
    cmd: [process.execPath, "test", `./${f}`],
    summarize: summarizeBunTest,
  }));
  return [
    ...tests,
    {
      name: "tsc (tools/, TypeScript 7)",
      cmd: [existsSync(tsc) ? tsc : join(REPO, "node_modules", ".bin", "tsc"), "-p", REPO],
      skip: existsSync(join(REPO, "node_modules", ".bin")) ? undefined : "run `bun install` at the repo root first",
      summarize: (o) => {
        const n = (o.match(/error TS\d+/g) ?? []).length;
        return n ? `${n} type errors` : "0 type errors";
      },
    },
    {
      name: "repo-check",
      cmd: ["repo-check", "--json", "--no-lost-work", REPO],
      skip: onPath("repo-check") ? undefined : "repo-check not on PATH (it lives in ~/4thwall on Jon's PC)",
      summarize: summarizeRepoCheck,
      judge: (out) => repoCheckFindings(out)?.code.length === 0,
    },
  ];
}

async function runStep(s: Step): Promise<StepResult> {
  if (s.skip) return { name: s.name, ok: true, ms: 0, summary: `skipped: ${s.skip}`, output: "", skipped: s.skip };
  const t0 = performance.now();
  const p = Bun.spawn(s.cmd, { cwd: REPO, stdout: "pipe", stderr: "pipe", env: { ...process.env, FORCE_COLOR: "0" } });
  const [out, err, code] = await Promise.all([new Response(p.stdout).text(), new Response(p.stderr).text(), p.exited]);
  const output = out + err;
  return { name: s.name, ok: s.judge ? s.judge(output, code) : code === 0, ms: performance.now() - t0, summary: s.summarize?.(output) ?? `exit ${code}`, output };
}

/** Runs steps with at most `limit` processes at once, in plan order of start. */
async function runAll(steps: Step[], limit: number): Promise<StepResult[]> {
  const results: StepResult[] = new Array(steps.length);
  let next = 0;
  const worker = async () => {
    while (next < steps.length) {
      const i = next++;
      results[i] = await runStep(steps[i]);
      if (!asJson) {
        const r = results[i];
        console.log(`${r.ok ? "ok  " : "FAIL"} ${String(Math.round(r.ms)).padStart(5)} ms  ${r.name}  (${r.summary})`);
      }
    }
  };
  await Promise.all(Array.from({ length: Math.min(limit, steps.length) }, worker));
  return results;
}

if (import.meta.main) {
  // Make sure the TypeScript toolchain exists (fresh worktree): one cached `bun install`, ~1 s.
  if (!existsSync(join(REPO, "node_modules", ".bin")) && existsSync(join(REPO, "bun.lock"))) {
    const i = Bun.spawnSync([process.execPath, "install", "--frozen-lockfile"], { cwd: REPO, stdout: "ignore", stderr: "inherit" });
    if (i.exitCode !== 0) console.error("[check] bun install failed; tsc will be skipped");
  }
  const steps = planSteps();
  if (args.includes("--list")) {
    for (const s of steps) console.log(`${s.name}: ${s.cmd.join(" ")}${s.skip ? `  [skip: ${s.skip}]` : ""}`);
    process.exit(0);
  }
  const t0 = performance.now();
  // Longest steps first so they never start last: repo-check and vps.test.ts dominate.
  const order = [...steps].sort((a, b) => weight(b) - weight(a));
  const results = await runAll(order, Math.max(4, availableParallelism()));
  const wallMs = performance.now() - t0;
  const failed = results.filter((r) => !r.ok);
  if (asJson) {
    console.log(JSON.stringify({ ok: failed.length === 0, wall_ms: Math.round(wallMs), steps: results.map(({ output, ...r }) => ({ ...r, ms: Math.round(r.ms) })) }, null, 2));
  } else {
    for (const f of failed) console.log(`\n---- ${f.name} ----\n${f.output.trim()}`);
    console.log(`\n[check] ${failed.length ? `FAILED ${failed.length}/${results.length}` : `all ${results.length} ok`} in ${(wallMs / 1000).toFixed(2)} s wall`);
  }
  process.exit(failed.length ? 1 : 0);
}

function weight(s: Step): number {
  if (s.name === "repo-check") return 3;
  if (s.name.startsWith("vps.test")) return 2;
  try {
    return statSync(join(TOOLS, s.name)).size / 1e6;
  } catch {
    return 1;
  }
}
