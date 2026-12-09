// steam-manifest.ts — Generate valid Steam appmanifest_2399830.acf & steam_appid.txt for the slim ASA install.
import { existsSync, readdirSync, statSync, writeFileSync } from "node:fs";
import path from "node:path";

const STEAMAPPS = "C:\\Program Files (x86)\\Steam\\steamapps";
const INSTALL_DIR = path.join(STEAMAPPS, "common", "ARK Survival Ascended");
const ACF_PATH = path.join(STEAMAPPS, "appmanifest_2399830.acf");
const WIN64_DIR = path.join(INSTALL_DIR, "ShooterGame", "Binaries", "Win64");

export function dirSizeBytes(root: string): { totalBytes: number; fileCount: number } {
  let totalBytes = 0;
  let fileCount = 0;
  const stack = [root];
  while (stack.length > 0) {
    const cur = stack.pop()!;
    if (!existsSync(cur)) continue;
    for (const ent of readdirSync(cur, { withFileTypes: true })) {
      const full = path.join(cur, ent.name);
      if (ent.isDirectory()) {
        if (ent.name === ".DepotDownloader") continue;
        stack.push(full);
      } else {
        totalBytes += statSync(full).size;
        fileCount++;
      }
    }
  }
  return { totalBytes, fileCount };
}

export function buildAppManifestAcf(opts: {
  buildId?: string;
  manifestGid?: string;
  sizeOnDiskBytes: number;
  lastOwner?: string;
  lastUpdatedUnix?: number;
}): string {
  const buildId = opts.buildId ?? "26821536";
  const manifestGid = opts.manifestGid ?? "2361110110825778296";
  const lastOwner = opts.lastOwner ?? "76561198090749127";
  const ts = opts.lastUpdatedUnix ?? Math.floor(Date.now() / 1000);
  return `"AppState"
{
\t"appid"\t\t"2399830"
\t"Universe"\t\t"1"
\t"LauncherPath"\t\t"C:\\\\Program Files (x86)\\\\Steam\\\\steam.exe"
\t"name"\t\t"ARK: Survival Ascended"
\t"StateFlags"\t\t"4"
\t"installdir"\t\t"ARK Survival Ascended"
\t"LastUpdated"\t\t"${ts}"
\t"SizeOnDisk"\t\t"${opts.sizeOnDiskBytes}"
\t"StagingSize"\t\t"0"
\t"buildid"\t\t"${buildId}"
\t"LastOwner"\t\t"${lastOwner}"
\t"DownloadType"\t\t"2"
\t"UpdateResult"\t\t"0"
\t"AutoUpdateBehavior"\t\t"1"
\t"AllowOtherDownloadsWhileRunning"\t\t"0"
\t"ScheduledAutoUpdate"\t\t"0"
\t"InstalledDepots"
\t{
\t\t"2399831"
\t\t{
\t\t\t"manifest"\t\t"${manifestGid}"
\t\t\t"size"\t\t"${opts.sizeOnDiskBytes}"
\t\t}
\t}
\t"MountedDepots"
\t{
\t\t"2399831"\t\t"${manifestGid}"
\t}
}
`;
}

if (import.meta.main) {
  const { totalBytes, fileCount } = dirSizeBytes(INSTALL_DIR);
  const acf = buildAppManifestAcf({ sizeOnDiskBytes: totalBytes });
  writeFileSync(ACF_PATH, acf, "utf8");
  if (existsSync(WIN64_DIR)) {
    writeFileSync(path.join(WIN64_DIR, "steam_appid.txt"), "2399830\n", "utf8");
  }
  console.log(
    JSON.stringify(
      {
        acfPath: ACF_PATH,
        installDir: INSTALL_DIR,
        fileCount,
        sizeOnDiskBytes: totalBytes,
        sizeOnDiskGiB: Number((totalBytes / 1073741824).toFixed(3)),
        sizeOnDiskGB: Number((totalBytes / 1e9).toFixed(3)),
        buildId: "26821536",
        stateFlags: 4,
        autoUpdateBehavior: 1,
      },
      null,
      2,
    ),
  );
}
