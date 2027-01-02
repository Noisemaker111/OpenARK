#!/usr/bin/env bun
/**
 * Unified, fast, atomic, flock-safe incremental rescore for OpenARK.
 *
 * Replaces the manual 6-step copy/score/delete/hand-edit ritual with one command:
 *   openark score [--incremental] [--side=server|client|both] [--refresh-answers]
 *                 [--background] [--force] [--dry-run] [--json]
 *
 * - Plans affected sides via `tools/score-paths.py` and `tools/answer-cache.py plan`.
 * - Reuses content-hash cached scorer binaries from OPENARK_SCORERS_CACHE
 *   (/insta_volume/box-cache/openark-scorers).
 * - Persists `blood lint --dead` span caches under OPENARK_SCORERS_CACHE/dead-cache/
 *   so unchanged packages skip the multi-minute dead-code lint even across restarts.
 * - Ephemerally symlinks persisted verdicts from OPENARK_SCORES_DIR/verdicts/ under a
 *   kernel flock and cleans up strictly in a `finally` block.
 * - Atomically updates latest/{server-score.json,client-score.json,summary.json,SHA256SUMS}
 *   and appends history.jsonl only when a side's commit or score changes.
 */
import { createHash } from "node:crypto";
import {
  appendFileSync,
  closeSync,
  copyFileSync,
  existsSync,
  linkSync,
  lstatSync,
  mkdirSync,
  openSync,
  readdirSync,
  readFileSync,
  renameSync,
  rmSync,
  statSync,
  unlinkSync,
  writeFileSync,
} from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

export type Side = "server" | "client";
export type SideChoice = Side | "both";

export interface ScoreOptions {
  repoRoot: string;
  scoresDir: string;
  toolsCache: string;
  scorersCache: string;
  side: SideChoice;
  incremental: boolean;
  refreshAnswers: boolean;
  background: boolean;
  force: boolean;
  dryRun: boolean;
  json: boolean;
  locked: boolean;
}

export interface ScorePart {
  name: string;
  matched: number;
  present: number;
  partly?: number;
  total: number;
  leftOut?: number;
}

export interface SideScore {
  product: string;
  matched: number;
  present: number;
  partly?: number;
  total: number;
  parts: ScorePart[];
  commit: string;
  scriptCommit: string;
  at: string;
}

export interface AnswerPlanSummary {
  runCount: number;
  total: number;
  cachedCount: number;
  needSteam: string[];
  reason: string;
}

export interface SidePlan {
  side: Side;
  needed: boolean;
  reason: string;
  previousCommit: string;
  changedFiles: string[];
  answerPlan: AnswerPlanSummary | null;
  verdictsReady: boolean;
  missingVerdicts: string[];
  scorerKey: string;
  scorerCached: boolean;
}

export interface ScorePlan {
  head: string;
  scriptCommit: string;
  scoresDir: string;
  scorersCache: string;
  toolsCache: string;
  sides: SidePlan[];
}

export interface ScoreResult {
  plan: ScorePlan;
  updatedSides: Side[];
  skippedSides: Side[];
  elapsedMs: number;
  scores: Partial<Record<Side, SideScore>>;
}

const DEFAULT_SCORES_DIR = "/insta_volume/openark-feature-proof/scores";
const DEFAULT_TOOLS_CACHE = "/insta_volume/box-cache/openark-tools";
const DEFAULT_SCORERS_CACHE = "/insta_volume/box-cache/openark-scorers";
const DEFAULT_CLIENT_ASSETS = "/insta_volume/box-cache/openark-client-assets";

export function defaultPaths(env: NodeJS.ProcessEnv = process.env) {
  return {
    scoresDir: env.OPENARK_SCORES_DIR || DEFAULT_SCORES_DIR,
    toolsCache: env.OPENARK_TOOLS_CACHE || DEFAULT_TOOLS_CACHE,
    scorersCache: env.OPENARK_SCORERS_CACHE || DEFAULT_SCORERS_CACHE,
  };
}

export function atomicWriteFile(filePath: string, content: string | Uint8Array): void {
  const dir = path.dirname(filePath);
  mkdirSync(dir, { recursive: true });
  const tmp = path.join(dir, `.${path.basename(filePath)}.${process.pid}.${Date.now()}.part`);
  try {
    writeFileSync(tmp, content);
    renameSync(tmp, filePath);
  } catch (err) {
    try {
      rmSync(tmp, { force: true });
    } catch {
      // ignore cleanup error
    }
    throw err;
  }
}

export function readJsonSafe<T = Record<string, unknown>>(filePath: string): T | null {
  try {
    return JSON.parse(readFileSync(filePath, "utf8")) as T;
  } catch {
    return null;
  }
}

function runSync(
  cmd: string[],
  opts: { cwd?: string; env?: NodeJS.ProcessEnv; inherit?: boolean } = {},
): { exitCode: number; stdout: string; stderr: string } {
  const proc = Bun.spawnSync(cmd, {
    cwd: opts.cwd,
    env: opts.env ?? process.env,
    stdout: opts.inherit ? "inherit" : "pipe",
    stderr: opts.inherit ? "inherit" : "pipe",
  });
  return {
    exitCode: proc.exitCode ?? 1,
    stdout: proc.stdout ? new TextDecoder().decode(proc.stdout) : "",
    stderr: proc.stderr ? new TextDecoder().decode(proc.stderr) : "",
  };
}

export function gitHead(repoRoot: string): string {
  const res = runSync(["git", "-C", repoRoot, "rev-parse", "HEAD"]);
  return res.exitCode === 0 ? res.stdout.trim() : "";
}

export function gitChangedFiles(repoRoot: string, baseCommit: string, headCommit: string): string[] | null {
  if (!baseCommit || !headCommit) return null;
  if (baseCommit === headCommit) return [];
  const res = runSync(["git", "-C", repoRoot, "diff", "--name-only", baseCommit, headCommit]);
  if (res.exitCode !== 0) return null;
  return res.stdout
    .split(/\r?\n/)
    .map((s) => s.trim())
    .filter(Boolean);
}

/** Match a repo-relative path against `tools/score-paths.py` prefixes. */
export function pathMatchesAnyPrefix(relPath: string, prefixes: string[]): boolean {
  const norm = relPath.replace(/\\/g, "/").replace(/^\.\//, "");
  return prefixes.some((raw) => {
    const p = raw.replace(/\\/g, "/").replace(/\/+$/, "");
    if (!p) return false;
    return norm === p || norm.startsWith(`${p}/`);
  });
}

export function loadScorePathPrefixes(repoRoot: string, side: Side): string[] {
  const script = path.join(repoRoot, "tools", "score-paths.py");
  if (!existsSync(script)) return [];
  const res = runSync(["python3", script, side], { cwd: repoRoot });
  if (res.exitCode !== 0) return [];
  return res.stdout
    .split(/\r?\n/)
    .map((s) => s.trim())
    .filter(Boolean);
}

/** Compute deterministic content-hash key for ark-server-list or ark-client-list scorer binary. */
export function computeScorerKey(repoRoot: string, side: Side, bloodVersion: string): string {
  const pkgDir = side === "server" ? "ark-server-list" : "ark-client-list";
  const hash = createHash("sha256");
  hash.update(`scorer=${pkgDir}\nblood=${bloodVersion}\nprofile=dev\n`);
  const candidates: string[] = [];
  const rootPkg = path.join(repoRoot, pkgDir);
  if (existsSync(rootPkg)) {
    const walk = (dir: string): void => {
      for (const ent of readdirSync(dir, { withFileTypes: true })) {
        if (ent.name === ".blood" || ent.name === "node_modules") continue;
        const full = path.join(dir, ent.name);
        if (ent.isDirectory()) walk(full);
        else if (ent.name.endsWith(".blood") || ent.name === "package.lock") {
          candidates.push(full);
        }
      }
    };
    walk(rootPkg);
  }
  for (const extra of ["workspace.blood", "package.lock"]) {
    const full = path.join(repoRoot, extra);
    if (existsSync(full)) candidates.push(full);
  }
  candidates.sort();
  for (const file of candidates) {
    const rel = path.relative(repoRoot, file).replace(/\\/g, "/");
    hash.update(`${rel}\0`);
    hash.update(readFileSync(file));
    hash.update("\0");
  }
  return hash.digest("hex").slice(0, 12);
}

export function getBloodVersion(): string {
  const res = runSync(["blood", "--version"]);
  return res.exitCode === 0 ? res.stdout.trim() : "unknown";
}

export function findCachedScorer(scorersCache: string, side: Side, key: string): string | null {
  const prefix = side === "server" ? "ark-server-list" : "ark-client-list";
  const exact = path.join(scorersCache, `${prefix}-${key}`);
  if (existsSync(exact)) {
    try {
      const st = statSync(exact);
      if (st.isFile() && (st.mode & 0o111) !== 0) return exact;
    } catch {
      // ignore
    }
  }
  return null;
}

export function ensureScorerBinary(
  repoRoot: string,
  scorersCache: string,
  side: Side,
  key: string,
): { binPath: string; rebuilt: boolean } {
  const existing = findCachedScorer(scorersCache, side, key);
  if (existing) return { binPath: existing, rebuilt: false };

  const pkgDir = side === "server" ? "ark-server-list" : "ark-client-list";
  mkdirSync(scorersCache, { recursive: true });
  const target = path.join(scorersCache, `${pkgDir}-${key}`);
  const tmp = path.join(scorersCache, `.${pkgDir}-${key}.${process.pid}.part`);
  try {
    const buildRes = runSync(["blood", "build", "--dev", pkgDir, "-o", tmp], {
      cwd: repoRoot,
      env: { ...process.env, BLOOD_OFFLINE: process.env.BLOOD_OFFLINE ?? "1" },
    });
    if (buildRes.exitCode !== 0) {
      throw new Error(`failed to build ${pkgDir}: ${buildRes.stderr || buildRes.stdout}`);
    }
    renameSync(tmp, target);
    return { binPath: target, rebuilt: true };
  } catch (err) {
    try {
      rmSync(tmp, { force: true });
    } catch {
      // ignore
    }
    throw err;
  }
}

/**
 * Persists `/var/tmp/ark-{server,client}-list-dead` into `scorersCache/dead-cache/{server,client}`
 * so `blood lint --dead` span caches survive `/var/tmp` wipes and are shared across worktrees.
 */
export function ensurePersistentDeadCache(scorersCache: string, side: Side): void {
  const varTmpPath = `/var/tmp/ark-${side}-list-dead`;
  const persistDir = path.join(scorersCache, "dead-cache", side);
  try {
    mkdirSync(persistDir, { recursive: true });
    let exists = false;
    let isLink = false;
    try {
      const lst = lstatSync(varTmpPath);
      exists = true;
      isLink = lst.isSymbolicLink();
    } catch {
      exists = false;
    }
    if (!exists) {
      symlinkSync(persistDir, varTmpPath);
      return;
    }
    if (isLink) return;
    // Real dir already exists: copy any .tsv cache entries both ways so neither side loses spans.
    for (const ent of readdirSync(varTmpPath)) {
      if (!ent.endsWith(".tsv")) continue;
      const src = path.join(varTmpPath, ent);
      const dst = path.join(persistDir, ent);
      if (!existsSync(dst)) {
        atomicWriteFile(dst, readFileSync(src));
      }
    }
    for (const ent of readdirSync(persistDir)) {
      if (!ent.endsWith(".tsv")) continue;
      const src = path.join(persistDir, ent);
      const dst = path.join(varTmpPath, ent);
      if (!existsSync(dst)) {
        atomicWriteFile(dst, readFileSync(src));
      }
    }
  } catch {
    // Non-fatal: scorer will still run with default cache location.
  }
}

export function verdictMappingsForSide(scoresDir: string, side: Side): Array<{ target: string; source: string }> {
  const vdir = path.join(scoresDir, "verdicts");
  if (side === "server") {
    return [
      { target: "stock-answers/verdicts.tsv", source: path.join(vdir, "server", "verdicts.tsv") },
      { target: "stock-answers/verdicts-by-value.tsv", source: path.join(vdir, "server", "verdicts-by-value.tsv") },
      { target: "stock-answers/replication-verdicts.tsv", source: path.join(vdir, "server", "replication-verdicts.tsv") },
      { target: "stock-answers/script-verdicts.tsv", source: path.join(vdir, "script-verdicts", "verdicts.tsv") },
    ];
  }
  return [
    { target: "client-answers/verdicts.tsv", source: path.join(vdir, "client", "verdicts.tsv") },
    { target: "client-answers/script-verdicts.tsv", source: path.join(vdir, "script-verdicts", "client-verdicts.tsv") },
    { target: "stock-answers/script-verdicts.tsv", source: path.join(vdir, "script-verdicts", "verdicts.tsv") },
  ];
}

export function missingVerdictSources(scoresDir: string, side: Side): string[] {
  return verdictMappingsForSide(scoresDir, side)
    .filter((m) => !existsSync(m.source))
    .map((m) => m.source);
}

/**
 * Temporarily symlink persisted verdict files into the repo for a scorer run,
 * then restore the exact prior state (never clobbering pre-existing files).
 */
export function withEphemeralVerdicts<T>(
  repoRoot: string,
  scoresDir: string,
  side: Side,
  fn: () => T,
): T {
  const mappings = verdictMappingsForSide(scoresDir, side);
  const backups: Array<{ absTarget: string; backupPath: string | null; createdLink: boolean }> = [];
  try {
    for (const m of mappings) {
      if (!existsSync(m.source)) {
        throw new Error(`missing persisted verdict file: ${m.source}`);
      }
      const absTarget = path.join(repoRoot, m.target);
      mkdirSync(path.dirname(absTarget), { recursive: true });
      let backupPath: string | null = null;
      let existed = false;
      try {
        lstatSync(absTarget);
        existed = true;
      } catch {
        existed = false;
      }
      if (existed) {
        backupPath = `${absTarget}.score-bak-${process.pid}`;
        renameSync(absTarget, backupPath);
      }
      try {
        linkSync(m.source, absTarget);
      } catch {
        copyFileSync(m.source, absTarget);
      }
      backups.push({ absTarget, backupPath, createdLink: true });
    }
    return fn();
  } finally {
    for (let i = backups.length - 1; i >= 0; i--) {
      const b = backups[i]!;
      try {
        if (b.createdLink) unlinkSync(b.absTarget);
      } catch {
        // ignore
      }
      if (b.backupPath) {
        try {
          renameSync(b.backupPath, b.absTarget);
        } catch {
          // ignore
        }
      }
    }
  }
}

export function readScriptCommit(scoresDir: string): string {
  const score = readJsonSafe<{ commit?: string }>(path.join(scoresDir, "verdicts", "script-verdicts", "score.json"));
  return typeof score?.commit === "string" ? score.commit : "";
}

export function runAnswerPlan(repoRoot: string, scoresDir: string, side: Side, prevCommit: string): AnswerPlanSummary | null {
  const script = path.join(repoRoot, "tools", "answer-cache.py");
  const cacheDir = path.join(scoresDir, "verdicts", side);
  const indexPath = path.join(cacheDir, "index.json");
  if (!existsSync(script) || !existsSync(indexPath)) return null;
  const nproc = String(os.cpus().length || 4);
  const res = runSync(["python3", script, "plan", side, cacheDir, prevCommit, nproc], { cwd: repoRoot });
  if (res.exitCode !== 0) return null;
  const plan = readJsonSafe<{
    run_count?: number;
    total?: number;
    cached_count?: number;
    need_steam?: string[];
    reason?: string;
  }>(path.join(cacheDir, "plan.json"));
  if (!plan || typeof plan.run_count !== "number" || typeof plan.total !== "number") return null;
  return {
    runCount: plan.run_count,
    total: plan.total,
    cachedCount: plan.cached_count ?? Math.max(0, plan.total - plan.run_count),
    needSteam: Array.isArray(plan.need_steam) ? plan.need_steam : [],
    reason: plan.reason ?? "",
  };
}

export function computePlan(opts: ScoreOptions): ScorePlan {
  const head = gitHead(opts.repoRoot);
  const scriptCommit = readScriptCommit(opts.scoresDir);
  const summary = readJsonSafe<{
    commit?: string;
    scriptCommit?: string;
  }>(path.join(opts.scoresDir, "latest", "summary.json"));
  const bloodVersion = getBloodVersion();
  const requested: Side[] = opts.side === "both" ? ["server", "client"] : [opts.side];
  const sides: SidePlan[] = [];

  for (const side of requested) {
    const sideScore = readJsonSafe<Partial<SideScore>>(path.join(opts.scoresDir, "latest", `${side}-score.json`));
    const previousCommit =
      (typeof sideScore?.commit === "string" && sideScore.commit) ||
      (typeof summary?.commit === "string" && summary.commit) ||
      "";
    const previousScriptCommit =
      (typeof sideScore?.scriptCommit === "string" && sideScore.scriptCommit) ||
      (typeof summary?.scriptCommit === "string" && summary.scriptCommit) ||
      "";
    const changed = gitChangedFiles(opts.repoRoot, previousCommit, head);
    const prefixes = loadScorePathPrefixes(opts.repoRoot, side);
    const relevantChanged = changed ? changed.filter((f) => pathMatchesAnyPrefix(f, prefixes)) : [];
    const scriptChanged = Boolean(scriptCommit && previousScriptCommit && scriptCommit !== previousScriptCommit);
    const answerPlan =
      opts.refreshAnswers && opts.incremental && !opts.force
        ? runAnswerPlan(opts.repoRoot, opts.scoresDir, side, previousCommit)
        : null;
    const missingVerdicts = missingVerdictSources(opts.scoresDir, side);
    const scorerKey = computeScorerKey(opts.repoRoot, side, bloodVersion);
    const scorerCached = findCachedScorer(opts.scorersCache, side, scorerKey) !== null;

    let needed = false;
    let reason = "up to date";
    if (opts.force || !opts.incremental) {
      needed = true;
      reason = opts.force ? "forced" : "full run";
    } else if (!previousCommit || changed === null) {
      needed = true;
      reason = "no prior scored commit";
    } else if (scriptChanged) {
      needed = true;
      reason = `script verdicts updated (${previousScriptCommit.slice(0, 9)} -> ${scriptCommit.slice(0, 9)})`;
    } else if (relevantChanged.length > 0) {
      needed = true;
      reason = `${relevantChanged.length} score-affecting file(s) changed since ${previousCommit.slice(0, 9)}`;
    } else if (answerPlan && answerPlan.runCount > 0) {
      needed = true;
      reason = `${answerPlan.runCount}/${answerPlan.total} answer sheet(s) changed`;
    }

    sides.push({
      side,
      needed,
      reason,
      previousCommit,
      changedFiles: relevantChanged,
      answerPlan,
      verdictsReady: missingVerdicts.length === 0,
      missingVerdicts,
      scorerKey,
      scorerCached,
    });
  }

  return {
    head,
    scriptCommit,
    scoresDir: opts.scoresDir,
    scorersCache: opts.scorersCache,
    toolsCache: opts.toolsCache,
    sides,
  };
}

function pct(matched: number, total: number): number {
  if (total <= 0) return 0;
  return Math.round((matched / total) * 10000) / 100;
}

function diffParts(prevParts: ScorePart[] | undefined, curParts: ScorePart[]) {
  if (!prevParts || prevParts.length === 0) return [];
  const prevMap = new Map(prevParts.map((p) => [p.name, p]));
  const changed = [];
  for (const cur of curParts) {
    const prev = prevMap.get(cur.name);
    if (!prev) continue;
    const dm = cur.matched - prev.matched;
    const dp = cur.present - prev.present;
    const dt = cur.total - prev.total;
    if (dm !== 0 || dp !== 0 || dt !== 0) {
      changed.push({
        name: cur.name,
        previous_refresh: { matched: prev.matched, present: prev.present, total: prev.total },
        current: { matched: cur.matched, present: cur.present, total: cur.total },
        delta_matched: dm,
        delta_present: dp,
        delta_total: dt,
      });
    }
  }
  return changed;
}

export function writeSha256Sums(latestDir: string): void {
  const entries = readdirSync(latestDir, { withFileTypes: true })
    .filter((e) => e.isFile() && e.name !== "SHA256SUMS" && !e.name.endsWith(".part"))
    .map((e) => e.name)
    .sort();
  const lines: string[] = [];
  for (const name of entries) {
    const data = readFileSync(path.join(latestDir, name));
    const digest = createHash("sha256").update(data).digest("hex");
    lines.push(`${digest}  ${name}`);
  }
  atomicWriteFile(path.join(latestDir, "SHA256SUMS"), `${lines.join("\n")}\n`);
}

export function appendHistoryIfChanged(
  scoresDir: string,
  side: Side,
  score: SideScore,
): boolean {
  const historyPath = path.join(scoresDir, "history.jsonl");
  let last: { side?: string; matched?: number; total?: number; commit?: string } | null = null;
  if (existsSync(historyPath)) {
    const lines = readFileSync(historyPath, "utf8").split(/\r?\n/).filter(Boolean);
    for (let i = lines.length - 1; i >= 0; i--) {
      try {
        const parsed = JSON.parse(lines[i]!) as { side?: string; matched?: number; total?: number; commit?: string };
        if (parsed.side === side) {
          last = parsed;
          break;
        }
      } catch {
        // ignore malformed line
      }
    }
  }
  if (last && last.commit === score.commit && last.matched === score.matched && last.total === score.total) {
    return false;
  }
  const entry = JSON.stringify({
    side,
    ts_ms: Date.parse(score.at) || Date.now(),
    matched: score.matched,
    total: score.total,
    commit: score.commit,
  });
  mkdirSync(scoresDir, { recursive: true });
  appendFileSync(historyPath, `${entry}\n`);
  return true;
}

export function publishScoresAtomic(
  scoresDir: string,
  head: string,
  scriptCommit: string,
  updated: Partial<Record<Side, SideScore>>,
  atIso: string = new Date().toISOString().replace(/\.\d{3}Z$/, "Z"),
): void {
  const latestDir = path.join(scoresDir, "latest");
  mkdirSync(latestDir, { recursive: true });

  const oldSummary = readJsonSafe<Record<string, unknown>>(path.join(latestDir, "summary.json")) ?? {};
  const oldServer = readJsonSafe<SideScore>(path.join(latestDir, "server-score.json"));
  const oldClient = readJsonSafe<SideScore>(path.join(latestDir, "client-score.json"));

  const nextSummary: Record<string, unknown> = {
    ...oldSummary,
    commit: head || oldSummary.commit || "",
    previous_refresh_commit: oldSummary.commit ?? "",
    scriptCommit: scriptCommit || oldSummary.scriptCommit || "",
    at: atIso,
  };

  for (const side of ["server", "client"] as const) {
    const fresh = updated[side];
    if (!fresh) continue;
    const prev = side === "server" ? oldServer : oldClient;
    atomicWriteFile(path.join(latestDir, `${side}-score.json`), `${JSON.stringify(fresh, null, 2)}\n`);

    const prevBlock = (oldSummary[side] as Record<string, unknown> | undefined) ?? {};
    const curMissing = Math.max(0, fresh.total - fresh.matched - fresh.present);
    const curStats = {
      matched: fresh.matched,
      present: fresh.present,
      missing: curMissing,
      total: fresh.total,
      pct: pct(fresh.matched, fresh.total),
    };
    const prevStats = prev
      ? {
          matched: prev.matched,
          present: prev.present,
          missing: Math.max(0, prev.total - prev.matched - prev.present),
          total: prev.total,
          pct: pct(prev.matched, prev.total),
        }
      : curStats;

    if (side === "server") {
      const base = (prevBlock.baseline as { matched?: number; present?: number; missing?: number; total?: number } | undefined) ?? curStats;
      nextSummary.server = {
        ...prevBlock,
        baseline: base,
        previous_refresh: prevStats,
        current: curStats,
        delta_vs_baseline: {
          matched: curStats.matched - (base.matched ?? 0),
          present: curStats.present - (base.present ?? 0),
          missing: curStats.missing - (base.missing ?? 0),
          total: curStats.total - (base.total ?? 0),
        },
        delta_vs_previous_refresh: {
          matched: curStats.matched - prevStats.matched,
          present: curStats.present - prevStats.present,
          missing: curStats.missing - prevStats.missing,
          total: curStats.total - prevStats.total,
        },
        changed_vs_previous_refresh: diffParts(prev?.parts, fresh.parts),
      };
    } else {
      nextSummary.client = {
        ...prevBlock,
        previous_refresh: prevStats,
        current: curStats,
        // Keep raw aliases for any older readers expecting single unified numbers.
        previous_refresh_raw: prevStats,
        current_raw: curStats,
        delta_vs_previous_refresh: curStats.matched - prevStats.matched,
        delta_raw_vs_previous_refresh: curStats.matched - prevStats.matched,
        changed_vs_previous_refresh: diffParts(prev?.parts, fresh.parts),
      };
    }

    appendHistoryIfChanged(scoresDir, side, fresh);
  }

  atomicWriteFile(path.join(latestDir, "summary.json"), `${JSON.stringify(nextSummary, null, 2)}\n`);
  writeSha256Sums(latestDir);
}

function runWithFlock(lockPath: string, argv: string[], nonBlocking: boolean): number {
  mkdirSync(path.dirname(lockPath), { recursive: true });
  const py = [
    "import fcntl, os, subprocess, sys",
    "lock_path, nb = sys.argv[1], sys.argv[2] == '1'",
    "fd = os.open(lock_path, os.O_CREAT | os.O_RDWR, 0o644)",
    "flags = fcntl.LOCK_EX | (fcntl.LOCK_NB if nb else 0)",
    "try: fcntl.flock(fd, flags)",
    "except BlockingIOError: sys.exit(75)",
    "res = subprocess.run(sys.argv[3:])",
    "sys.exit(res.returncode)",
  ].join("\n");
  const proc = Bun.spawnSync(["python3", "-c", py, lockPath, nonBlocking ? "1" : "0", ...argv], {
    stdout: "inherit",
    stderr: "inherit",
    stdin: "inherit",
    env: process.env,
  });
  return proc.exitCode ?? 1;
}

function spawnBackground(opts: ScoreOptions): number {
  mkdirSync(opts.scoresDir, { recursive: true });
  const lockPath = path.join(opts.scoresDir, ".score.lock");
  const logPath = path.join(opts.scoresDir, ".score-background.log");
  const self = fileURLToPath(import.meta.url);
  const args = [process.execPath, self, "--locked"];
  if (opts.side !== "both") args.push(`--side=${opts.side}`);
  if (opts.incremental) args.push("--incremental");
  if (opts.refreshAnswers) args.push("--refresh-answers");
  if (opts.force) args.push("--force");

  const py = [
    "import fcntl, os, subprocess, sys",
    "lock_path, log_path = sys.argv[1], sys.argv[2]",
    "fd = os.open(lock_path, os.O_CREAT | os.O_RDWR, 0o644)",
    "try: fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)",
    "except BlockingIOError: print('score: background refresh already running'); sys.exit(0)",
    "log_fd = os.open(log_path, os.O_CREAT | os.O_WRONLY | os.O_TRUNC, 0o644)",
    "subprocess.Popen(sys.argv[3:], stdout=log_fd, stderr=log_fd, stdin=subprocess.DEVNULL, start_new_session=True, pass_fds=(fd,))",
    "print(f'score: scheduled background refresh (log: {log_path})')",
  ].join("\n");
  const res = runSync(["python3", "-c", py, lockPath, logPath, ...args], { cwd: opts.repoRoot });
  if (opts.json) {
    console.log(JSON.stringify({ scheduled: res.exitCode === 0, log: logPath, message: res.stdout.trim() }));
  } else if (res.stdout.trim()) {
    console.log(res.stdout.trim());
  }
  return res.exitCode === 0 ? 0 : 1;
}

function refreshAnswersIfRequested(opts: ScoreOptions, side: Side): void {
  if (!opts.refreshAnswers) return;
  const cacheDir = path.join(opts.scoresDir, "verdicts", side);
  const script = side === "server" ? "tools/stock-answers.sh" : "tools/client-answers.sh";
  const env: NodeJS.ProcessEnv = {
    ...process.env,
    OPENARK_TOOLS_CACHE: opts.toolsCache,
    OPENARK_CLIENT_ASSETS: process.env.OPENARK_CLIENT_ASSETS || DEFAULT_CLIENT_ASSETS,
    BLOOD_OFFLINE: process.env.BLOOD_OFFLINE ?? "1",
  };
  const res = runSync(["bash", script, "--cached", cacheDir], { cwd: opts.repoRoot, env, inherit: !opts.json });
  if (res.exitCode !== 0) {
    throw new Error(`${script} --cached failed with exit ${res.exitCode}`);
  }
}

export function runScore(opts: ScoreOptions): ScoreResult {
  const started = Date.now();
  const plan = computePlan(opts);
  const updatedSides: Side[] = [];
  const skippedSides: Side[] = [];
  const scores: Partial<Record<Side, SideScore>> = {};
  const atIso = new Date().toISOString().replace(/\.\d{3}Z$/, "Z");

  for (const sp of plan.sides) {
    if (!sp.needed) {
      skippedSides.push(sp.side);
      continue;
    }
    if (opts.refreshAnswers) {
      refreshAnswersIfRequested(opts, sp.side);
    }
    const missing = missingVerdictSources(opts.scoresDir, sp.side);
    if (missing.length > 0) {
      throw new Error(`cannot score ${sp.side}: missing persisted verdict(s): ${missing.join(", ")}`);
    }

    ensurePersistentDeadCache(opts.scorersCache, sp.side);
    const { binPath, rebuilt } = ensureScorerBinary(opts.repoRoot, opts.scorersCache, sp.side, sp.scorerKey);
    if (rebuilt && !opts.json) {
      console.log(`score: built & cached ${sp.side} scorer (${sp.scorerKey})`);
    }

    const tmpOut = path.join(os.tmpdir(), `openark-score-${sp.side}-${process.pid}-${Date.now()}.json`);
    try {
      const code = withEphemeralVerdicts(opts.repoRoot, opts.scoresDir, sp.side, () => {
        const res = runSync([binPath, "match", "--json", tmpOut], {
          cwd: opts.repoRoot,
          env: {
            ...process.env,
            BLOOD_OFFLINE: process.env.BLOOD_OFFLINE ?? "1",
          },
        });
        if (res.exitCode !== 0) {
          throw new Error(`${sp.side} scorer failed (${res.exitCode}): ${res.stderr || res.stdout}`);
        }
        return res.exitCode;
      });
      if (code === 0) {
        const parsed = readJsonSafe<Omit<SideScore, "commit" | "scriptCommit" | "at">>(tmpOut);
        if (!parsed || typeof parsed.matched !== "number" || typeof parsed.total !== "number") {
          throw new Error(`${sp.side} scorer produced invalid JSON at ${tmpOut}`);
        }
        scores[sp.side] = {
          ...parsed,
          commit: plan.head,
          scriptCommit: plan.scriptCommit,
          at: atIso,
        };
        updatedSides.push(sp.side);
      }
    } finally {
      try {
        rmSync(tmpOut, { force: true });
      } catch {
        // ignore
      }
    }
  }

  if (updatedSides.length > 0) {
    publishScoresAtomic(opts.scoresDir, plan.head, plan.scriptCommit, scores, atIso);
  }

  return {
    plan,
    updatedSides,
    skippedSides,
    elapsedMs: Date.now() - started,
    scores,
  };
}

export function parseScoreArgs(args: string[], repoRoot: string): ScoreOptions {
  const defaults = defaultPaths();
  let side: SideChoice = "both";
  let incremental = true;
  let refreshAnswers = false;
  let background = false;
  let force = false;
  let dryRun = false;
  let json = false;
  let locked = false;
  let scoresDir = defaults.scoresDir;
  let toolsCache = defaults.toolsCache;
  let scorersCache = defaults.scorersCache;

  for (const arg of args) {
    if (arg === "--incremental") incremental = true;
    else if (arg === "--full") incremental = false;
    else if (arg === "--refresh-answers") refreshAnswers = true;
    else if (arg === "--background") background = true;
    else if (arg === "--force") force = true;
    else if (arg === "--dry-run") dryRun = true;
    else if (arg === "--json") json = true;
    else if (arg === "--locked") locked = true;
    else if (arg.startsWith("--side=")) {
      const val = arg.slice("--side=".length);
      if (val !== "server" && val !== "client" && val !== "both") {
        throw new Error(`invalid --side=${val} (expected server, client, or both)`);
      }
      side = val;
    } else if (arg.startsWith("--scores-dir=")) scoresDir = path.resolve(arg.slice("--scores-dir=".length));
    else if (arg.startsWith("--tools-cache=")) toolsCache = path.resolve(arg.slice("--tools-cache=".length));
    else if (arg.startsWith("--scorers-cache=")) scorersCache = path.resolve(arg.slice("--scorers-cache=".length));
    else throw new Error(`unknown option for score: ${arg}`);
  }

  return {
    repoRoot,
    scoresDir,
    toolsCache,
    scorersCache,
    side,
    incremental,
    refreshAnswers,
    background,
    force,
    dryRun,
    json,
    locked,
  };
}

export function cmdScore(args: string[], repoRoot: string = process.cwd()): number {
  let opts: ScoreOptions;
  try {
    opts = parseScoreArgs(args, repoRoot);
  } catch (err) {
    console.error(`score: ${(err as Error).message}`);
    return 2;
  }

  if (opts.dryRun) {
    const plan = computePlan(opts);
    if (opts.json) {
      console.log(JSON.stringify(plan, null, 2));
    } else {
      console.log(`score plan (HEAD ${plan.head.slice(0, 9)}, scripts ${plan.scriptCommit.slice(0, 9) || "none"}):`);
      for (const s of plan.sides) {
        const status = s.needed ? "RUN " : "SKIP";
        const cache = s.scorerCached ? "scorer=cached" : "scorer=build";
        const sheets = s.answerPlan ? `sheets=${s.answerPlan.runCount}/${s.answerPlan.total}` : "sheets=n/a";
        console.log(`  [${status}] ${s.side.padEnd(6)} ${s.reason} (${cache}, ${sheets}, verdicts=${s.verdictsReady ? "ok" : "missing"})`);
      }
    }
    return 0;
  }

  if (opts.background) {
    return spawnBackground(opts);
  }

  if (!opts.locked) {
    const lockPath = path.join(opts.scoresDir, ".score.lock");
    const self = fileURLToPath(import.meta.url);
    return runWithFlock(lockPath, [process.execPath, self, "--locked", ...args], false);
  }

  try {
    const res = runScore(opts);
    if (opts.json) {
      console.log(JSON.stringify(res, null, 2));
    } else {
      const ms = `${res.elapsedMs}ms`;
      if (res.updatedSides.length === 0) {
        console.log(`score: up to date (${ms}; skipped: ${res.skippedSides.join(", ")})`);
      } else {
        for (const side of res.updatedSides) {
          const s = res.scores[side]!;
          console.log(
            `score: ${side} ${s.matched.toLocaleString()}/${s.total.toLocaleString()} (${pct(s.matched, s.total)}%) [${s.commit.slice(0, 9)}]`,
          );
        }
        console.log(`score: published atomically to ${path.join(opts.scoresDir, "latest")} in ${ms}`);
      }
    }
    return 0;
  } catch (err) {
    console.error(`score: ${(err as Error).message}`);
    return 1;
  }
}

if (import.meta.main) {
  const repoRoot = path.resolve(fileURLToPath(new URL("../", import.meta.url)));
  process.exit(cmdScore(process.argv.slice(2), repoRoot));
}
