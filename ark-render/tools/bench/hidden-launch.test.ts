// hidden-launch.test.ts — Real end-to-end Win32 hidden desktop proof + static visible-launch guard tests (ZERO game launches).
import { describe, expect, test } from "bun:test";
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import {
  assertNoVisibleAutomatedLaunchers,
  buildWin32CommandLine,
  buildWin32EnvBlock,
  countWindowsForPidOnDesktop,
  DEFAULT_HIDDEN_DESKTOP,
  enumDesktopWindows,
  quoteWin32Arg,
  resolveLaunchVisibility,
  scanLauncherSourceForVisibleLaunch,
  spawnHidden,
  VISIBLE_DEFAULT_DESKTOP,
  withOffscreenFallbackArgs,
} from "./hidden-launch.ts";

const REPO_ROOT = path.resolve(import.meta.dir, "..", "..");

async function waitForFile(filePath: string, timeoutMs: number, isAlive: () => boolean): Promise<boolean> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (existsSync(filePath)) return true;
    if (!isAlive()) return false;
    await Bun.sleep(25);
  }
  return existsSync(filePath);
}

describe("tools/bench/hidden-launch.ts", () => {
  test("resolveLaunchVisibility defaults to hidden unless --visible or ARK_VISIBLE_LAUNCH=1", () => {
    expect(resolveLaunchVisibility([], {})).toEqual({
      hidden: true,
      visible: false,
      reason: "default-hidden",
      desktopName: DEFAULT_HIDDEN_DESKTOP,
    });

    expect(resolveLaunchVisibility(["--visible"], {})).toEqual({
      hidden: false,
      visible: true,
      reason: "cli-flag",
      desktopName: null,
    });

    expect(resolveLaunchVisibility([], { ARK_VISIBLE_LAUNCH: "1" })).toEqual({
      hidden: false,
      visible: true,
      reason: "env-override",
      desktopName: null,
    });

    expect(resolveLaunchVisibility(["--hidden"], { ARK_VISIBLE_LAUNCH: "1" })).toEqual({
      hidden: true,
      visible: false,
      reason: "cli-hidden",
      desktopName: DEFAULT_HIDDEN_DESKTOP,
    });
  });

  test("Win32 command-line quoting, env block, and offscreen fallback args", () => {
    expect(quoteWin32Arg("simple")).toBe("simple");
    expect(quoteWin32Arg("C:\\Program Files (x86)\\ARK\\ShooterGame.exe")).toBe(
      '"C:\\Program Files (x86)\\ARK\\ShooterGame.exe"',
    );
    expect(buildWin32CommandLine(["C:\\ARK\\ShooterGame.exe", "-windowed", "-ResX=1280"])).toBe(
      "C:\\ARK\\ShooterGame.exe -windowed -ResX=1280",
    );
    expect(withOffscreenFallbackArgs(["ShooterGame.exe", "-windowed"])).toEqual([
      "ShooterGame.exe",
      "-windowed",
      "-WinX=-32000",
      "-WinY=-32000",
    ]);

    const envBuf = buildWin32EnvBlock({ Z_KEY: "9", a_key: "1" });
    expect(Buffer.from(envBuf).toString("utf16le")).toBe("a_key=1\0Z_KEY=9\0\0");
  });

  test("static guard passes on wired tools/bench/run.ts", () => {
    const runFile = path.join(REPO_ROOT, "tools", "bench", "run.ts");
    expect(() => assertNoVisibleAutomatedLaunchers([runFile])).not.toThrow();
  });

  test("static guard catches a planted visible -Windowed spawn without spawnHidden", () => {
    const tmp = mkdtempSync(path.join(os.tmpdir(), "ark-hidden-guard-"));
    try {
      const planted = path.join(tmp, "bad-bench.ts");
      writeFileSync(
        planted,
        [
          'const exe = "C:\\\\Steam\\\\ShooterGame.exe";',
          'const p = Bun.spawn([exe, "-Windowed", "-NoBattlEye"], { stdout: "ignore" });',
        ].join("\n"),
        "utf8",
      );

      expect(() => assertNoVisibleAutomatedLaunchers([planted])).toThrow(/Visible automated launcher/i);

      const hardcodedVisible = scanLauncherSourceForVisibleLaunch(
        "hardcoded.ts",
        [
          'import { spawnHidden } from "./hidden-launch.ts";',
          'spawnHidden(["ArkAscended.exe", "-Windowed"], { hidden: false });',
        ].join("\n"),
      );
      expect(hardcodedVisible.length).toBeGreaterThan(0);

      // play.ts is explicitly exempt
      expect(
        scanLauncherSourceForVisibleLaunch("tools/play.ts", 'Bun.spawn(["ShooterGame.exe", "-Windowed"]);'),
      ).toEqual([]);
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  // Win32 desktops and window stations exist only on Windows: skipped (and counted as skipped) elsewhere.
  test.skipIf(process.platform !== "win32")("real Win32 hidden desktop proof: GUI Form runs on ArkHiddenBench with 0 windows on WinSta0\\Default and exits cleanly", async () => {

    const tmp = mkdtempSync(path.join(os.tmpdir(), "ark-hidden-e2e-"));
    const readyFile = path.join(tmp, "form-ready.txt");
    const logFile = path.join(tmp, "form-out.log");
    const formTitle = `ArkRenderHiddenProofForm_${process.pid}`;
    const psScript = path.join(tmp, "show-form.ps1");

    writeFileSync(
      psScript,
      [
        "Add-Type -AssemblyName System.Windows.Forms",
        "$f = New-Object System.Windows.Forms.Form",
        `$f.Text = '${formTitle}'`,
        "$f.Width = 320",
        "$f.Height = 200",
        "$f.ShowInTaskbar = $true",
        `$f.Add_Shown({ Set-Content -Path '${readyFile.replace(/'/g, "''")}' -Value ([string]$PID) })`,
        "[void][System.Windows.Forms.Application]::Run($f)",
      ].join("\r\n"),
      "utf8",
    );

    const proc = spawnHidden(
      ["powershell.exe", "-NoProfile", "-STA", "-ExecutionPolicy", "Bypass", "-File", psScript],
      {
        cwd: tmp,
        desktopName: DEFAULT_HIDDEN_DESKTOP,
        consoleApp: true,
        logFile,
      },
    );

    try {
      expect(proc.pid).toBeGreaterThan(0);
      expect(proc.hidden).toBe(true);
      expect(proc.mode).toBe("hidden-desktop");
      expect(proc.desktopName).toBe(DEFAULT_HIDDEN_DESKTOP);

      const shown = await waitForFile(readyFile, 12_000, () => proc.isAlive());
      expect(shown).toBe(true);
      expect(proc.isAlive()).toBe(true);

      // 1. Verify ZERO windows for this PID appear on Jon's visible desktop (WinSta0\Default)
      const defaultDesktopCount = countWindowsForPidOnDesktop(proc.pid, VISIBLE_DEFAULT_DESKTOP);
      expect(defaultDesktopCount).toBe(0);

      // 2. Verify the real GUI window actually exists on the hidden desktop (ArkHiddenBench)
      const hiddenWindows = enumDesktopWindows(DEFAULT_HIDDEN_DESKTOP).filter((w) => w.pid === proc.pid);
      expect(hiddenWindows.length).toBeGreaterThan(0);
      expect(hiddenWindows.some((w) => w.title === formTitle)).toBe(true);
    } finally {
      await proc.kill();
      rmSync(tmp, { recursive: true, force: true });
    }

    // 3. Verify clean termination (0 stray processes)
    expect(proc.isAlive()).toBe(false);
    const checkStray = Bun.spawnSync(
      ["powershell.exe", "-NoProfile", "-Command", `(Get-Process -Id ${proc.pid} -ErrorAction SilentlyContinue).Count`],
      { stdout: "pipe", stderr: "ignore" },
    );
    expect(Number(checkStray.stdout.toString().trim() || "0")).toBe(0);
  }, 20_000);

  test.skipIf(process.platform !== "win32")("real hidden console process captures logFile, inherits custom env, and returns exact exit code", async () => {

    const tmp = mkdtempSync(path.join(os.tmpdir(), "ark-hidden-log-"));
    const logFile = path.join(tmp, "out.log");
    try {
      const proc = spawnHidden(
        ["cmd.exe", "/c", "echo hidden-log-proof-ok %ARK_HIDDEN_ENV_CHECK% && exit /b 7"],
        {
          cwd: tmp,
          logFile,
          consoleApp: true,
          env: { ARK_HIDDEN_ENV_CHECK: "env-42" },
        },
      );
      const code = await proc.waitExit(10_000);
      expect(code).toBe(7);
      expect(proc.exitCode).toBe(7);
      expect(proc.isAlive()).toBe(false);
      const out = readFileSync(logFile, "utf8");
      expect(out).toContain("hidden-log-proof-ok");
      expect(out).toContain("env-42");
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  }, 15_000);
});
