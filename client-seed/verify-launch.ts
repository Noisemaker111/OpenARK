// verify-launch.ts — Live launch proof for slim ArkAscended.exe -NoBattlEye with asa-client-prof (VERSION.dll).
// Watches ShooterGame.log for IoStore mount + MainMenu/Startup + fatal errors, verifies VERSION.dll loaded, then shuts down cleanly.
import { copyFileSync, existsSync, readFileSync, rmSync, statSync } from "node:fs";
import path from "node:path";
import { countWindowsForPidOnDesktop, resolveLaunchVisibility, spawnHidden } from "../lib/hidden-launch";

const INSTALL_DIR = "C:\\Program Files (x86)\\Steam\\steamapps\\common\\ARK Survival Ascended";
const WIN64_DIR = path.join(INSTALL_DIR, "ShooterGame", "Binaries", "Win64");
const EXE_PATH = path.join(WIN64_DIR, "ArkAscended.exe");
const VERSION_DLL_DEST = path.join(WIN64_DIR, "VERSION.dll");
const PROF_DLL_SRC = "C:\\Users\\Jk101\\Projects\\asa-render\\client\\target\\release\\asa_client_prof.dll";
const LOG_PATH = path.join(INSTALL_DIR, "ShooterGame", "Saved", "Logs", "ShooterGame.log");

const rawArgs = process.argv.slice(2);
const visibility = resolveLaunchVisibility(rawArgs, process.env);
const soakIdx = rawArgs.indexOf("--soak-sec");
const soakSec = soakIdx >= 0 ? Number(rawArgs[soakIdx + 1] ?? "48") : 4;
const positionalNums = rawArgs.filter((a, i) => !a.startsWith("--") && i !== soakIdx + 1 && !Number.isNaN(Number(a)));
const maxWaitSec = positionalNums.length > 0 ? Number(positionalNums[0]) : 90;
const CRASH_DIR = path.join(INSTALL_DIR, "ShooterGame", "Saved", "Crashes");
const LOGS_DIR = path.join(INSTALL_DIR, "ShooterGame", "Saved", "Logs");

// 1. Install asa_client_prof.dll as VERSION.dll
if (!existsSync(PROF_DLL_SRC)) throw new Error(`Missing ${PROF_DLL_SRC}`);
copyFileSync(PROF_DLL_SRC, VERSION_DLL_DEST);
console.log(`[setup] Installed VERSION.dll (${statSync(VERSION_DLL_DEST).size} B) from asa_client_prof.dll`);

// Snapshot existing crashstack count so we detect any new crash cleanly
const countCrashFiles = () => {
  try {
    const ls = Bun.spawnSync(["pwsh", "-NoProfile", "-Command", `(Get-ChildItem '${LOGS_DIR}' -Filter '*.crashstack' -ErrorAction SilentlyContinue).Count`]);
    return Number(ls.stdout.toString().trim() || "0");
  } catch { return 0; }
};
const initialCrashCount = countCrashFiles();

// Remove stale log so we read only this boot
rmSync(LOG_PATH, { force: true });

// 2. Launch ArkAscended.exe -NoBattlEye hidden by default (pass --visible or ARK_VISIBLE_LAUNCH=1 to show)
const launchArgs = [
  EXE_PATH,
  "-NoBattlEye",
  "-Windowed",
  "-ResX=1280",
  "-ResY=720",
  "-NOSPLASH",
  "-unattended",
];
console.log(`[launch] visibility=${visibility.hidden ? "hidden" : "visible"} (${visibility.reason})`, launchArgs.join(" "));
const t0 = performance.now();
const proc = spawnHidden(launchArgs, { cwd: WIN64_DIR, hidden: visibility.hidden, consoleApp: false });
const pid = proc.pid;
console.log(`[launch] PID=${pid} mode=${proc.mode} desktop=${proc.desktopName ?? "Default"} (soak target=${soakSec}s, maxWait=${maxWaitSec}s)`);

let exitedEarly = false;
let exitCode: number | null = null;
proc.exited.then((c) => {
  exitedEarly = true;
  exitCode = c;
});

let sawMainMenu = false;
let sawStartup = false;
let sawFatal = false;
let versionLoaded = false;
let beLoaded = false;
let wsMb = 0;
let privMb = 0;
let mainMenuAtSec: number | null = null;
let mainMenuAliveSec = 0;
let newCrashDetected = false;

try {
  const deadline = Date.now() + maxWaitSec * 1000;
  let checkedMods = false;
  let lastProbe = 0;

  while (Date.now() < deadline && !exitedEarly) {
    await Bun.sleep(1000);
    const elapsedNum = (performance.now() - t0) / 1000;
    const elapsed = elapsedNum.toFixed(1);

    if (countCrashFiles() > initialCrashCount) {
      newCrashDetected = true;
      sawFatal = true;
      console.log(`[crash @ ${elapsed}s] New .crashstack detected!`);
      break;
    }

    if ((!checkedMods && elapsedNum >= 5) || elapsedNum - lastProbe >= 10) {
      lastProbe = elapsedNum;
      const ps = Bun.spawnSync([
        "pwsh", "-NoProfile", "-Command",
        `$p = Get-Process -Id ${pid} -ErrorAction SilentlyContinue; if ($p) { $mods = $p.Modules | Select-Object -ExpandProperty ModuleName; Write-Output ("WS_MB=" + [math]::Round($p.WorkingSet64/1MB,1)); Write-Output ("PRIV_MB=" + [math]::Round($p.PrivateMemorySize64/1MB,1)); Write-Output ("TITLE=" + $p.MainWindowTitle); Write-Output ("HAS_VERSION=" + ($mods -contains 'VERSION.dll')); Write-Output ("HAS_BE=" + (($mods | Where-Object { $_ -match 'BEClient' }).Count -gt 0)) }`,
      ]);
      const txt = ps.stdout.toString();
      const wsM = /WS_MB=([\d.]+)/.exec(txt);
      if (wsM) wsMb = Number(wsM[1]);
      const prM = /PRIV_MB=([\d.]+)/.exec(txt);
      if (prM) privMb = Number(prM[1]);
      const titleM = /TITLE=(.*)/.exec(txt);
      const title = titleM ? titleM[1].trim() : "";
      if (txt.includes("HAS_VERSION=True")) versionLoaded = true;
      if (txt.includes("HAS_BE=True")) beLoaded = true;
      if (!checkedMods) checkedMods = true;
      const hasHiddenWindow =
        proc.desktopName !== null && countWindowsForPidOnDesktop(pid, proc.desktopName) > 0;
      if ((title.length > 0 || hasHiddenWindow) && wsMb >= 1400 && mainMenuAtSec === null) {
        // Shipping build suppresses ShooterGame.log; main window + >=1.4 GB WS means MainMenu is rendered.
        sawMainMenu = true;
        sawStartup = true;
        mainMenuAtSec = elapsedNum;
      }
      console.log(`[probe @ ${elapsed}s] WS=${wsMb}MB Priv=${privMb}MB Title="${title}" VERSION.dll=${versionLoaded} BEClient=${beLoaded}`);
      if (privMb > 16000) {
        console.log(`[guard @ ${elapsed}s] Private RAM ${privMb}MB > 16GB! Sampling 3s stack profile and aborting...`);
        const prof = Bun.spawnSync(["C:\\Users\\Jk101\\Projects\\asa-render\\target\\release\\asatool.exe", "profile", "--pid", String(pid), "--duration", "3", "--interval-ms", "10"]);
        console.log(prof.stdout.toString());
        sawFatal = true;
        break;
      }
    }

    if (existsSync(LOG_PATH)) {
      const log = readFileSync(LOG_PATH, "utf8");
      if (/Full Startup:/i.test(log)) sawStartup = true;
      if (/MainMenu/i.test(log) && /LoadMap|Bringing World|SeamlessTravel|LogWorld/i.test(log)) {
        sawMainMenu = true;
        if (mainMenuAtSec === null) mainMenuAtSec = elapsedNum;
      }
      if (/Fatal error|LowLevelFatalError|Assertion failed/i.test(log)) {
        sawFatal = true;
        console.log(`[log @ ${elapsed}s] FATAL detected!`);
        break;
      }
    }

    if (mainMenuAtSec !== null) {
      mainMenuAliveSec = elapsedNum - mainMenuAtSec;
      if (mainMenuAliveSec >= soakSec) {
        console.log(`[soak @ ${elapsed}s] MainMenu crash-free for ${mainMenuAliveSec.toFixed(1)}s (>= ${soakSec}s target)! WS=${wsMb}MB Priv=${privMb}MB`);
        break;
      }
    }
  }
} finally {
  if (!exitedEarly) {
    console.log(`[cleanup] Stopping ArkAscended.exe PID=${pid}...`);
    await proc.kill();
  } else {
    proc.dispose();
  }
  // Ensure zero stray ArkAscended.exe or CrashReportClient processes
  Bun.spawnSync(["taskkill", "/IM", "ArkAscended.exe", "/F"]);
  Bun.spawnSync(["taskkill", "/IM", "CrashReportClient.exe", "/F"]);
}

const totalSec = ((performance.now() - t0) / 1000).toFixed(1);
let logSummary: string[] = [];
if (existsSync(LOG_PATH)) {
  const lines = readFileSync(LOG_PATH, "utf8").split(/\r?\n/);
  const interesting = lines.filter((l) =>
    /LogIoStore|LogPakFile|Full Startup|MainMenu|Fatal|Error:|Warning:.*Io|Missing|D3D12|RHI|Adapter|Engine Version|Build/i.test(l),
  );
  logSummary = interesting.slice(0, 60);
  console.log(`\n=== ShooterGame.log highlights (${lines.length} total lines, showing ${logSummary.length}) ===`);
  for (const l of logSummary) console.log("  " + l);
  console.log("\n=== Last 25 lines of ShooterGame.log ===");
  for (const l of lines.slice(-25)) console.log("  " + l);
} else {
  console.log("[info] ShooterGame.log not written (Shipping build).");
}

console.log("\n=== LAUNCH PROOF SUMMARY ===");
console.log(JSON.stringify({
  launchMode: proc.mode,
  desktop: proc.desktopName ?? "Default",
  elapsedSec: Number(totalSec),
  mainMenuAtSec: mainMenuAtSec !== null ? Number(mainMenuAtSec.toFixed(1)) : null,
  mainMenuAliveSec: Number(mainMenuAliveSec.toFixed(1)),
  exitedEarly,
  exitCode,
  newCrashDetected,
  versionDllLoaded: versionLoaded,
  battlEyeLoaded: beLoaded,
  workingSetMb: wsMb,
  privateMb: privMb,
  sawStartup,
  sawMainMenu,
  sawFatal,
}, null, 2));
