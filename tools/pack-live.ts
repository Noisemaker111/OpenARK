// pack-live.ts — One-command standalone packager for Product 5 (`ark-live`: Hot-Reload + Live Mod Sync).
// Usage:
//   bun tools/pack-live.ts [--out dist/ark-live] [--dry-run] [--skip-build] [--json]

import { createHash } from "node:crypto";
import {
  copyFileSync,
  existsSync,
  mkdirSync,
  readdirSync,
  readFileSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import path from "node:path";
import { exec, Failure, main, step, verify } from "../lib/run";

export const REPO_ROOT = path.resolve(import.meta.dir, "..");
export const DEFAULT_OUT_DIR = path.join(REPO_ROOT, "dist", "ark-live");

export interface PackLiveOptions {
  outDir: string;
  dryRun: boolean;
  skipBuild: boolean;
  json: boolean;
}

export interface BundleSourceEntry {
  label: string;
  srcPath: string;
  destRel: string;
  required: boolean;
}

export interface PackagedFileInfo {
  relPath: string;
  bytes: number;
  sha256: string;
}

export interface PackLiveResult {
  outDir: string;
  dryRun: boolean;
  files: PackagedFileInfo[];
  missingOptional: string[];
  totalBytes: number;
  checksumFile: string;
}

export function parsePackLiveArgs(argv: string[], repoRoot: string = REPO_ROOT): PackLiveOptions {
  let outDir = path.join(repoRoot, "dist", "ark-live");
  let dryRun = false;
  let skipBuild = false;
  let json = false;

  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === "--out") {
      const next = argv[++i];
      if (!next) throw new Failure("--out requires a directory path", 2);
      outDir = path.isAbsolute(next) ? next : path.resolve(repoRoot, next);
    } else if (a === "--dry-run") {
      dryRun = true;
    } else if (a === "--skip-build") {
      skipBuild = true;
    } else if (a === "--json") {
      json = true;
    } else if (a === "-h" || a === "--help") {
      console.log(
        "Usage: bun tools/pack-live.ts [--out dist/ark-live] [--dry-run] [--skip-build] [--json]",
      );
      process.exit(0);
    } else {
      throw new Failure(`Unknown argument: ${a}`, 2);
    }
  }

  return { outDir, dryRun, skipBuild, json };
}

export function sha256File(filePath: string): string {
  const hash = createHash("sha256");
  hash.update(readFileSync(filePath));
  return hash.digest("hex");
}

export function defaultBundleSources(repoRoot: string = REPO_ROOT): BundleSourceEntry[] {
  const exeName = process.platform === "win32" ? "ark-modsync.exe" : "ark-modsync";
  return [
    {
      label: "ark-modsync CLI",
      srcPath: path.join(repoRoot, "target", "release", exeName),
      destRel: exeName,
      required: true,
    },
    {
      label: "ASA client hot-reload loader",
      srcPath: path.join(repoRoot, "client", "target", "release", "asa_client_loader.dll"),
      destRel: "client/asa_client_loader.dll",
      required: false,
    },
    {
      label: "ASA client hot-reload payload",
      srcPath: path.join(repoRoot, "client", "target", "release", "asa_client_prof.dll"),
      destRel: "client/asa_client_prof.dll",
      required: false,
    },
    {
      label: "ASA server hot-reload loader",
      srcPath: path.join(repoRoot, "target", "release", "asa_loader.dll"),
      destRel: "server/asa_loader.dll",
      required: false,
    },
    {
      label: "ASA server hot-reload payload",
      srcPath: path.join(repoRoot, "target", "release", "asa_payload.dll"),
      destRel: "server/asa_payload.dll",
      required: false,
    },
  ];
}

export function generateBundleReadme(includedRels: string[], missingOptional: string[]): string {
  const hasClientLoader = includedRels.includes("client/asa_client_loader.dll");
  const hasServerLoader = includedRels.includes("server/asa_loader.dll");
  const lines: string[] = [
    "# ARK Live (`ark-live`) — Standalone Hot-Reload & Auto Mod Sync Bundle",
    "",
    "Self-contained package for **Product 5 (`ark-live`)**: works standalone for **client only**, **server only**, or **both**, across **ASA** and **ASE**.",
    "",
    "## Included Files",
    "",
    ...includedRels.map((rel) => `- \`${rel}\``),
  ];

  if (missingOptional.length > 0) {
    lines.push(
      "",
      "## Optional Artifacts Not Built at Package Time",
      "",
      ...missingOptional.map((m) => `- ${m}`),
    );
  }

  lines.push(
    "",
    "## Quick Start — Server Side (Serve & Push Mods)",
    "",
    "```bash",
    "# 1. Start live mod server (scans folder, computes SHA-256, serves HTTP 206 Range + SSE push)",
    "./ark-modsync.exe serve --mods-dir ./mods --bind 0.0.0.0:8790 --game asa",
    "",
    "# 2. Pull a mod from any HTTP/HTTPS/R2 URL straight into the live manifest & notify players",
    "./ark-modsync.exe pull-mod --url https://example.com/MyMod.pak --id my_mod --mods-dir ./mods --notify-server http://127.0.0.1:8790",
    "```",
    "",
    "## Quick Start — Client Side (Auto-Download & Zero-Restart Watch)",
    "",
    "```bash",
    "# One-shot sync (resumable, SHA-256 verified, CAS-cached, structured JSONL progress)",
    "./ark-modsync.exe sync --server http://<SERVER_IP>:8790 --out ./ark-mods",
    "",
    "# Continuous live watch (subscribes to SSE /v1/events, pulls changes in <1 s, fires reload trigger)",
    "./ark-modsync.exe sync --server http://<SERVER_IP>:8790 --out ./ark-mods --watch --reload-trigger ./ark-mods/.reload",
    "```",
  );

  if (hasClientLoader || hasServerLoader) {
    lines.push(
      "",
      "## Hot-Reload Loader Install",
      "",
      ...(hasClientLoader
        ? [
            "- **Client:** Copy `client/asa_client_loader.dll` next to `ArkAscended.exe` as `VERSION.dll` (and `client/asa_client_prof.dll` alongside it for live hot-swapping).",
          ]
        : []),
      ...(hasServerLoader
        ? [
            "- **Server:** Copy `server/asa_loader.dll` next to `ArkAscendedServer.exe` as `VERSION.dll` (and `server/asa_payload.dll` alongside it for live hot-swapping).",
          ]
        : []),
    );
  }

  lines.push(
    "",
    "## Integrity Verification",
    "",
    "Every file in this bundle is hashed in `SHA256SUMS.txt` (`sha256sum -c SHA256SUMS.txt` or `Get-FileHash`).",
    "",
  );
  return lines.join("\n");
}

function walkFilesSorted(root: string, dir: string = root): string[] {
  if (!existsSync(dir)) return [];
  const out: string[] = [];
  for (const ent of readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, ent.name);
    if (ent.isDirectory()) {
      out.push(...walkFilesSorted(root, full));
    } else if (ent.isFile()) {
      out.push(path.relative(root, full).replace(/\\/g, "/"));
    }
  }
  out.sort();
  return out;
}

export function assemblePackage(
  outDir: string,
  sources: BundleSourceEntry[],
  dryRun: boolean,
): PackLiveResult {
  const missingRequired: string[] = [];
  const missingOptional: string[] = [];
  const presentSources: BundleSourceEntry[] = [];

  for (const s of sources) {
    if (existsSync(s.srcPath)) {
      presentSources.push(s);
    } else if (s.required) {
      missingRequired.push(`${s.label} (${s.srcPath})`);
    } else {
      missingOptional.push(`${s.label} (${s.destRel})`);
    }
  }

  if (missingRequired.length > 0 && !dryRun) {
    throw new Failure(
      `Missing required release binary:\n  - ${missingRequired.join("\n  - ")}`,
      2,
    );
  }

  const checksumFile = path.join(outDir, "SHA256SUMS.txt");

  if (dryRun) {
    const plannedFiles: PackagedFileInfo[] = presentSources.map((s) => ({
      relPath: s.destRel,
      bytes: statSync(s.srcPath).size,
      sha256: sha256File(s.srcPath),
    }));
    return {
      outDir,
      dryRun: true,
      files: plannedFiles,
      missingOptional,
      totalBytes: plannedFiles.reduce((acc, f) => acc + f.bytes, 0),
      checksumFile,
    };
  }

  // Clean & recreate bundle directories deterministically.
  if (existsSync(outDir)) {
    rmSync(outDir, { recursive: true, force: true });
  }
  mkdirSync(path.join(outDir, "client"), { recursive: true });
  mkdirSync(path.join(outDir, "server"), { recursive: true });

  const includedRels: string[] = [];
  for (const s of presentSources) {
    const dest = path.join(outDir, s.destRel);
    mkdirSync(path.dirname(dest), { recursive: true });
    copyFileSync(s.srcPath, dest);
    includedRels.push(s.destRel);
  }

  const readmeText = generateBundleReadme(includedRels, missingOptional);
  writeFileSync(path.join(outDir, "README.md"), readmeText, "utf8");

  // Hash every packaged file (excluding SHA256SUMS.txt itself) deterministically.
  const allRels = walkFilesSorted(outDir).filter((r) => r !== "SHA256SUMS.txt");
  const files: PackagedFileInfo[] = allRels.map((relPath) => {
    const full = path.join(outDir, relPath);
    return {
      relPath,
      bytes: statSync(full).size,
      sha256: sha256File(full),
    };
  });

  const sumsContent = files.map((f) => `${f.sha256}  ${f.relPath}`).join("\n") + "\n";
  writeFileSync(checksumFile, sumsContent, "utf8");

  return {
    outDir,
    dryRun: false,
    files,
    missingOptional,
    totalBytes: files.reduce((acc, f) => acc + f.bytes, 0),
    checksumFile,
  };
}

export function verifyPackageChecksums(outDir: string): { ok: boolean; checked: number; errors: string[] } {
  const checksumPath = path.join(outDir, "SHA256SUMS.txt");
  if (!existsSync(checksumPath)) {
    return { ok: false, checked: 0, errors: [`Missing ${checksumPath}`] };
  }
  const lines = readFileSync(checksumPath, "utf8")
    .split(/\r?\n/)
    .map((l) => l.trim())
    .filter(Boolean);
  const errors: string[] = [];
  let checked = 0;

  for (const line of lines) {
    const match = /^([0-9a-f]{64})\s+(.+)$/i.exec(line);
    if (!match) {
      errors.push(`Malformed checksum line: ${line}`);
      continue;
    }
    const expected = match[1].toLowerCase();
    const relPath = match[2];
    const full = path.join(outDir, relPath);
    if (!existsSync(full)) {
      errors.push(`Missing packaged file: ${relPath}`);
      continue;
    }
    const actual = sha256File(full);
    if (actual !== expected) {
      errors.push(`SHA-256 mismatch for ${relPath}: expected ${expected}, got ${actual}`);
    }
    checked++;
  }

  return { ok: errors.length === 0 && checked > 0, checked, errors };
}

if (import.meta.main) {
  await main("pack-live", async () => {
    const opts = parsePackLiveArgs(process.argv.slice(2), REPO_ROOT);
    const sources = defaultBundleSources(REPO_ROOT);

    if (!opts.dryRun && !opts.skipBuild) {
      await step("build ark-modsync (--release)", async () => {
        await exec(["cargo", "build", "--release", "-p", "ark-modsync"], { cwd: REPO_ROOT });
      });
    }

    const result = await step(
      opts.dryRun ? "plan ark-live bundle (--dry-run)" : "assemble ark-live bundle",
      () => assemblePackage(opts.outDir, sources, opts.dryRun),
    );

    if (opts.dryRun) {
      await verify("dry-run bundle plan validated", () => true);
    } else {
      const check = await step("verify SHA256SUMS.txt", () => verifyPackageChecksums(result.outDir));
      await verify("all packaged files match SHA256SUMS.txt", () =>
        check.ok ? true : `checksum verification failed: ${check.errors.join("; ")}`,
      );
    }

    if (opts.json) {
      console.log(JSON.stringify(result, null, 2));
    } else {
      const kb = (result.totalBytes / 1024).toFixed(1);
      console.log(
        `\nark-live package ${opts.dryRun ? "(dry-run)" : "ready"}: ${result.outDir} (${result.files.length} files, ${kb} KiB)`,
      );
      for (const f of result.files) {
        console.log(`  ${f.sha256.slice(0, 12)}  ${String(f.bytes).padStart(9)} B  ${f.relPath}`);
      }
      if (result.missingOptional.length > 0) {
        console.log(`  optional skipped: ${result.missingOptional.join(", ")}`);
      }
    }
  });
}
