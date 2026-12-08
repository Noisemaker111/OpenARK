// setup-server — Download and validate ASA dedicated server (AppID 2430930) via SteamCMD into C:\Users\Jk101\asa-server
// Built on lib/run.ts: live timed steps, fail-fast errors, verified postconditions.
import { existsSync, mkdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import path from "node:path";
import { exec, Failure, main, need, step, verify } from "../lib/run";

const STEAMCMD_URL = "https://steamcdn-a.akamaihd.net/client/installer/steamcmd.zip";
const ASA_APP_ID = "2430930";

function parseArgs(args: string[]) {
  let rootDir = process.env.ASA_SERVER_DIR ?? "C:\\Users\\Jk101\\asa-server";
  let validate = true;
  for (let i = 0; i < args.length; i++) {
    const a = args[i];
    if (a === "--dir" && args[i + 1]) {
      rootDir = args[++i];
    } else if (a === "--no-validate") {
      validate = false;
    } else if (a === "--help" || a === "-h") {
      console.log("Usage: bun tools/setup-server.ts [--dir <path>] [--no-validate]");
      process.exit(0);
    }
  }
  return {
    rootDir,
    steamCmdDir: path.join(rootDir, "steamcmd"),
    steamCmdExe: path.join(rootDir, "steamcmd", "steamcmd.exe"),
    serverDir: path.join(rootDir, "server"),
    validate,
  };
}

main("setup-server", async (args) => {
  const cfg = parseArgs(args);
  const serverExe = path.join(cfg.serverDir, "ShooterGame", "Binaries", "Win64", "ArkAscendedServer.exe");
  const manifestPath = path.join(cfg.serverDir, "steamapps", `appmanifest_${ASA_APP_ID}.acf`);

  await need("PC is idle (compute status --fast)", async () => {
    const r = await exec(["compute", "status", "--fast"], { quiet: true });
    const firstLine = r.out.split(/\r?\n/).find((l) => l.startsWith("PC (")) ?? "";
    if (!firstLine.includes("idle")) {
      return `PC is not idle: ${firstLine}`;
    }
    return true;
  });

  mkdirSync(cfg.steamCmdDir, { recursive: true });
  mkdirSync(cfg.serverDir, { recursive: true });

  if (!existsSync(cfg.steamCmdExe)) {
    await step("download-steamcmd", async () => {
      const zipPath = path.join(cfg.steamCmdDir, "steamcmd.zip");
      const res = await fetch(STEAMCMD_URL);
      if (!res.ok) throw new Failure(`HTTP ${res.status} fetching ${STEAMCMD_URL}`);
      const buf = new Uint8Array(await res.arrayBuffer());
      writeFileSync(zipPath, buf);
      await exec(
        [
          "powershell",
          "-NoProfile",
          "-Command",
          `Expand-Archive -Force -Path '${zipPath}' -DestinationPath '${cfg.steamCmdDir}'`,
        ],
        { quiet: true },
      );
      if (!existsSync(cfg.steamCmdExe)) {
        throw new Failure(`steamcmd.exe missing after unzip in ${cfg.steamCmdDir}`);
      }
    });

    await step("bootstrap-steamcmd", async () => {
      // First-run self-update often exits 0 or 7 after downloading Steam runtime files
      await exec([cfg.steamCmdExe, "+quit"], { cwd: cfg.steamCmdDir, ok: [0, 7] });
    });
  } else {
    await need("steamcmd.exe present", () => existsSync(cfg.steamCmdExe));
  }

  await step("app-update-2430930", async () => {
    const cmd = [
      cfg.steamCmdExe,
      "+@sSteamCmdForcePlatformType",
      "windows",
      "+@sSteamCmdForcePlatformBitness",
      "64",
      "+force_install_dir",
      cfg.serverDir,
      "+login",
      "anonymous",
      "+app_update",
      ASA_APP_ID,
      ...(cfg.validate ? ["validate"] : []),
      "+quit",
    ];
    await exec(cmd, { cwd: cfg.steamCmdDir, ok: [0] });
  });

  await verify("ArkAscendedServer.exe exists and is non-trivial", () => {
    if (!existsSync(serverExe)) return `missing ${serverExe}`;
    const st = statSync(serverExe);
    if (st.size < 50 * 1024 * 1024) return `unexpectedly small exe: ${st.size} bytes`;
    const mb = (st.size / (1024 * 1024)).toFixed(1);
    let buildId = "unknown";
    if (existsSync(manifestPath)) {
      const acf = readFileSync(manifestPath, "utf8");
      buildId = /"buildid"\s+"(\d+)"/.exec(acf)?.[1] ?? "unknown";
    }
    console.log(`Verified ${serverExe} (${mb} MB, BuildID ${buildId})`);
    return true;
  });
});
