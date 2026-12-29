// openark-native.ts — workspace-current native Blood `openark-cli` resolution, atomic caching,
// and delegation for OpenARK commands. Inside a Linux InstaBox worker checkout (.t3box), this
// never calls a stale installed `openark-cli` image binary; it builds and caches `blood/cli`
// keyed by compiler identity, `workspace.blood`, `package.lock`, `blood/cli`, and `blood-ark-core`.
import { createHash } from "node:crypto";
import { chmodSync, existsSync, mkdirSync, readdirSync, readFileSync, realpathSync, renameSync, rmSync, statSync } from "node:fs";
import os from "node:os";
import path from "node:path";

export const NATIVE_SUBCOMMANDS = [
  "offset-lint",
  "symbols",
  "files",
  "search",
] as const;

export type NativeSubcommand = (typeof NATIVE_SUBCOMMANDS)[number];

const NATIVE_SET = new Set<string>(NATIVE_SUBCOMMANDS);
const SKIP_DIRS = new Set([".blood", ".git", "target", "node_modules"]);
const INPUT_DIRS = ["blood/cli", "blood-ark-core"] as const;
const INPUT_FILES = ["workspace.blood", "package.lock"] as const;

export function isNativeSubcommand(cmd: string): cmd is NativeSubcommand {
  return NATIVE_SET.has(cmd);
}

export interface NativeResolveOptions {
  env?: Record<string, string | undefined>;
  platform?: NodeJS.Platform;
  homeDir?: string;
  repoRoot?: string;
  which?: (cmd: string) => string | null;
  exists?: (p: string) => boolean;
}

export function isNativeDisabled(env: Record<string, string | undefined> = process.env): boolean {
  return (
    (env.OPENARK_CLI_RUNTIME ?? "").trim().toLowerCase() === "bun" ||
    (env.OPENARK_USE_BUN ?? "").trim() === "1"
  );
}

/**
 * True only inside a Linux InstaBox (.t3box) worker checkout that has `blood/cli/package.blood`.
 * Never true on Windows PCs, macOS, or OVH (`/srv/ark`).
 */
export function isWorkerCheckout(repoRoot: string, opts: NativeResolveOptions = {}): boolean {
  const env = opts.env ?? process.env;
  const platform = opts.platform ?? process.platform;
  if (platform !== "linux") return false;
  const exists = opts.exists ?? existsSync;
  if (exists("/srv/ark")) return false;
  if (!exists(path.join(repoRoot, "blood", "cli", "package.blood"))) return false;
  const home = opts.homeDir ?? env.HOME ?? env.USERPROFILE ?? os.homedir();
  const boxUnit = (env.T3CODE_BOX_UNIT ?? "").trim();
  const gitCfg = (env.GIT_CONFIG_GLOBAL ?? "").trim();
  return (
    boxUnit.startsWith("instabox:") ||
    gitCfg.includes(".t3box") ||
    Boolean(home && exists(path.join(home, ".t3box")))
  );
}

export function nativeCliCacheDir(
  env: Record<string, string | undefined> = process.env,
  homeDir: string = env.HOME ?? env.USERPROFILE ?? os.homedir(),
): string {
  const override = (env.OPENARK_CLI_CACHE_DIR ?? "").trim();
  if (override) return path.resolve(override);
  return path.join(homeDir, ".cache", "openark", "openark-cli");
}

function resolveBloodBin(opts: NativeResolveOptions = {}): string | null {
  const env = opts.env ?? process.env;
  const exists = opts.exists ?? existsSync;
  const which = opts.which ?? ((name: string) => Bun.which(name));
  const onPath = which("blood");
  if (onPath && exists(onPath)) return onPath;
  const home = opts.homeDir ?? env.HOME ?? env.USERPROFILE ?? os.homedir();
  if (home) {
    const candidate = path.join(home, ".blood", "bin", "blood");
    if (exists(candidate)) return candidate;
  }
  return null;
}

function hashFileEntry(hash: ReturnType<typeof createHash>, label: string, fullPath: string): void {
  hash.update(label);
  hash.update("\0");
  hash.update(readFileSync(fullPath));
  hash.update("\0");
}

function collectInputFiles(baseDir: string, relPrefix: string, out: Array<{ label: string; full: string }>): void {
  let entries: import("node:fs").Dirent[];
  try {
    entries = readdirSync(baseDir, { withFileTypes: true });
  } catch {
    return;
  }
  for (const e of entries) {
    if (e.name.startsWith(".")) continue;
    const full = path.join(baseDir, e.name);
    const rel = `${relPrefix}/${e.name}`;
    if (e.isDirectory()) {
      if (!SKIP_DIRS.has(e.name)) collectInputFiles(full, rel, out);
    } else if (e.isFile() && !e.name.endsWith("_tests.blood")) {
      out.push({ label: rel, full });
    }
  }
}

export interface NativeCliKey {
  key: string;
  bloodBin: string;
  bloodVersion: string;
  fileCount: number;
}

/**
 * Computes the cache key for the workspace `blood/cli` binary from:
 * - resolved `blood` compiler version + real binary path/size/mtime (and `BLOOD_REAL_BIN` if set)
 * - `workspace.blood` and `package.lock`
 * - all non-test files under `blood/cli/` and `blood-ark-core/`
 * Unrelated repo edits and `*_tests.blood` edits do not change the key.
 */
export function computeNativeCliKey(repoRoot: string, opts: NativeResolveOptions = {}): NativeCliKey {
  const env = opts.env ?? process.env;
  const bloodBin = resolveBloodBin(opts);
  if (!bloodBin) {
    throw new NativeCliBuildError("blood compiler not found on PATH or ~/.blood/bin/blood", 1);
  }

  const versionProc = Bun.spawnSync([bloodBin, "--version"], {
    env: { ...process.env, ...env },
    stdout: "pipe",
    stderr: "pipe",
  });
  const bloodVersion = `${versionProc.stdout.toString()}${versionProc.stderr.toString()}`.trim();
  if (versionProc.exitCode !== 0) {
    throw new NativeCliBuildError(`blood --version failed (exit ${versionProc.exitCode}): ${bloodVersion}`, versionProc.exitCode ?? 1);
  }

  const hash = createHash("sha256");
  hash.update("openark-cli-v1\0");
  hash.update(`platform:${opts.platform ?? process.platform}/${process.arch}\0`);
  hash.update(`blood-version:${bloodVersion}\0`);

  const compilerPaths = new Set<string>([bloodBin]);
  if (env.BLOOD_REAL_BIN?.trim()) compilerPaths.add(env.BLOOD_REAL_BIN.trim());
  for (const cp of [...compilerPaths].sort()) {
    try {
      const real = realpathSync(cp);
      const st = statSync(real);
      hash.update(`compiler:${cp}->${real}:${st.size}:${Math.trunc(st.mtimeMs)}\0`);
    } catch {
      hash.update(`compiler-missing:${cp}\0`);
    }
  }

  const files: Array<{ label: string; full: string }> = [];
  for (const rel of INPUT_FILES) {
    const full = path.join(repoRoot, rel);
    if (existsSync(full)) files.push({ label: rel, full });
  }
  for (const dir of INPUT_DIRS) {
    collectInputFiles(path.join(repoRoot, dir), dir, files);
  }
  files.sort((a, b) => (a.label < b.label ? -1 : a.label > b.label ? 1 : 0));

  for (const f of files) {
    hashFileEntry(hash, f.label, f.full);
  }

  return {
    key: hash.digest("hex").slice(0, 16),
    bloodBin,
    bloodVersion,
    fileCount: files.length,
  };
}

export class NativeCliBuildError extends Error {
  readonly exitCode: number;
  constructor(message: string, exitCode = 1) {
    super(message);
    this.name = "NativeCliBuildError";
    this.exitCode = exitCode;
  }
}

export interface EnsureNativeOptions extends NativeResolveOptions {
  build?: (repoRoot: string, bloodBin: string, tmpOut: string) => { code: number; output: string };
  stderr?: (msg: string) => void;
}

function defaultRunBuild(repoRoot: string, bloodBin: string, tmpOut: string, env: Record<string, string | undefined>): { code: number; output: string } {
  const spawnEnv = { ...process.env, ...env };
  const runCmd = (argv: string[]) => {
    const proc = Bun.spawnSync(argv, { cwd: repoRoot, env: spawnEnv, stdout: "pipe", stderr: "pipe" });
    return {
      code: proc.exitCode ?? 1,
      output: `${proc.stdout.toString()}${proc.stderr.toString()}`.trim(),
    };
  };

  if (!existsSync(path.join(repoRoot, ".blood", "pkgs"))) {
    const fetchRes = runCmd([bloodBin, "pkg", "fetch"]);
    if (fetchRes.code !== 0) {
      return { code: fetchRes.code, output: `blood pkg fetch failed:\n${fetchRes.output}` };
    }
  }

  let buildRes = runCmd([bloodBin, "build", "--release", "blood/cli", "-o", tmpOut]);
  if (buildRes.code !== 0 && /run blood pkg fetch/i.test(buildRes.output)) {
    const fetchRes = runCmd([bloodBin, "pkg", "fetch"]);
    if (fetchRes.code !== 0) {
      return { code: fetchRes.code, output: `blood pkg fetch failed:\n${fetchRes.output}` };
    }
    buildRes = runCmd([bloodBin, "build", "--release", "blood/cli", "-o", tmpOut]);
  }
  return buildRes;
}

/**
 * Ensures the workspace-current `blood/cli` binary exists in the content-addressed cache.
 * Builds atomically into a temp file and renames into place. Throws `NativeCliBuildError` on failure.
 */
export function ensureWorkspaceNativeCli(repoRoot: string, opts: EnsureNativeOptions = {}): string {
  const env = opts.env ?? process.env;
  const home = opts.homeDir ?? env.HOME ?? env.USERPROFILE ?? os.homedir();
  const { key, bloodBin } = computeNativeCliKey(repoRoot, opts);
  const binName = (opts.platform ?? process.platform) === "win32" ? "openark-cli.exe" : "openark-cli";
  const dir = path.join(nativeCliCacheDir(env, home), key);
  const finalBin = path.join(dir, binName);
  if (existsSync(finalBin)) return finalBin;

  mkdirSync(dir, { recursive: true });
  const tmpBin = path.join(dir, `${binName}.tmp.${process.pid}.${Date.now()}`);
  const logErr = opts.stderr ?? ((msg: string) => console.error(msg));
  logErr(`openark: building workspace Blood CLI (${key})...`);

  const runBuild = opts.build ?? ((r, b, t) => defaultRunBuild(r, b, t, env));
  try {
    const res = runBuild(repoRoot, bloodBin, tmpBin);
    if (res.code !== 0) {
      throw new NativeCliBuildError(
        `failed to build workspace Blood CLI (exit ${res.code})${res.output ? `:\n${res.output}` : ""}`,
        res.code,
      );
    }
    if (!existsSync(tmpBin)) {
      throw new NativeCliBuildError(`blood build exited 0 but did not produce ${tmpBin}`, 1);
    }
    chmodSync(tmpBin, 0o755);
    renameSync(tmpBin, finalBin);
    return finalBin;
  } finally {
    if (existsSync(tmpBin)) {
      try {
        rmSync(tmpBin, { force: true });
      } catch {
        // best-effort cleanup
      }
    }
  }
}

/**
 * Resolves the native `openark-cli` binary.
 * - Honors `OPENARK_CLI_RUNTIME=bun`, `OPENARK_USE_BUN=1`, and `OPENARK_CLI_BIN` (including `""`).
 * - Inside a Linux InstaBox worker checkout (`opts.repoRoot` set and `isWorkerCheckout` true),
 *   never falls back to PATH / `~/.local/bin` / `~/.cache/blood-bins` (avoiding stale image binaries).
 *   Returns the cached workspace-current binary path if already built, or `null` if not built yet.
 * - Outside a worker checkout, resolves installed binaries from PATH, `~/.local/bin`, or `~/.cache/blood-bins`.
 */
export function resolveNativeCli(opts: NativeResolveOptions = {}): string | null {
  const env = opts.env ?? process.env;
  if (isNativeDisabled(env)) return null;

  const exists = opts.exists ?? existsSync;
  const platform = opts.platform ?? process.platform;
  const binName = platform === "win32" ? "openark-cli.exe" : "openark-cli";

  // Explicit override for custom installs or deterministic missing-binary testing.
  if (env.OPENARK_CLI_BIN !== undefined) {
    const override = env.OPENARK_CLI_BIN.trim();
    return override && exists(override) ? override : null;
  }

  // Inside a worker checkout, never pick up a stale pre-installed image binary.
  if (opts.repoRoot && isWorkerCheckout(opts.repoRoot, opts)) {
    try {
      const home = opts.homeDir ?? env.HOME ?? env.USERPROFILE ?? os.homedir();
      const { key } = computeNativeCliKey(opts.repoRoot, opts);
      const cached = path.join(nativeCliCacheDir(env, home), key, binName);
      return exists(cached) ? cached : null;
    } catch {
      return null;
    }
  }

  const which = opts.which ?? ((name: string) => Bun.which(name));
  const onPath = which("openark-cli");
  if (onPath && exists(onPath)) return onPath;

  const home = opts.homeDir ?? env.HOME ?? env.USERPROFILE ?? os.homedir();
  if (home) {
    for (const candidate of [
      path.join(home, ".local", "bin", binName),
      path.join(home, ".cache", "blood-bins", binName),
    ]) {
      if (exists(candidate)) return candidate;
    }
  }

  return null;
}

export interface NativeInvocation {
  args: string[];
  cwd: string;
}

/**
 * Normalizes a target path relative to `cwd` for `openark-cli`'s `symbols`/`files`/`search`
 * commands (whose Blood implementation joins targets onto `root`). Returns `null` if an
 * absolute target lies outside `cwd` so the caller safely falls back to Bun.
 */
function normalizeTargetForCwd(target: string, cwd: string): string | null {
  if (!path.isAbsolute(target)) return target;
  const rel = path.relative(cwd, target);
  if (!rel) return ".";
  if (rel === ".." || rel.startsWith(`..${path.sep}`) || path.isAbsolute(rel)) return null;
  return rel.replace(/\\/g, "/");
}

/**
 * Builds the `openark-cli` argv + cwd for a verified native subcommand.
 * Returns `null` when the invocation requires Bun-only behavior (invalid or missing arguments, whose
 * usage errors belong to Bun, or absolute scan paths outside `cwd`).
 */
export function buildNativeInvocation(
  cmd: string,
  rest: string[],
  opts: { repoRoot: string; cwd?: string },
): NativeInvocation | null {
  if (!isNativeSubcommand(cmd)) return null;
  const repoRoot = path.resolve(opts.repoRoot);
  const cwd = path.resolve(opts.cwd ?? process.cwd());

  switch (cmd) {
    case "offset-lint": {
      const positional = rest.filter((a) => !a.startsWith("--"));
      if (positional.length > 1) return null;
      const targetRoot = positional[0] ? path.resolve(cwd, positional[0]) : repoRoot;
      const flags = rest.filter((a) => a.startsWith("--"));
      return { args: [cmd, targetRoot, ...flags], cwd };
    }

    case "symbols": {
      const mapped: string[] = [];
      let targetCount = 0;
      for (const a of rest) {
        if (a.startsWith("--")) {
          mapped.push(a);
          continue;
        }
        const norm = normalizeTargetForCwd(a, cwd);
        if (norm === null) return null;
        mapped.push(norm);
        targetCount++;
      }
      if (targetCount === 0) return null;
      return { args: ["symbols", ...mapped], cwd };
    }

    case "files": {
      const mapped: string[] = [];
      for (const a of rest) {
        if (a.startsWith("--")) {
          mapped.push(a);
          continue;
        }
        const norm = normalizeTargetForCwd(a, cwd);
        if (norm === null) return null;
        mapped.push(norm);
      }
      return { args: ["files", ...mapped], cwd };
    }

    case "search": {
      const mapped: string[] = [];
      let sawPattern = false;
      for (const a of rest) {
        if (a.startsWith("--")) {
          mapped.push(a);
          continue;
        }
        if (!sawPattern) {
          sawPattern = true;
          mapped.push(a);
          continue;
        }
        const norm = normalizeTargetForCwd(a, cwd);
        if (norm === null) return null;
        mapped.push(norm);
      }
      if (!sawPattern) return null;
      return { args: ["search", ...mapped], cwd };
    }
  }
}

export interface TryNativeOptions extends EnsureNativeOptions {
  repoRoot: string;
  cwd?: string;
  spawn?: (bin: string, args: string[], cwd: string) => Promise<number>;
}

/**
 * Resolves (and inside a worker checkout, atomically builds if stale/missing) the native Blood CLI
 * and runs `args` with `cwd`, inheriting stdio and preserving exit status and `OPENARK_CALLER_CWD`.
 * Returns `null` when native is disabled, `OPENARK_CLI_BIN` is empty/missing, or no installed binary
 * exists outside a worker checkout. In a worker checkout, build failures print to stderr and return
 * a non-zero exit code (no silent fallback to stale binaries or Bun).
 */
export async function execNativeCli(
  args: string[],
  cwd: string,
  opts: TryNativeOptions,
): Promise<number | null> {
  const env = opts.env ?? process.env;
  if (isNativeDisabled(env)) return null;

  let bin: string | null;
  if (env.OPENARK_CLI_BIN !== undefined) {
    const override = env.OPENARK_CLI_BIN.trim();
    const exists = opts.exists ?? existsSync;
    bin = override && exists(override) ? override : null;
  } else if (isWorkerCheckout(opts.repoRoot, opts)) {
    try {
      bin = ensureWorkspaceNativeCli(opts.repoRoot, opts);
    } catch (err) {
      const logErr = opts.stderr ?? ((msg: string) => console.error(msg));
      logErr(`openark: ${err instanceof Error ? err.message : String(err)}`);
      return err instanceof NativeCliBuildError ? err.exitCode || 1 : 1;
    }
  } else {
    bin = resolveNativeCli(opts);
  }

  if (!bin) return null;

  if (opts.spawn) {
    return opts.spawn(bin, args, cwd);
  }

  try {
    const spawnEnv = {
      ...process.env,
      ...env,
      OPENARK_CALLER_CWD: env.OPENARK_CALLER_CWD ?? process.cwd(),
    };
    const proc = Bun.spawn([bin, ...args], {
      cwd,
      env: spawnEnv,
      stdout: "inherit",
      stderr: "inherit",
      stdin: "inherit",
    });
    return await proc.exited;
  } catch (err) {
    if (isWorkerCheckout(opts.repoRoot, opts) && env.OPENARK_CLI_BIN === undefined) {
      const logErr = opts.stderr ?? ((msg: string) => console.error(msg));
      logErr(`openark: failed to execute ${bin}: ${err instanceof Error ? err.message : String(err)}`);
      return 1;
    }
    return null;
  }
}

/**
 * Attempts to run `cmd` on the native Blood `openark-cli` binary, inheriting stdout/stderr/stdin
 * and returning its exact exit code. Returns `null` if native delegation is disabled, binary is
 * missing (outside a worker checkout), or the invocation needs Bun fallback.
 */
export async function tryNativeCli(
  cmd: string,
  rest: string[],
  opts: TryNativeOptions,
): Promise<number | null> {
  const invocation = buildNativeInvocation(cmd, rest, { repoRoot: opts.repoRoot, cwd: opts.cwd });
  if (!invocation) return null;
  return execNativeCli(invocation.args, invocation.cwd, opts);
}
