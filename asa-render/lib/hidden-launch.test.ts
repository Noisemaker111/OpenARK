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
} from "./hidden-launch";

const REPO_ROOT = path.resolve(import.meta.dir, "..");

async function waitForFile(filePath: string, timeoutMs: number, isAlive: () => boolean): Promise<boolean> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (existsSync(filePath)) return true;
    if (!isAlive()) return false;
    await Bun.sleep(25);
  }
  return existsSync(filePath);
}

describe("lib/hidden-launch.ts", () => {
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

    expect(resolveLaunchVisibility(["--hidden", "--visible"], {})).toEqual({
      hidden: false,
      visible: true,
      reason: "cli-flag",
      desktopName: null,
    });
  });

  test("Win32 command-line quoting, env block, and offscreen fallback args", () => {
    expect(quoteWin32Arg("simple")).toBe("simple");
    expect(quoteWin32Arg("")).toBe('""');
    expect(quoteWin32Arg("C:\\Program Files (x86)\\ARK\\ArkAscended.exe")).toBe(
      '"C:\\Program Files (x86)\\ARK\\ArkAscended.exe"',
    );
    expect(quoteWin32Arg('say "hi"')).toBe('"say \\"hi\\""');
    expect(quoteWin32Arg("trailing\\")).toBe("trailing\\");
    expect(quoteWin32Arg("has space\\")).toBe('"has space\\\\"');

    expect(buildWin32CommandLine(["C:\\Program Files\\app.exe", "-Windowed", "-ResX=1280"])).toBe(
      '"C:\\Program Files\\app.exe" -Windowed -ResX=1280',
    );

    expect(withOffscreenFallbackArgs(["ArkAscended.exe", "-Windowed"])).toEqual([
      "ArkAscended.exe",
      "-Windowed",
      "-WinX=-32000",
      "-WinY=-32000",
    ]);
    expect(withOffscreenFallbackArgs(["ArkAscended.exe", "-WinX=10", "-WinY=20"])).toEqual([
      "ArkAscended.exe",
      "-WinX=10",
      "-WinY=20",
    ]);

    const envBuf = buildWin32EnvBlock({ B_VAR: "2", a_var: "1", IGNORED: undefined });
    const decoded = Buffer.from(envBuf).toString("utf16le");
    expect(decoded).toBe("a_var=1\0B_VAR=2\0\0");
  });

  test("static guard passes on all wired asa-render launchers and exempts tools/play.ts", () => {
    const wiredFiles = [
      path.join(REPO_ROOT, "client-seed", "verify-launch.ts"),
      path.join(REPO_ROOT, "client-seed", "prove-join-and-bench.ts"),
      path.join(REPO_ROOT, "tools", "bench.ts"),
      path.join(REPO_ROOT, "tools", "grind.ts"),
    ];
    const playFile = path.join(REPO_ROOT, "tools", "play.ts");
    const filesToCheck = existsSync(playFile) ? [...wiredFiles, playFile] : wiredFiles;

    expect(() => assertNoVisibleAutomatedLaunchers(filesToCheck)).not.toThrow();
  });

  test("static guard catches a planted visible -Windowed spawn without spawnHidden", () => {
    const tmp = mkdtempSync(path.join(os.tmpdir(), "asa-hidden-guard-"));
    try {
      const planted = path.join(tmp, "bad-launcher.ts");
      writeFileSync(
        planted,
        [
          'const exe = "C:\\\\Steam\\\\ArkAscended.exe";',
          'const proc = Bun.spawn([exe, "-NoBattlEye", "-Windowed", "-ResX=1280"], { stdout: "ignore" });',
        ].join("\n"),
        "utf8",
      );

      expect(() => assertNoVisibleAutomatedLaunchers([planted])).toThrow(/Visible automated launcher/i);

      const hardcodedVisible = scanLauncherSourceForVisibleLaunch(
        "hardcoded.ts",
        [
          'import { spawnHidden } from "../lib/hidden-launch";',
          'spawnHidden(["ShooterGame.exe", "-windowed"], { hidden: false });',
        ].join("\n"),
      );
      expect(hardcodedVisible.length).toBeGreaterThan(0);
      expect(hardcodedVisible[0].reason).toContain("hidden: false");

      // play.ts is explicitly allowed to spawn visibly for Jon to play
      const playViolations = scanLauncherSourceForVisibleLaunch(
        "tools/play.ts",
        'Bun.spawn(["ArkAscended.exe", "-Windowed"]);',
      );
      expect(playViolations).toEqual([]);
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  test("real Win32 hidden desktop proof: GUI Form runs on ArkHiddenBench with 0 windows on WinSta0\\Default and exits cleanly", async () => {
    if (process.platform !== "win32") return;

    const tmp = mkdtempSync(path.join(os.tmpdir(), "asa-hidden-e2e-"));
    const readyFile = path.join(tmp, "form-ready.txt");
    const logFile = path.join(tmp, "form-out.log");
    const formTitle = `ArkHiddenBenchProofForm_${process.pid}`;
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

  test("real hidden console process captures logFile, inherits custom env, and returns exact exit code", async () => {
    if (process.platform !== "win32") return;

    const tmp = mkdtempSync(path.join(os.tmpdir(), "asa-hidden-log-"));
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
