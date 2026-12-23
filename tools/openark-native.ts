// openark-native.ts — fast native Blood `openark-cli` delegation for 100%-parity local subcommands,
// with safe Bun fallback when `OPENARK_CLI_RUNTIME=bun`, binary is missing, or a Bun-only flag is used.
import { existsSync } from "node:fs";
import os from "node:os";
import path from "node:path";

export const NATIVE_SUBCOMMANDS = [
  "hygiene-check",
  "maps-check",
  "offset-lint",
  "stock-drift",
  "symbols",
  "files",
  "search",
] as const;

export type NativeSubcommand = (typeof NATIVE_SUBCOMMANDS)[number];

const NATIVE_SET = new Set<string>(NATIVE_SUBCOMMANDS);

export function isNativeSubcommand(cmd: string): cmd is NativeSubcommand {
  return NATIVE_SET.has(cmd);
}

export interface NativeResolveOptions {
  env?: Record<string, string | undefined>;
  platform?: NodeJS.Platform;
  homeDir?: string;
  which?: (cmd: string) => string | null;
  exists?: (p: string) => boolean;
}

export function isNativeDisabled(env: Record<string, string | undefined> = process.env): boolean {
  return (env.OPENARK_CLI_RUNTIME ?? "").trim().toLowerCase() === "bun";
}

/**
 * Resolves the installed native `openark-cli` binary from `PATH` or `~/.local/bin`.
 * Returns `null` when `OPENARK_CLI_RUNTIME=bun` or no binary is found (caller falls back to Bun).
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

  const which = opts.which ?? ((name: string) => Bun.which(name));
  const onPath = which("openark-cli");
  if (onPath && exists(onPath)) return onPath;

  const home = opts.homeDir ?? env.HOME ?? env.USERPROFILE ?? os.homedir();
  if (home) {
    const localBin = path.join(home, ".local", "bin", binName);
    if (exists(localBin)) return localBin;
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
 * Returns `null` when the invocation requires Bun-only behavior (e.g. `hygiene-check --tighten`,
 * invalid/missing required arguments whose usage/error formatting belongs to Bun, or absolute
 * scan paths outside `cwd`).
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
    case "hygiene-check": {
      if (rest.includes("--tighten")) return null;
      // Validate arguments so unexpected positional args or empty --rules fall through to Bun's error exit 2.
      for (let i = 0; i < rest.length; i++) {
        const a = rest[i]!;
        if (a === "--json") continue;
        if (a === "--rules") {
          const val = rest[i + 1];
          if (!val) return null;
          i++;
          continue;
        }
        if (a.startsWith("--rules=")) {
          if (!a.slice(8)) return null;
          continue;
        }
        return null;
      }
      return { args: ["hygiene-check", repoRoot, ...rest], cwd: repoRoot };
    }

    case "maps-check":
    case "offset-lint": {
      const positional = rest.filter((a) => !a.startsWith("--"));
      if (positional.length > 1) return null;
      const targetRoot = positional[0] ? path.resolve(cwd, positional[0]) : repoRoot;
      const flags = rest.filter((a) => a.startsWith("--"));
      return { args: [cmd, targetRoot, ...flags], cwd };
    }

    case "stock-drift": {
      return { args: ["stock-drift", "--root", repoRoot, ...rest], cwd };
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

export interface TryNativeOptions extends NativeResolveOptions {
  repoRoot: string;
  cwd?: string;
  spawn?: (bin: string, args: string[], cwd: string) => Promise<number>;
}

/**
 * Attempts to run `cmd` on the native Blood `openark-cli` binary, inheriting stdout/stderr/stdin
 * and returning its exact exit code. Returns `null` if native delegation is disabled, binary is
 * missing, spawn fails, or the invocation needs Bun fallback.
 */
export async function tryNativeCli(
  cmd: string,
  rest: string[],
  opts: TryNativeOptions,
): Promise<number | null> {
  const invocation = buildNativeInvocation(cmd, rest, { repoRoot: opts.repoRoot, cwd: opts.cwd });
  if (!invocation) return null;

  const bin = resolveNativeCli(opts);
  if (!bin) return null;

  if (opts.spawn) {
    return opts.spawn(bin, invocation.args, invocation.cwd);
  }

  try {
    const proc = Bun.spawn([bin, ...invocation.args], {
      cwd: invocation.cwd,
      stdout: "inherit",
      stderr: "inherit",
      stdin: "inherit",
    });
    return await proc.exited;
  } catch {
    return null;
  }
}
