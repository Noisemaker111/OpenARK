// HEAD-only deploy (`vps.ts deploy`).
import { spawnSync } from "node:child_process";
import { checkPanelDistFreshness } from "../lib/panel-dist.ts";
import { REPO } from "../lib/ssh.ts";
import { runUsersSeeCheck } from "../check-users-see.ts";

/** Runs the "Users see:" check over what a deploy would push; true when it passes. */
export function usersSeeCheck(): boolean {
  const arkTip = spawnSync("git", ["rev-parse", "--verify", "refs/remotes/ark/rust-renderer"], { cwd: REPO, encoding: "utf8" });
  const tip = arkTip.status === 0 ? arkTip.stdout.trim() : "";
  // In-process, one `git log` for the whole range (no cold `bun` subprocess).
  return runUsersSeeCheck(tip ? { range: `${tip}..HEAD` } : { commit: "HEAD" }, REPO);
}

export function cmdDeploy(args: string[]) {
  const dryRun = args.includes("--dry-run");
  const t0 = performance.now();

  const git = (gargs: string[]) => spawnSync("git", gargs, { cwd: REPO, encoding: "utf8" });
  const branch = git(["rev-parse", "--abbrev-ref", "HEAD"]).stdout.trim();
  const sha = git(["rev-parse", "--short", "HEAD"]).stdout.trim();
  const subject = git(["log", "-1", "--pretty=%s", "HEAD"]).stdout.trim();
  const status = git(["status", "--porcelain"]).stdout.trim();

  console.log(`[deploy] branch=${branch} committed HEAD=${sha} ("${subject}")`);
  if (status) {
    const dirtyLines = status.split("\n").filter(Boolean);
    console.error(`[deploy] REFUSED: working tree has ${dirtyLines.length} uncommitted/untracked file(s):`);
    for (const l of dirtyLines.slice(0, 12)) console.error(`  ${l}`);
    if (dirtyLines.length > 12) console.error(`  ... and ${dirtyLines.length - 12} more`);
    console.error(
      "[deploy] Deploys must run from a clean committed checkout, never a dirty shared working tree.\n" +
        "         Commit/clean your tree or deploy from a clean worktree: git worktree add --detach ../ark-deploy HEAD",
    );
    process.exit(1);
  }

  if (!usersSeeCheck()) {
    console.error("[deploy] REFUSED: user-visible change check failed.");
    process.exit(1);
  }

  const dist = checkPanelDistFreshness(REPO);
  if (!dist.ok) {
    console.error(`[deploy] REFUSED: ${dist.message}`);
    process.exit(1);
  }

  console.log("[deploy] deploying committed HEAD only (git push ark HEAD:rust-renderer)");
  if (dryRun) {
    console.log("[deploy] --dry-run: clean tree + Users-see check passed; skipped push");
    return;
  }

  const push = spawnSync("git", ["push", "ark", "HEAD:rust-renderer"], { cwd: REPO, stdio: "inherit" });
  const ms = Math.round(performance.now() - t0);
  console.log(`[deploy] finished in ${(ms / 1000).toFixed(2)}s (exit ${push.status})`);
  process.exit(push.status ?? 1);
}
