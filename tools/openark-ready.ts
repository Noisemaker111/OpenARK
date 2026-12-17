// openark-ready.ts — `openark ready`: make a worker branch landable without hand-merging.
//
// Before a worker reports, its branch must sit on top of origin/main with checks green on that
// base (Stage 57: six Dec 13 branches hand-conflicted because each was based on a stale main).
// `ready` refuses a dirty tree / main / detached HEAD / mid-rebase state, fetches origin/main,
// rebases onto origin/main (leaving any conflict
// for the worker to resolve, then re-run), runs the fast offline gate (tools/check.ts), and
// prints the HEAD SHA — the value that belongs in the handoff report's `Commit:` field.
import { spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import path from "node:path";
import { contentTree, passFor } from "./gate/pass.ts";
import { gateOs } from "./gate/plan.ts";
import { commandError, wantsJson } from "./openark-shared";

export const readyUsage = "openark ready [--no-fetch] [--skip-checks] [--dry-run] [--json]";

export interface ReadyArgs {
  json: boolean;
  dryRun: boolean;
  noFetch: boolean;
  skipChecks: boolean;
}

export function parseReadyArgs(args: string[]): ReadyArgs {
  const out: ReadyArgs = { json: wantsJson(args), dryRun: false, noFetch: false, skipChecks: false };
  for (const arg of args) {
    if (arg === "--json") continue;
    else if (arg === "--dry-run") out.dryRun = true;
    else if (arg === "--no-fetch") out.noFetch = true;
    else if (arg === "--skip-checks") out.skipChecks = true;
    else throw new Error(`ready: unexpected argument "${arg}" (usage: ${readyUsage})`);
  }
  return out;
}

/**
 * ready only means something in the worker's own worktree on this PC: it rebases that checkout and
 * gates it with the PDB-backed checks. A compute job runs on a shipped copy on a Linux box, where the
 * rebase lands in a throwaway tree (Dec 14: three workers got conflict markers synced back) and the
 * PDB checks skip. tools/openark.ts carries compute's "this PC" head mark so the hook never moves it;
 * this refuses if anything moves it anyway.
 */
export function remoteJobBlocker(env: Record<string, string | undefined> = process.env): string | null {
  return env.COMPUTE_JOB_ID
    ? `running inside compute job ${env.COMPUTE_JOB_ID} (a copy of the tree on another box); ready must run in your worktree on this PC: bun.exe tools/openark.ts ready`
    : null;
}

export interface ReadyFacts {
  branch: string | null;
  head: string | null;
  base: string | null;
  /** null when either side is unknown (no origin/main yet). */
  baseIsAncestor: boolean | null;
  clean: boolean;
  inRebase: boolean;
}

/** Why this checkout cannot be made ready; empty when it can. */
export function readyBlockers(facts: ReadyFacts): string[] {
  const blockers: string[] = [];
  if (!facts.head) blockers.push("not inside a git checkout (no HEAD)");
  if (facts.inRebase) blockers.push("a rebase is already in progress: resolve it, run `git rebase --continue`, then re-run ready (or `git rebase --abort`)");
  if (facts.head && !facts.branch) blockers.push("detached HEAD: check out the worker branch first");
  if (facts.branch === "main") blockers.push("on branch main: ready is for worker branches (main lands via `openark land`)");
  if (!facts.clean) blockers.push("uncommitted changes: commit or stash first (ready never touches uncommitted work)");
  return blockers;
}

export interface ReadyPlan {
  blockers: string[];
  needsRebase: boolean;
  steps: string[];
}

export function planReady(facts: ReadyFacts, args: ReadyArgs): ReadyPlan {
  const blockers = readyBlockers(facts);
  const needsRebase = facts.baseIsAncestor === false;
  const steps: string[] = [];
  if (!args.noFetch) steps.push("git fetch origin main");
  steps.push(
    facts.baseIsAncestor === null
      ? "rebase on origin/main (base unknown until fetch)"
      : needsRebase
        ? "git rebase origin/main"
        : "already on top of origin/main (no rebase needed)",
  );
  if (!args.skipChecks) steps.push("openark parity run <case> for each perf default this branch changed with no current record (tools/parity/needs.ts); the record is committed");
  steps.push(args.skipChecks ? "checks skipped (--skip-checks)" : "bun tools/check.ts (fast offline gate), unless it already passed on this exact tree");
  steps.push("print HEAD SHA");
  return { blockers, needsRebase, steps };
}

/** Git calls (including fetches) fail fast instead of hanging a worker or land. */
export const GIT_TIMEOUT_MS = 60_000;
function gitTimeoutMs(): number {
  const override = Number(process.env.OPENARK_READY_GIT_TIMEOUT_MS);
  return Number.isFinite(override) && override > 0 ? override : GIT_TIMEOUT_MS;
}

export function git(cwd: string, args: string[]): { code: number; out: string } {
  const r = spawnSync("git", args, { cwd, encoding: "utf8", timeout: gitTimeoutMs() });
  return { code: r.status ?? 1, out: (r.stdout ?? "").trim() };
}

/** Run a mutating git command captured, so --json stdout stays machine-only; replay output after. */
export function gitRun(cwd: string, args: string[], json: boolean, label: string): number {
  if (!json) console.log(`$ git ${label}`);
  const r = spawnSync("git", args, { cwd, encoding: "utf8", timeout: gitTimeoutMs() });
  const code = r.status ?? 1;
  const err = r.error ? String((r.error as Error).message ?? r.error) : "";
  const shown = `${r.stdout ?? ""}${r.stderr ?? ""}${err}`.trim();
  if (shown && (!json || code !== 0)) (code === 0 ? console.log : console.error)(shown);
  return code;
}

export function probeReadyFacts(root: string): ReadyFacts {
  const head = git(root, ["rev-parse", "HEAD"]);
  const branch = git(root, ["branch", "--show-current"]);
  const base = git(root, ["rev-parse", "origin/main"]);
  const status = git(root, ["status", "--porcelain"]);
  const headSha = head.code === 0 ? head.out : null;
  const baseSha = base.code === 0 ? base.out : null;
  const ancestor =
    headSha && baseSha ? git(root, ["merge-base", "--is-ancestor", baseSha, headSha]).code === 0 : null;
  const gitDir = git(root, ["rev-parse", "--absolute-git-dir"]);
  const inRebase =
    gitDir.code === 0 &&
    (existsSync(path.join(gitDir.out, "rebase-merge")) || existsSync(path.join(gitDir.out, "rebase-apply")));
  return {
    branch: branch.code === 0 && branch.out ? branch.out : null,
    head: headSha,
    base: baseSha,
    baseIsAncestor: ancestor,
    clean: status.code === 0 && status.out === "",
    inRebase: Boolean(inRebase),
  };
}

/** Parity cases this branch must run (it changed what they cover) and the ones main owes; null when the repo has no parity tool. */
export function branchParityNeeds(root: string): { run: string[]; mainOwes: string[] } | null {
  const tool = path.join(root, "tools", "parity", "needs.ts");
  if (!existsSync(tool)) return null;
  const changed = git(root, ["diff", "--name-only", "origin/main...HEAD"]).out.split("\n").filter(Boolean);
  const r = spawnSync(process.execPath, [tool, ...changed], { cwd: root, encoding: "utf8" });
  if (r.status !== 0) throw new Error(`tools/parity/needs.ts failed: ${(r.stderr ?? "").trim().slice(-500)}`);
  return JSON.parse(r.stdout.trim().split("\n").at(-1) ?? "{}");
}

/** Runs the branch's parity cases on the box and commits their record files; an error text or null. */
async function runBranchParity(root: string, cases: string[], json: boolean): Promise<string | null> {
  const argv = [process.execPath, path.join(root, "tools", "openark.ts"), "parity", "run", ...cases];
  if (!json) console.log(`$ openark parity run ${cases.join(" ")}   (this branch changed what they cover; ~10 min on the box)`);
  const p = Bun.spawn(argv, { cwd: root, stdout: json ? "pipe" : "inherit", stderr: json ? "pipe" : "inherit", stdin: "ignore" });
  // Drain both pipes concurrently with the exit wait: in --json mode a parity run's output can
  // fill the pipe buffer and deadlock if nobody reads it until exited resolves.
  const drained = json && p.stdout && p.stderr
    ? Promise.all([new Response(p.stdout).text(), new Response(p.stderr).text()])
    : Promise.resolve(["", ""] as [string, string]);
  const [code, [so, se]] = await Promise.all([p.exited, drained]);
  const records = git(root, ["status", "--porcelain", "--untracked-files=all", "--", "tools/parity/records"]).out;
  if (records) {
    git(root, ["add", "--", "tools/parity/records"]);
    git(root, ["commit", "-q", "-m", `Parity record: ${cases.join(", ")}`, "--", "tools/parity/records"]);
  }
  if (code === 0) return null;
  const tail = json ? `${so}\n${se}`.split(/\r?\n/).filter(Boolean).slice(-15).join("\n") : "";
  return `openark parity run ${cases.join(" ")} exited ${code}${records ? " (its record is committed)" : ""}${tail ? `:\n${tail}` : ""}`;
}

export async function cmdReady(args: string[], cwd: string = process.cwd()): Promise<number> {
  const json = wantsJson(args);
  if (args.includes("--help") || args.includes("-h")) {
    console.log(`${readyUsage}\nRebase this worker branch on origin/main, run the fast checks (tools/check.ts), and print the SHA for the handoff report Commit: field. Refuses a dirty tree, branch main, detached HEAD, or a rebase already in progress.`);
    return 0;
  }
  let parsed: ReadyArgs;
  try {
    parsed = parseReadyArgs(args);
  } catch (e) {
    return commandError((e as Error).message, json);
  }
  const remote = remoteJobBlocker();
  if (remote) return commandError(`ready: ${remote}`, json, 1);
  const top = git(cwd, ["rev-parse", "--show-toplevel"]);
  if (top.code !== 0) return commandError("ready: not inside a git checkout", json, 1);
  const root = top.out;

  let facts = probeReadyFacts(root);
  let plan = planReady(facts, parsed);
  const fail = (message: string, code = 1, extra: Record<string, unknown> = {}) => {
    if (json) console.log(JSON.stringify({ ok: false, error: message, ...extra }, null, 1));
    else console.error(`openark ready: ${message}`);
    return code;
  };

  if (parsed.dryRun) {
    if (json) {
      console.log(JSON.stringify({
        ok: plan.blockers.length === 0, dryRun: true, branch: facts.branch, head: facts.head,
        base: facts.base, needsRebase: plan.needsRebase, blockers: plan.blockers, steps: plan.steps,
        checkCommand: [process.execPath, "tools/check.ts"],
      }, null, 1));
    } else {
      console.log(`ready plan (${root}):`);
      for (const s of plan.steps) console.log(`  ${s}`);
      console.log(`  branch: ${facts.branch ?? "(detached)"}  head: ${facts.head ?? "?"}  origin/main: ${facts.base ?? "(not fetched)"}`);
      for (const b of plan.blockers) console.log(`  BLOCKED: ${b}`);
    }
    return plan.blockers.length ? 1 : 0;
  }

  if (plan.blockers.length && facts.base) return fail(plan.blockers.join("; "), 1, { blockers: plan.blockers });
  if (plan.blockers.length && facts.head) {
    // Base-independent blockers (dirty/main/detached/rebase) fail before we touch the network.
    const baseIndependent = readyBlockers({ ...facts, base: facts.head, baseIsAncestor: true });
    if (baseIndependent.length) return fail(baseIndependent.join("; "), 1, { blockers: baseIndependent });
  }

  if (!parsed.noFetch) {
    const fetched = gitRun(root, ["fetch", "origin", "main"], json, "fetch origin main");
    if (fetched !== 0) return fail("git fetch origin main failed (offline? no origin?) — retry with --no-fetch to use the local origin/main", 1);
  }
  facts = probeReadyFacts(root);
  plan = planReady(facts, parsed);
  if (plan.blockers.length) return fail(plan.blockers.join("; "), 1, { blockers: plan.blockers });
  if (!facts.base) return fail("origin/main not found: fetch first (or check the remote)", 1);

  let rebased = false;
  if (plan.needsRebase) {
    const r = gitRun(root, ["rebase", "origin/main"], json, "rebase origin/main");
    if (r !== 0) {
      return fail("rebase on origin/main stopped (conflicts?): resolve them, `git add` the files, run `git rebase --continue`, then re-run `openark ready` — or `git rebase --abort` to back out", 1);
    }
    rebased = true;
  }

  if (!parsed.skipChecks) {
    let needs: ReturnType<typeof branchParityNeeds>;
    try {
      needs = branchParityNeeds(root);
    } catch (e) {
      return fail((e as Error).message, 1);
    }
    if (needs?.mainOwes.length && !json) console.log(`parity: main has no current record for ${needs.mainOwes.join(", ")}; this branch did not change what they cover, so it does not run them (whoever changed main does)`);
    if (needs?.run.length) {
      const err = await runBranchParity(root, needs.run, json);
      if (err) return fail(`${err}; fix it (or the box), then re-run ready`, 1);
    }
  }

  let checks: "pass" | "skipped" = "skipped";
  // check.ts records the content it passed on; the same tree after the rebase needs no second run.
  const reused = parsed.skipChecks ? null : passFor(root, contentTree(root), gateOs());
  if (reused) {
    checks = "pass";
    if (!json) console.log(`checks: tools/check.ts passed on this exact tree at ${reused.at} (${reused.wallS} s); not run again`);
  } else if (!parsed.skipChecks) {
    const checkArgv = [process.execPath, path.join(root, "tools", "check.ts")];
    if (!json) console.log(`$ ${checkArgv.join(" ")}`);
    // --json keeps stdout machine-only: capture the gate's output, surface its tail on failure.
    const proc = Bun.spawn(checkArgv, {
      cwd: root,
      stdout: json ? "pipe" : "inherit",
      stderr: json ? "pipe" : "inherit",
      stdin: json ? "ignore" : "inherit",
    });
    const tail = json
      ? await Promise.all([
          new Response(proc.stdout).text(),
          new Response(proc.stderr).text(),
        ]).then(([so, se]) => `${so}\n${se}`.split(/\r?\n/).filter(Boolean).slice(-15).join("\n"))
      : "";
    const code = await proc.exited;
    if (code !== 0) {
      if (tail) console.error(tail);
      return fail(`fast checks failed (tools/check.ts exited ${code}); fix them, then re-run ready`, code, { rebased });
    }
    checks = "pass";
  }

  const headRun = git(root, ["rev-parse", "HEAD"]);
  const sha = headRun.out;
  facts = probeReadyFacts(root);
  const onTop = facts.baseIsAncestor === true;
  const summary = {
    ok: true, sha, head: sha, base: facts.base, branch: facts.branch,
    rebased, alreadyOnTop: !rebased, onTopOfOriginMain: onTop,
    checks, checksReused: Boolean(reused),
  };
  if (json) console.log(JSON.stringify(summary, null, 1));
  else console.log(`ready: ${sha} on origin/main ${facts.base?.slice(0, 7) ?? "?"} (branch ${facts.branch}, ${rebased ? "rebased" : "already on top"}, checks ${checks}${reused ? " (reused)" : ""})`);
  return onTop ? 0 : 1;
}
