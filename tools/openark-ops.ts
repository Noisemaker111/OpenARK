#!/usr/bin/env bun
// openark-ops.ts — prune-worktrees, fast-check, build-live-dlls, release, and north-star-check commands split out of openark.ts so every tools module stays <= 1,000 lines (openark hygiene-check).
import { copyFileSync, existsSync, lstatSync, mkdirSync, readdirSync, readFileSync } from "node:fs";
import { homedir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { commandError, humanSize, runCapture, wantsJson } from "./openark-shared";

// ---------- prune-worktrees & fast-check ----------

export interface WorktreeEntry {
  path: string;
  head: string | null;
  /** Short branch name (`refs/heads/` stripped), or null for detached/bare entries. */
  branch: string | null;
  bare: boolean;
  detached: boolean;
  locked: boolean;
  prunableByGit: boolean;
}

/** Parses `git worktree list --porcelain` blocks (blank-line separated). */
export function parseWorktreeListPorcelain(text: string): WorktreeEntry[] {
  const entries: WorktreeEntry[] = [];
  let cur: WorktreeEntry | null = null;
  const flush = () => {
    if (cur) entries.push(cur);
    cur = null;
  };
  for (const raw of text.split(/\r?\n/)) {
    const line = raw.trimEnd();
    if (!line) {
      flush();
      continue;
    }
    if (line.startsWith("worktree ")) {
      flush();
      cur = { path: line.slice("worktree ".length).trim(), head: null, branch: null, bare: false, detached: false, locked: false, prunableByGit: false };
    } else if (!cur) {
      continue;
    } else if (line.startsWith("HEAD ")) cur.head = line.slice(5).trim();
    else if (line.startsWith("branch ")) cur.branch = line.slice(7).trim().replace(/^refs\/heads\//, "");
    else if (line === "bare") cur.bare = true;
    else if (line === "detached") cur.detached = true;
    else if (line.startsWith("locked")) cur.locked = true;
    else if (line.startsWith("prunable")) cur.prunableByGit = true;
  }
  flush();
  return entries;
}

/** Parses `git branch --merged <ref>` output into short branch names (strips `*`/`+` markers). */
export function parseMergedBranches(text: string): Set<string> {
  const out = new Set<string>();
  for (const raw of text.split(/\r?\n/)) {
    const name = raw.trim().replace(/^[*+]\s+/, "");
    if (name && !name.startsWith("(")) out.add(name);
  }
  return out;
}

export interface PruneSkip {
  path: string;
  branch: string | null;
  reason: string;
}

function normWorktreePath(p: string): string {
  return path.resolve(p).replace(/\\/g, "/").replace(/\/+$/, "").toLowerCase();
}

/** Default freshness guard for prune-worktrees: worktrees younger than this are never pruned implicitly. */
export const DEFAULT_MIN_AGE_MIN = 30;

/** Directories skipped when scanning a worktree for its newest file mtime (build/vendor trees dominate and say nothing about agent activity). */
const AGE_SCAN_SKIP_DIRS = new Set([".git", "target", "node_modules", ".runs", ".t3", "dist"]);
const AGE_SCAN_MAX_ENTRIES = 50_000;

/**
 * Newest activity timestamp (ms) in a worktree: the `.git` file/dir mtime plus
 * the newest regular-file mtime outside build/vendor trees. A brand-new
 * worktree has HEAD == main and a clean tree, so without this it looks exactly
 * like a finished merged worktree. Returns null when nothing can be stat'ed
 * (callers must fail closed on null).
 */
export function worktreeLastActivityMs(worktreePath: string): number | null {
  let newest: number | null = null;
  const consider = (ms: number) => {
    if (Number.isFinite(ms) && (newest === null || ms > newest)) newest = ms;
  };
  try {
    consider(lstatSync(path.join(worktreePath, ".git")).mtimeMs);
  } catch {
    // no .git entry — the file scan below may still find activity
  }
  const stack = [worktreePath];
  let scanned = 0;
  while (stack.length && scanned < AGE_SCAN_MAX_ENTRIES) {
    const dir = stack.pop() as string;
    let entries: import("node:fs").Dirent[];
    try {
      entries = readdirSync(dir, { withFileTypes: true });
    } catch {
      continue;
    }
    for (const e of entries) {
      if (++scanned >= AGE_SCAN_MAX_ENTRIES) break;
      if (e.isDirectory() && AGE_SCAN_SKIP_DIRS.has(e.name)) continue;
      const p = path.join(dir, e.name);
      try {
        const st = lstatSync(p);
        if (st.isDirectory() && !st.isSymbolicLink()) stack.push(p);
        else if (!st.isDirectory()) consider(st.mtimeMs);
      } catch {
        // vanished mid-scan — contributes nothing
      }
    }
  }
  return newest;
}

/** Age of a worktree in ms (`nowMs - lastActivity`), or null when unknown (fail closed). */
export function worktreeAgeMs(worktreePath: string, nowMs: number = Date.now()): number | null {
  const last = worktreeLastActivityMs(worktreePath);
  return last === null ? null : Math.max(0, nowMs - last);
}

export interface PruneWorktreesArgs {
  apply: boolean;
  dryRun: boolean;
  /** Single branch to target (bypasses the freshness guard for that branch only); null = no targeting. */
  branchOnly: string | null;
  minAgeMin: number;
}

/** Parses `prune-worktrees` flags; throws on anything malformed so the caller can fail closed with exit 2. */
export function parsePruneWorktreesArgs(args: string[]): PruneWorktreesArgs {
  const out: PruneWorktreesArgs = { apply: false, dryRun: false, branchOnly: null, minAgeMin: DEFAULT_MIN_AGE_MIN };
  for (let i = 0; i < args.length; i++) {
    const arg = args[i]!;
    if (arg === "--json" || arg === "--dry-run") {
      if (arg === "--dry-run") out.dryRun = true;
    } else if (arg === "--apply") out.apply = true;
    else if (arg === "--branch" || arg.startsWith("--branch=")) {
      const value = arg === "--branch" ? args[++i] : arg.slice("--branch=".length);
      if (!value || value.startsWith("--")) throw new Error("--branch requires a branch name");
      out.branchOnly = value;
    } else if (arg === "--min-age-min" || arg.startsWith("--min-age-min=")) {
      const raw = arg === "--min-age-min" ? args[++i] : arg.slice("--min-age-min=".length);
      const value = raw === undefined ? NaN : Number(raw);
      if (!Number.isFinite(value) || value < 0) throw new Error(`--min-age-min requires a non-negative number (got "${raw ?? ""}")`);
      out.minAgeMin = value;
    } else throw new Error(`unexpected argument "${arg}"`);
  }
  if (out.apply && out.dryRun) throw new Error("--apply and --dry-run are mutually exclusive");
  return out;
}

/**
 * Fail-closed selection: a worktree is prunable ONLY when it has a branch that
 * `git branch --merged main` reports (HEAD is an ancestor of `main`), its tree
 * is 100% clean, it is unlocked, it is not on branch `main`, and it is neither the main checkout (first
 * porcelain entry / `mainPath`) nor the currently running checkout.
 *
 * Freshness guard: when `minAgeMin`/`minAgeMs` is given, worktrees whose age
 * (per `ageMsOf`, default {@link worktreeAgeMs}) is below the minimum — or
 * whose age is unknown — are skipped as `too-fresh`. A brand-new worktree has
 * HEAD == main and a clean tree before its first edit, so merged+clean alone
 * cannot distinguish it from a finished worktree. The ONE exception: when
 * `branchOnly` explicitly names a branch, that single (still merged+clean)
 * worktree bypasses the freshness guard, and every other branch is skipped
 * as `not targeted branch` — so a Lead can prune one just-merged worktree
 * immediately without ever touching any other running worktree.
 */
export function selectPrunableWorktrees(opts: {
  worktrees: WorktreeEntry[];
  mergedBranches: ReadonlySet<string> | string[];
  mainPath?: string | null;
  currentPath?: string | null;
  isClean: (p: string) => boolean;
  exists?: (p: string) => boolean;
  /** Minimum worktree age in minutes; omit (with `minAgeMs`) to disable the freshness guard. */
  minAgeMin?: number;
  /** Minimum worktree age in ms; takes precedence over `minAgeMin`. */
  minAgeMs?: number;
  /** Age probe per worktree path; null (unknown) fails closed as `too-fresh`. Defaults to {@link worktreeAgeMs}. */
  ageMsOf?: (p: string) => number | null;
  /** Target exactly one branch (see above); null/omit considers every branch. */
  branchOnly?: string | null;
}): { prunable: WorktreeEntry[]; skipped: PruneSkip[] } {
  const merged = opts.mergedBranches instanceof Set ? opts.mergedBranches : new Set(opts.mergedBranches);
  // Probes must fail closed: a throwing/non-boolean/NaN probe result skips the
  // worktree, never crashes selection and never makes it prunable.
  const exists = (p: string): boolean => {
    try { return (opts.exists ?? (() => true))(p) === true; } catch { return false; }
  };
  const isClean = (p: string): boolean => {
    try { return opts.isClean(p) === true; } catch { return false; }
  };
  const ageMsOf = opts.ageMsOf ?? ((p: string) => worktreeAgeMs(p));
  const safeAgeMsOf = (p: string): number | null => {
    try {
      const age = ageMsOf(p);
      return typeof age === "number" && Number.isFinite(age) ? age : null;
    } catch { return null; }
  };
  let minAgeMs = opts.minAgeMs ?? (opts.minAgeMin === undefined ? undefined : opts.minAgeMin * 60_000);
  // NaN min-age (e.g. minAgeMin: NaN) must fail closed, not silently disable the guard.
  if (minAgeMs !== undefined && Number.isNaN(minAgeMs)) minAgeMs = Infinity;
  const branchOnly = opts.branchOnly ?? null;
  const mainNorm = normWorktreePath(opts.mainPath ?? opts.worktrees[0]?.path ?? "");
  const currentNorm = opts.currentPath ? normWorktreePath(opts.currentPath) : null;
  const prunable: WorktreeEntry[] = [];
  const skipped: PruneSkip[] = [];
  for (const w of opts.worktrees) {
    const skip = (reason: string) => skipped.push({ path: w.path, branch: w.branch, reason });
    if (w.bare) skip("bare");
    else if (w.locked) skip("locked");
    else if (!w.branch || w.detached) skip("detached (no branch)");
    else if (normWorktreePath(w.path) === mainNorm) skip("main checkout");
    else if (w.branch === "main") skip("main branch");
    else if (currentNorm && normWorktreePath(w.path) === currentNorm) skip("current checkout");
    else if (branchOnly !== null && w.branch !== branchOnly) skip("not targeted branch");
    else if (!merged.has(w.branch)) skip("unmerged");
    else if (!exists(w.path)) skip("missing");
    else if (!isClean(w.path)) skip("dirty");
    else if (
      minAgeMs !== undefined && minAgeMs > 0 && w.branch !== branchOnly &&
      (() => { const age = safeAgeMsOf(w.path); return age === null || age < minAgeMs; })()
    ) skip("too-fresh");
    else prunable.push(w);
  }
  return { prunable, skipped };
}

/** Recursive byte size; symlinks/junctions are counted by their own size, never followed. */
export function dirSizeBytes(root: string): number {
  let total = 0;
  const stack = [root];
  while (stack.length) {
    const dir = stack.pop() as string;
    let entries: import("node:fs").Dirent[];
    try {
      entries = readdirSync(dir, { withFileTypes: true });
    } catch {
      continue;
    }
    for (const e of entries) {
      const p = path.join(dir, e.name);
      try {
        const st = lstatSync(p);
        if (st.isSymbolicLink() || !st.isDirectory()) total += st.size;
        else stack.push(p);
      } catch {
        // vanished mid-scan — contributes nothing
      }
    }
  }
  return total;
}

function gitCapture(args: string[], cwd: string): { code: number; out: string } {
  try {
    const r = Bun.spawnSync(["git", ...args], { cwd, stdout: "pipe", stderr: "pipe" });
    return { code: r.exitCode ?? 1, out: new TextDecoder().decode(r.stdout ?? new Uint8Array()) };
  } catch (e) {
    return { code: 1, out: String(e) };
  }
}

export async function cmdPruneWorktrees(args: string[]): Promise<number> {
  const json = wantsJson(args);
  let parsed: PruneWorktreesArgs;
  try {
    parsed = parsePruneWorktreesArgs(args);
  } catch (e) {
    return commandError(`prune-worktrees: ${(e as Error).message}`, json);
  }
  const { apply, branchOnly, minAgeMin } = parsed;
  const minAgeMs = minAgeMin * 60_000;
  const history = gitCapture(["rev-parse", "--show-toplevel"], process.cwd());
  if (history.code !== 0) return commandError("prune-worktrees: not inside a git checkout", json);
  const repoRoot = history.out.trim();
  const list = gitCapture(["worktree", "list", "--porcelain"], repoRoot);
  if (list.code !== 0) return commandError(`prune-worktrees: git worktree list failed (${list.out.trim().slice(0, 200)})`, json);
  const mergedRun = gitCapture(["branch", "--merged", "main"], repoRoot);
  if (mergedRun.code !== 0) return commandError("prune-worktrees: git branch --merged main failed (no local main branch?) — refusing to guess", json);
  const worktrees = parseWorktreeListPorcelain(list.out);
  const mergedBranches = parseMergedBranches(mergedRun.out);
  const statusOf = (p: string) => gitCapture(["status", "--porcelain"], p);
  const { prunable, skipped } = selectPrunableWorktrees({
    worktrees,
    mergedBranches,
    mainPath: worktrees[0]?.path ?? repoRoot,
    currentPath: repoRoot,
    exists: (p) => existsSync(p),
    isClean: (p) => {
      const s = statusOf(p);
      return s.code === 0 && s.out.trim() === "";
    },
    minAgeMs,
    ageMsOf: (p) => worktreeAgeMs(p),
    branchOnly,
  });
  const candidates = prunable.map((w) => ({ path: w.path, branch: w.branch as string, sizeBytes: dirSizeBytes(w.path) }));
  const totalBytes = candidates.reduce((a, c) => a + c.sizeBytes, 0);
  const totalMiB = Math.round((totalBytes / (1024 * 1024)) * 10) / 10;
  const failures: string[] = [];
  if (apply) {
    for (const c of candidates) {
      // Re-verify at removal time: the tree may have been dirtied since planning.
      const s = statusOf(c.path);
      if (!existsSync(c.path) || s.code !== 0 || s.out.trim() !== "" || !mergedBranches.has(c.branch)) {
        failures.push(`${c.path}: no longer clean+merged at removal time, kept`);
        continue;
      }
      if (c.branch !== branchOnly && minAgeMs > 0) {
        const age = worktreeAgeMs(c.path);
        if (typeof age !== "number" || !Number.isFinite(age) || age < minAgeMs) {
          failures.push(`${c.path}: too-fresh at removal time, kept`);
          continue;
        }
      }
      const rm = gitCapture(["worktree", "remove", c.path], repoRoot);
      if (rm.code !== 0) {
        failures.push(`${c.path}: git worktree remove failed (${rm.out.trim().slice(0, 200)})`);
        continue;
      }
      const bd = gitCapture(["branch", "-d", c.branch], repoRoot);
      if (bd.code !== 0) failures.push(`${c.branch}: worktree removed but git branch -d failed (${bd.out.trim().slice(0, 200)})`);
    }
  }
  if (json) {
    console.log(JSON.stringify({
      dryRun: !apply,
      apply,
      branchOnly,
      minAgeMin,
      count: candidates.length,
      totalBytes,
      totalMiB,
      totalGiB: Math.round((totalBytes / (1024 * 1024 * 1024)) * 100) / 100,
      prunable: candidates,
      skipped,
      ...(failures.length ? { failures } : {}),
    }, null, 1));
  } else if (apply) {
    for (const c of candidates) console.log(`removed ${c.path} (${c.branch}, ${humanSize(c.sizeBytes)})`);
    for (const f of failures) console.log(`kept: ${f}`);
    console.log(`prune-worktrees: ${candidates.length - failures.length}/${candidates.length} pruned, ${totalMiB} MiB reclaimed`);
  } else {
    console.log(`prune-worktrees (dry-run): ${candidates.length} prunable worktree(s), ${totalMiB} MiB (${(totalBytes / (1024 * 1024 * 1024)).toFixed(2)} GiB) reclaimable — pass --apply to remove (min-age ${minAgeMin}m${branchOnly ? `, branch ${branchOnly}` : ""})`);
    for (const c of candidates) console.log(`  ${c.path}  ${c.branch}  ${humanSize(c.sizeBytes)}`);
    const byReason = new Map<string, number>();
    for (const s of skipped) byReason.set(s.reason, (byReason.get(s.reason) ?? 0) + 1);
    console.log(`skipped ${skipped.length}: ${[...byReason.entries()].map(([r, n]) => `${r} ×${n}`).join(", ") || "none"}`);
  }
  return failures.length ? 1 : 0;
}

/** Canonical fast-check manifests: the `--lib`-checkable OpenARK workspaces (all carry `warnings = "deny"` lints where applicable). */
export const FAST_CHECK_MANIFESTS = [
  "asa-render/client/Cargo.toml",
  "asa-render/crates/ark-dxil-vk/Cargo.toml",
  "asa-render/crates/ark-swapchain-interop/Cargo.toml",
  "asa-render/crates/ark-patcher/Cargo.toml",
] as const;

/**
 * Fast canonical checks: `cargo check --lib` per workspace, NEVER toggling
 * `RUSTFLAGS` (that busts every fingerprint and the kache/sccache hit rate;
 * warning-clean workspaces deny warnings via `[lints.rust]` instead).
 */
export function fastCheckCommands(cwd: string, opts: { remote?: boolean } = {}): string[][] {
  return FAST_CHECK_MANIFESTS.map((manifest) => {
    const rel = path.relative(cwd, path.resolve(cwd, manifest)).replace(/\\/g, "/") || manifest;
    const argv = ["cargo", "check", "--lib", "--manifest-path", rel];
    return opts.remote ? ["compute", "run", "--no-paid", "--", ...argv] : argv;
  });
}

export async function cmdFastCheck(args: string[]): Promise<number> {
  const remote = args.includes("--remote");
  const dry = args.includes("--dry-run");
  const json = wantsJson(args);
  const root = fileURLToPath(new URL("../", import.meta.url));
  const cmds = fastCheckCommands(root, { remote });
  if (dry) {
    if (json) console.log(JSON.stringify({ cwd: root, argv: cmds, rustflagsToggled: false }, null, 1));
    else for (const c of cmds) console.log(c.join(" "));
    return 0;
  }
  let allOk = true;
  const runs: Array<{ argv: string[]; code: number; ok: boolean; warnings: number; errors: string[] }> = [];
  for (const argv of cmds) {
    if (!json) console.log(`$ ${argv.join(" ")}`);
    const { code, out } = await runCapture(argv, root);
    const s = summarizeCargoOutput(out);
    const ok = code === 0 && s.ok;
    allOk = allOk && ok;
    runs.push({ argv, code, ok, warnings: s.warnings, errors: s.errors });
    if (!json) {
      console.log(`== ${ok ? "PASS" : "FAIL"} warnings=${s.warnings} (${argv[argv.length - 1]})`);
      for (const e of s.errors) console.log(`   ${e}`);
      if (!ok && !s.errors.length && code !== 0) {
        for (const l of out.split(/\r?\n/).filter(Boolean).slice(-15)) console.log(`   ${l}`);
      }
    }
  }
  if (json) console.log(JSON.stringify({ ok: allOk, rustflagsToggled: false, runs }, null, 1));
  else console.log(allOk ? "FAST-CHECK PASS" : "FAST-CHECK FAIL");
  return allOk ? 0 : 1;
}

// ---------- build-live-dlls ----------

export interface LiveDllTargetSpec {
  id: string;
  /** Manifest + crate dir, relative to the repo root. */
  manifest: string;
  crateDir: string;
  /** Expected output, relative to the repo root (host-default `target/release/`, never a `--target` dir). */
  output: string;
  /** Cargo argv suffix after `cargo build --release` (manifest flag appended by the plan builder). */
  cargoArgs: string[];
  /** May be seeded (copied) from the main checkout when its crate has no diff vs `main`. */
  seedable: boolean;
}

/** The exact 4 binaries `prove-renderer.ts` needs. NO `--target` anywhere: host MSVC default -> `target/release/`. */
export const REAL_SHADER_LIVE_DLL_TARGETS: LiveDllTargetSpec[] = [
  { id: "asa_client_loader", manifest: "asa-render/client/Cargo.toml", crateDir: "asa-render/client/crates/asa-client-loader", output: "asa-render/client/target/release/asa_client_loader.dll", cargoArgs: ["-p", "asa-client-loader", "--lib"], seedable: true },
  { id: "asa_client_prof", manifest: "asa-render/client/Cargo.toml", crateDir: "asa-render/client/crates/asa-client-prof", output: "asa-render/client/target/release/asa_client_prof.dll", cargoArgs: ["-p", "asa-client-prof", "--lib"], seedable: false },
  { id: "ark_vk_pipeline", manifest: "asa-render/crates/ark-vk-pipeline/Cargo.toml", crateDir: "asa-render/crates/ark-vk-pipeline", output: "asa-render/crates/ark-vk-pipeline/target/release/ark_vk_pipeline.dll", cargoArgs: ["-p", "ark-vk-pipeline", "--lib"], seedable: false },
  { id: "asa_client_stream", manifest: "asa-render/client-stream/Cargo.toml", crateDir: "asa-render/client-stream", output: "asa-render/client-stream/target/release/asa-client-stream.exe", cargoArgs: ["-p", "asa-client-stream"], seedable: true },
];

/** Back-compat alias: the original live set is the real-shader set. */
export const LIVE_DLL_TARGETS: LiveDllTargetSpec[] = REAL_SHADER_LIVE_DLL_TARGETS;

export type BuildLiveDllsMode = "cutover" | "real-shader";

/**
 * The cutover set (default): the 200+ FPS clean-sheet Rust Vulkan 3D stack —
 * client loader/prof/stream plus `ark-renderer-host` and `ark_vk_replay` built
 * from the `asa-render` workspace manifest. NO `--target` anywhere.
 */
export const CUTOVER_LIVE_DLL_TARGETS: LiveDllTargetSpec[] = [
  { id: "asa_client_loader", manifest: "asa-render/client/Cargo.toml", crateDir: "asa-render/client/crates/asa-client-loader", output: "asa-render/client/target/release/asa_client_loader.dll", cargoArgs: ["-p", "asa-client-loader", "--lib"], seedable: true },
  { id: "asa_client_prof", manifest: "asa-render/client/Cargo.toml", crateDir: "asa-render/client/crates/asa-client-prof", output: "asa-render/client/target/release/asa_client_prof.dll", cargoArgs: ["-p", "asa-client-prof", "--lib"], seedable: false },
  { id: "ark_renderer_host", manifest: "asa-render/Cargo.toml", crateDir: "asa-render/crates/ark-renderer-host", output: "asa-render/target/release/ark_renderer_host.dll", cargoArgs: ["-p", "ark-renderer-host", "--lib"], seedable: true },
  { id: "ark_vk_replay", manifest: "asa-render/Cargo.toml", crateDir: "asa-render/crates/ark-vk-renderer", output: "asa-render/target/release/ark_vk_replay.exe", cargoArgs: ["-p", "ark-vk-renderer", "--bin", "ark_vk_replay"], seedable: true },
  { id: "asa_client_stream", manifest: "asa-render/client-stream/Cargo.toml", crateDir: "asa-render/client-stream", output: "asa-render/client-stream/target/release/asa-client-stream.exe", cargoArgs: ["-p", "asa-client-stream"], seedable: true },
];

/** `ARK_DXIL_SPIRV_LIB_DIR`: honor an existing value, else default to the prebuilt dxil-spirv cache under the home dir. */
export function defaultDxilSpirvLibDir(env: Record<string, string | undefined>, home: string = homedir()): string {
  const existing = env.ARK_DXIL_SPIRV_LIB_DIR?.trim();
  return existing || path.join(home, ".cache", "openark", "dxil-spirv-win64-lib");
}

export interface BuildLiveDllsArgs {
  dryRun: boolean;
  seedFrom: string | null;
  json: boolean;
  /** Binary set to build; defaults to the cutover (200+ FPS Rust Vulkan) stack. */
  mode: BuildLiveDllsMode;
}

/** Parses `build-live-dlls` flags; throws on anything malformed so the caller can fail closed with exit 2. */
export function parseBuildLiveDllsArgs(args: string[]): BuildLiveDllsArgs {
  const out: BuildLiveDllsArgs = { dryRun: false, seedFrom: null, json: false, mode: "cutover" };
  let modeSeen = false;
  for (let i = 0; i < args.length; i++) {
    const arg = args[i]!;
    if (arg === "--json") out.json = true;
    else if (arg === "--dry-run") out.dryRun = true;
    else if (arg === "--cutover" || arg === "--real-shader") {
      if (modeSeen && out.mode !== (arg === "--cutover" ? "cutover" : "real-shader")) throw new Error("--cutover and --real-shader are mutually exclusive");
      modeSeen = true;
      out.mode = arg === "--cutover" ? "cutover" : "real-shader";
    }
    else if (arg === "--seed-from" || arg.startsWith("--seed-from=")) {
      const value = arg === "--seed-from" ? args[++i] : arg.slice("--seed-from=".length);
      if (!value || value.startsWith("--")) throw new Error("--seed-from requires a mainRoot path");
      out.seedFrom = value;
    } else throw new Error(`unexpected argument "${arg}"`);
  }
  return out;
}

export interface LiveDllSeedCopy { id: string; from: string; to: string }

export interface LiveDllPlanTarget extends LiveDllTargetSpec {
  argv: string[];
  /** Absolute expected output path. */
  outputAbs: string;
  env: Record<string, string>;
  seeded: boolean;
}

export interface BuildLiveDllsPlan {
  root: string;
  mode: BuildLiveDllsMode;
  seedFrom: string | null;
  targets: LiveDllPlanTarget[];
  seedCopies: LiveDllSeedCopy[];
  outputs: string[];
}

/**
 * Seed copy plan: seedable targets only, whose source binary exists in `seedRoot`
 * and whose crate has no diff vs `main` in this checkout. Seeding from the
 * checkout itself is a no-op (never copy a file onto itself).
 */
export function planSeedCopies(root: string, seedRoot: string | null, opts: {
  exists?: (p: string) => boolean;
  hasDiff?: (crateDirRel: string) => boolean;
  /** Target set to seed from; defaults to the real-shader set (back-compat). */
  targets?: LiveDllTargetSpec[];
} = {}): LiveDllSeedCopy[] {
  if (!seedRoot) return [];
  const seedAbs = path.resolve(seedRoot);
  if (path.resolve(root) === seedAbs) return [];
  const exists = opts.exists ?? existsSync;
  const hasDiff = opts.hasDiff ?? (() => true); // unknown diff fails closed: no seeding
  const copies: LiveDllSeedCopy[] = [];
  for (const t of opts.targets ?? LIVE_DLL_TARGETS) {
    if (!t.seedable) continue;
    if (hasDiff(t.crateDir)) continue;
    const from = path.join(seedAbs, t.output);
    if (!exists(from)) continue;
    copies.push({ id: t.id, from, to: path.join(path.resolve(root), t.output) });
  }
  return copies;
}

/**
 * Full build-live-dlls plan: exact cargo argv per target (never `--target`),
 * `ARK_DXIL_SPIRV_LIB_DIR` defaulted for the pipeline build, and the seed copy
 * plan. Pure given `exists`/`hasDiff` probes (tests inject fakes).
 */
export function buildLiveDllsPlan(root: string, opts: {
  env?: Record<string, string | undefined>;
  homeDir?: string;
  seedFrom?: string | null;
  exists?: (p: string) => boolean;
  hasDiff?: (crateDirRel: string) => boolean;
  /** Binary set to plan; defaults to `cutover` (the 200+ FPS Rust Vulkan stack). */
  mode?: BuildLiveDllsMode;
} = {}): BuildLiveDllsPlan {
  const rootAbs = path.resolve(root);
  const env = opts.env ?? {};
  const mode: BuildLiveDllsMode = opts.mode ?? "cutover";
  const specs = mode === "real-shader" ? REAL_SHADER_LIVE_DLL_TARGETS : CUTOVER_LIVE_DLL_TARGETS;
  const seedFrom = opts.seedFrom ? path.resolve(opts.seedFrom) : null;
  const seedCopies = planSeedCopies(rootAbs, seedFrom, { ...opts, targets: specs });
  const seededIds = new Set(seedCopies.map((c) => c.id));
  const pipelineEnv = { ARK_DXIL_SPIRV_LIB_DIR: defaultDxilSpirvLibDir(env, opts.homeDir) };
  const targets: LiveDllPlanTarget[] = specs.map((t) => ({
    ...t,
    argv: ["cargo", "build", "--release", ...t.cargoArgs, "--manifest-path", t.manifest],
    outputAbs: path.join(rootAbs, t.output),
    env: t.id === "ark_vk_pipeline" ? pipelineEnv : {},
    seeded: seededIds.has(t.id),
  }));
  return { root: rootAbs, mode, seedFrom, targets, seedCopies, outputs: targets.map((t) => t.outputAbs) };
}

/** Main-checkout path from `git worktree list --porcelain` entries (first entry), or null when none. */
export function mainCheckoutPath(worktrees: WorktreeEntry[]): string | null {
  return worktrees.find((w) => !w.bare)?.path ?? null;
}

/** True when the crate differs from `main` (committed diff, staged, or dirty/untracked). Git failure fails closed as "differs". */
export function crateHasDiffVsMain(root: string, crateDirRel: string): boolean {
  const diff = gitCapture(["diff", "--quiet", "main", "--", crateDirRel], root);
  if (diff.code !== 0) return true;
  const status = gitCapture(["status", "--porcelain", "--", crateDirRel], root);
  return status.code !== 0 || status.out.trim() !== "";
}

export async function cmdBuildLiveDlls(args: string[]): Promise<number> {
  const json = wantsJson(args);
  let parsed: BuildLiveDllsArgs;
  try {
    parsed = parseBuildLiveDllsArgs(args);
  } catch (e) {
    return commandError(`build-live-dlls: ${(e as Error).message}`, json);
  }
  const root = fileURLToPath(new URL("../", import.meta.url));
  let seedFrom = parsed.seedFrom ? path.resolve(parsed.seedFrom) : null;
  if (!seedFrom) {
    const list = gitCapture(["worktree", "list", "--porcelain"], root);
    if (list.code === 0) {
      const mainPath = mainCheckoutPath(parseWorktreeListPorcelain(list.out));
      if (mainPath && path.resolve(mainPath) !== path.resolve(root)) seedFrom = path.resolve(mainPath);
    }
  }
  const plan = buildLiveDllsPlan(root, {
    env: process.env,
    seedFrom,
    mode: parsed.mode,
    hasDiff: (rel) => crateHasDiffVsMain(root, rel),
  });
  if (parsed.dryRun) {
    if (json) {
      console.log(JSON.stringify({ dryRun: true, mode: plan.mode, root: plan.root, seedFrom: plan.seedFrom, targets: plan.targets, seedCopies: plan.seedCopies, outputs: plan.outputs }, null, 1));
    } else {
      for (const c of plan.seedCopies) console.log(`seed cp ${c.from} -> ${c.to}`);
      if (!plan.seedCopies.length && plan.seedFrom) console.log(`seed: none (no unchanged, present seedable binaries under ${plan.seedFrom})`);
      for (const t of plan.targets) {
        const envPrefix = Object.entries(t.env).map(([k, v]) => `${k}=${v} `).join("");
        console.log(t.seeded ? `seeded (skip build): ${t.outputAbs}` : `$ ${envPrefix}${t.argv.join(" ")}`);
        console.log(`  output: ${t.outputAbs}`);
      }
    }
    return 0;
  }
  const failures: string[] = [];
  for (const c of plan.seedCopies) {
    try {
      mkdirSync(path.dirname(c.to), { recursive: true });
      copyFileSync(c.from, c.to);
      console.log(`seeded ${c.id}: ${c.to}`);
    } catch (e) {
      failures.push(`seed copy for ${c.id} failed (${(e as Error).message})`);
    }
  }
  if (!failures.length) {
    for (const t of plan.targets) {
      if (t.seeded) continue;
      console.log(`$ ${Object.entries(t.env).map(([k, v]) => `${k}=${v} `).join("")}${t.argv.join(" ")}`);
      const proc = Bun.spawn(t.argv, { cwd: root, stdout: "inherit", stderr: "inherit", stdin: "inherit", env: { ...process.env, ...t.env } });
      const code = await proc.exited;
      if (code !== 0) failures.push(`${t.id}: cargo exited ${code}`);
    }
  }
  const missing = plan.outputs.filter((o) => !existsSync(o));
  for (const m of missing) failures.push(`expected output missing after build: ${m}`);
  if (json) {
    console.log(JSON.stringify({ ok: failures.length === 0, mode: plan.mode, root: plan.root, seedFrom: plan.seedFrom, targets: plan.targets, seedCopies: plan.seedCopies, outputs: plan.outputs, missing, failures }, null, 1));
  } else if (failures.length) {
    for (const f of failures) console.error(`openark: build-live-dlls: ${f}`);
    console.log("BUILD-LIVE-DLLS FAIL");
  } else {
    for (const o of plan.outputs) console.log(`built: ${o}`);
    console.log("BUILD-LIVE-DLLS PASS");
  }
  return failures.length ? 1 : 0;
}

// ---------- release ----------

export type ReleaseBump = "patch" | "minor";

export interface Semver { major: number; minor: number; patch: number }

/** Strict canonical `vX.Y.Z` parse (no leading zeros, no prerelease/build suffixes, safe-integer components only); returns null for anything else. */
export function parseVersionTag(tag: string): Semver | null {
  if (typeof tag !== "string") return null;
  const m = /^v(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/.exec(tag.trim());
  if (!m) return null;
  const major = Number(m[1]);
  const minor = Number(m[2]);
  const patch = Number(m[3]);
  if (!Number.isSafeInteger(major) || !Number.isSafeInteger(minor) || !Number.isSafeInteger(patch)) return null;
  return { major, minor, patch };
}

/** Highest strict `vX.Y.Z` tag among `tags`, normalized to `vX.Y.Z`; null when none qualify. */
export function latestReleaseTag(tags: Iterable<string>): string | null {
  let best: Semver | null = null;
  for (const tag of tags) {
    const v = parseVersionTag(tag);
    if (!v) continue;
    if (!best || v.major > best.major || (v.major === best.major && (v.minor > best.minor || (v.minor === best.minor && v.patch > best.patch)))) best = v;
  }
  return best ? `v${best.major}.${best.minor}.${best.patch}` : null;
}

/** Next release tag: no prior tag -> v0.1.0 (first release); otherwise bump patch, or minor resetting patch. */
export function computeNextReleaseTag(latestTag: string | null | undefined, bump: ReleaseBump): string {
  if (bump !== "patch" && bump !== "minor") throw new Error(`invalid release bump "${String(bump)}" (expected patch|minor)`);
  if (latestTag === null || latestTag === undefined) return "v0.1.0";
  if (typeof latestTag !== "string") throw new Error(`invalid latest release tag "${String(latestTag)}" (expected vX.Y.Z)`);
  if (!latestTag.trim()) return "v0.1.0";
  const v = parseVersionTag(latestTag);
  if (!v) throw new Error(`invalid latest release tag "${latestTag}" (expected vX.Y.Z)`);
  if (bump === "patch") {
    if (v.patch >= Number.MAX_SAFE_INTEGER) throw new Error(`version overflow: cannot bump patch of "${latestTag}" past Number.MAX_SAFE_INTEGER`);
    return `v${v.major}.${v.minor}.${v.patch + 1}`;
  }
  if (v.minor >= Number.MAX_SAFE_INTEGER) throw new Error(`version overflow: cannot bump minor of "${latestTag}" past Number.MAX_SAFE_INTEGER`);
  return `v${v.major}.${v.minor + 1}.0`;
}

/** Standard `<sha256>  <filename>\n` manifest line (two spaces, as `sha256sum -c` expects). */
export function formatSha256Manifest(sha256: string, filename = "OpenARK.exe"): string {
  const norm = sha256.trim().toLowerCase();
  if (!/^[0-9a-f]{64}$/.test(norm)) throw new Error(`invalid SHA-256 digest "${sha256}" (expected 64 hex chars)`);
  if (!filename || /[\s/\\]/.test(filename)) throw new Error(`invalid manifest filename "${filename}" (expected a bare filename)`);
  return `${norm}  ${filename}\n`;
}

/** A `git status --porcelain` output represents a clean tree only when it prints nothing at all. */
export function isCleanGitTree(porcelainStatus: string): boolean {
  return porcelainStatus.trim() === "";
}

/** Rehearsal whenever this run must never tag/publish: local dry-run, explicit rehearsal, or any non-main branch. */
export function releaseMode(opts: { branch: string | null | undefined; dryRun?: boolean; rehearsal?: boolean }): "rehearsal" | "publish" {
  return opts.dryRun || opts.rehearsal || opts.branch !== "main" ? "rehearsal" : "publish";
}

export function releaseWorkflowCommand(bump: ReleaseBump, dryRun: boolean, ref = "main"): string {
  return `gh workflow run release.yml --ref ${ref} -f bump=${bump} -f dry_run=${dryRun ? "true" : "false"}`;
}

export interface ReleasePlan {
  bump: ReleaseBump;
  latestTag: string | null;
  nextTag: string;
  mode: "rehearsal" | "publish";
  rehearsal: boolean;
  dryRun: boolean;
  branch: string | null;
  headSha: string | null;
  clean: boolean;
  ghReady: boolean;
  /** Command for the effective mode (dry_run=true in rehearsal); previews never execute it. */
  workflowCommand: string;
  /** The live publish command (dry_run=false on main), shown alongside a preview. */
  publishCommand: string;
  /** Blockers for a live publish; empty for dry-run/rehearsal previews (checks are still recorded). */
  errors: string[];
}

export function planRelease(opts: {
  bump: ReleaseBump;
  latestTag: string | null;
  branch: string | null;
  headSha: string | null;
  clean: boolean;
  ghReady: boolean;
  dryRun?: boolean;
  rehearsal?: boolean;
}): ReleasePlan {
  const mode = releaseMode(opts);
  const rehearsal = mode === "rehearsal";
  const errors: string[] = [];
  if (mode === "publish") {
    if (!opts.clean) errors.push("git working tree is not clean");
    if (!opts.ghReady) errors.push("gh CLI not found on PATH");
  }
  return {
    bump: opts.bump,
    latestTag: opts.latestTag,
    nextTag: computeNextReleaseTag(opts.latestTag, opts.bump),
    mode,
    rehearsal,
    dryRun: !!opts.dryRun,
    branch: opts.branch,
    headSha: opts.headSha,
    clean: opts.clean,
    ghReady: opts.ghReady,
    workflowCommand: releaseWorkflowCommand(opts.bump, rehearsal),
    publishCommand: releaseWorkflowCommand(opts.bump, false),
    errors,
  };
}

export async function cmdRelease(args: string[]): Promise<number> {
  const json = wantsJson(args);
  let bump: string = "patch";
  let dryRun = false;
  let rehearsal = false;
  for (let i = 0; i < args.length; i++) {
    const arg = args[i]!;
    if (arg === "--json") continue;
    else if (arg === "--dry-run") dryRun = true;
    else if (arg === "--rehearsal") rehearsal = true;
    else if (arg === "--bump") {
      const next = args[++i];
      if (!next) return commandError("release: --bump requires patch|minor", json);
      bump = next;
    } else if (arg.startsWith("--bump=")) bump = arg.slice("--bump=".length);
    else if (arg === "--help" || arg === "-h") { console.log(`Usage: ${"openark release [--bump patch|minor] [--dry-run] [--rehearsal] [--json]"}`); return 0; }
    else return commandError(`release: unexpected argument "${arg}"`, json);
  }
  if (bump !== "patch" && bump !== "minor") return commandError(`release: invalid --bump "${bump}" (expected patch|minor)`, json);

  const root = fileURLToPath(new URL("../", import.meta.url));
  const tagsRun = gitCapture(["tag", "--list", "v*", "--sort=-v:refname"], root);
  if (tagsRun.code !== 0) return commandError(`release: git tag failed (${tagsRun.out.trim().slice(0, 200)})`, json);
  const headRun = gitCapture(["rev-parse", "HEAD"], root);
  const branchRun = gitCapture(["branch", "--show-current"], root);
  const statusRun = gitCapture(["status", "--porcelain"], root);
  const plan = planRelease({
    bump: bump as ReleaseBump,
    latestTag: latestReleaseTag(tagsRun.out.split(/\r?\n/)),
    branch: branchRun.code === 0 && branchRun.out.trim() ? branchRun.out.trim() : "HEAD",
    headSha: headRun.code === 0 && headRun.out.trim() ? headRun.out.trim() : null,
    clean: statusRun.code === 0 && isCleanGitTree(statusRun.out),
    ghReady: Bun.which("gh") !== null,
    dryRun,
    rehearsal,
  });

  if (dryRun) {
    if (json) console.log(JSON.stringify(plan, null, 1));
    else {
      console.log(`release plan (${plan.mode}${plan.rehearsal ? ", no tag/publish" : ""}):`);
      console.log(`  latest tag:  ${plan.latestTag ?? "(none)"}`);
      console.log(`  next tag:    ${plan.nextTag}`);
      console.log(`  commit:      ${plan.headSha ?? "(unknown)"}`);
      console.log(`  branch:      ${plan.branch ?? "(unknown)"}  clean: ${plan.clean}  gh: ${plan.ghReady ? "ready" : "NOT FOUND"}`);
      console.log(`  workflow:    ${plan.workflowCommand}`);
      if (plan.mode === "rehearsal") console.log(`  publish was: ${plan.publishCommand}`);
      console.log("  dry-run: nothing mutated, GitHub Actions not triggered");
    }
    return 0;
  }
  if (plan.errors.length) {
    if (json) console.log(JSON.stringify({ ...plan, error: plan.errors.join("; ") }, null, 1));
    else console.error(`openark: release: ${plan.errors.join("; ")}`);
    return 2;
  }
  if (!plan.ghReady) return commandError("release: gh CLI not found on PATH", json);
  const ref = plan.mode === "publish" || !plan.branch || plan.branch === "HEAD" ? "main" : plan.branch;
  const argv = ["gh", "workflow", "run", "release.yml", "--ref", ref, "-f", `bump=${plan.bump}`, "-f", `dry_run=${plan.rehearsal ? "true" : "false"}`];
  console.log(`$ ${argv.join(" ")}`);
  const proc = Bun.spawn(argv, { cwd: root, stdout: "inherit", stderr: "inherit", stdin: "inherit" });
  return proc.exited;
}

// ---------- north-star-check ----------

export interface NorthStarCheck {
  id: string;
  ok: boolean;
  detail: string;
}

export interface NorthStarCheckReport {
  ok: boolean;
  checks: NorthStarCheck[];
  violations: string[];
}

/** Workspace members the North Star contract requires in `asa-render/Cargo.toml`. */
export const NORTH_STAR_REQUIRED_MEMBERS = ["crates/ark-vk-renderer", "crates/ark-renderer-host"] as const;

/**
 * Pure, fail-closed structural lint of OpenARK's 200+ FPS (<= 5.0 ms) contract:
 * 1. `AGENTS.md` exists and carries the `200+ FPS` / `<= 5.0 ms` physics floor.
 * 2. `asa-render/Cargo.toml` lists both required renderer crates as members.
 * 3. `asa-render/client/crates/asa-client-prof/render-dev.ts` exists.
 * `exists`/`readFile` are injectable so unit tests can prove fail-closed
 * behavior on fixture trees without touching the real checkout.
 */
export function checkNorthStar(root: string, opts: {
  exists?: (p: string) => boolean;
  readFile?: (p: string) => string;
} = {}): NorthStarCheckReport {
  const exists = opts.exists ?? existsSync;
  const readFile = opts.readFile ?? ((p: string) => readFileSync(p, "utf8"));
  const checks: NorthStarCheck[] = [];
  const add = (id: string, ok: boolean, detail: string) => {
    checks.push({ id, ok, detail });
  };

  const agentsPath = path.join(root, "AGENTS.md");
  if (!exists(agentsPath)) {
    add("north-star-floor", false, `missing ${agentsPath.replace(/\\/g, "/")}`);
  } else {
    let text = "";
    try {
      text = readFile(agentsPath);
    } catch {
      text = "";
    }
    const missing = ["200+ FPS", "<= 5.0 ms"].filter((s) => !text.includes(s));
    add(
      "north-star-floor",
      missing.length === 0,
      missing.length === 0 ? "AGENTS.md carries the 200+ FPS (<= 5.0 ms) floor" : `AGENTS.md missing contract text: ${missing.join(", ")}`,
    );
  }

  const cargoPath = path.join(root, "asa-render", "Cargo.toml");
  let cargoText = "";
  if (exists(cargoPath)) {
    try {
      cargoText = readFile(cargoPath);
    } catch {
      cargoText = "";
    }
  }
  for (const member of NORTH_STAR_REQUIRED_MEMBERS) {
    const id = member === "crates/ark-vk-renderer" ? "ark-vk-renderer-member" : "ark-renderer-host-member";
    const present = cargoText.includes(`"${member}"`);
    add(id, present, present ? `asa-render/Cargo.toml lists "${member}"` : `asa-render/Cargo.toml missing workspace member "${member}"`);
  }

  const renderDevPath = path.join(root, "asa-render", "client", "crates", "asa-client-prof", "render-dev.ts");
  const renderDevPresent = exists(renderDevPath);
  add("render-dev-exists", renderDevPresent, renderDevPresent ? "render-dev.ts present" : `missing ${renderDevPath.replace(/\\/g, "/")}`);

  const violations = checks.filter((c) => !c.ok).map((c) => `${c.id}: ${c.detail}`);
  return { ok: violations.length === 0, checks, violations };
}

export async function cmdNorthStarCheck(args: string[]): Promise<number> {
  const json = wantsJson(args);
  for (const arg of args) {
    if (arg !== "--json") return commandError(`north-star-check: unexpected argument "${arg}"`, json);
  }
  const root = fileURLToPath(new URL("../", import.meta.url));
  const report = checkNorthStar(root);
  if (json) {
    console.log(JSON.stringify(report, null, 1));
  } else if (report.ok) {
    console.log("NORTH-STAR-CHECK PASS");
    for (const c of report.checks) console.log(`  ok ${c.id}: ${c.detail}`);
  } else {
    for (const c of report.checks) console.log(`  ${c.ok ? "ok" : "VIOLATION"} ${c.id}: ${c.detail}`);
    console.log("NORTH-STAR-CHECK FAIL");
  }
  return report.ok ? 0 : 1;
}
