// `openark ready`: pure plan/blockers plus real-git CLI runs (dry-run, dirty refusal, rebase).
import { describe, expect, test } from "bun:test";
import { spawnSync } from "node:child_process";
import { chmodSync, existsSync, mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { contentTree, passFile, passFor, recordPass } from "./gate/pass.ts";
import { gateOs } from "./gate/plan.ts";
import { GIT_TIMEOUT_MS, gitRun, parseReadyArgs, planReady, readyBlockers, remoteJobBlocker, type ReadyFacts } from "./openark-ready.ts";

/** Drives real git + bun processes end to end (~5-10 s on Windows, more while cargo builds); bun's 5 s default fails it. */
const REAL_GIT_MS = 60_000;

const facts = (over: Partial<ReadyFacts> = {}): ReadyFacts => ({
  branch: "t3/worker", head: "a".repeat(40), base: "b".repeat(40),
  baseIsAncestor: true, clean: true, inRebase: false, ...over,
});

describe("ready runs on this PC", () => {
  test("inside a compute job ready refuses and names the command to run here", () => {
    expect(remoteJobBlocker({ COMPUTE_JOB_ID: "bx_x5cduban" })).toMatch(/compute job bx_x5cduban.*bun\.exe tools\/openark\.ts ready/);
    expect(remoteJobBlocker({})).toBeNull();
  });
  test("openark.ts carries compute's this-PC head mark, so the hook never moves any openark verb", () => {
    // The mark compute reads (~/Projects/compute/tools/compute-pool/windows-only.ts HEAD_MARK, first 1 KB).
    const head = readFileSync(path.join(path.dirname(fileURLToPath(import.meta.url)), "openark.ts"), "utf8").slice(0, 1024);
    expect(head).toMatch(/^\s*(?:\/\/|#|\/\*+|\*)\s*(?:4thwall check: this PC\b|windows-only\b)/im);
  });
});

describe("ready plan", () => {
  test("clean worker branch on top of origin/main needs no rebase", () => {
    expect(readyBlockers(facts())).toEqual([]);
    const plan = planReady(facts(), parseReadyArgs([]));
    expect(plan.needsRebase).toBe(false);
    expect(plan.steps.join("\n")).toContain("already on top");
    expect(plan.steps.join("\n")).toContain("tools/check.ts");
  });

  test("stale base needs a rebase; unknown base says so until fetch", () => {
    expect(planReady(facts({ baseIsAncestor: false }), parseReadyArgs([])).needsRebase).toBe(true);
    const unknown = planReady(facts({ base: null, baseIsAncestor: null }), parseReadyArgs([]));
    expect(unknown.needsRebase).toBe(false);
    expect(unknown.steps.join("\n")).toContain("base unknown until fetch");
  });

  test("blockers: main, detached, dirty, mid-rebase, no HEAD", () => {
    expect(readyBlockers(facts({ branch: "main" })).join(" ")).toContain("branch main");
    expect(readyBlockers(facts({ branch: null })).join(" ")).toContain("detached");
    expect(readyBlockers(facts({ clean: false })).join(" ")).toContain("uncommitted");
    expect(readyBlockers(facts({ inRebase: true })).join(" ")).toContain("rebase is already in progress");
    expect(readyBlockers(facts({ head: null })).join(" ")).toContain("no HEAD");
  });

  test("args: flags parse, unknown flags throw", () => {
    expect(parseReadyArgs(["--json", "--no-fetch", "--skip-checks", "--dry-run"]))
      .toEqual({ json: true, dryRun: true, noFetch: true, skipChecks: true });
    expect(() => parseReadyArgs(["--bogus"])).toThrow('unexpected argument "--bogus"');
  });
});

const openarkScript = fileURLToPath(new URL("./openark.ts", import.meta.url));
// Scratch repos must not run the PC's global lefthook on every commit (~seconds each on Windows;
// it timed the land tests out at 60 s under Cargo load, Dec 14). Each scratch repo sets
// `core.hooksPath` to this empty dir; LEFTHOOK=0 covers git spawned inside `openark ready` itself.
const NO_HOOKS = mkdtempSync(path.join(os.tmpdir(), "openark-no-hooks-"));
function git(cwd: string, args: string[]): { code: number; out: string } {
  const r = spawnSync("git", args, { cwd, encoding: "utf8", env: { ...process.env, LEFTHOOK: "0" } });
  return { code: r.status ?? 1, out: `${r.stdout ?? ""}${r.stderr ?? ""}` };
}
const gitOk = (cwd: string, args: string[]) => {
  const r = git(cwd, args);
  if (r.code !== 0) throw new Error(`git ${args.join(" ")} failed: ${r.out}`);
  return r.out.trim();
};
function localChildEnv(): NodeJS.ProcessEnv {
  // The gate goes through compute (gate/compute.ts); here a stub runs each part in place instead of placing it.
  const env: NodeJS.ProcessEnv = { ...process.env, LEFTHOOK: "0", OPENARK_COMPUTE: `${process.execPath} ${fileURLToPath(new URL("./gate/compute-stub.ts", import.meta.url))}` };
  delete env.COMPUTE_JOB_ID;
  delete env.COMPUTE_STUB_EXIT;
  return env;
}
function readyCli(cwd: string, ...args: string[]) {
  const r = spawnSync(process.execPath, [openarkScript, "ready", ...args], { cwd, encoding: "utf8", env: localChildEnv() });
  return { code: r.status ?? 1, out: `${r.stdout ?? ""}`, err: `${r.stderr ?? ""}` };
}

describe("openark ready CLI on a real git repo", () => {
  test("dry-run reports the plan without mutating; dirty tree refuses; --json parses", () => {
    const root = mkdtempSync(path.join(os.tmpdir(), "openark-ready-"));
    try {
      gitOk(root, ["init", "-q", "-b", "main"]);
      gitOk(root, ["config", "user.name", "OpenARK test"]);
      gitOk(root, ["config", "user.email", "test@example.invalid"]);
      gitOk(root, ["config", "core.hooksPath", NO_HOOKS]);
      writeFileSync(path.join(root, "f.txt"), "base\n");
      gitOk(root, ["add", "-A"]);
      gitOk(root, ["commit", "-qm", "base"]);
      const base = gitOk(root, ["rev-parse", "HEAD"]);
      gitOk(root, ["update-ref", "refs/remotes/origin/main", base]);
      gitOk(root, ["checkout", "-qb", "t3/worker"]);
      writeFileSync(path.join(root, "g.txt"), "worker\n");
      gitOk(root, ["add", "-A"]);
      gitOk(root, ["commit", "-qm", "worker"]);

      const dry = readyCli(root, "--dry-run", "--json", "--no-fetch");
      expect(dry.code).toBe(0);
      const plan = JSON.parse(dry.out);
      expect(plan).toMatchObject({ ok: true, dryRun: true, branch: "t3/worker", base, needsRebase: false });
      expect(plan.steps.join("\n")).toContain("already on top");

      writeFileSync(path.join(root, "g.txt"), "dirty\n");
      const dirty = readyCli(root, "--dry-run", "--json", "--no-fetch");
      expect(dirty.code).toBe(1);
      expect(JSON.parse(dirty.out).blockers.join(" ")).toContain("uncommitted");
      const dirtyRun = readyCli(root, "--json", "--no-fetch");
      expect(dirtyRun.code).toBe(1);
      expect(JSON.parse(dirtyRun.out).error).toContain("uncommitted");
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  }, REAL_GIT_MS);

  test("non-dry ready rebases on origin/main, runs checks, prints the SHA", () => {
    const root = mkdtempSync(path.join(os.tmpdir(), "openark-ready-"));
    try {
      gitOk(root, ["init", "-q", "-b", "main"]);
      gitOk(root, ["config", "user.name", "OpenARK test"]);
      gitOk(root, ["config", "user.email", "test@example.invalid"]);
      gitOk(root, ["config", "core.hooksPath", NO_HOOKS]);
      mkdirSync(path.join(root, "tools"), { recursive: true });
      const marker = path.join(root, "check-ran.txt");
      writeFileSync(path.join(root, "tools", "check.ts"),
        `Bun.write(${JSON.stringify(marker)}, "ran");\nconsole.log("stub-checks pass");\n`);
      writeFileSync(path.join(root, "f.txt"), "base\n");
      gitOk(root, ["add", "-A"]);
      gitOk(root, ["commit", "-qm", "base"]);
      gitOk(root, ["update-ref", "refs/remotes/origin/main", gitOk(root, ["rev-parse", "HEAD"])]);

      gitOk(root, ["checkout", "-qb", "t3/worker"]);
      writeFileSync(path.join(root, "g.txt"), "worker\n");
      gitOk(root, ["add", "-A"]);
      gitOk(root, ["commit", "-qm", "worker"]);

      // origin/main advances on a different file: worker base is now stale.
      gitOk(root, ["checkout", "-q", "main"]);
      writeFileSync(path.join(root, "h.txt"), "main-advance\n");
      gitOk(root, ["add", "-A"]);
      gitOk(root, ["commit", "-qm", "advance"]);
      gitOk(root, ["update-ref", "refs/remotes/origin/main", gitOk(root, ["rev-parse", "HEAD"])]);
      gitOk(root, ["checkout", "-q", "t3/worker"]);

      const run = readyCli(root, "--json", "--no-fetch");
      expect(run.code).toBe(0);
      const out = JSON.parse(run.out);
      const head = gitOk(root, ["rev-parse", "HEAD"]);
      expect(out).toMatchObject({ ok: true, sha: head, branch: "t3/worker", rebased: true, checks: "pass" });
      expect(out.onTopOfOriginMain).toBe(true);
      expect(readFileSync(marker, "utf8")).toBe("ran");
      expect(existsSync(path.join(root, "h.txt"))).toBe(true);
      expect(readFileSync(path.join(root, "g.txt"), "utf8").replace(/\r\n/g, "\n")).toBe("worker\n");
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  }, REAL_GIT_MS);

  test("ready reuses a check.ts pass on the identical tree and runs the gate again after any change", () => {
    // Dec 13: workers ran tools/check.ts, then `ready` ran it again on the same tree (~2.5 h a day).
    const root = mkdtempSync(path.join(os.tmpdir(), "openark-ready-"));
    try {
      gitOk(root, ["init", "-q", "-b", "main"]);
      gitOk(root, ["config", "user.name", "OpenARK test"]);
      gitOk(root, ["config", "user.email", "test@example.invalid"]);
      gitOk(root, ["config", "core.hooksPath", NO_HOOKS]);
      mkdirSync(path.join(root, "tools"), { recursive: true });
      const marker = path.join(os.tmpdir(), `openark-ready-ran-${process.pid}.txt`);
      rmSync(marker, { force: true });
      writeFileSync(path.join(root, "tools", "check.ts"), `Bun.write(${JSON.stringify(marker)}, "ran");\n`);
      writeFileSync(path.join(root, "f.txt"), "base\n");
      gitOk(root, ["add", "-A"]);
      gitOk(root, ["commit", "-qm", "base"]);
      gitOk(root, ["update-ref", "refs/remotes/origin/main", gitOk(root, ["rev-parse", "HEAD"])]);
      gitOk(root, ["checkout", "-qb", "t3/worker"]);
      writeFileSync(path.join(root, "g.txt"), "worker\n");
      // What check.ts records after a green run with the work still uncommitted.
      recordPass(root, { tree: contentTree(root)!, os: gateOs(), head: "", at: "2026-12-14T05:00:00Z", wallS: 237 });
      gitOk(root, ["add", "-A"]);
      gitOk(root, ["commit", "-qm", "worker"]);

      const same = readyCli(root, "--json", "--no-fetch");
      expect(same.code).toBe(0);
      expect(JSON.parse(same.out)).toMatchObject({ ok: true, checks: "pass", checksReused: true });
      expect(existsSync(marker)).toBe(false);

      writeFileSync(path.join(root, "g.txt"), "worker, changed after the gate\n");
      gitOk(root, ["commit", "-qam", "change"]);
      const changed = readyCli(root, "--json", "--no-fetch");
      expect(JSON.parse(changed.out)).toMatchObject({ ok: true, checks: "pass", checksReused: false });
      expect(readFileSync(marker, "utf8")).toBe("ran");
      // The pass record sits in the git dir: it never changes the tree it describes.
      expect(passFile(root)!.replace(/\\/g, "/")).toContain("/.git/");
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  }, REAL_GIT_MS);

  test("a pass recorded in a worker's worktree is reused by main once main has the same tree (land after a fast-forward)", () => {
    const root = mkdtempSync(path.join(os.tmpdir(), "openark-pass-wt-"));
    try {
      gitOk(root, ["init", "-q", "-b", "main"]);
      gitOk(root, ["config", "user.email", "t@t"]);
      gitOk(root, ["config", "core.hooksPath", NO_HOOKS]);
      gitOk(root, ["config", "user.name", "t"]);
      writeFileSync(path.join(root, "f.txt"), "base\n");
      gitOk(root, ["add", "-A"]);
      gitOk(root, ["commit", "-qm", "base"]);
      const wt = path.join(root, "..", `${path.basename(root)}-wt`);
      gitOk(root, ["worktree", "add", "-q", "-b", "t3/worker", wt]);
      try {
        writeFileSync(path.join(wt, "g.txt"), "worker\n");
        gitOk(wt, ["add", "-A"]);
        gitOk(wt, ["commit", "-qm", "worker"]);
        recordPass(wt, { tree: contentTree(wt)!, os: gateOs(), head: "", at: "2026-12-14T05:00:00Z", wallS: 114 });
        expect(passFor(root, contentTree(root), gateOs())).toBeNull(); // main is not there yet
        gitOk(root, ["merge", "-q", "--ff-only", "t3/worker"]);
        expect(passFor(root, contentTree(root), gateOs())?.wallS).toBe(114);
        expect(passFile(wt)).toBe(passFile(root));
      } finally {
        rmSync(wt, { recursive: true, force: true });
      }
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  }, REAL_GIT_MS);

  test("--json drains a chatty parity run concurrently (no pipe deadlock) and surfaces its failure tail", () => {
    const root = mkdtempSync(path.join(os.tmpdir(), "openark-ready-parity-"));
    try {
      gitOk(root, ["init", "-q", "-b", "main"]);
      gitOk(root, ["config", "user.name", "OpenARK test"]);
      gitOk(root, ["config", "user.email", "test@example.invalid"]);
      gitOk(root, ["config", "core.hooksPath", NO_HOOKS]);
      mkdirSync(path.join(root, "tools", "parity"), { recursive: true });
      writeFileSync(path.join(root, "tools", "parity", "needs.ts"),
        `console.log(JSON.stringify({ run: ["chatty-case"], mainOwes: [] }));\n`);
      writeFileSync(path.join(root, "tools", "openark.ts"),
        `const line = "x".repeat(1024) + "\\n";\n` +
        `for (let i = 0; i < 2048; i++) process.stdout.write(line);\n` +
        `process.stderr.write("PARITY-STUB-FAIL-MARKER\\n");\n` +
        `process.exit(7);\n`);
      writeFileSync(path.join(root, "f.txt"), "base\n");
      gitOk(root, ["add", "-A"]);
      gitOk(root, ["commit", "-qm", "base"]);
      gitOk(root, ["update-ref", "refs/remotes/origin/main", gitOk(root, ["rev-parse", "HEAD"])]);
      gitOk(root, ["checkout", "-qb", "t3/worker"]);
      writeFileSync(path.join(root, "g.txt"), "worker\n");
      gitOk(root, ["add", "-A"]);
      gitOk(root, ["commit", "-qm", "worker"]);

      const r = spawnSync(process.execPath, [openarkScript, "ready", "--json", "--no-fetch"], {
        cwd: root, encoding: "utf8", env: localChildEnv(), timeout: REAL_GIT_MS,
      });
      expect(r.status).toBe(1);
      const out = JSON.parse(r.stdout);
      expect(out.ok).toBe(false);
      expect(out.error).toContain("exited 7");
      expect(out.error).toContain("PARITY-STUB-FAIL-MARKER");
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  }, REAL_GIT_MS);

  test("gitRun fails fast on a hung git call (60 s default, env override in tests)", async () => {
    expect(GIT_TIMEOUT_MS).toBe(60_000);
    const root = mkdtempSync(path.join(os.tmpdir(), "openark-ready-timeout-"));
    const prev = process.env.OPENARK_READY_GIT_TIMEOUT_MS;
    try {
      gitOk(root, ["init", "-q", "-b", "main"]);
      gitOk(root, ["config", "user.name", "OpenARK test"]);
      gitOk(root, ["config", "user.email", "test@example.invalid"]);
      gitOk(root, ["config", "core.hooksPath", NO_HOOKS]);
      writeFileSync(path.join(root, "f.txt"), "base\n");
      gitOk(root, ["add", "-A"]);
      gitOk(root, ["commit", "-qm", "base"]);
      const hooksDir = path.join(root, "hooks");
      mkdirSync(hooksDir, { recursive: true });
      const hook = path.join(hooksDir, "pre-commit");
      writeFileSync(hook, "#!/bin/sh\nexec sleep 0.6 >/dev/null 2>&1\n");
      try { chmodSync(hook, 0o755); } catch {}
      gitOk(root, ["config", "core.hooksPath", hooksDir]);
      process.env.OPENARK_READY_GIT_TIMEOUT_MS = "120";
      const t0 = performance.now();
      const code = gitRun(root, ["commit", "--allow-empty", "-m", "hung"], true, "commit");
      const elapsed = performance.now() - t0;
      expect(code).not.toBe(0);
      expect(elapsed).toBeLessThan(1000);
      expect(gitOk(root, ["rev-list", "--count", "HEAD"]).trim()).toBe("1");
    } finally {
      if (prev === undefined) delete process.env.OPENARK_READY_GIT_TIMEOUT_MS;
      else process.env.OPENARK_READY_GIT_TIMEOUT_MS = prev;
      // On Windows the timed-out hook's child may still hold the directory briefly.
      for (let attempt = 0; attempt < 20; attempt++) {
        try { rmSync(root, { recursive: true, force: true }); break; }
        catch { await Bun.sleep(100); }
      }
    }
  }, REAL_GIT_MS);

  test("--help and unknown commands behave", () => {
    const cwd = fileURLToPath(new URL("../", import.meta.url));
    const run = (...a: string[]) => spawnSync(process.execPath, [openarkScript, ...a], { cwd, encoding: "utf8" });
    const help = run("ready", "--help");
    expect(help.status).toBe(0);
    expect(help.stdout.toString()).toContain("openark ready");
    const bad = run("ready", "--bogus", "--json");
    expect(bad.status).toBe(2);
    expect(JSON.parse(bad.stdout.toString()).error).toContain('invalid option "--bogus" for ready');
  });
});
