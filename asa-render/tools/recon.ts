// recon — Build asatool if stale, inspect ArkAscendedServer.exe PE64/UE5/allocator/proxy/globals, and inventory content paks/iostore.
import { existsSync, mkdirSync, readdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import path from "node:path";
import { exec, fresh, main, need, step, verify } from "../lib/run";

function parseArgs(args: string[]) {
  const root = process.env.ASA_SERVER_DIR ?? "C:\\Users\\Jk101\\asa-server";
  let exe = path.join(root, "server", "ShooterGame", "Binaries", "Win64", "ArkAscendedServer.exe");
  for (let i = 0; i < args.length; i++) {
    if (args[i] === "--exe" && args[i + 1]) exe = args[++i];
    else if (args[i] === "--help" || args[i] === "-h") {
      console.log("Usage: bun tools/recon.ts [--exe <path-to-ArkAscendedServer.exe>]");
      process.exit(0);
    }
  }
  return { root, exe, serverDir: path.join(root, "server") };
}

function summarizeDir(dir: string) {
  const byExt = new Map<string, { count: number; bytes: number }>();
  const walk = (d: string) => {
    if (!existsSync(d)) return;
    for (const ent of readdirSync(d, { withFileTypes: true })) {
      const p = path.join(d, ent.name);
      if (ent.isDirectory()) walk(p);
      else {
        const ext = path.extname(ent.name).toLowerCase() || "(none)";
        const sz = statSync(p).size;
        const cur = byExt.get(ext) ?? { count: 0, bytes: 0 };
        cur.count++;
        cur.bytes += sz;
        byExt.set(ext, cur);
      }
    }
  };
  walk(dir);
  return [...byExt.entries()].sort((a, b) => b[1].bytes - a[1].bytes);
}

main("recon", async (args) => {
  const cfg = parseArgs(args);
  const asatool = path.resolve("../target/release/asatool.exe");

  await need("ArkAscendedServer.exe exists", () => existsSync(cfg.exe) || `missing ${cfg.exe}`);

  if (fresh(asatool, "../games/ascended/asatool/src", "../games/ascended/asatool/Cargo.toml") !== true) {
    await step("build-asatool", async () => {
      await exec(["cargo", "build", "--release", "-p", "asatool", "--manifest-path", "../Cargo.toml"]);
    });
  }

  let reconOut = "";
  await step("pe64-recon", async () => {
    const r = await exec([asatool, "recon", cfg.exe]);
    reconOut = r.out;
  });

  await step("inventory-content", async () => {
    const paksDir = path.join(cfg.serverDir, "ShooterGame", "Content", "Paks");
    const manifestPath = path.join(cfg.serverDir, "steamapps", "appmanifest_2430930.acf");
    let manifestInfo = "";
    if (existsSync(manifestPath)) {
      const acf = readFileSync(manifestPath, "utf8");
      const buildId = /"buildid"\s+"(\d+)"/.exec(acf)?.[1] ?? "unknown";
      const sizeOnDisk = Number(/"SizeOnDisk"\s+"(\d+)"/.exec(acf)?.[1] ?? "0");
      manifestInfo = `Steam AppID 2430930 BuildID=${buildId} SizeOnDisk=${(sizeOnDisk / 1e9).toFixed(2)} GB`;
      console.log(`\n=== STEAM MANIFEST ===\n  ${manifestInfo}`);
    }
    const paks = summarizeDir(paksDir);
    let totalPakBytes = 0;
    console.log(`\n=== CONTENT PAKS / IOSTORE (${paksDir}) ===`);
    for (const [ext, info] of paks) {
      totalPakBytes += info.bytes;
      console.log(`  ${ext.padEnd(10)} count=${String(info.count).padStart(4)}  size=${(info.bytes / (1024 ** 3)).toFixed(2)} GB`);
    }
    console.log(`  TOTAL      size=${(totalPakBytes / (1024 ** 3)).toFixed(2)} GB`);

    // Check Engine/Binaries/Win64 and ShooterGame/Binaries/Win64 extra folders (e.g. BattlEye, CrashReportClient)
    const win64 = path.dirname(cfg.exe);
    const subdirs = readdirSync(win64, { withFileTypes: true }).filter((d) => d.isDirectory()).map((d) => d.name);
    console.log(`\n=== WIN64 SUBDIRS ===\n  ${subdirs.join(", ") || "(none)"}`);

    const outDir = path.resolve(".runs/recon");
    mkdirSync(outDir, { recursive: true });
    writeFileSync(path.join(outDir, "last-recon.txt"), reconOut + `\n${manifestInfo}\n`);
  });

  await verify("recon parsed PE64 and wrote report", () => {
    if (!reconOut.includes("=== PE64 HEADER ===")) return "missing PE64 header output";
    if (!existsSync(path.resolve(".runs/recon/last-recon.txt"))) return "missing saved recon report";
    return true;
  });
});
