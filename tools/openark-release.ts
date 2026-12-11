// openark-release.ts — Safe one-button release dispatcher (`openark release [--bump minor|patch]`).
// Refuses unless on a clean `main` branch whose HEAD matches `origin/main`, then triggers
// `.github/workflows/release.yml` via `gh workflow run` and prints the run URL.

export const RELEASE_WORKFLOW = "release.yml";
export const RELEASE_REPO = "Noisemaker111/OpenARK";
export const releaseUsage = "openark release [--bump minor|patch] [--dry-run] [--json]";

export type ReleaseBump = "minor" | "patch";

export interface ReleasePlan {
  bump: ReleaseBump;
  branch: string;
  head: string;
  originMain: string;
  clean: boolean;
  argv: string[];
}

function runSync(argv: string[], cwd: string): { code: number; stdout: string; stderr: string } {
  const r = Bun.spawnSync(argv, { cwd, stdout: "pipe", stderr: "pipe" });
  return {
    code: r.exitCode,
    stdout: new TextDecoder().decode(r.stdout ?? new Uint8Array()).trim(),
    stderr: new TextDecoder().decode(r.stderr ?? new Uint8Array()).trim(),
  };
}

export function parseReleaseArgs(args: string[]): { bump: ReleaseBump; dryRun: boolean; json: boolean } {
  let bump: ReleaseBump = "minor";
  let dryRun = false;
  let json = false;
  for (let i = 0; i < args.length; i++) {
    const a = args[i]!;
    if (a === "--dry-run") {
      dryRun = true;
    } else if (a === "--json") {
      json = true;
    } else if (a === "--bump") {
      const val = args[++i];
      if (val !== "minor" && val !== "patch") {
        throw new Error(`--bump must be "minor" or "patch" (got "${val ?? ""}")`);
      }
      bump = val;
    } else if (a.startsWith("--bump=")) {
      const val = a.slice("--bump=".length);
      if (val !== "minor" && val !== "patch") {
        throw new Error(`--bump must be "minor" or "patch" (got "${val}")`);
      }
      bump = val;
    } else {
      throw new Error(`unknown option "${a}". Usage: ${releaseUsage}`);
    }
  }
  return { bump, dryRun, json };
}

/** Validates that `cwd` is on a clean `main` branch matching `origin/main`, returning the release dispatch plan. */
export function checkReleasePreconditions(cwd: string, bump: ReleaseBump): ReleasePlan {
  const branchRes = runSync(["git", "rev-parse", "--abbrev-ref", "HEAD"], cwd);
  if (branchRes.code !== 0) {
    throw new Error(`not a git repository: ${branchRes.stderr || branchRes.stdout}`);
  }
  const branch = branchRes.stdout;
  if (branch !== "main") {
    throw new Error(`refusing to release from branch "${branch}"; switch to a clean main matching origin/main`);
  }

  const statusRes = runSync(["git", "status", "--porcelain"], cwd);
  if (statusRes.code !== 0) {
    throw new Error(`git status failed: ${statusRes.stderr}`);
  }
  if (statusRes.stdout.length > 0) {
    throw new Error("refusing to release from a dirty working tree; commit or stash changes first");
  }

  const fetchRes = runSync(["git", "fetch", "origin", "main", "--quiet"], cwd);
  if (fetchRes.code !== 0) {
    throw new Error(`failed to fetch origin/main: ${fetchRes.stderr || fetchRes.stdout}`);
  }

  const headRes = runSync(["git", "rev-parse", "HEAD"], cwd);
  const originRes = runSync(["git", "rev-parse", "origin/main"], cwd);
  if (headRes.code !== 0 || originRes.code !== 0) {
    throw new Error("failed resolving HEAD or origin/main commit SHA");
  }
  const head = headRes.stdout;
  const originMain = originRes.stdout;
  if (head !== originMain) {
    throw new Error(
      `refusing to release: local main (${head.slice(0, 12)}) does not match origin/main (${originMain.slice(0, 12)})`,
    );
  }

  return {
    bump,
    branch,
    head,
    originMain,
    clean: true,
    argv: [
      "gh",
      "workflow",
      "run",
      RELEASE_WORKFLOW,
      "--repo",
      RELEASE_REPO,
      "--ref",
      "main",
      "-f",
      `bump=${bump}`,
    ],
  };
}

export async function cmdRelease(args: string[], repoRoot: string): Promise<number> {
  const wantsJson = args.includes("--json");
  let parsed: { bump: ReleaseBump; dryRun: boolean; json: boolean };
  try {
    parsed = parseReleaseArgs(args);
  } catch (e) {
    const msg = (e as Error).message;
    if (wantsJson) console.log(JSON.stringify({ error: msg }));
    else console.error(`openark release: ${msg}`);
    return 2;
  }

  let plan: ReleasePlan;
  try {
    plan = checkReleasePreconditions(repoRoot, parsed.bump);
  } catch (e) {
    const msg = (e as Error).message;
    if (parsed.json) console.log(JSON.stringify({ error: msg }));
    else console.error(`openark release: ${msg}`);
    return 1;
  }

  if (parsed.dryRun) {
    if (parsed.json) {
      console.log(JSON.stringify({ action: "dry-run", ...plan }, null, 1));
    } else {
      console.log(`Ready to release main @ ${plan.head.slice(0, 12)} (bump=${plan.bump})`);
      console.log(`argv: ${JSON.stringify(plan.argv)}`);
    }
    return 0;
  }

  const ghBin = Bun.which("gh");
  if (!ghBin) {
    const msg = "gh CLI not found on PATH";
    if (parsed.json) console.log(JSON.stringify({ error: msg }));
    else console.error(`openark release: ${msg}`);
    return 1;
  }

  const trigger = runSync([ghBin, ...plan.argv.slice(1)], repoRoot);
  if (trigger.code !== 0) {
    const msg = `gh workflow run failed: ${trigger.stderr || trigger.stdout}`;
    if (parsed.json) console.log(JSON.stringify({ error: msg }));
    else console.error(`openark release: ${msg}`);
    return 1;
  }

  const list = runSync(
    [
      ghBin,
      "run",
      "list",
      "--repo",
      RELEASE_REPO,
      "--workflow",
      RELEASE_WORKFLOW,
      "--branch",
      "main",
      "--event",
      "workflow_dispatch",
      "--limit",
      "5",
      "--json",
      "databaseId,url,headSha,status,createdAt",
    ],
    repoRoot,
  );
  let runUrl = `https://github.com/${RELEASE_REPO}/actions/workflows/${RELEASE_WORKFLOW}`;
  if (list.code === 0 && list.stdout) {
    try {
      const runs = JSON.parse(list.stdout) as Array<{ url?: string; headSha?: string }>;
      const match = runs.find((r) => r.headSha === plan.head) ?? runs[0];
      if (match?.url) runUrl = match.url;
    } catch {
      // fall back to workflow page URL
    }
  }

  if (parsed.json) {
    console.log(
      JSON.stringify(
        { action: "dispatched", bump: plan.bump, head: plan.head, url: runUrl },
        null,
        1,
      ),
    );
  } else {
    console.log(`Dispatched OpenARK release (bump=${plan.bump}) for main @ ${plan.head.slice(0, 12)}`);
    console.log(`Run URL: ${runUrl}`);
  }
  return 0;
}
