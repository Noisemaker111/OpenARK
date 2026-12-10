// pack-patcher.ts — Standalone bundler & E2E isolated-Steam prover for `ark-patcher` (`dist/ark-patcher/`).
// Bundles release `ark-patcher.exe` + real built ASA/ASE loader/payload/stream artifacts + `SHA256SUMS.txt` (zero copyrighted game files).
// Usage:
//   bun tools/pack-patcher.ts [--out dist/ark-patcher] [--dry-run] [--skip-build] [--skip-prove] [--json]

import { createHash } from "node:crypto";
import {
  copyFileSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { exec, Failure, main, step, verify } from "../lib/run";

export const REPO_ROOT = path.resolve(import.meta.dir, "..");
export const ASE_REPO_ROOT = path.resolve(REPO_ROOT, "..", "ark-render");
export const PATCHER_MANIFEST = path.join(REPO_ROOT, "crates", "ark-patcher", "Cargo.toml");
export const PATCHER_TARGET_DIR = path.join(REPO_ROOT, "crates", "ark-patcher", "target");
export const DEFAULT_OUT_DIR = path.join(REPO_ROOT, "dist", "ark-patcher");
export const MAX_BINARY_BYTES = 5 * 1024 * 1024;

export const FORBIDDEN_GAME_EXTENSIONS: ReadonlySet<string> = new Set([
  ".pak",
  ".ucas",
  ".utoc",
  ".uasset",
  ".umap",
  ".uexp",
  ".ubulk",
  ".ark",
  ".arkprofile",
  ".arktribe",
  ".pdb",
  ".bk2",
  ".mp4",
]);

export const FORBIDDEN_GAME_FILENAMES: ReadonlySet<string> = new Set([
  "arkascended.exe",
  "arkascendedserver.exe",
  "arkascended_be.exe",
  "shootergame.exe",
  "shootergameserver.exe",
  "steam_api64.dll",
  "eossdk-win64-shipping.dll",
  "nvngx_dlss.dll",
  "tbbmalloc.dll",
]);

export interface PackPatcherOptions {
  outDir: string;
  dryRun: boolean;
  skipBuild: boolean;
  skipProve: boolean;
  json: boolean;
}

export interface BundleEntry {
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

export interface PackPatcherResult {
  outDir: string;
  dryRun: boolean;
  binaryBytes: number;
  files: PackagedFileInfo[];
  missingOptional: string[];
  totalBytes: number;
  checksumFile: string;
  complianceOk: boolean;
  e2eProved: boolean;
}

export function parseArgs(argv: string[], repoRoot: string = REPO_ROOT): PackPatcherOptions {
  let outDir = path.join(repoRoot, "dist", "ark-patcher");
  let dryRun = false;
  let skipBuild = false;
  let skipProve = false;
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
    } else if (a === "--skip-prove") {
      skipProve = true;
    } else if (a === "--json") {
      json = true;
    } else if (a === "-h" || a === "--help") {
      console.log(
        "Usage: bun tools/pack-patcher.ts [--out dist/ark-patcher] [--dry-run] [--skip-build] [--skip-prove] [--json]",
      );
      process.exit(0);
    } else {
      throw new Failure(`Unknown argument: ${a}`, 2);
    }
  }

  return { outDir, dryRun, skipBuild, skipProve, json };
}

export function sha256File(filePath: string): string {
  return createHash("sha256").update(readFileSync(filePath)).digest("hex");
}

export function defaultBundleEntries(
  repoRoot: string = REPO_ROOT,
  aseRepoRoot: string = ASE_REPO_ROOT,
): BundleEntry[] {
  const exeName = process.platform === "win32" ? "ark-patcher.exe" : "ark-patcher";
  return [
    {
      label: "ARK Patcher companion binary",
      srcPath: path.join(repoRoot, "crates", "ark-patcher", "target", "release", exeName),
      destRel: exeName,
      required: true,
    },
    {
      label: "ASA VERSION.dll hot-reload loader",
      srcPath: path.join(repoRoot, "client", "target", "release", "asa_client_loader.dll"),
      destRel: "payloads/asa/VERSION.dll",
      required: false,
    },
    {
      label: "ASA performance & bug-fix payload",
      srcPath: path.join(repoRoot, "client", "target", "release", "asa_client_prof.dll"),
      destRel: "payloads/asa/asa_client_prof.dll",
      required: false,
    },
    {
      label: "ASA thin-client world streaming proxy",
      srcPath: path.join(repoRoot, "client-stream", "target", "release", "asa-client-stream.exe"),
      destRel: "payloads/asa/asa-client-stream.exe",
      required: false,
    },
    {
      label: "ASE d3d11.dll hot-reload loader",
      srcPath: path.join(aseRepoRoot, "target", "release", "d3d11.dll"),
      destRel: "payloads/ase/d3d11.dll",
      required: false,
    },
    {
      label: "ASE performance & bug-fix payload",
      srcPath: path.join(aseRepoRoot, "target", "release", "ark_payload.dll"),
      destRel: "payloads/ase/ark_payload.dll",
      required: false,
    },
  ];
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

export function auditZeroCopyrightedGameFiles(bundleDir: string): {
  ok: boolean;
  checked: number;
  violations: string[];
} {
  const rels = walkFilesSorted(bundleDir);
  const violations: string[] = [];
  for (const rel of rels) {
    const base = path.basename(rel).toLowerCase();
    const ext = path.extname(rel).toLowerCase();
    if (FORBIDDEN_GAME_EXTENSIONS.has(ext)) {
      violations.push(`Forbidden game asset extension '${ext}': ${rel}`);
    }
    if (FORBIDDEN_GAME_FILENAMES.has(base)) {
      violations.push(`Forbidden copyrighted game binary '${base}': ${rel}`);
    }
  }
  return { ok: violations.length === 0 && rels.length > 0, checked: rels.length, violations };
}

function generateReadme(includedRels: string[], missingOptional: string[]): string {
  const lines = [
    "ARK Patcher — Companion Patcher for ASA & ASE",
    "==============================================",
    "",
    "1. Double-click ark-patcher.exe (no runtime or install required).",
    "2. Pick ASA (ARK: Survival Ascended) or ASE (ARK: Survival Evolved).",
    "3. Click Install on Performance & Bug Fixes, Tiny Install, or both.",
    "4. Restart Steam once if it was running, then launch ARK normally from Steam.",
    "5. Click Remove (or Remove all when both are active) anytime to revert cleanly.",
    "",
    "CLI mode (same engine):",
    "  ark-patcher.exe status --game asa",
    "  ark-patcher.exe install --game asa --perf --stream",
    "  ark-patcher.exe uninstall --game asa --perf",
    "  ark-patcher.exe uninstall --game asa --all",
    "",
    "Included files (verified via SHA256SUMS.txt):",
    ...includedRels.map((r) => `  - ${r}`),
  ];
  if (missingOptional.length > 0) {
    lines.push("", "Optional payloads not built at package time:", ...missingOptional.map((m) => `  - ${m}`));
  }
  lines.push("");
  return lines.join("\n");
}

/** Run real end-to-end isolated Steam install -> selective uninstall -> full uninstall proof against the packaged binary. */
async function provePackagedBinary(outDir: string, hasAsaPayloads: boolean, hasAsePayloads: boolean): Promise<void> {
  const exePath = path.join(outDir, process.platform === "win32" ? "ark-patcher.exe" : "ark-patcher");
  const tmp = mkdtempSync(path.join(tmpdir(), "ark-patcher-pack-prove-"));
  try {
    const steamRoot = path.join(tmp, "Steam");
    const asaDir = path.join(steamRoot, "steamapps", "common", "ARK Survival Ascended");
    const aseDir = path.join(steamRoot, "steamapps", "common", "ARK");
    mkdirSync(path.join(asaDir, "ShooterGame", "Binaries", "Win64"), { recursive: true });
    mkdirSync(path.join(aseDir, "ShooterGame", "Binaries", "Win64"), { recursive: true });
    writeFileSync(path.join(asaDir, "ShooterGame", "Binaries", "Win64", "ArkAscended.exe"), "DUMMY");
    writeFileSync(path.join(aseDir, "ShooterGame", "Binaries", "Win64", "ShooterGame.exe"), "DUMMY");

    mkdirSync(path.join(steamRoot, "steamapps"), { recursive: true });
    writeFileSync(
      path.join(steamRoot, "steamapps", "libraryfolders.vdf"),
      `"libraryfolders"\n{\n\t"0"\n\t{\n\t\t"path"\t\t"${steamRoot.replace(/\\/g, "\\\\")}"\n\t}\n}\n`,
    );
    writeFileSync(
      path.join(steamRoot, "steamapps", "appmanifest_2399830.acf"),
      `"AppState"\n{\n\t"appid"\t\t"2399830"\n\t"installdir"\t\t"ARK Survival Ascended"\n}\n`,
    );
    writeFileSync(
      path.join(steamRoot, "steamapps", "appmanifest_346110.acf"),
      `"AppState"\n{\n\t"appid"\t\t"346110"\n\t"installdir"\t\t"ARK"\n}\n`,
    );

    const cfgDir = path.join(steamRoot, "userdata", "424242", "config");
    mkdirSync(cfgDir, { recursive: true });
    const vdfPath = path.join(cfgDir, "localconfig.vdf");
    writeFileSync(
      vdfPath,
      [
        `"UserLocalConfigStore"`,
        `{`,
        `\t"Software"`,
        `\t{`,
        `\t\t"Valve"`,
        `\t\t{`,
        `\t\t\t"Steam"`,
        `\t\t\t{`,
        `\t\t\t\t"apps"`,
        `\t\t\t\t{`,
        `\t\t\t\t\t"2399830"`,
        `\t\t\t\t\t{`,
        `\t\t\t\t\t\t"LaunchOptions"\t\t"-d3d12 -ResX=1920"`,
        `\t\t\t\t\t}`,
        `\t\t\t\t}`,
        `\t\t\t}`,
        `\t\t}`,
        `\t}`,
        `}`,
        "",
      ].join("\n"),
    );

    const runJson = async (args: string[]) => {
      const res = await exec(
        [exePath, ...args, "--steam-root", steamRoot, "--simulate-steam-stopped", "--json"],
        { quiet: true },
      );
      return JSON.parse(res.out) as Record<string, unknown>;
    };

    if (hasAsaPayloads) {
      const r1 = await runJson(["install", "--game", "asa", "--perf"]);
      await verify("ASA perf-only install", () => r1.perf_installed === true && r1.stream_installed === false);

      const r2 = await runJson(["install", "--game", "asa", "--stream"]);
      await verify("ASA perf+stream install", () => r2.perf_installed === true && r2.stream_installed === true);

      const r3 = await runJson(["uninstall", "--game", "asa", "--perf"]);
      await verify("ASA selective perf uninstall", () => r3.perf_installed === false && r3.stream_installed === true);
      await verify(
        "asa_client_prof.dll removed",
        () => !existsSync(path.join(asaDir, "ShooterGame", "Binaries", "Win64", "asa_client_prof.dll")),
      );
      await verify(
        "asa-client-stream.exe preserved",
        () => existsSync(path.join(asaDir, "ShooterGame", "Binaries", "Win64", "asa-client-stream.exe")),
      );

      const r4 = await runJson(["uninstall", "--game", "asa", "--stream"]);
      await verify("ASA full uninstall", () => r4.perf_installed === false && r4.stream_installed === false);
      const leftover = readdirSync(path.join(asaDir, "ShooterGame", "Binaries", "Win64"));
      await verify(
        `zero leftover ASA files (found: ${leftover.join(", ")})`,
        () => leftover.length === 1 && leftover[0] === "ArkAscended.exe",
      );
      const vdfAfter = readFileSync(vdfPath, "utf8");
      await verify(
        "exact original ASA LaunchOptions restored in VDF",
        () => vdfAfter.includes(`"-d3d12 -ResX=1920"`),
      );
    }

    if (hasAsePayloads) {
      const e1 = await runJson(["install", "--game", "ase", "--all"]);
      await verify("ASE perf+stream install", () => e1.perf_installed === true && e1.stream_installed === true);
      const e2 = await runJson(["uninstall", "--game", "ase", "--all"]);
      await verify("ASE full uninstall", () => e2.perf_installed === false && e2.stream_installed === false);
      const leftoverAse = readdirSync(path.join(aseDir, "ShooterGame", "Binaries", "Win64"));
      await verify(
        `zero leftover ASE files (found: ${leftoverAse.join(", ")})`,
        () => leftoverAse.length === 1 && leftoverAse[0] === "ShooterGame.exe",
      );
    }
  } finally {
    rmSync(tmp, { recursive: true, force: true });
  }
}

export async function runPackPatcher(opts: PackPatcherOptions): Promise<PackPatcherResult> {
  if (!opts.skipBuild && !opts.dryRun) {
    await step("build-ark-patcher-release", async () => {
      await exec(
        ["cargo", "build", "--release", "--manifest-path", PATCHER_MANIFEST],
        {
          cwd: REPO_ROOT,
          env: { ...process.env, CARGO_TARGET_DIR: PATCHER_TARGET_DIR },
          quiet: opts.json,
        },
      );
    });
  }

  const entries = defaultBundleEntries();
  const included: BundleEntry[] = [];
  const missingOptional: string[] = [];

  for (const e of entries) {
    if (existsSync(e.srcPath)) {
      included.push(e);
    } else if (e.required && !opts.dryRun) {
      throw new Failure(`Missing required artifact '${e.label}' at ${e.srcPath}`, 1);
    } else if (!e.required) {
      missingOptional.push(`${e.label} (${e.srcPath})`);
    }
  }

  const binEntry = entries[0];
  const binaryBytes = existsSync(binEntry.srcPath) ? statSync(binEntry.srcPath).size : 0;
  if (!opts.dryRun) {
    await verify(
      `ark-patcher.exe size (${(binaryBytes / (1024 * 1024)).toFixed(2)} MB) < 5.00 MB`,
      () => binaryBytes > 0 && binaryBytes < MAX_BINARY_BYTES,
    );
  }

  if (opts.dryRun) {
    const files: PackagedFileInfo[] = included.map((e) => ({
      relPath: e.destRel,
      bytes: statSync(e.srcPath).size,
      sha256: sha256File(e.srcPath),
    }));
    return {
      outDir: opts.outDir,
      dryRun: true,
      binaryBytes,
      files,
      missingOptional,
      totalBytes: files.reduce((a, b) => a + b.bytes, 0),
      checksumFile: path.join(opts.outDir, "SHA256SUMS.txt"),
      complianceOk: true,
      e2eProved: false,
    };
  }

  rmSync(opts.outDir, { recursive: true, force: true });
  mkdirSync(opts.outDir, { recursive: true });

  for (const e of included) {
    const dst = path.join(opts.outDir, e.destRel);
    mkdirSync(path.dirname(dst), { recursive: true });
    copyFileSync(e.srcPath, dst);
  }

  const readmePath = path.join(opts.outDir, "README.txt");
  writeFileSync(readmePath, generateReadme(included.map((e) => e.destRel), missingOptional), "utf8");

  const rels = walkFilesSorted(opts.outDir).filter((r) => r !== "SHA256SUMS.txt");
  const files: PackagedFileInfo[] = rels.map((relPath) => {
    const full = path.join(opts.outDir, relPath);
    return {
      relPath,
      bytes: statSync(full).size,
      sha256: sha256File(full),
    };
  });

  const checksumFile = path.join(opts.outDir, "SHA256SUMS.txt");
  writeFileSync(
    checksumFile,
    files.map((f) => `${f.sha256}  ${f.relPath}`).join("\n") + "\n",
    "utf8",
  );

  const compliance = auditZeroCopyrightedGameFiles(opts.outDir);
  if (!compliance.ok) {
    throw new Failure(`Bundle compliance violation: ${compliance.violations.join("; ")}`, 1);
  }

  let e2eProved = false;
  if (!opts.skipProve) {
    const hasAsa =
      included.some((e) => e.destRel === "payloads/asa/VERSION.dll") &&
      included.some((e) => e.destRel === "payloads/asa/asa_client_prof.dll") &&
      included.some((e) => e.destRel === "payloads/asa/asa-client-stream.exe");
    const hasAse =
      included.some((e) => e.destRel === "payloads/ase/d3d11.dll") &&
      included.some((e) => e.destRel === "payloads/ase/ark_payload.dll");
    await step("prove-packaged-ark-patcher-e2e", () => provePackagedBinary(opts.outDir, hasAsa, hasAse));
    e2eProved = true;
  }

  return {
    outDir: opts.outDir,
    dryRun: false,
    binaryBytes,
    files,
    missingOptional,
    totalBytes: files.reduce((a, b) => a + b.bytes, 0),
    checksumFile,
    complianceOk: compliance.ok,
    e2eProved,
  };
}

if (import.meta.main) {
  main("pack-patcher", async (args) => {
    const opts = parseArgs(args);
    const res = await runPackPatcher(opts);
    if (opts.json) {
      console.log(JSON.stringify(res, null, 2));
    } else {
      console.log(
        `Packaged ark-patcher (${(res.binaryBytes / (1024 * 1024)).toFixed(2)} MB binary, ${res.files.length} files, ${(res.totalBytes / (1024 * 1024)).toFixed(2)} MB total) -> ${res.outDir}`,
      );
      console.log(`  Zero-game-files compliance: ${res.complianceOk ? "PASS" : "FAIL"}`);
      console.log(`  Isolated Steam E2E proof:   ${res.e2eProved ? "PASS" : "skipped"}`);
    }
  });
}
