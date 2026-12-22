#!/usr/bin/env bun
// Fast (<1s) OpenARK worktree bootstrapper (`runOnWorktreeCreate`): links the shared repo-root `target/release/pdbscan.exe`, junctions `target/pdbscan-index`, and verifies `kache` Rust compile cache. Bun deps come from 4thwall's global post-checkout hook (per-worktree, hard-linked from a shared store); never junction a whole node_modules to main: a worker's `bun install` writes through it into main (downgraded @types/bun, Dec 14). Cargo target stays per worktree: a shared one hands workers each other's binaries.
import { spawnSync } from "node:child_process";
import { copyFileSync, existsSync, linkSync, lstatSync, mkdirSync, readFileSync, statSync, symlinkSync, unlinkSync } from "node:fs";
import { homedir } from "node:os";
import { join, relative, resolve, sep } from "node:path";
import { mainCheckout } from "./lib/env.ts";
import { sharedTargetDir } from "./lib/ssh.ts";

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
  kache: KacheStatus;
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

/** Verifies `mbx` Cargo shim or `kache` Rust compile cache across env, repo, and user `~/.cargo/config.toml`. */
export function detectKache(opts?: {
  repoDir?: string;
  homeDir?: string;
  env?: Record<string, string | undefined>;
  whichFn?: (bin: string) => string | null;
}): KacheStatus {
  const env = opts?.env ?? process.env;
  const home = opts?.homeDir ?? homedir();
  const whichFn = opts?.whichFn ?? ((b: string) => Bun.which(b));
  const mbxBin = join(home, ".local", "bin", process.platform === "win32" ? "mbx.exe" : "mbx");
  const mbxShim = process.platform === "win32"
    ? join(home, "AppData", "Local", "mbx", "bin", "cargo.exe")
    : join(home, ".local", "share", "mbx", "bin", "cargo");
  if ((whichFn("mbx") || existsSync(mbxBin)) && existsSync(mbxShim)) {
    return { installed: true, binary: whichFn("mbx") ?? mbxBin, configured: true, source: mbxShim };
  }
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
  const kache = detectKache({ repoDir: absRepo, homeDir: opts?.homeDir });

  const pdbOk = pdbscan.action !== "missing";
  const kacheOk = kache.installed && kache.configured;

  return {
    repo: absRepo,
    mainCheckout: absMain,
    isWorktree,
    elapsedMs: Math.round(performance.now() - t0),
    pdbscan,
    pdbscanIndex,
    kache,
    ok: pdbOk && kacheOk,
  };
}

export function formatWorktreeSetupReport(r: WorktreeSetupReport): string {
  const lines = [
    `[worktree-setup] ${r.isWorktree ? "worktree" : "main checkout"} ready in ${r.elapsedMs} ms (${r.repo})`,
    `  pdbscan:       ${r.pdbscan.action} (${r.pdbscan.path})`,
    `  pdbscan-index: ${r.pdbscanIndex.action} (${r.pdbscanIndex.path})`,
    `  kache:         ${r.kache.installed ? `ok (${r.kache.binary})` : "MISSING"} | rustc-wrapper=${r.kache.configured ? r.kache.source : "not configured (run: kache init)"}`,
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
  // Surface current live cluster truth (cached <=30 s or fast live brief) so new ARK agents never plan blind.
  if (!asJson && !check) {
    const briefFile = join(resolve(repoDir), "..", "target", "live-brief.txt");
    const altBrief = join(resolve(repoDir), "target", "live-brief.txt");
    const targetBrief = existsSync(altBrief) ? altBrief : existsSync(briefFile) ? briefFile : null;
    if (targetBrief) {
      try {
        const text = readFileSync(targetBrief, "utf8").trim();
        if (text) console.log(`\n${text}`);
      } catch {}
    } else {
      const liveScript = join(resolve(repoDir), "tools", "live-truth.ts");
      if (existsSync(liveScript)) {
        const res = spawnSync(process.execPath, [liveScript, "--brief", "--cached"], {
          cwd: resolve(repoDir),
          encoding: "utf8",
          timeout: 5000,
        });
        if (res.status === 0 && res.stdout?.trim()) console.log(`\n${res.stdout.trim()}`);
      }
    }
  }
  process.exit(report.ok ? 0 : 1);
}
