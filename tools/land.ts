#!/usr/bin/env bun
// Land local main commits on GitHub main, which only accepts squash PRs with `check` green.
//
//   bun tools/openark.ts land [--title "..."]
//
// accept status (warning; app-release hard-gates) -> branch from local main -> push -> PR -> follow the `check` run live -> squash merge ->
// reset local main to the merged origin/main (only after proving the trees are identical).
// Each stage is timed into target/land-runs.jsonl.
import { appendFileSync, mkdirSync } from "node:fs";
import { join, resolve } from "node:path";
import { acceptWarn } from "./accept/gate.ts";

const REPO = "Noisemaker111/OpenARK";
const root = resolve(import.meta.dir, "..");
const args = process.argv.slice(2);
if (args.includes("-h") || args.includes("--help")) {
  console.log('usage: openark land [--title "PR title"]   (default title: newest commit subject)');
  process.exit(0);
}
const titleArg = args.includes("--title") ? args[args.indexOf("--title") + 1] : undefined;

const run = new Date().toISOString().replace(/[:.]/g, "-");
const ledger = join(root, "target", "land-runs.jsonl");
mkdirSync(join(root, "target"), { recursive: true });
const t0 = performance.now();
const say = (s: string) => console.log(`[${((performance.now() - t0) / 1000).toFixed(1).padStart(6)}s] ${s}`);

function sh(cmd: string[]): string {
  const p = Bun.spawnSync(cmd, { cwd: root, stdout: "pipe", stderr: "pipe" });
  if (p.exitCode !== 0) {
    throw new Error(`${cmd.join(" ")} failed (${p.exitCode}):\n${(p.stdout.toString() + p.stderr.toString()).trim().slice(-1500)}`);
  }
  return p.stdout.toString().trim();
}

async function stage<T>(name: string, fn: () => Promise<T> | T): Promise<T> {
  const start = performance.now();
  const record = (ok: boolean) => {
    const ms = Math.round(performance.now() - start);
    appendFileSync(ledger, JSON.stringify({ run, stage: name, ms, ok }) + "\n");
    return (ms / 1000).toFixed(1);
  };
  try {
    const r = await fn();
    say(`   ${name} done in ${record(true)}s`);
    return r;
  } catch (e) {
    console.error(`\n${name} FAILED after ${record(false)}s: ${(e as Error).message}`);
    process.exit(1);
  }
}

// Real-use gate status first. Warn only: land must work while Jon plays; app-release hard-gates (tools/accept/gate.ts).
await stage("accept", () => {
  say(acceptWarn());
});

const { branch, title, count } = await stage("prepare", () => {
  if (sh(["git", "branch", "--show-current"]) !== "main") throw new Error("run from main");
  if (sh(["git", "status", "--porcelain"])) throw new Error("commit or stash changes first");
  sh(["git", "fetch", "-q", "origin", "main"]);
  const [ahead, behind] = sh(["git", "rev-list", "--left-right", "--count", "main...origin/main"]).split(/\s+/).map(Number);
  if (!ahead) throw new Error("nothing to land: main equals origin/main");
  if (behind) throw new Error(`origin/main has ${behind} new commit(s); run: git rebase origin/main`);
  const subjects = sh(["git", "log", "--format=%s", "origin/main..main"]).split("\n");
  const sha = sh(["git", "rev-parse", "--short=7", "main"]);
  return { branch: `land/${sha}`, title: titleArg ?? subjects[0]!, count: ahead };
});
say(`landing ${count} commit(s) as "${title}"`);

// GitHub's `check` runs on Linux and never compiles the Windows-only installer tests,
// so a broken installer test once reached main. Run them here whenever installer/ changed.
const changed = sh(["git", "diff", "--name-only", "origin/main..main"]).split("\n");
if (changed.some((f) => f.startsWith("installer/") || f.startsWith("helpers/"))) {
  await stage("installer-test", () => {
    const p = Bun.spawnSync(["bun", "tools/installer-test.ts"], { cwd: root, stdout: "pipe", stderr: "pipe" });
    const out = (p.stdout.toString() + p.stderr.toString()).trim();
    if (p.exitCode !== 0 || /FAILED/.test(out)) throw new Error(out.slice(-1500));
    say(`   ${out.split("\n").filter((l) => /test result/.test(l)).at(-1)?.trim() ?? "passed"}`);
  });
}

const pr = await stage("push+pr", () => {
  sh(["git", "push", "-q", "-f", "origin", `main:refs/heads/${branch}`]);
  const body = sh(["git", "log", "--format=- %s", "origin/main..main"]) + "\n\n🤖 Generated with [Claude Code](https://claude.com/claude-code)";
  const url = sh(["gh", "pr", "create", "-R", REPO, "--base", "main", "--head", branch, "--title", title, "--body", body]);
  say(url);
  return url.match(/pull\/(\d+)/)![1]!;
});

await stage("check", async () => {
  // gh pr checks --watch exits when every check finishes; its output shows progress.
  // GitHub registers the PR's checks a few seconds after the PR opens and emits nothing we can
  // wait on, so "no checks reported" is retried for up to 120 s (PR #52 took ~40 s on Dec 13). Any other exit is the real result.
  for (let attempt = 0; ; attempt++) {
    const p = Bun.spawn(["gh", "pr", "checks", pr, "-R", REPO, "--watch", "--fail-fast", "--interval", "5"], { cwd: root, stdout: "pipe", stderr: "pipe" });
    const [out, err] = await Promise.all([new Response(p.stdout).text(), new Response(p.stderr).text()]);
    const code = await p.exited;
    if (code !== 0 && /no checks reported/i.test(out + err) && attempt < 60) {
      if (attempt === 0) say("   waiting for GitHub to register the check");
      await Bun.sleep(2_000); // watch-run: ok (GitHub check registration settle, no event exists)
      continue;
    }
    for (const line of out.split("\n").filter((l) => /\bcheck\b/.test(l)).slice(-1)) say(`   ${line.trim()}`);
    if (code !== 0) throw new Error(`checks failed on PR #${pr}: https://github.com/${REPO}/pull/${pr}/checks\n${err.trim()}`);
    return;
  }
});

await stage("merge", () => {
  const head = sh(["git", "rev-parse", "main"]);
  sh(["gh", "pr", "merge", pr, "-R", REPO, "--squash", "--delete-branch", "--match-head-commit", head]);
  sh(["git", "fetch", "-q", "origin", "main"]);
  if (sh(["git", "rev-parse", "main^{tree}"]) !== sh(["git", "rev-parse", "origin/main^{tree}"])) {
    throw new Error("merged tree differs from local main; local main left untouched");
  }
  sh(["git", "reset", "-q", "--hard", "origin/main"]);
});
say(`landed PR #${pr} as ${sh(["git", "log", "-1", "--format=%h %s"])}`);
