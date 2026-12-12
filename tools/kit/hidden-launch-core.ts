// hidden-launch-core.ts — Shared pure helpers, types, and constants for the hidden-desktop launcher.
// Split from the canonical tools/kit/hidden-launch.ts implementation (formerly duplicated in
// asa-render/lib/ and ark-render/tools/bench/); see hidden-launch-win32.ts (FFI spawn) and
// hidden-launch-guard.ts (static visible-launch guard).
import path from "node:path";

export const DEFAULT_HIDDEN_DESKTOP = "ArkHiddenBench";
export const VISIBLE_DEFAULT_DESKTOP = "Default";

export const GENERIC_ALL = 0x10000000;
export const DESKTOP_READOBJECTS = 0x0001;
export const DESKTOP_ENUMERATE = 0x0040;

export const CREATE_SUSPENDED = 0x00000004;
export const CREATE_UNICODE_ENVIRONMENT = 0x00000400;
export const CREATE_NO_WINDOW = 0x08000000;

export const STARTF_USESHOWWINDOW = 0x00000001;
export const STARTF_USESTDHANDLES = 0x00000100;

export const SW_HIDE = 0;
export const SW_SHOWNORMAL = 1;
export const SW_SHOWMINNOACTIVE = 7;

export const WAIT_OBJECT_0 = 0x00000000;
export const WAIT_TIMEOUT = 0x00000102;
export const STILL_ACTIVE = 259;

export const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS = 9;
export const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE = 0x00002000;

export const GENERIC_WRITE = 0x40000000;
export const FILE_SHARE_ALL = 0x00000007;
export const CREATE_ALWAYS = 2;
export const FILE_ATTRIBUTE_NORMAL = 0x00000080;
export const INVALID_HANDLE_VALUE = -1n;

export interface LaunchVisibility {
  hidden: boolean;
  visible: boolean;
  reason: "default-hidden" | "cli-flag" | "cli-hidden" | "env-override";
  desktopName: string | null;
}

export interface HiddenSpawnOptions {
  /** Working directory for the child process. */
  cwd?: string;
  /** Extra environment variables merged onto process.env. Omit to inherit parent env directly. */
  env?: Record<string, string | undefined>;
  /** Hidden desktop name (default: "ArkHiddenBench"). Ignored when hidden=false. */
  desktopName?: string;
  /** Default true (hidden). Pass resolveLaunchVisibility(args, env).hidden to honor --visible / ARK_VISIBLE_LAUNCH=1. */
  hidden?: boolean;
  /** True for console binaries (adds CREATE_NO_WINDOW). Auto-detected if omitted. */
  consoleApp?: boolean;
  /** Optional stdout+stderr log file (created/truncated before launch; inherited by child). */
  logFile?: string;
  /** Append -WinX=-32000 -WinY=-32000 if CreateDesktopW is unavailable on a UE client (default: true). */
  offscreenFallback?: boolean;
  /** Assign child to a Win32 Job Object with KILL_ON_JOB_CLOSE so crashes leave zero orphans (default: true). */
  killOnClose?: boolean;
}

export interface HiddenProcess {
  readonly pid: number;
  readonly exitCode: number | null;
  readonly hidden: boolean;
  readonly desktopName: string | null;
  readonly mode: "hidden-desktop" | "offscreen-fallback" | "no-window" | "visible";
  readonly exited: Promise<number>;
  isAlive(): boolean;
  waitExit(timeoutMs?: number): Promise<number>;
  kill(): Promise<void>;
  dispose(): void;
}

export interface DesktopWindowInfo {
  hwnd: bigint;
  pid: number;
  visible: boolean;
  title: string;
}

export interface VisibleLaunchViolation {
  file: string;
  line: number;
  reason: string;
  snippet: string;
}

/** Resolve visibility from CLI flags and environment: hidden by default everywhere unless --visible or ARK_VISIBLE_LAUNCH=1. */
export function resolveLaunchVisibility(
  args: readonly string[] = process.argv.slice(2),
  env: Record<string, string | undefined> = process.env,
): LaunchVisibility {
  if (args.includes("--visible")) {
    return { hidden: false, visible: true, reason: "cli-flag", desktopName: null };
  }
  if (args.includes("--hidden")) {
    return { hidden: true, visible: false, reason: "cli-hidden", desktopName: DEFAULT_HIDDEN_DESKTOP };
  }
  const envVal = (env.ARK_VISIBLE_LAUNCH ?? "").trim().toLowerCase();
  if (envVal === "1" || envVal === "true" || envVal === "yes") {
    return { hidden: false, visible: true, reason: "env-override", desktopName: null };
  }
  return { hidden: true, visible: false, reason: "default-hidden", desktopName: DEFAULT_HIDDEN_DESKTOP };
}

/** Quote a single argument according to Win32 CommandLineToArgvW rules. */
export function quoteWin32Arg(arg: string): string {
  if (arg.length === 0) return '""';
  if (!/[\s"]/.test(arg)) return arg;
  let out = '"';
  let backslashes = 0;
  for (let i = 0; i < arg.length; i++) {
    const ch = arg[i];
    if (ch === "\\") {
      backslashes++;
    } else if (ch === '"') {
      out += "\\".repeat(backslashes * 2 + 1) + '"';
      backslashes = 0;
    } else {
      if (backslashes > 0) {
        out += "\\".repeat(backslashes);
        backslashes = 0;
      }
      out += ch;
    }
  }
  if (backslashes > 0) {
    out += "\\".repeat(backslashes * 2);
  }
  out += '"';
  return out;
}

/** Build a Win32 command line from an argv array. */
export function buildWin32CommandLine(argv: readonly string[]): string {
  return argv.map(quoteWin32Arg).join(" ");
}

/** Encode a JS string to a NUL-terminated UTF-16LE Uint8Array. */
export function toUtf16Le(str: string): Uint8Array {
  const buf = new Uint8Array((str.length + 1) * 2);
  const view = new DataView(buf.buffer);
  for (let i = 0; i < str.length; i++) {
    view.setUint16(i * 2, str.charCodeAt(i), true);
  }
  view.setUint16(str.length * 2, 0, true);
  return buf;
}

/** Build a sorted, double-NUL-terminated UTF-16LE Win32 environment block. */
export function buildWin32EnvBlock(env: Record<string, string | undefined>): Uint8Array {
  const entries = Object.entries(env)
    .filter((kv): kv is [string, string] => kv[1] !== undefined)
    .sort(([a], [b]) => {
      const al = a.toUpperCase();
      const bl = b.toUpperCase();
      return al < bl ? -1 : al > bl ? 1 : 0;
    });
  const joined = entries.map(([k, v]) => `${k}=${v}`).join("\0") + "\0\0";
  const buf = new Uint8Array(joined.length * 2);
  const view = new DataView(buf.buffer);
  for (let i = 0; i < joined.length; i++) {
    view.setUint16(i * 2, joined.charCodeAt(i), true);
  }
  return buf;
}

export function isLikelyConsoleExe(exe: string): boolean {
  const base = path.basename(exe).toLowerCase();
  return (
    base === "arkascendedserver.exe" ||
    base === "shootergameserver.exe" ||
    base === "cmd" ||
    base === "cmd.exe" ||
    base === "pwsh" ||
    base === "pwsh.exe" ||
    base === "powershell" ||
    base === "powershell.exe" ||
    base === "bun" ||
    base === "bun.exe" ||
    base === "node" ||
    base === "node.exe" ||
    base === "asa-client-stream.exe"
  );
}

export function isUeClientExe(exe: string): boolean {
  const base = path.basename(exe).toLowerCase();
  return base === "arkascended.exe" || base === "shootergame.exe";
}

/** Append UE offscreen coordinates (-WinX=-32000 -WinY=-32000) when missing. */
export function withOffscreenFallbackArgs(argv: readonly string[]): string[] {
  const out = [...argv];
  const hasWinX = out.some((a) => /^-winx=/i.test(a));
  const hasWinY = out.some((a) => /^-winy=/i.test(a));
  if (!hasWinX) out.push("-WinX=-32000");
  if (!hasWinY) out.push("-WinY=-32000");
  return out;
}
