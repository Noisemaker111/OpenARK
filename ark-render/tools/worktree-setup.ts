#!/usr/bin/env bun
// Fast (<1s) OpenARK worktree bootstrapper (`runOnWorktreeCreate`): links the shared repo-root `target/release/pdbscan.exe`, junctions `target/pdbscan-index`, `crates/panel/web/node_modules` and the engine's `node_modules`, verifies `kache` Rust compile cache, and registers the hygiene-baseline git merge driver (`openark-baseline`, tools/merge-baseline.ts) so worker branches merge the oversize baseline without hand-resolving. One shared `target/` per checkout (repo-root `.cargo/config.toml`) means a worktree never grows a second multi-GB build folder.
import { spawnSync } from "node:child_process";
import { copyFileSync, existsSync, linkSync, lstatSync, mkdirSync, readFileSync, statSync, symlinkSync, unlinkSync } from "node:fs";
import { homedir } from "node:os";
import { join, relative, resolve, sep } from "node:path";
import { ensureBaselineMergeDriver, type BaselineMergeDriverResult } from "../../tools/merge-baseline.ts";
import { mainCheckout } from "./lib/env.ts";
import { sharedTargetDir } from "./lib/ssh.ts";
import { ensureWebNodeModules, type EnsureNodeModulesResult } from "./vps/web.ts";

export interface LinkActionResult {
  action: "present" | "hardlink" | "copy" | "junction" | "missing" | "main-checkout" | "would-link";
  path: string;
  target?: string;
  note?: string;
}

export interface KacheStatus {
  installed: boolean;
  binary: string | null;
  configured: boolean;
  source: string | null;
}

export interface WorktreeSetupReport {
  repo: string;
  mainCheckout: string;
  isWorktree: boolean;
  elapsedMs: number;
  pdbscan: LinkActionResult;
  pdbscanIndex: LinkActionResult;
  webNodeModules: EnsureNodeModulesResult | LinkActionResult;
  sharedDirs: LinkActionResult[];
  kache: KacheStatus;
  /** Hygiene-baseline merge driver registration (git config shared across worktrees; skipped outside a git checkout). */
  baselineMergeDriver: BaselineMergeDriverResult;
  ok: boolean;
}

function normPath(p: string): string {
  return resolve(p).replace(/\\/g, "/").replace(/\/+$/, "").toLowerCase();
}

function pathExistsOrSymlink(p: string): boolean {
  try {
    lstatSync(p);
    return true;
  } catch {
    return false;
  }
}

/** Ensures the shared `target/release/pdbscan[.exe]` exists in a worktree via zero-copy hardlink (or copy fallback). */
export function linkPdbscan(repoDir: string, mainDir: string, opts?: { check?: boolean }): LinkActionResult {
  const binName = process.platform === "win32" ? "pdbscan.exe" : "pdbscan";
  const wtBin = join(sharedTargetDir(repoDir), "release", binName);
  const mainBin = join(sharedTargetDir(mainDir), "release", binName);
  const isWorktree = normPath(repoDir) !== normPath(mainDir);

  if (!isWorktree) {
    return existsSync(mainBin)
      ? { action: "main-checkout", path: mainBin }
      : { action: "missing", path: mainBin, note: "build once with: cargo build --release -p arkpdb --bin pdbscan" };
  }
  if (!existsSync(mainBin)) {
    return existsSync(wtBin)
      ? { action: "present", path: wtBin }
      : { action: "missing", path: wtBin, target: mainBin, note: "main checkout missing target/release/pdbscan" };
  }

  if (existsSync(wtBin)) {
    const wtSt = statSync(wtBin);
    const mainSt = statSync(mainBin);
    // Keep existing binary if same size & at least as new as main checkout.
    if (wtSt.size === mainSt.size && wtSt.mtimeMs >= mainSt.mtimeMs - 1000) {
      return { action: "present", path: wtBin, target: mainBin };
    }
    if (opts?.check) {
      return { action: "would-link", path: wtBin, target: mainBin, note: "stale copy in worktree" };
    }
    try {
      unlinkSync(wtBin);
    } catch {}
  } else if (opts?.check) {
    return { action: "would-link", path: wtBin, target: mainBin };
  }

  mkdirSync(join(sharedTargetDir(repoDir), "release"), { recursive: true });
  try {
    linkSync(mainBin, wtBin);
    return { action: "hardlink", path: wtBin, target: mainBin };
  } catch {
    copyFileSync(mainBin, wtBin);
    return { action: "copy", path: wtBin, target: mainBin };
  }
}

/** Junctions/symlinks the shared `target/pdbscan-index` in a worktree to the main checkout's prebuilt index dir (0 ms, 0 disk). */
export function linkPdbscanIndex(repoDir: string, mainDir: string, opts?: { check?: boolean }): LinkActionResult {
  const rel = [...relative(resolve(repoDir), sharedTargetDir(repoDir)).split(sep), "pdbscan-index"];
  return linkSharedDir(repoDir, mainDir, rel, {
    check: opts?.check,
    missingNote: "run: target/release/pdbscan.exe client index",
  });
}

/**
 * Shared, untracked dirs a worktree borrows from the main checkout: the engine's and the repo root's
 * Bun dependencies. Paths are relative to the ASE engine directory (`ark-render`). The root one was
 * missing after the monorepo move: every worker's tsc failed until it ran `bun install` (Dec 14 trace).
 */
export const SHARED_ENGINE_DIRS: readonly (readonly string[])[] = [
  ["node_modules"],
  ["..", "node_modules"],
];

/** Junctions/symlinks `<repoDir>/<rel>` in a worktree to the same directory in the main checkout. */
export function linkSharedDir(
  repoDir: string,
  mainDir: string,
  rel: readonly string[],
  opts?: { check?: boolean; missingNote?: string },
): LinkActionResult {
  const wtIdx = resolve(repoDir, ...rel);
  const mainIdx = resolve(mainDir, ...rel);
  const isWorktree = normPath(repoDir) !== normPath(mainDir);

  if (!isWorktree) {
    return existsSync(mainIdx)
      ? { action: "main-checkout", path: mainIdx }
      : { action: "missing", path: mainIdx, note: opts?.missingNote };
  }
  if (pathExistsOrSymlink(wtIdx)) {
    return { action: "present", path: wtIdx, target: mainIdx };
  }
  if (!existsSync(mainIdx)) {
    return { action: "missing", path: wtIdx, target: mainIdx };
  }
  if (opts?.check) {
    return { action: "would-link", path: wtIdx, target: mainIdx };
  }

  mkdirSync(resolve(wtIdx, ".."), { recursive: true });
  if (process.platform === "win32") {
    const r = spawnSync("cmd", ["/c", "mklink", "/J", wtIdx, mainIdx], {
      encoding: "utf8",
      windowsHide: true,
    });
    if (r.status === 0 && existsSync(wtIdx)) {
      return { action: "junction", path: wtIdx, target: mainIdx };
    }
    return { action: "missing", path: wtIdx, target: mainIdx, note: (r.stderr || r.stdout || "mklink /J failed").trim() };
  }

  symlinkSync(mainIdx, wtIdx, "dir");
  return { action: "junction", path: wtIdx, target: mainIdx };
}

/** Verifies `kache` binary and `rustc-wrapper` configuration across env, repo, and user `~/.cargo/config.toml`. */
export function detectKache(opts?: {
  repoDir?: string;
  homeDir?: string;
  env?: Record<string, string | undefined>;
  whichFn?: (bin: string) => string | null;
}): KacheStatus {
  const env = opts?.env ?? process.env;
  const home = opts?.homeDir ?? homedir();
  const whichFn = opts?.whichFn ?? ((b: string) => Bun.which(b));
  const localBin = join(home, ".local", "bin", process.platform === "win32" ? "kache.exe" : "kache");
  const binary = whichFn("kache") || (existsSync(localBin) ? localBin : null);
  const installed = Boolean(binary);

  if (env.RUSTC_WRAPPER && /kache/i.test(env.RUSTC_WRAPPER)) {
    return { installed, binary, configured: true, source: "env:RUSTC_WRAPPER" };
  }

  const cargoConfigs = [
    opts?.repoDir ? join(opts.repoDir, ".cargo", "config.toml") : null,
    join(home, ".cargo", "config.toml"),
  ].filter((p): p is string => Boolean(p));

  for (const cfg of cargoConfigs) {
    if (!existsSync(cfg)) continue;
    try {
      const txt = readFileSync(cfg, "utf8");
      if (/rustc-wrapper\s*=\s*["'][^"']*kache[^"']*["']/i.test(txt)) {
        return { installed, binary, configured: true, source: cfg };
      }
    } catch {}
  }

  return { installed, binary, configured: false, source: null };
}

export function setupWorktree(
  repoDir = process.cwd(),
  opts?: { mainDir?: string; check?: boolean; homeDir?: string },
): WorktreeSetupReport {
  const t0 = performance.now();
  const absRepo = resolve(repoDir);
  const absMain = resolve(opts?.mainDir ?? mainCheckout(absRepo));
  const isWorktree = normPath(absRepo) !== normPath(absMain);

  const pdbscan = linkPdbscan(absRepo, absMain, { check: opts?.check });
  const pdbscanIndex = linkPdbscanIndex(absRepo, absMain, { check: opts?.check });
  const webNodeModules = opts?.check
    ? {
        action: existsSync(join(absRepo, "crates", "panel", "web", "node_modules"))
          ? ("present" as const)
          : existsSync(join(absMain, "crates", "panel", "web", "node_modules"))
            ? ("would-link" as const)
            : ("missing" as const),
        path: join(absRepo, "crates", "panel", "web", "node_modules"),
        target: join(absMain, "crates", "panel", "web", "node_modules"),
      }
    : ensureWebNodeModules(absRepo, absMain);
  const sharedDirs = SHARED_ENGINE_DIRS.map((rel) => linkSharedDir(absRepo, absMain, rel, { check: opts?.check }));
  const kache = detectKache({ repoDir: absRepo, homeDir: opts?.homeDir });
  // Registers in the shared git config (all worktrees + main checkout see it); `check` only reports.
  const baselineMergeDriver = ensureBaselineMergeDriver(absRepo, { check: opts?.check });

  const pdbOk = pdbscan.action !== "missing";
  const kacheOk = kache.installed && kache.configured;

  return {
    repo: absRepo,
    mainCheckout: absMain,
    isWorktree,
    elapsedMs: Math.round(performance.now() - t0),
    pdbscan,
    pdbscanIndex,
    webNodeModules,
    sharedDirs,
    kache,
    baselineMergeDriver,
    ok: pdbOk && kacheOk,
  };
}

export function formatWorktreeSetupReport(r: WorktreeSetupReport): string {
  const lines = [
    `[worktree-setup] ${r.isWorktree ? "worktree" : "main checkout"} ready in ${r.elapsedMs} ms (${r.repo})`,
    `  pdbscan:       ${r.pdbscan.action} (${r.pdbscan.path})`,
    `  pdbscan-index: ${r.pdbscanIndex.action} (${r.pdbscanIndex.path})`,
    `  web deps:      ${r.webNodeModules.action} (${r.webNodeModules.path})`,
    ...r.sharedDirs.map((d) => `  shared:        ${d.action} (${d.path})${d.note ? ` — ${d.note}` : ""}`),
    `  kache:         ${r.kache.installed ? `ok (${r.kache.binary})` : "MISSING"} | rustc-wrapper=${r.kache.configured ? r.kache.source : "not configured (run: kache init)"}`,
    `  merge driver:  ${r.baselineMergeDriver.action}${r.baselineMergeDriver.script ? ` (${r.baselineMergeDriver.script})` : ""}${r.baselineMergeDriver.note ? ` — ${r.baselineMergeDriver.note}` : ""}`,
  ];
  return lines.join("\n");
}

if (import.meta.main) {
  const args = process.argv.slice(2);
  let repoDir = process.cwd();
  let check = false;
  let asJson = false;

  for (let i = 0; i < args.length; i++) {
    const a = args[i];
    if (a === "--check") check = true;
    else if (a === "--json") asJson = true;
    else if (a === "--repo" && i + 1 < args.length) repoDir = args[++i];
    else if (a === "-h" || a === "--help") {
      console.log("Usage: bun tools/worktree-setup.ts [--repo <dir>] [--check] [--json]");
      process.exit(0);
    } else {
      console.error(`Unknown option: ${a}`);
      process.exit(2);
    }
  }

  const report = setupWorktree(repoDir, { check });
  console.log(asJson ? JSON.stringify(report, null, 2) : formatWorktreeSetupReport(report));
  process.exit(report.ok ? 0 : 1);
}
