// hidden-launch-win32.ts — Bun FFI Win32 implementation of spawnHidden/enumDesktopWindows.
// Verbatim lift from the former asa-render/lib/hidden-launch.ts + ark-render/tools/bench/hidden-launch.ts
// pair (canonical variant: CreateFileW hTemplateFile is a number, as in the ASE copy).
import { existsSync, mkdirSync, writeFileSync } from "node:fs";
import path from "node:path";
import {
  CREATE_ALWAYS,
  CREATE_NO_WINDOW,
  CREATE_SUSPENDED,
  CREATE_UNICODE_ENVIRONMENT,
  DESKTOP_ENUMERATE,
  DESKTOP_READOBJECTS,
  DEFAULT_HIDDEN_DESKTOP,
  FILE_ATTRIBUTE_NORMAL,
  FILE_SHARE_ALL,
  GENERIC_ALL,
  GENERIC_WRITE,
  INVALID_HANDLE_VALUE,
  JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS,
  JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
  STARTF_USESHOWWINDOW,
  STARTF_USESTDHANDLES,
  STILL_ACTIVE,
  SW_HIDE,
  SW_SHOWNORMAL,
  SW_SHOWMINNOACTIVE,
  VISIBLE_DEFAULT_DESKTOP,
  WAIT_OBJECT_0,
  WAIT_TIMEOUT,
  buildWin32CommandLine,
  buildWin32EnvBlock,
  isLikelyConsoleExe,
  isUeClientExe,
  toUtf16Le,
  withOffscreenFallbackArgs,
  type DesktopWindowInfo,
  type HiddenProcess,
  type HiddenSpawnOptions,
} from "./hidden-launch-core.ts";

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
