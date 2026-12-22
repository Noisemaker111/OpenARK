// Fail-closed freshness check for the panel frontend bundle embedded into `ark`
// via `include_str!` / `include_bytes!` (`crates/panel/src/routes/mod.rs`).
//
// Avoids raw mtime false positives on fresh git checkouts/worktrees (where git
// checks out `static/dist/` milliseconds before `web/src/`):
//   1. All embedded dist outputs must exist and be non-empty.
//   2. Inside a git repo:
//      - Dirty/untracked web inputs with no dirty dist output fail closed.
//      - Dirty web inputs alongside dirty dist outputs compare those live disk
//        mtimes (so editing `web/src/` again after a rebuild still fails).
//      - Clean working tree compares the last commits touching web inputs vs
//        dist outputs via `merge-base --is-ancestor`.
//   3. Outside a git repo (tarball/plain fixture): falls back to mtime comparison.
import { spawnSync } from "node:child_process";
import { existsSync, readdirSync, statSync } from "node:fs";
import { join, relative } from "node:path";

export const PANEL_WEB_INPUTS = [
  "crates/panel/web/src",
  "crates/panel/web/public",
  "crates/panel/web/index.html",
  "crates/panel/web/vite.config.ts",
  "crates/panel/web/tsconfig.json",
  "crates/panel/web/package.json",
  "crates/panel/web/bun.lock",
] as const;

export const PANEL_DIST_OUTPUTS = [
  "crates/panel/static/dist/index.html",
  "crates/panel/static/dist/assets/app.js",
  "crates/panel/static/dist/assets/app.css",
] as const;

export const PANEL_REBUILD_CMD = "openark vps web build";

export type PanelDistFailureReason =
  | "missing"
  | "dirty-unbuilt"
  | "stale-dirty"
  | "never-built"
  | "stale-commit"
  | "stale-mtime"
  | "git-error";

export type PanelDistCheckResult =
  | { ok: true; mode: "git" | "git-dirty-built" | "mtime" }
  | { ok: false; reason: PanelDistFailureReason; message: string; files?: string[] };

const norm = (p: string) => p.replace(/\\/g, "/").replace(/^\.\//, "");

function isWebInput(relFromEngine: string): boolean {
  const r = norm(relFromEngine);
  return PANEL_WEB_INPUTS.some((p) => (p.endsWith("/src") || p.endsWith("/public") ? r === p || r.startsWith(`${p}/`) : r === p));
}

function isDistOutput(relFromEngine: string): boolean {
  const r = norm(relFromEngine);
  return PANEL_DIST_OUTPUTS.includes(r as (typeof PANEL_DIST_OUTPUTS)[number]);
}

function runGit(engineDir: string, args: string[]): { status: number | null; stdout: string; stderr: string } {
  const r = spawnSync("git", ["-c", "core.fsmonitor=false", "--no-optional-locks", "-C", engineDir, ...args], {
    encoding: "utf8",
    maxBuffer: 16 * 1024 * 1024,
  });
  return { status: r.status, stdout: r.stdout ?? "", stderr: r.stderr ?? "" };
}

function collectFiles(absPath: string, out: string[]) {
  if (!existsSync(absPath)) return;
  const st = statSync(absPath);
  if (st.isFile()) {
    out.push(absPath);
    return;
  }
  if (!st.isDirectory()) return;
  for (const ent of readdirSync(absPath, { withFileTypes: true })) {
    if (ent.name === "node_modules" || ent.name === ".git") continue;
    collectFiles(join(absPath, ent.name), out);
  }
}

function formatFileList(files: string[]): string {
  const shown = files.slice(0, 5);
  return shown.join(", ") + (files.length > 5 ? ` (+${files.length - 5} more)` : "");
}

function commitSummary(engineDir: string, sha: string): string {
  const r = runGit(engineDir, ["log", "-1", "--format=%h %s", sha]);
  return r.status === 0 && r.stdout.trim() ? r.stdout.trim() : sha.slice(0, 9);
}

/** Parses `git status --porcelain=v1 -z` into raw repo-root-relative paths (handling renames/copies). */
function parsePorcelainZ(out: string): string[] {
  const entries = out.split("\0");
  const paths: string[] = [];
  for (let i = 0; i < entries.length; i++) {
    const rec = entries[i]!;
    if (rec.length < 4) continue;
    const xy = rec.slice(0, 2);
    paths.push(rec.slice(3));
    if ((xy[0] === "R" || xy[0] === "C") && i + 1 < entries.length && entries[i + 1]) {
      paths.push(entries[++i]!);
    }
  }
  return paths;
}

function fail(reason: PanelDistFailureReason, detail: string, files?: string[]): PanelDistCheckResult {
  const hint = reason === "git-error" ? "" : ` Run \`${PANEL_REBUILD_CMD}\` and commit crates/panel/static/dist/.`;
  return { ok: false, reason, message: `panel static/dist is stale (${detail}).${hint}`, files };
}

/**
 * Checks whether `crates/panel/static/dist/` is fresh relative to `crates/panel/web/` inputs.
 * `engineDir` is the `ark-render` directory.
 */
export function checkPanelDistFreshness(engineDir: string): PanelDistCheckResult {
  const missing: string[] = [];
  let minDistMtime = Infinity;
  for (const rel of PANEL_DIST_OUTPUTS) {
    const abs = join(engineDir, rel);
    if (!existsSync(abs)) {
      missing.push(`${rel} (missing)`);
      continue;
    }
    const st = statSync(abs);
    if (!st.isFile() || st.size === 0) {
      missing.push(`${rel} (empty)`);
      continue;
    }
    if (st.mtimeMs < minDistMtime) minDistMtime = st.mtimeMs;
  }
  if (missing.length > 0) {
    return fail("missing", `missing/empty embedded bundle file(s): ${missing.join(", ")}`, missing);
  }

  const inside = runGit(engineDir, ["rev-parse", "--show-toplevel", "--show-prefix"]);
  if (inside.status !== 0) {
    // Not a git repository: fall back to filesystem mtime comparison.
    let newestInputPath = "";
    let newestInputMtime = -Infinity;
    const inputFiles: string[] = [];
    for (const rel of PANEL_WEB_INPUTS) collectFiles(join(engineDir, rel), inputFiles);
    for (const abs of inputFiles) {
      const m = statSync(abs).mtimeMs;
      if (m > newestInputMtime) {
        newestInputMtime = m;
        newestInputPath = norm(relative(engineDir, abs));
      }
    }
    if (newestInputMtime > minDistMtime) {
      return fail("stale-mtime", `${newestInputPath} is newer than static/dist/`, [newestInputPath]);
    }
    return { ok: true, mode: "mtime" };
  }

  const [topLevelRaw = "", prefixRaw = ""] = inside.stdout.split(/\r?\n/);
  const topLevel = topLevelRaw.trim();
  const prefix = norm(prefixRaw.trim());
  const allPaths = [...PANEL_WEB_INPUTS, ...PANEL_DIST_OUTPUTS];

  const statusRes = runGit(engineDir, ["status", "--porcelain=v1", "-z", "--untracked-files=all", "--", ...allPaths]);
  if (statusRes.status !== 0) {
    return fail("git-error", `git status failed: ${statusRes.stderr.trim() || `exit ${statusRes.status}`}`);
  }

  const dirtyInputs: { rel: string; abs: string }[] = [];
  const dirtyOutputs: { rel: string; abs: string }[] = [];
  for (const repoRel of parsePorcelainZ(statusRes.stdout)) {
    const cleanRepoRel = norm(repoRel);
    if (prefix && !cleanRepoRel.startsWith(prefix)) continue;
    const rel = prefix ? cleanRepoRel.slice(prefix.length) : cleanRepoRel;
    const abs = join(topLevel, cleanRepoRel);
    if (isWebInput(rel)) dirtyInputs.push({ rel, abs });
    else if (isDistOutput(rel)) dirtyOutputs.push({ rel, abs });
  }

  if (dirtyInputs.length > 0) {
    if (dirtyOutputs.length === 0) {
      const rels = [...new Set(dirtyInputs.map((d) => d.rel))];
      return fail("dirty-unbuilt", `uncommitted web edit(s) without rebuilt static/dist/: ${formatFileList(rels)}`, rels);
    }
    let maxDirtyInputMtime = -Infinity;
    let newestDirtyInput = "";
    for (const d of dirtyInputs) {
      if (!existsSync(d.abs)) continue;
      const m = statSync(d.abs).mtimeMs;
      if (m > maxDirtyInputMtime) {
        maxDirtyInputMtime = m;
        newestDirtyInput = d.rel;
      }
    }
    let maxDirtyOutputMtime = -Infinity;
    for (const d of dirtyOutputs) {
      if (!existsSync(d.abs)) continue;
      const m = statSync(d.abs).mtimeMs;
      if (m > maxDirtyOutputMtime) maxDirtyOutputMtime = m;
    }
    if (maxDirtyInputMtime > maxDirtyOutputMtime) {
      return fail("stale-dirty", `${newestDirtyInput} was edited after the last static/dist/ rebuild`, [newestDirtyInput]);
    }
    return { ok: true, mode: "git-dirty-built" };
  }

  // Clean web inputs with freshly rebuilt (uncommitted) dist outputs pass.
  if (dirtyOutputs.length > 0) {
    return { ok: true, mode: "git-dirty-built" };
  }

  const webLog = runGit(engineDir, ["log", "-1", "--format=%H", "HEAD", "--", ...PANEL_WEB_INPUTS]);
  if (webLog.status !== 0) {
    return fail("git-error", `git log (web inputs) failed: ${webLog.stderr.trim() || `exit ${webLog.status}`}`);
  }
  const distLog = runGit(engineDir, ["log", "-1", "--format=%H", "HEAD", "--", ...PANEL_DIST_OUTPUTS]);
  if (distLog.status !== 0) {
    return fail("git-error", `git log (static/dist) failed: ${distLog.stderr.trim() || `exit ${distLog.status}`}`);
  }

  const webCommit = webLog.stdout.trim();
  const distCommit = distLog.stdout.trim();
  if (!webCommit) return { ok: true, mode: "git" };
  if (!distCommit) {
    return fail("never-built", `web sources committed at ${commitSummary(engineDir, webCommit)}, but static/dist/ is not in git`);
  }
  if (webCommit === distCommit) return { ok: true, mode: "git" };

  const anc = runGit(engineDir, ["merge-base", "--is-ancestor", webCommit, distCommit]);
  if (anc.status === 0) return { ok: true, mode: "git" };
  if (anc.status === 1) {
    return fail(
      "stale-commit",
      `web sources changed in ${commitSummary(engineDir, webCommit)}, while static/dist/ was last updated in ${commitSummary(engineDir, distCommit)}`,
    );
  }
  return fail("git-error", `git merge-base failed: ${anc.stderr.trim() || `exit ${anc.status}`}`);
}
