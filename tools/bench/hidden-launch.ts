// hidden-launch.ts — Pure Bun + Win32 FFI hidden-desktop launcher (CreateDesktopW + CreateProcessW lpDesktop="ArkHiddenBench") and static visible-launch guard.
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import path from "node:path";

export const DEFAULT_HIDDEN_DESKTOP = "ArkHiddenBench";
export const VISIBLE_DEFAULT_DESKTOP = "Default";

const GENERIC_ALL = 0x10000000;
const DESKTOP_READOBJECTS = 0x0001;
const DESKTOP_ENUMERATE = 0x0040;

const CREATE_SUSPENDED = 0x00000004;
const CREATE_UNICODE_ENVIRONMENT = 0x00000400;
const CREATE_NO_WINDOW = 0x08000000;

const STARTF_USESHOWWINDOW = 0x00000001;
const STARTF_USESTDHANDLES = 0x00000100;

const SW_HIDE = 0;
const SW_SHOWNORMAL = 1;
const SW_SHOWMINNOACTIVE = 7;

const WAIT_OBJECT_0 = 0x00000000;
const WAIT_TIMEOUT = 0x00000102;
const STILL_ACTIVE = 259;

const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS = 9;
const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE = 0x00002000;

const GENERIC_WRITE = 0x40000000;
const FILE_SHARE_ALL = 0x00000007;
const CREATE_ALWAYS = 2;
const FILE_ATTRIBUTE_NORMAL = 0x00000080;
const INVALID_HANDLE_VALUE = -1n;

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

function isLikelyConsoleExe(exe: string): boolean {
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

function isUeClientExe(exe: string): boolean {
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

interface Win32Bindings {
  ffi: typeof import("bun:ffi");
  user32: {
    symbols: {
      CreateDesktopW: (
        lpszDesktop: number,
        lpszDevice: number,
        pDevmode: number,
        dwFlags: number,
        dwDesiredAccess: number,
        lpsa: number,
      ) => bigint;
      OpenDesktopW: (lpszDesktop: number, dwFlags: number, fInherit: number, dwDesiredAccess: number) => bigint;
      CloseDesktop: (hDesktop: bigint) => number;
      EnumDesktopWindows: (hDesktop: bigint, lpfn: number, lParam: bigint) => number;
      GetWindowThreadProcessId: (hWnd: bigint, lpdwProcessId: number) => number;
      IsWindowVisible: (hWnd: bigint) => number;
      GetWindowTextW: (hWnd: bigint, lpString: number, nMaxCount: number) => number;
    };
  };
  kernel32: {
    symbols: {
      CreateProcessW: (
        lpApplicationName: number,
        lpCommandLine: number,
        lpProcessAttributes: number,
        lpThreadAttributes: number,
        bInheritHandles: number,
        dwCreationFlags: number,
        lpEnvironment: number,
        lpCurrentDirectory: number,
        lpStartupInfo: number,
        lpProcessInformation: number,
      ) => number;
      CreateJobObjectW: (lpJobAttributes: number, lpName: number) => bigint;
      SetInformationJobObject: (
        hJob: bigint,
        infoClass: number,
        lpInfo: number,
        cbInfoLength: number,
      ) => number;
      AssignProcessToJobObject: (hJob: bigint, hProcess: bigint) => number;
      TerminateJobObject: (hJob: bigint, uExitCode: number) => number;
      ResumeThread: (hThread: bigint) => number;
      TerminateProcess: (hProcess: bigint, uExitCode: number) => number;
      WaitForSingleObject: (hHandle: bigint, dwMilliseconds: number) => number;
      GetExitCodeProcess: (hProcess: bigint, lpExitCode: number) => number;
      CloseHandle: (hObject: bigint) => number;
      GetLastError: () => number;
      CreateFileW: (
        lpFileName: number,
        dwDesiredAccess: number,
        dwShareMode: number,
        lpSecurityAttributes: number,
        dwCreationDisposition: number,
        dwFlagsAndAttributes: number,
        hTemplateFile: number,
      ) => bigint;
    };
  };
}

let cachedWin32: Win32Bindings | null = null;

function loadWin32(): Win32Bindings {
  if (cachedWin32) return cachedWin32;
  // Lazy-load bun:ffi so offline tests & non-Windows callers never load Win32 DLLs unless invoked.
  // eslint-disable-next-line @typescript-eslint/no-require-imports
  const ffi = require("bun:ffi") as typeof import("bun:ffi");
  const { dlopen, FFIType } = ffi;

  const user32 = dlopen("user32.dll", {
    CreateDesktopW: {
      args: [FFIType.ptr, FFIType.ptr, FFIType.ptr, FFIType.u32, FFIType.u32, FFIType.ptr],
      returns: FFIType.u64,
    },
    OpenDesktopW: {
      args: [FFIType.ptr, FFIType.u32, FFIType.i32, FFIType.u32],
      returns: FFIType.u64,
    },
    CloseDesktop: {
      args: [FFIType.u64],
      returns: FFIType.i32,
    },
    EnumDesktopWindows: {
      args: [FFIType.u64, FFIType.ptr, FFIType.u64],
      returns: FFIType.i32,
    },
    GetWindowThreadProcessId: {
      args: [FFIType.u64, FFIType.ptr],
      returns: FFIType.u32,
    },
    IsWindowVisible: {
      args: [FFIType.u64],
      returns: FFIType.i32,
    },
    GetWindowTextW: {
      args: [FFIType.u64, FFIType.ptr, FFIType.i32],
      returns: FFIType.i32,
    },
  });

  const kernel32 = dlopen("kernel32.dll", {
    CreateProcessW: {
      args: [
        FFIType.ptr,
        FFIType.ptr,
        FFIType.ptr,
        FFIType.ptr,
        FFIType.i32,
        FFIType.u32,
        FFIType.ptr,
        FFIType.ptr,
        FFIType.ptr,
        FFIType.ptr,
      ],
      returns: FFIType.i32,
    },
    CreateJobObjectW: {
      args: [FFIType.ptr, FFIType.ptr],
      returns: FFIType.u64,
    },
    SetInformationJobObject: {
      args: [FFIType.u64, FFIType.i32, FFIType.ptr, FFIType.u32],
      returns: FFIType.i32,
    },
    AssignProcessToJobObject: {
      args: [FFIType.u64, FFIType.u64],
      returns: FFIType.i32,
    },
    TerminateJobObject: {
      args: [FFIType.u64, FFIType.u32],
      returns: FFIType.i32,
    },
    ResumeThread: {
      args: [FFIType.u64],
      returns: FFIType.u32,
    },
    TerminateProcess: {
      args: [FFIType.u64, FFIType.u32],
      returns: FFIType.i32,
    },
    WaitForSingleObject: {
      args: [FFIType.u64, FFIType.u32],
      returns: FFIType.u32,
    },
    GetExitCodeProcess: {
      args: [FFIType.u64, FFIType.ptr],
      returns: FFIType.i32,
    },
    CloseHandle: {
      args: [FFIType.u64],
      returns: FFIType.i32,
    },
    GetLastError: {
      args: [],
      returns: FFIType.u32,
    },
    CreateFileW: {
      args: [FFIType.ptr, FFIType.u32, FFIType.u32, FFIType.ptr, FFIType.u32, FFIType.u32, FFIType.u64],
      returns: FFIType.i64,
    },
  });

  cachedWin32 = { ffi, user32: user32 as unknown as Win32Bindings["user32"], kernel32: kernel32 as unknown as Win32Bindings["kernel32"] };
  return cachedWin32;
}

/** Enumerate all top-level windows on a named Win32 desktop (e.g. "Default" or "ArkHiddenBench"). */
export function enumDesktopWindows(desktopName: string): DesktopWindowInfo[] {
  if (process.platform !== "win32") return [];
  const win = loadWin32();
  const { ptr, JSCallback, FFIType } = win.ffi;

  const deskBuf = toUtf16Le(desktopName);
  const hDesk = win.user32.symbols.OpenDesktopW(ptr(deskBuf), 0, 0, DESKTOP_ENUMERATE | DESKTOP_READOBJECTS);
  if (!hDesk) return [];

  const results: DesktopWindowInfo[] = [];
  const pidBuf = new Uint32Array(1);
  const titleBuf = new Uint16Array(256);

  const cb = new JSCallback(
    (hwnd: bigint, _lparam: bigint) => {
      pidBuf[0] = 0;
      win.user32.symbols.GetWindowThreadProcessId(hwnd, ptr(pidBuf));
      const visible = win.user32.symbols.IsWindowVisible(hwnd) !== 0;
      const len = win.user32.symbols.GetWindowTextW(hwnd, ptr(titleBuf), titleBuf.length);
      const title = len > 0 ? String.fromCharCode(...titleBuf.subarray(0, len)) : "";
      results.push({ hwnd, pid: pidBuf[0], visible, title });
      return 1;
    },
    { args: [FFIType.u64, FFIType.u64], returns: FFIType.i32 },
  );

  try {
    win.user32.symbols.EnumDesktopWindows(hDesk, cb.ptr!, 0n);
  } finally {
    cb.close();
    win.user32.symbols.CloseDesktop(hDesk);
  }
  return results;
}

/** Count windows belonging to `pid` on a named Win32 desktop (`"Default"` = Jon's visible desktop). */
export function countWindowsForPidOnDesktop(
  pid: number,
  desktopName: string = VISIBLE_DEFAULT_DESKTOP,
  opts: { visibleOnly?: boolean } = {},
): number {
  const wins = enumDesktopWindows(desktopName);
  return wins.filter((w) => w.pid === pid && (!opts.visibleOnly || w.visible)).length;
}

function wrapBunSubprocess(
  argv: readonly string[],
  opts: HiddenSpawnOptions,
  mode: HiddenProcess["mode"],
): HiddenProcess {
  if (opts.logFile) {
    mkdirSync(path.dirname(path.resolve(opts.logFile)), { recursive: true });
    writeFileSync(opts.logFile, "");
  }
  const mergedEnv = opts.env ? { ...process.env, ...opts.env } : undefined;
  const sub = Bun.spawn([...argv], {
    cwd: opts.cwd,
    env: mergedEnv as Record<string, string> | undefined,
    stdout: opts.logFile ? Bun.file(opts.logFile) : "ignore",
    stderr: opts.logFile ? Bun.file(opts.logFile) : "ignore",
  });
  let alive = true;
  let codeVal: number | null = null;
  const exited = sub.exited.then((code) => {
    alive = false;
    codeVal = code;
    return code;
  });
  return {
    pid: sub.pid,
    get exitCode() {
      return codeVal;
    },
    hidden: mode !== "visible",
    desktopName: null,
    mode,
    exited,
    isAlive: () => alive,
    waitExit: async (timeoutMs?: number) => {
      if (timeoutMs === undefined) return exited;
      let timer: ReturnType<typeof setTimeout> | undefined;
      try {
        return await Promise.race([
          exited,
          new Promise<number>((_, reject) => {
            timer = setTimeout(() => reject(new Error(`Timed out waiting for PID ${sub.pid} after ${timeoutMs}ms`)), timeoutMs);
          }),
        ]);
      } finally {
        if (timer) clearTimeout(timer);
      }
    },
    kill: async () => {
      if (!alive) return;
      try {
        if (process.platform === "win32") {
          Bun.spawnSync(["taskkill", "/PID", String(sub.pid), "/T", "/F"], { stdout: "ignore", stderr: "ignore" });
        } else {
          sub.kill("SIGKILL");
        }
      } catch {}
      await exited.catch(() => -1);
    },
    dispose: () => {
      // No native Win32 handles held.
    },
  };
}

/**
 * Spawn a process hidden by default on the invisible `"ArkHiddenBench"` Win32 desktop via
 * `CreateDesktopW` + `CreateProcessW(STARTUPINFOW.lpDesktop)`.
 * - GUI/game processes render at full D3D12/D3D11 speed with 0 windows, 0 taskbar icons, and 0 focus steal on `WinSta0\Default`.
 * - Console apps/servers additionally receive `CREATE_NO_WINDOW`.
 * - Falls back cleanly to `-WinX=-32000 -WinY=-32000` / `SW_SHOWMINNOACTIVE` / `CREATE_NO_WINDOW` if `CreateDesktopW` fails.
 * - Attaches to a Win32 Job Object (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`) for leak-free cleanup.
 */
export function spawnHidden(argv: readonly string[], opts: HiddenSpawnOptions = {}): HiddenProcess {
  if (argv.length === 0 || !argv[0]) {
    throw new Error("spawnHidden requires a non-empty argv");
  }

  const hidden = opts.hidden ?? true;
  if (!hidden) {
    return wrapBunSubprocess(argv, opts, "visible");
  }

  if (process.platform !== "win32") {
    return wrapBunSubprocess(argv, opts, "no-window");
  }

  const win = loadWin32();
  const { ptr } = win.ffi;
  const desktopName = opts.desktopName ?? DEFAULT_HIDDEN_DESKTOP;
  const isConsole = opts.consoleApp ?? isLikelyConsoleExe(argv[0]);
  const isUeClient = isUeClientExe(argv[0]);
  const wantJob = opts.killOnClose !== false;

  // 1. Create or open the invisible Win32 desktop ("ArkHiddenBench")
  const deskNameBuf = toUtf16Le(desktopName);
  const hDesktop = win.user32.symbols.CreateDesktopW(ptr(deskNameBuf), 0, 0, 0, GENERIC_ALL, 0);

  let effectiveArgv = [...argv];
  let mode: HiddenProcess["mode"];
  let usedDesktop: string | null = null;

  if (hDesktop !== 0n) {
    mode = "hidden-desktop";
    usedDesktop = desktopName;
  } else {
    if (isUeClient && opts.offscreenFallback !== false) {
      effectiveArgv = withOffscreenFallbackArgs(effectiveArgv);
      mode = "offscreen-fallback";
    } else {
      mode = isConsole ? "no-window" : "offscreen-fallback";
    }
  }

  // 2. Resolve application path & build mutable UTF-16LE command line
  const exeArg = effectiveArgv[0];
  let resolvedApp: string | null = null;
  if (exeArg.includes("\\") || exeArg.includes("/") || existsSync(exeArg)) {
    resolvedApp = path.resolve(exeArg);
  } else {
    resolvedApp = Bun.which(exeArg);
  }
  const appBuf = resolvedApp ? toUtf16Le(resolvedApp) : null;
  const cmdLineBuf = toUtf16Le(buildWin32CommandLine(effectiveArgv));
  const cwdBuf = opts.cwd ? toUtf16Le(path.resolve(opts.cwd)) : null;
  const envBuf = opts.env ? buildWin32EnvBlock({ ...process.env, ...opts.env }) : null;

  // 3. Optional inheritable log file handle for stdout+stderr
  let hLog = INVALID_HANDLE_VALUE;
  if (opts.logFile) {
    const absLog = path.resolve(opts.logFile);
    mkdirSync(path.dirname(absLog), { recursive: true });
    const logBuf = toUtf16Le(absLog);
    const saBuf = new Uint8Array(24);
    const saView = new DataView(saBuf.buffer);
    saView.setUint32(0, 24, true); // nLength
    saView.setBigUint64(8, 0n, true); // lpSecurityDescriptor
    saView.setInt32(16, 1, true); // bInheritHandle = TRUE
    hLog = win.kernel32.symbols.CreateFileW(
      ptr(logBuf),
      GENERIC_WRITE,
      FILE_SHARE_ALL,
      ptr(saBuf),
      CREATE_ALWAYS,
      FILE_ATTRIBUTE_NORMAL,
      0, // hTemplateFile = NULL (u64 arg takes a number)
    );
    if (hLog === INVALID_HANDLE_VALUE) {
      const err = win.kernel32.symbols.GetLastError();
      if (hDesktop !== 0n) win.user32.symbols.CloseDesktop(hDesktop);
      throw new Error(`spawnHidden: CreateFileW failed for logFile '${absLog}' (Win32 error ${err})`);
    }
  }

  // 4. Populate STARTUPINFOW (x64 size = 104 bytes)
  const siBuf = new Uint8Array(104);
  const siView = new DataView(siBuf.buffer);
  siView.setUint32(0, 104, true); // cb = sizeof(STARTUPINFOW)
  if (hDesktop !== 0n) {
    siView.setBigUint64(16, BigInt(ptr(deskNameBuf)), true); // lpDesktop = "ArkHiddenBench"
  }

  let startFlags = STARTF_USESHOWWINDOW;
  let showWindow: number;
  if (hDesktop !== 0n) {
    // On the invisible desktop, GUI apps run SW_SHOWNORMAL so D3D12/D3D11 present loops stay at full speed,
    // while remaining 100% invisible on WinSta0\Default.
    showWindow = isConsole ? SW_HIDE : SW_SHOWNORMAL;
  } else {
    showWindow = isConsole ? SW_HIDE : SW_SHOWMINNOACTIVE;
  }
  if (hLog !== INVALID_HANDLE_VALUE) {
    startFlags |= STARTF_USESTDHANDLES;
    siView.setBigInt64(80, INVALID_HANDLE_VALUE, true); // hStdInput
    siView.setBigInt64(88, hLog, true); // hStdOutput
    siView.setBigInt64(96, hLog, true); // hStdError
  }
  siView.setUint32(60, startFlags, true); // dwFlags
  siView.setUint16(64, showWindow, true); // wShowWindow

  // 5. Creation flags
  let creationFlags = 0;
  if (wantJob) creationFlags |= CREATE_SUSPENDED;
  if (envBuf) creationFlags |= CREATE_UNICODE_ENVIRONMENT;
  if (isConsole) creationFlags |= CREATE_NO_WINDOW;

  // 6. PROCESS_INFORMATION (x64 size = 24 bytes)
  const piBuf = new Uint8Array(24);
  const piView = new DataView(piBuf.buffer);

  // Create Job Object before spawning so child starts inside it before main thread runs
  let hJob = 0n;
  if (wantJob) {
    hJob = win.kernel32.symbols.CreateJobObjectW(0, 0);
    if (hJob !== 0n) {
      const jobInfo = new Uint8Array(144);
      const jobView = new DataView(jobInfo.buffer);
      jobView.setUint32(16, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, true); // BasicLimitInformation.LimitFlags
      const setOk = win.kernel32.symbols.SetInformationJobObject(
        hJob,
        JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS,
        ptr(jobInfo),
        144,
      );
      if (!setOk) {
        win.kernel32.symbols.CloseHandle(hJob);
        hJob = 0n;
      }
    }
  }

  const ok = win.kernel32.symbols.CreateProcessW(
    appBuf ? ptr(appBuf) : 0,
    ptr(cmdLineBuf),
    0,
    0,
    hLog !== INVALID_HANDLE_VALUE ? 1 : 0,
    creationFlags,
    envBuf ? ptr(envBuf) : 0,
    cwdBuf ? ptr(cwdBuf) : 0,
    ptr(siBuf),
    ptr(piBuf),
  );

  // Keep buffers referenced across CreateProcessW so GC cannot touch them during the call
  void deskNameBuf.byteLength;
  void cmdLineBuf.byteLength;

  // Parent no longer needs its copy of the log handle
  if (hLog !== INVALID_HANDLE_VALUE) {
    win.kernel32.symbols.CloseHandle(BigInt.asUintN(64, hLog));
  }

  if (!ok) {
    const err = win.kernel32.symbols.GetLastError();
    if (hJob !== 0n) win.kernel32.symbols.CloseHandle(hJob);
    if (hDesktop !== 0n) win.user32.symbols.CloseDesktop(hDesktop);
    throw new Error(`spawnHidden: CreateProcessW failed for '${effectiveArgv[0]}' (Win32 error ${err})`);
  }

  let hProcess = piView.getBigUint64(0, true);
  const hThread = piView.getBigUint64(8, true);
  const pid = piView.getUint32(16, true);

  // Assign suspended process to Job Object, then resume
  if (hJob !== 0n) {
    const assigned = win.kernel32.symbols.AssignProcessToJobObject(hJob, hProcess);
    if (!assigned) {
      // Nested job restriction fallback: close unused job handle, rely on TerminateProcess + taskkill
      win.kernel32.symbols.CloseHandle(hJob);
      hJob = 0n;
    }
  }
  if (wantJob) {
    win.kernel32.symbols.ResumeThread(hThread);
  }
  win.kernel32.symbols.CloseHandle(hThread);

  let closed = false;
  let exitedCode: number | null = null;
  let desktopHandle = hDesktop;
  let jobHandle = hJob;
  let pollTimer: ReturnType<typeof setInterval> | null = null;
  let resolveExit!: (code: number) => void;

  const closeHandles = () => {
    if (closed) return;
    closed = true;
    if (pollTimer) {
      clearInterval(pollTimer);
      pollTimer = null;
    }
    process.off("exit", onParentExit);
    if (hProcess !== 0n) {
      win.kernel32.symbols.CloseHandle(hProcess);
      hProcess = 0n;
    }
    if (jobHandle !== 0n) {
      win.kernel32.symbols.CloseHandle(jobHandle);
      jobHandle = 0n;
    }
    if (desktopHandle !== 0n) {
      win.user32.symbols.CloseDesktop(desktopHandle);
      desktopHandle = 0n;
    }
  };

  const readExitCode = (): number => {
    if (hProcess === 0n) return exitedCode ?? -1;
    const codeBuf = new Uint32Array(1);
    const got = win.kernel32.symbols.GetExitCodeProcess(hProcess, ptr(codeBuf));
    return got ? codeBuf[0] : -1;
  };

  const finishWithCode = (code: number) => {
    if (exitedCode !== null) return;
    exitedCode = code;
    closeHandles();
    resolveExit(code);
  };

  const onParentExit = () => {
    if (closed) return;
    if (jobHandle !== 0n) {
      win.kernel32.symbols.TerminateJobObject(jobHandle, 1);
    } else if (hProcess !== 0n) {
      win.kernel32.symbols.TerminateProcess(hProcess, 1);
    }
    closeHandles();
  };
  process.on("exit", onParentExit);

  const exited = new Promise<number>((resolve) => {
    resolveExit = resolve;
  });

  const checkExit = () => {
    if (closed || hProcess === 0n) return;
    const waitRc = win.kernel32.symbols.WaitForSingleObject(hProcess, 0);
    if (waitRc === WAIT_OBJECT_0) {
      finishWithCode(readExitCode());
    }
  };

  pollTimer = setInterval(checkExit, 25);
  // Don't pin the Bun event loop forever if the caller forgets to await or kill; onParentExit cleans up on exit.
  if (typeof (pollTimer as { unref?: () => void }).unref === "function") {
    (pollTimer as { unref: () => void }).unref();
  }

  return {
    pid,
    get exitCode() {
      return exitedCode;
    },
    hidden: true,
    desktopName: usedDesktop,
    mode,
    exited,
    isAlive: () => {
      if (closed || hProcess === 0n) return false;
      const waitRc = win.kernel32.symbols.WaitForSingleObject(hProcess, 0);
      if (waitRc === WAIT_OBJECT_0) {
        finishWithCode(readExitCode());
        return false;
      }
      if (waitRc === WAIT_TIMEOUT) return true;
      return readExitCode() === STILL_ACTIVE;
    },
    waitExit: async (timeoutMs?: number) => {
      if (exitedCode !== null) return exitedCode;
      // Keep the event loop active while explicitly awaiting exit
      let keepAliveTimer: ReturnType<typeof setInterval> | null = setInterval(checkExit, 25);
      let timeoutTimer: ReturnType<typeof setTimeout> | null = null;
      try {
        if (timeoutMs === undefined) {
          return await exited;
        }
        return await Promise.race([
          exited,
          new Promise<number>((_, reject) => {
            timeoutTimer = setTimeout(
              () => reject(new Error(`spawnHidden: timed out waiting for PID ${pid} after ${timeoutMs}ms`)),
              timeoutMs,
            );
          }),
        ]);
      } finally {
        if (keepAliveTimer) clearInterval(keepAliveTimer);
        if (timeoutTimer) clearTimeout(timeoutTimer);
      }
    },
    kill: async () => {
      if (exitedCode !== null) {
        closeHandles();
        return;
      }
      if (jobHandle !== 0n) {
        win.kernel32.symbols.TerminateJobObject(jobHandle, 1);
      }
      if (hProcess !== 0n) {
        win.kernel32.symbols.TerminateProcess(hProcess, 1);
        const rc = win.kernel32.symbols.WaitForSingleObject(hProcess, 2000);
        if (rc !== WAIT_OBJECT_0) {
          Bun.spawnSync(["taskkill", "/PID", String(pid), "/T", "/F"], { stdout: "ignore", stderr: "ignore" });
          win.kernel32.symbols.WaitForSingleObject(hProcess, 2000);
        }
      } else {
        Bun.spawnSync(["taskkill", "/PID", String(pid), "/T", "/F"], { stdout: "ignore", stderr: "ignore" });
      }
      const code = readExitCode();
      finishWithCode(code === STILL_ACTIVE ? 1 : code);
    },
    dispose: () => {
      closeHandles();
    },
  };
}

// ---- Static repo guard: assertNoVisibleAutomatedLaunchers ---------------------------------

const GAME_EXE_RE = /\b(ArkAscended(?:Server)?\.exe|ShooterGame(?:Server)?\.exe)\b/i;
const DIRECT_SPAWN_RE = /\b(?:Bun\.spawn|child_process|spawn)\s*\(/;
const HIDDEN_HELPER_RE = /\bspawnHidden\b/;
const VISIBILITY_RESOLVER_RE = /\bresolveLaunchVisibility\b/;

/** Strip single-line and block comments while preserving line count so line numbers remain exact. */
function stripCommentsPreserveLines(src: string): string {
  let out = "";
  let i = 0;
  let inSingle = false;
  let inDouble = false;
  let inTemplate = false;
  let inLineComment = false;
  let inBlockComment = false;
  while (i < src.length) {
    const c = src[i];
    const next = src[i + 1];
    if (inLineComment) {
      if (c === "\n") {
        inLineComment = false;
        out += "\n";
      } else {
        out += " ";
      }
      i++;
      continue;
    }
    if (inBlockComment) {
      if (c === "*" && next === "/") {
        inBlockComment = false;
        out += "  ";
        i += 2;
      } else {
        out += c === "\n" ? "\n" : " ";
        i++;
      }
      continue;
    }
    if (inSingle) {
      out += c;
      if (c === "\\" && i + 1 < src.length) {
        out += next;
        i += 2;
        continue;
      }
      if (c === "'") inSingle = false;
      i++;
      continue;
    }
    if (inDouble) {
      out += c;
      if (c === "\\" && i + 1 < src.length) {
        out += next;
        i += 2;
        continue;
      }
      if (c === '"') inDouble = false;
      i++;
      continue;
    }
    if (inTemplate) {
      out += c;
      if (c === "\\" && i + 1 < src.length) {
        out += next;
        i += 2;
        continue;
      }
      if (c === "`") inTemplate = false;
      i++;
      continue;
    }
    if (c === "/" && next === "/") {
      inLineComment = true;
      out += "  ";
      i += 2;
      continue;
    }
    if (c === "/" && next === "*") {
      inBlockComment = true;
      out += "  ";
      i += 2;
      continue;
    }
    if (c === "'") inSingle = true;
    else if (c === '"') inDouble = true;
    else if (c === "`") inTemplate = true;
    out += c;
    i++;
  }
  return out;
}

/**
 * Scan a launcher file's source code and report any automated launch of ArkAscended.exe,
 * ArkAscendedServer.exe, ShooterGame.exe, or ShooterGameServer.exe that spawns visibly by default.
 * `play.ts` and `hidden-launch.ts` are explicitly exempt.
 */
export function scanLauncherSourceForVisibleLaunch(filePath: string, source: string): VisibleLaunchViolation[] {
  const base = path.basename(filePath).toLowerCase();
  if (base === "play.ts" || base === "hidden-launch.ts") return [];

  const stripped = stripCommentsPreserveLines(source);
  const exeMatch = GAME_EXE_RE.exec(stripped);
  if (!exeMatch) return [];

  const hasHiddenHelper = HIDDEN_HELPER_RE.test(stripped);
  const hasVisibilityResolver = VISIBILITY_RESOLVER_RE.test(stripped);
  const lines = stripped.split(/\r?\n/);
  const rawLines = source.split(/\r?\n/);
  const violations: VisibleLaunchViolation[] = [];

  // Look for direct raw spawn calls (Bun.spawn / spawn) that launch a game/server binary
  const rawSpawnRe = /\b(?:Bun\.spawn|spawn)\s*\(/;
  const gameTargetHintRe =
    /(?:ArkAscended(?:Server)?\.exe|ShooterGame(?:Server)?\.exe|CLIENT_EXE|SERVER_EXE|EXE_PATH|launchArgs|cliArgs|srvArgs|\bexe\b|-Windowed|-windowed)/i;

  for (let idx = 0; idx < lines.length; idx++) {
    const line = lines[idx];
    if (!rawSpawnRe.test(line)) continue;
    // Ignore spawnSync / spawnHidden
    if (/\bspawnHidden\s*\(/.test(line) || /\bspawnSync\s*\(/.test(line)) continue;
    // Inspect the spawn call expression window (current line + next 8 lines, plus previous 2 lines)
    const windowText = lines.slice(Math.max(0, idx - 2), Math.min(lines.length, idx + 9)).join("\n");
    // Skip helper spawns like udp-probe.ts, watch-run, on-demand-cdn.ts, etc. unless they target a game exe
    if (!gameTargetHintRe.test(windowText)) continue;
    // Ignore helper spawns that explicitly launch non-game tools (watch-run, udp-probe, on-demand-cdn, bun)
    if (/(?:watch-run|udp-probe|on-demand-cdn\.ts|ORIGIN_SCRIPT|STREAM_EXE|asatool)/.test(line)) continue;

    violations.push({
      file: filePath,
      line: idx + 1,
      reason: `Direct visible spawn of ${exeMatch[1]} without spawnHidden()`,
      snippet: rawLines[idx].trim(),
    });
  }

  // Also fail if a launcher spawns with -Windowed / game exe and never imports/uses spawnHidden + resolveLaunchVisibility
  if (violations.length === 0 && DIRECT_SPAWN_RE.test(stripped) && (!hasHiddenHelper || !hasVisibilityResolver)) {
    const firstSpawnIdx = lines.findIndex((l) => rawSpawnRe.test(l) && !/\bspawnSync\s*\(/.test(l));
    if (firstSpawnIdx >= 0) {
      violations.push({
        file: filePath,
        line: firstSpawnIdx + 1,
        reason: `Launcher references ${exeMatch[1]} without both spawnHidden() and resolveLaunchVisibility()`,
        snippet: rawLines[firstSpawnIdx].trim(),
      });
    }
  }

  // Flag explicit hidden: false passed to spawnHidden() without using resolveLaunchVisibility()
  if (hasHiddenHelper) {
    for (let idx = 0; idx < lines.length; idx++) {
      if (/\bspawnHidden\s*\(/.test(lines[idx])) {
        const callWindow = lines.slice(idx, Math.min(lines.length, idx + 8)).join("\n");
        if (/\bhidden\s*:\s*false\b/.test(callWindow)) {
          violations.push({
            file: filePath,
            line: idx + 1,
            reason: `Hardcoded hidden: false in spawnHidden() for ${exeMatch[1]} (must default hidden unless --visible)`,
            snippet: rawLines[idx].trim(),
          });
        }
      }
    }
  }

  return violations;
}

/**
 * Static repo guard: scans every provided file and throws if any non-`play.ts` automated launcher
 * starts `ArkAscended.exe`, `ArkAscendedServer.exe`, `ShooterGame.exe`, or `ShooterGameServer.exe` visibly by default.
 */
export function assertNoVisibleAutomatedLaunchers(files: readonly string[]): void {
  const allViolations: VisibleLaunchViolation[] = [];
  for (const file of files) {
    if (!existsSync(file)) {
      throw new Error(`assertNoVisibleAutomatedLaunchers: file not found: ${file}`);
    }
    const src = readFileSync(file, "utf8");
    allViolations.push(...scanLauncherSourceForVisibleLaunch(file, src));
  }
  if (allViolations.length > 0) {
    const details = allViolations
      .map((v) => `  - ${v.file}:${v.line}: ${v.reason}\n      ${v.snippet}`)
      .join("\n");
    throw new Error(`Visible automated launcher(s) detected (violates hidden-by-default rule):\n${details}`);
  }
}
