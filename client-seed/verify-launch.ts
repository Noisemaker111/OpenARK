// verify-launch.ts — Live launch proof for slim ArkAscended.exe -NoBattlEye with asa-client-prof (VERSION.dll).
// Watches ShooterGame.log for IoStore mount + MainMenu/Startup + fatal errors, verifies VERSION.dll loaded, then shuts down cleanly.
import { copyFileSync, existsSync, readFileSync, rmSync, statSync } from "node:fs";
import path from "node:path";

const INSTALL_DIR = "C:\\Program Files (x86)\\Steam\\steamapps\\common\\ARK Survival Ascended";
const WIN64_DIR = path.join(INSTALL_DIR, "ShooterGame", "Binaries", "Win64");
const EXE_PATH = path.join(WIN64_DIR, "ArkAscended.exe");
const VERSION_DLL_DEST = path.join(WIN64_DIR, "VERSION.dll");
const PROF_DLL_SRC = "C:\\Users\\Jk101\\Projects\\asa-render\\client\\target\\release\\asa_client_prof.dll";
const LOG_PATH = path.join(INSTALL_DIR, "ShooterGame", "Saved", "Logs", "ShooterGame.log");

const maxWaitSec = Number(process.argv[2] ?? "45");

// 1. Install asa_client_prof.dll as VERSION.dll
if (!existsSync(PROF_DLL_SRC)) throw new Error(`Missing ${PROF_DLL_SRC}`);
copyFileSync(PROF_DLL_SRC, VERSION_DLL_DEST);
console.log(`[setup] Installed VERSION.dll (${statSync(VERSION_DLL_DEST).size} B) from asa_client_prof.dll`);

// Remove stale log so we read only this boot
rmSync(LOG_PATH, { force: true });

// 2. Launch ArkAscended.exe -NoBattlEye cleanly
const launchArgs = [
  EXE_PATH,
  "-NoBattlEye",
  "-Windowed",
  "-ResX=1280",
  "-ResY=720",
  "-NOSPLASH",
  "-unattended",
];
console.log("[launch]", launchArgs.join(" "));
const t0 = performance.now();
const proc = Bun.spawn(launchArgs, { cwd: WIN64_DIR, stdout: "ignore", stderr: "ignore" });
const pid = proc.pid;
console.log(`[launch] PID=${pid}`);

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

try {
  const deadline = Date.now() + maxWaitSec * 1000;
  let checkedMods = false;

  while (Date.now() < deadline && !exitedEarly) {
    await Bun.sleep(1000);
    const elapsed = ((performance.now() - t0) / 1000).toFixed(1);

    if (!checkedMods && Number(elapsed) >= 5) {
      checkedMods = true;
      const ps = Bun.spawnSync([
        "pwsh", "-NoProfile", "-Command",
        `$p = Get-Process -Id ${pid} -ErrorAction SilentlyContinue; if ($p) { $mods = $p.Modules | Select-Object -ExpandProperty ModuleName; Write-Output ("WS_MB=" + [math]::Round($p.WorkingSet64/1MB,1)); Write-Output ("HAS_VERSION=" + ($mods -contains 'VERSION.dll')); Write-Output ("HAS_BE=" + (($mods | Where-Object { $_ -match 'BEClient' }).Count -gt 0)) }`,
      ]);
      const txt = ps.stdout.toString();
      const wsM = /WS_MB=([\d.]+)/.exec(txt);
      if (wsM) wsMb = Number(wsM[1]);
      if (txt.includes("HAS_VERSION=True")) versionLoaded = true;
      if (txt.includes("HAS_BE=True")) beLoaded = true;
      console.log(`[probe @ ${elapsed}s] WS=${wsMb}MB VERSION.dll=${versionLoaded} BEClient=${beLoaded}`);
    }

    if (existsSync(LOG_PATH)) {
      const log = readFileSync(LOG_PATH, "utf8");
      if (/Full Startup:/i.test(log)) sawStartup = true;
      if (/MainMenu/i.test(log) && /LoadMap|Bringing World|SeamlessTravel|LogWorld/i.test(log)) sawMainMenu = true;
      if (/Fatal error|LowLevelFatalError|Assertion failed/i.test(log)) {
        sawFatal = true;
        console.log(`[log @ ${elapsed}s] FATAL detected!`);
        break;
      }
      if (sawStartup && sawMainMenu) {
        // Wait 4 more seconds in steady MainMenu to confirm no post-load crash, then sample RAM
        await Bun.sleep(4000);
        const ps = Bun.spawnSync([
          "pwsh", "-NoProfile", "-Command",
          `$p = Get-Process -Id ${pid} -ErrorAction SilentlyContinue; if ($p) { Write-Output ("WS_MB=" + [math]::Round($p.WorkingSet64/1MB,1)) }`,
        ]);
        const wsM = /WS_MB=([\d.]+)/.exec(ps.stdout.toString());
        if (wsM) wsMb = Number(wsM[1]);
        console.log(`[probe @ MainMenu] Alive! WS=${wsMb}MB`);
        break;
      }
    }
  }
} finally {
  if (!exitedEarly) {
    console.log(`[cleanup] Stopping ArkAscended.exe PID=${pid}...`);
    Bun.spawnSync(["taskkill", "/PID", String(pid), "/T", "/F"]);
    await proc.exited;
  }
  // Ensure zero stray ArkAscended.exe processes
  Bun.spawnSync(["taskkill", "/IM", "ArkAscended.exe", "/F"]);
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
  console.log("[warn] ShooterGame.log was not created!");
}

console.log("\n=== LAUNCH PROOF SUMMARY ===");
console.log(JSON.stringify({
  elapsedSec: Number(totalSec),
  exitedEarly,
  exitCode,
  versionDllLoaded: versionLoaded,
  battlEyeLoaded: beLoaded,
  workingSetMb: wsMb,
  sawStartup,
  sawMainMenu,
  sawFatal,
}, null, 2));
