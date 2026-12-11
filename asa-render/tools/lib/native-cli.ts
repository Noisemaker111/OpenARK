/**
 * Shared runner for native CLIs that emit a JSON report.
 *
 * Native C++/Vulkan/driver code prints diagnostics to stdout/stderr that can
 * corrupt or interleave with machine-readable JSON, and a bare `exit 1`
 * hides the real reason. So runners must NEVER parse raw native stdout for
 * JSON. Instead this helper passes `--out <tmpfile>` (atomically written by
 * the native CLI) and parses strictly from that file, ignoring any garbage
 * on stdout. On non-zero exit, missing file, or corrupt JSON it throws a
 * structured {@link NativeCliError} carrying the exit code plus the last 25
 * non-empty stderr/stdout lines — never a blind `exit 1`.
 *
 * Usage:
 * ```ts
 * const { report } = await runNativeJsonCli({
 *   cmd: "ark-dxil-vk",
 *   args: ["difftest", "--json"],
 * });
 * // `ark-dxil-vk translate ...` takes its SPIR-V dir via `--out`, so point
 * // the helper at its summary flag instead:
 * const { report } = await runNativeJsonCli({
 *   cmd: "ark-dxil-vk",
 *   args: ["translate", shadersDir, "--out", spirvDir],
 *   outFlag: "--summary-out",
 * });
 * ```
 */
import { randomUUID } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, rmSync } from "node:fs";
import * as os from "node:os";
import * as path from "node:path";

/** Last non-empty lines of `text` (blank/whitespace-only lines dropped). */
export function diagnosticTail(text: string, maxLines = 25): string[] {
  const lines = text
    .split(/\r?\n/)
    .map((line) => line.trimEnd())
    .filter((line) => line.trim().length > 0);
  return lines.slice(-maxLines);
}

export interface RunNativeJsonCliOptions {
  /** Executable to run (e.g. `"ark-dxil-vk"`, `process.execPath`, `"cargo"`). */
  cmd: string;
  /** Arguments before the `--out <tmpfile>` pair the helper appends. */
  args?: string[];
  /** Flag used to pass the report path. Default `"--out"`. */
  outFlag?: string;
  cwd?: string;
  /** Extra environment variables (merged over `process.env`). */
  env?: Record<string, string>;
}

export interface RunNativeJsonCliResult<T = unknown> {
  /** JSON parsed strictly from the `--out` file — never from stdout. */
  report: T;
  exitCode: 0;
  stdout: string;
  stderr: string;
  /** Temp `--out` path used (already cleaned up when this resolves). */
  outPath: string;
}

export class NativeCliError extends Error {
  readonly exitCode: number | null;
  readonly signal: string | null;
  readonly cmdLine: string;
  readonly outPath: string;
  readonly stdoutTail: string[];
  readonly stderrTail: string[];
  /** Report parsed from the `--out` file before the failure, when it existed. */
  readonly report?: unknown;

  constructor(init: {
    message: string;
    exitCode: number | null;
    signal: string | null;
    cmdLine: string;
    outPath: string;
    stdoutTail: string[];
    stderrTail: string[];
    report?: unknown;
    cause?: unknown;
  }) {
    super(init.message, init.cause === undefined ? undefined : { cause: init.cause });
    this.name = "NativeCliError";
    this.exitCode = init.exitCode;
    this.signal = init.signal;
    this.cmdLine = init.cmdLine;
    this.outPath = init.outPath;
    this.stdoutTail = init.stdoutTail;
    this.stderrTail = init.stderrTail;
    if ("report" in init) this.report = init.report;
  }
}

function quoteArg(arg: string): string {
  return /[\s"]/.test(arg) ? JSON.stringify(arg) : arg;
}

function formatTails(stdoutTail: string[], stderrTail: string[]): string {
  const section = (title: string, lines: string[]) =>
    lines.length > 0 ? `${title}\n${lines.join("\n")}` : `${title}\n<empty>`;
  return [
    section("--- stderr (last 25 non-empty lines) ---", stderrTail),
    section("--- stdout (last 25 non-empty lines) ---", stdoutTail),
  ].join("\n");
}

export async function runNativeJsonCli<T = unknown>(
  options: RunNativeJsonCliOptions,
): Promise<RunNativeJsonCliResult<T>> {
  const { cmd, cwd, env } = options;
  const args = options.args ?? [];
  const outFlag = options.outFlag ?? "--out";

  const tmpDir = path.join(os.tmpdir(), "opencode");
  mkdirSync(tmpDir, { recursive: true });
  const outPath = path.join(tmpDir, `native-cli-${process.pid}-${randomUUID()}.json`);
  const cmdLine = [cmd, ...args, outFlag, outPath].map(quoteArg).join(" ");

  let stdout = "";
  let stderr = "";
  let exitCode: number | null = null;
  let signal: string | null = null;
  let spawnError: unknown;

  try {
    const proc = Bun.spawn([cmd, ...args, outFlag, outPath], {
      cwd,
      env: { ...(process.env as Record<string, string>), ...env },
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
    });
    const [stdoutText, stderrText, code] = await Promise.all([
      new Response(proc.stdout).text(),
      new Response(proc.stderr).text(),
      proc.exited,
    ]);
    stdout = stdoutText;
    stderr = stderrText;
    exitCode = code;
    signal = proc.signalCode == null ? null : String(proc.signalCode);
  } catch (err) {
    spawnError = err;
  }

  const stdoutTail = diagnosticTail(stdout);
  const stderrTail = diagnosticTail(stderr);
  const cleanup = () => {
    try {
      if (existsSync(outPath)) rmSync(outPath, { force: true });
    } catch {
      // Best-effort cleanup; the report/diagnostic below is what matters.
    }
  };

  if (spawnError !== undefined) {
    cleanup();
    const detail = spawnError instanceof Error ? spawnError.message : String(spawnError);
    throw new NativeCliError({
      message: `native CLI failed to run: ${cmdLine}\nspawn error: ${detail}\n${formatTails(stdoutTail, stderrTail)}`,
      exitCode: null,
      signal: null,
      cmdLine,
      outPath,
      stdoutTail,
      stderrTail,
      cause: spawnError,
    });
  }

  // Parse strictly from the --out file. Stdout is never consulted for JSON.
  let report: unknown;
  let parseError: string | null = null;
  let fileExisted = false;
  let fileSnippet = "";
  if (exitCode === 0 || existsSync(outPath)) {
    try {
      const raw = readFileSync(outPath, "utf8");
      fileExisted = true;
      fileSnippet = raw.slice(0, 200);
      report = JSON.parse(raw) as unknown;
    } catch (err) {
      if (exitCode === 0 && !fileExisted && (err as NodeJS.ErrnoException)?.code === "ENOENT") {
        // exit 0 without writing the file: handled below as missing file.
      } else {
        parseError = err instanceof Error ? err.message : String(err);
      }
    }
  }

  if (exitCode === null || exitCode !== 0) {
    const status =
      exitCode === null ? `terminated by signal ${signal ?? "unknown"}` : `exited with code ${exitCode}`;
    const reportNote =
      parseError === null && fileExisted
        ? `\n--out report was written and parsed before the failure; it is attached as error.report (file: ${outPath})`
        : "";
    cleanup();
    throw new NativeCliError({
      message: `native CLI failed: ${cmdLine} ${status} (expected 0)${reportNote}\n${formatTails(stdoutTail, stderrTail)}`,
      exitCode,
      signal,
      cmdLine,
      outPath,
      stdoutTail,
      stderrTail,
      ...(parseError === null && fileExisted ? { report } : {}),
    });
  }

  if (!fileExisted && parseError === null) {
    cleanup();
    throw new NativeCliError({
      message: `native CLI exited 0 but did not write its ${outFlag} file: ${outPath}\ncommand: ${cmdLine}\n${formatTails(stdoutTail, stderrTail)}`,
      exitCode,
      signal,
      cmdLine,
      outPath,
      stdoutTail,
      stderrTail,
    });
  }

  if (parseError !== null) {
    cleanup();
    throw new NativeCliError({
      message: `native CLI wrote invalid JSON to its ${outFlag} file: ${outPath}\nparse error: ${parseError}\nfirst 200 chars: ${JSON.stringify(fileSnippet)}\ncommand: ${cmdLine}\n${formatTails(stdoutTail, stderrTail)}`,
      exitCode,
      signal,
      cmdLine,
      outPath,
      stdoutTail,
      stderrTail,
    });
  }

  cleanup();
  return { report: report as T, exitCode: 0, stdout, stderr, outPath };
}
