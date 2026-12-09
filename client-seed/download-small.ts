// download-small.ts — Generate filelist for all non-movie, non-pakchunk0.ucas Depot 2399831 files (~2.74 GiB) and pull directly from Steam ($0 GCP).
import { mkdirSync, readFileSync, writeFileSync, existsSync } from "node:fs";
import path from "node:path";

const MANIFEST_TXT = "C:\\Users\\Jk101\\asa-server\\manifest\\manifest_2399831_2361110110825778296.txt";
const DEPOT_DL = "C:\\Users\\Jk101\\asa-server\\depotdownloader\\DepotDownloader.exe";
const INSTALL_DIR = "C:\\Program Files (x86)\\Steam\\steamapps\\common\\ARK Survival Ascended";
const FILELIST_PATH = path.join(import.meta.dir, "small-files.filelist.txt");

export interface ManifestEntry {
  size: number;
  chunks: number;
  sha1: string;
  flags: number;
  name: string;
}

export function parseDepotManifest(txt: string): ManifestEntry[] {
  const entries: ManifestEntry[] = [];
  for (const line of txt.split(/\r?\n/)) {
    const m = /^\s*(\d+)\s+(\d+)\s+([0-9a-f]{40})\s+(\d+)\s+(.+)$/.exec(line);
    if (!m) continue;
    entries.push({
      size: Number(m[1]),
      chunks: Number(m[2]),
      sha1: m[3],
      flags: Number(m[4]),
      name: m[5].trim().replace(/\\/g, "/"),
    });
  }
  return entries;
}

export function filterSmallClientFiles(entries: ManifestEntry[]): {
  kept: ManifestEntry[];
  skippedMovies: number;
  skippedMoviesBytes: number;
  skippedUcasBytes: number;
  keptBytes: number;
} {
  const kept: ManifestEntry[] = [];
  let skippedMovies = 0;
  let skippedMoviesBytes = 0;
  let skippedUcasBytes = 0;
  let keptBytes = 0;

  for (const e of entries) {
    if (e.flags === 40) continue; // directory entry
    const lower = e.name.toLowerCase();
    if (lower.startsWith("shootergame/content/movies/")) {
      skippedMovies++;
      skippedMoviesBytes += e.size;
      continue;
    }
    if (lower === "shootergame/content/paks/pakchunk0-windows.ucas") {
      skippedUcasBytes += e.size;
      continue;
    }
    kept.push(e);
    keptBytes += e.size;
  }
  return { kept, skippedMovies, skippedMoviesBytes, skippedUcasBytes, keptBytes };
}

if (import.meta.main) {
  const dryRun = process.argv.includes("--dry-run");
  const txt = readFileSync(MANIFEST_TXT, "utf8");
  const entries = parseDepotManifest(txt);
  const res = filterSmallClientFiles(entries);

  writeFileSync(FILELIST_PATH, res.kept.map((e) => e.name).join("\n") + "\n", "utf8");
  console.log(
    `Generated ${FILELIST_PATH}: ${res.kept.length} files (${(res.keptBytes / 1073741824).toFixed(3)} GiB) | skipped ${res.skippedMovies} movies (${(res.skippedMoviesBytes / 1073741824).toFixed(2)} GiB) + pakchunk0-Windows.ucas (${(res.skippedUcasBytes / 1073741824).toFixed(2)} GiB)`,
  );

  if (dryRun) process.exit(0);

  if (!existsSync(INSTALL_DIR)) {
    mkdirSync(INSTALL_DIR, { recursive: true });
  }

  const args = [
    DEPOT_DL,
    "-app", "2399830",
    "-depot", "2399831",
    "-manifest", "2361110110825778296",
    "-username", "noisemaker11",
    "-remember-password",
    "-loginid", "777",
    "-filelist", FILELIST_PATH,
    "-dir", INSTALL_DIR,
    "-max-downloads", "16",
  ];
  console.log("Running:", args.join(" "));
  const t0 = performance.now();
  const proc = Bun.spawn(args, { stdout: "inherit", stderr: "inherit" });
  const code = await proc.exited;
  const elapsedSec = ((performance.now() - t0) / 1000).toFixed(1);
  console.log(`DepotDownloader exited with code ${code} in ${elapsedSec}s`);
  process.exit(code);
}
