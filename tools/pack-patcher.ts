// pack-patcher.ts — ASE-only standalone bundler, release ZIP packager (`dist/ark-patcher-win64.zip`), & E2E isolated-Steam prover for `ark-patcher`.
// Bundles release `ark-patcher.exe` (OpenARK.exe) + ASE `d3d11.dll`, `ark_symbols.bin`, and signed `ark-payload/` +
// `SHA256SUMS.txt` + plain-English `README.txt` (zero copyrighted game files). ASE-only in E1.1.
// Usage:
//   bun tools/pack-patcher.ts [--out dist/ark-patcher] [--zip] [--zip-out dist/ark-patcher-win64.zip] [--dry-run] [--skip-build] [--skip-prove] [--json]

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
import { homedir, tmpdir } from "node:os";
import path from "node:path";
import { exec, Failure, main, step, verify } from "./kit/run.ts";
import { extractZipPortable, walkFilesSorted, writeReleaseZip } from "./pack-zip.ts";

export const REPO_ROOT = path.resolve(import.meta.dir, "..");
export const ASE_REPO_ROOT = path.join(REPO_ROOT, "ark-render");
export const PATCHER_MANIFEST = path.join(REPO_ROOT, "installer", "Cargo.toml");
/** The one shared Cargo target dir (repo-root `target/`, see `.cargo/config.toml`). */
export const PATCHER_TARGET_DIR = path.join(REPO_ROOT, "target");
export const DEFAULT_OUT_DIR = path.join(REPO_ROOT, "dist", "ark-patcher");
export const DEFAULT_ZIP_PATH = path.join(REPO_ROOT, "dist", "ark-patcher-win64.zip");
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

/**
 * Legacy filename audit kept for genuinely forbidden artifacts (copyrighted game files are
 * covered by `FORBIDDEN_GAME_EXTENSIONS` / `FORBIDDEN_GAME_FILENAMES` above).
 * The set stays empty by default so the mechanism remains auditable.
 */
export const FORBIDDEN_LEGACY_FILENAMES: ReadonlySet<string> = new Set([]);

export interface PackPatcherOptions {
  outDir: string;
  zip: boolean;
  zipOutPath: string;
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
  zipPath: string | null;
  zipBytes: number | null;
  zipSha256: string | null;
  complianceOk: boolean;
  e2eProved: boolean;
}

export function parseArgs(argv: string[], repoRoot: string = REPO_ROOT): PackPatcherOptions {
  let outDir = path.join(repoRoot, "dist", "ark-patcher");
  let zip = false;
  let zipOutPath: string | null = null;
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
    } else if (a === "--zip") {
      zip = true;
    } else if (a === "--zip-out") {
      const next = argv[++i];
      if (!next) throw new Failure("--zip-out requires a file path", 2);
      zip = true;
      zipOutPath = path.isAbsolute(next) ? next : path.resolve(repoRoot, next);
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
        "Usage: bun tools/pack-patcher.ts [--out dist/ark-patcher] [--zip] [--zip-out dist/ark-patcher-win64.zip] [--dry-run] [--skip-build] [--skip-prove] [--json]",
      );
      process.exit(0);
    } else {
      throw new Failure(`Unknown argument: ${a}`, 2);
    }
  }

  const resolvedZipPath = zipOutPath ?? path.join(path.dirname(outDir), "ark-patcher-win64.zip");
  return { outDir, zip, zipOutPath: resolvedZipPath, dryRun, skipBuild, skipProve, json };
}

export function sha256File(filePath: string): string {
  return createHash("sha256").update(readFileSync(filePath)).digest("hex");
}

function firstExistingPath(candidates: string[]): string {
  for (const c of candidates) {
    if (existsSync(c)) return c;
  }
  return candidates[0];
}

function findPreSignedAsePayload(
  aseRepoRoot: string,
): { version: number; dllPath: string; manifestPath: string; statePath?: string } | null {
  const sharedTarget = path.join(path.dirname(path.resolve(aseRepoRoot)), "target");
  const dirs = [
    path.join(sharedTarget, "vps", "ark-payload"),
    path.join(sharedTarget, "x86_64-pc-windows-msvc", "release", "ark-payload"),
    path.join(sharedTarget, "release", "ark-payload"),
    path.join(aseRepoRoot, "dist", "ark-payload"),
  ];
  for (const dir of dirs) {
    if (!existsSync(dir)) continue;
    let bestVer = 0;
    for (const ent of readdirSync(dir, { withFileTypes: true })) {
      if (!ent.isFile()) continue;
      const m = /^payload-v(\d+)\.manifest\.json$/i.exec(ent.name);
      if (!m) continue;
      const v = Number(m[1]);
      if (v > bestVer && existsSync(path.join(dir, `payload-v${v}.dll`))) {
        bestVer = v;
      }
    }
    if (bestVer > 0) {
      const statePath = path.join(dir, "state.json");
      return {
        version: bestVer,
        dllPath: path.join(dir, `payload-v${bestVer}.dll`),
        manifestPath: path.join(dir, `payload-v${bestVer}.manifest.json`),
        statePath: existsSync(statePath) ? statePath : undefined,
      };
    }
  }
  return null;
}

export function defaultBundleEntries(
  repoRoot: string = REPO_ROOT,
  aseRepoRoot: string = ASE_REPO_ROOT,
): BundleEntry[] {
  const exeName = process.platform === "win32" ? "ark-patcher.exe" : "ark-patcher";
  const sharedTarget = path.join(path.dirname(path.resolve(aseRepoRoot)), "target");
  const aseLoaderPath = firstExistingPath([
    path.join(sharedTarget, "vps", "d3d11.dll"),
    path.join(sharedTarget, "x86_64-pc-windows-msvc", "release", "d3d11.dll"),
    path.join(sharedTarget, "release", "d3d11.dll"),
  ]);
  const aseSymbolsPath = firstExistingPath([
    path.join(sharedTarget, "vps", "ark_symbols.bin"),
    path.join(sharedTarget, "release", "ark_symbols.bin"),
    path.join(sharedTarget, "x86_64-pc-windows-msvc", "release", "ark_symbols.bin"),
    path.join(aseRepoRoot, "dist", "ark_symbols.bin"),
  ]);

  const entries: BundleEntry[] = [
    {
      label: "ARK Patcher companion binary",
      srcPath: path.join(repoRoot, "target", "release", exeName),
      destRel: exeName,
      required: true,
    },
    {
      label: "ASE d3d11.dll signed-update loader (ark-loader)",
      srcPath: aseLoaderPath,
      destRel: "payloads/ase/d3d11.dll",
      required: false,
    },
    {
      label: "ASE Vulkan 1.3 real-shader pipeline (ark_vk_pipeline.dll)",
      srcPath: firstExistingPath([
        path.join(sharedTarget, "vps", "ark_vk_pipeline.dll"),
        path.join(sharedTarget, "x86_64-pc-windows-msvc", "release", "ark_vk_pipeline.dll"),
        path.join(sharedTarget, "release", "ark_vk_pipeline.dll"),
      ]),
      destRel: "payloads/ase/ark_vk_pipeline.dll",
      required: false,
    },
    {
      label: "ASE compact PE-keyed symbol table (ark_symbols.bin)",
      srcPath: aseSymbolsPath,
      destRel: "payloads/ase/ark_symbols.bin",
      required: false,
    },
  ];

  const preSigned = findPreSignedAsePayload(aseRepoRoot);
  if (preSigned) {
    entries.push(
      {
        label: `ASE Ed25519-signed payload v${preSigned.version} DLL`,
        srcPath: preSigned.dllPath,
        destRel: `payloads/ase/ark-payload/payload-v${preSigned.version}.dll`,
        required: false,
      },
      {
        label: `ASE Ed25519-signed payload v${preSigned.version} manifest`,
        srcPath: preSigned.manifestPath,
        destRel: `payloads/ase/ark-payload/payload-v${preSigned.version}.manifest.json`,
        required: false,
      },
    );
    if (preSigned.statePath) {
      entries.push({
        label: "ASE ark-loader state.json",
        srcPath: preSigned.statePath,
        destRel: "payloads/ase/ark-payload/state.json",
        required: false,
      });
    }
  }

  return entries;
}

/** Generate `payloads/ase/ark_symbols.bin` (~23 KB) via the shared `target/release/pdbscan.exe` if absent. */
async function ensureAseSymbolsBin(
  outDir: string,
  aseRepoRoot: string,
  quiet: boolean,
): Promise<boolean> {
  const dst = path.join(outDir, "payloads", "ase", "ark_symbols.bin");
  if (existsSync(dst)) return true;

  const pdbscanExe = path.join(
    path.dirname(path.resolve(aseRepoRoot)),
    "target",
    "release",
    process.platform === "win32" ? "pdbscan.exe" : "pdbscan",
  );
  if (!existsSync(pdbscanExe)) return false;

  mkdirSync(path.dirname(dst), { recursive: true });
  try {
    await exec(
      [
        pdbscanExe,
        "client",
        "export-symbols",
        dst,
        "--src",
        path.join(aseRepoRoot, "crates", "ark-render", "src"),
        "--src",
        path.join(aseRepoRoot, "crates", "ark-render", "examples", "benchcheck.rs"),
      ],
      { cwd: aseRepoRoot, quiet },
    );
    return existsSync(dst) && statSync(dst).size > 0;
  } catch {
    return false;
  }
}

/** Sign `ark_payload.dll` into `payloads/ase/ark-payload/payload-v1.{dll,manifest.json}` + `state.json` using the PC-only Ed25519 key if not already staged. */
async function ensureSignedAsePayload(
  outDir: string,
  aseRepoRoot: string,
  quiet: boolean,
): Promise<string[]> {
  const dstDir = path.join(outDir, "payloads", "ase", "ark-payload");
  if (existsSync(dstDir)) {
    const existing = readdirSync(dstDir);
    if (
      existing.some((f) => /^payload-v\d+\.dll$/i.test(f)) &&
      existing.some((f) => /^payload-v\d+\.manifest\.json$/i.test(f))
    ) {
      return existing.map((f) => `payloads/ase/ark-payload/${f}`);
    }
  }

  const signingKeyPath = path.join(homedir(), ".ark-render", "signing-key.pem");
  const publishScript = path.join(aseRepoRoot, "tools", "publish-client-dll.ts");
  const sharedTarget = path.join(path.dirname(path.resolve(aseRepoRoot)), "target");
  const payloadDll = firstExistingPath([
    path.join(sharedTarget, "vps", "ark_payload.dll"),
    path.join(sharedTarget, "x86_64-pc-windows-msvc", "release", "ark_payload.dll"),
    path.join(sharedTarget, "release", "ark_payload.dll"),
  ]);

  if (!existsSync(signingKeyPath) || !existsSync(publishScript) || !existsSync(payloadDll)) {
    return [];
  }

  mkdirSync(dstDir, { recursive: true });
  await exec(
    [
      "bun",
      publishScript,
      "--sign-local",
      dstDir,
      "--dll",
      payloadDll,
      "--version",
      "1",
      "--note",
      "ark-patcher bundled payload",
    ],
    { cwd: aseRepoRoot, quiet },
  );

  return readdirSync(dstDir)
    .sort()
    .map((f) => `payloads/ase/ark-payload/${f}`);
}

function snapshotTree(root: string): Record<string, string> {
  const out: Record<string, string> = {};
  for (const rel of walkFilesSorted(root)) {
    out[rel] = sha256File(path.join(root, rel));
  }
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
    // Normalize the smuggling spellings Windows/extraction tolerate but a
    // naive extname/basename check misses: both separators, NTFS ADS
    // (`:stream`), trailing dots/spaces, and case. Any dot-suffix counts,
    // so `.pak`, `evil.pak `, and `evil.pak.txt` are all game assets.
    const segments = rel.split(/[\\/]+/).filter((s) => s.length > 0);
    const base = (segments[segments.length - 1] ?? "").split(":")[0]!.replace(/[\s.]+$/, "").toLowerCase();
    const parts = base.split(".");
    for (let i = 1; i < parts.length; i++) {
      const ext = `.${parts[i]}`;
      if (FORBIDDEN_GAME_EXTENSIONS.has(ext)) {
        violations.push(`Forbidden game asset extension '${ext}': ${rel}`);
        break;
      }
    }
    if (FORBIDDEN_GAME_FILENAMES.has(base)) {
      violations.push(`Forbidden copyrighted game binary '${base}': ${rel}`);
    }
    if (FORBIDDEN_LEGACY_FILENAMES.has(base)) {
      violations.push(`Forbidden frozen legacy renderer artifact '${base}': ${rel}`);
    }
  }
  return { ok: violations.length === 0 && rels.length > 0, checked: rels.length, violations };
}

/** Extract the generated ZIP into a temp folder via portable CRC-32-verified PKZIP reader and verify every file hash + zero copyrighted game files. */
async function verifyReleaseZip(
  zipOutPath: string,
  expectedFiles: PackagedFileInfo[],
  checksumFilePath: string,
): Promise<void> {
  const tmp = mkdtempSync(path.join(tmpdir(), "ark-patcher-zip-verify-"));
  try {
    extractZipPortable(zipOutPath, tmp);

    const extractedRels = walkFilesSorted(tmp);
    const expectedAll = [
      ...expectedFiles.map((f) => ({ relPath: f.relPath, sha256: f.sha256 })),
      { relPath: "SHA256SUMS.txt", sha256: sha256File(checksumFilePath) },
    ].sort((a, b) => (a.relPath < b.relPath ? -1 : a.relPath > b.relPath ? 1 : 0));

    await verify(
      `ZIP extracts all ${expectedAll.length} release files cleanly`,
      () =>
        extractedRels.length === expectedAll.length &&
        expectedAll.every(
          (e, idx) =>
            extractedRels[idx] === e.relPath &&
            sha256File(path.join(tmp, e.relPath)) === e.sha256,
        ),
    );

    const zipCompliance = auditZeroCopyrightedGameFiles(tmp);
    await verify(
      `ZIP contains 0 copyrighted game files (${zipCompliance.checked} files checked)`,
      () => zipCompliance.ok,
    );
  } finally {
    rmSync(tmp, { recursive: true, force: true });
  }
}

function generateReadme(includedRels: string[], missingOptional: string[]): string {
  const lines = [
    "ARK Patcher — Companion Patcher for ASE",
    "=======================================",
    "",
    "How to use:",
    "1. Extract this entire ZIP folder somewhere convenient.",
    "2. Double-click ark-patcher.exe (no runtime or installer needed).",
    "3. ASE (ARK: Survival Evolved) is the supported game in this bundle.",
    "4. Choose either or both:",
    "   - Performance & Bug Fixes: patches your existing Steam install cleanly",
    "     (restart Steam once if it was open, then launch ARK normally from Steam).",
    "   - Tiny Install (Streaming): hydrates ONLY the minimal runnable core",
    "     into its own separate folder (ARK (Stream)) — never modifies,",
    "     shrinks, or deletes your existing Steam game files. Safe to uninstall",
    "     your full Steam copy after joining a streamed server.",
    "5. Click Remove anytime to revert cleanly (Tiny Install removes only its",
    "   managed separate folder and never touches your full Steam install or saves).",
    "",
    "CLI mode (same engine):",
    "  ark-patcher.exe status --game ase",
    "  ark-patcher.exe install --game ase --perf",
    "  ark-patcher.exe install --game ase --stream [--stream-dir <folder>]",
    "  ark-patcher.exe uninstall --game ase --all",
    "",
    "Included files (verified via SHA256SUMS.txt — 0 copyrighted game files):",
    ...includedRels.map((r) => `  - ${r}`),
  ];
  if (missingOptional.length > 0) {
    lines.push("", "Optional payloads not built at package time:", ...missingOptional.map((m) => `  - ${m}`));
  }
  lines.push("");
  return lines.join("\n");
}

/** Run real end-to-end isolated Steam install -> coexistence -> selective uninstall -> full uninstall proof against the packaged binary. */
async function provePackagedBinary(
  outDir: string,
  hasAsePayloads: boolean,
  hasAseSignedPayload: boolean,
): Promise<void> {
  const exePath = path.join(outDir, process.platform === "win32" ? "ark-patcher.exe" : "ark-patcher");
  const tmp = mkdtempSync(path.join(tmpdir(), "ark-patcher-pack-prove-"));
  try {
    const steamRoot = path.join(tmp, "Steam");
    mkdirSync(path.join(aseDir, "ShooterGame", "Binaries", "Win64", "BattlEye"), { recursive: true });
    mkdirSync(path.join(aseDir, "ShooterGame", "Config"), { recursive: true });
    mkdirSync(path.join(aseDir, "ShooterGame", "Content", "Paks"), { recursive: true });
    mkdirSync(path.join(aseDir, "ShooterGame", "Content", "Splash"), { recursive: true });
    mkdirSync(path.join(aseDir, "ShooterGame", "SeekFreeContent", "Maps"), { recursive: true });
    mkdirSync(path.join(aseDir, "Engine", "Config"), { recursive: true });
    writeFileSync(path.join(aseDir, "ShooterGame", "Binaries", "Win64", "ShooterGame.exe"), "DUMMY-ASE");
    writeFileSync(path.join(aseDir, "ShooterGame", "Binaries", "Win64", "steam_api64.dll"), "DUMMY-STEAM-DLL");
    writeFileSync(path.join(aseDir, "ShooterGame", "Binaries", "Win64", "ShooterGame.pdb"), "DUMMY-PDB-336MB");
    writeFileSync(
      path.join(aseDir, "ShooterGame", "Binaries", "Win64", "BattlEye", "BEService_x64.exe"),
      "DUMMY-BE-EXCLUDED",
    );
    writeFileSync(path.join(aseDir, "Engine", "Config", "BaseEngine.ini"), "[Engine.Engine]\n");
    writeFileSync(path.join(aseDir, "ShooterGame", "Config", "DefaultEngine.ini"), "[ShooterGame]\n");
    writeFileSync(path.join(aseDir, "PackageInfo.bin"), "DUMMY-PKG-INFO");
    writeFileSync(path.join(aseDir, "ShooterGame", "Content", "Cookinfo.bin"), "DUMMY-COOKINFO");
    writeFileSync(path.join(aseDir, "ShooterGame", "Content", "Splash", "Splash.bmp"), "DUMMY-SPLASH");
    writeFileSync(path.join(aseDir, "ShooterGame", "Content", "Paks", "ShooterGame.pak"), "DUMMY-ASE-PAK");
    writeFileSync(path.join(aseDir, "ShooterGame", "SeekFreeContent", "Maps", "TheIsland.umap"), "DUMMY-MAP-STREAMED");
    writeFileSync(path.join(aseDir, "ShooterGame", "SeekFreeContent", "Maps", "TheIsland.sm4"), "DUMMY-SM4-EXCLUDED");

    mkdirSync(path.join(steamRoot, "steamapps"), { recursive: true });
    writeFileSync(
      path.join(steamRoot, "steamapps", "libraryfolders.vdf"),
      `"libraryfolders"\n{\n\t"0"\n\t{\n\t\t"path"\t\t"${steamRoot.replace(/\\/g, "\\\\")}"\n\t}\n}\n`,
    );
    writeFileSync(
      path.join(steamRoot, "steamapps", "appmanifest_346110.acf"),
      `"AppState"\n{\n\t"appid"\t\t"346110"\n\t"installdir"\t\t"ARK"\n}\n`,
    );

    const cfgDir = path.join(steamRoot, "userdata", "424242", "config");
    mkdirSync(cfgDir, { recursive: true });
    const vdfPath = path.join(cfgDir, "localconfig.vdf");
    const origVdf = [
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
      `\t\t\t\t\t"346110"`,
      `\t\t\t\t\t{`,
      `\t\t\t\t\t\t"LaunchOptions"\t\t"-nomansky"`,
      `\t\t\t\t\t}`,
      `\t\t\t\t}`,
      `\t\t\t}`,
      `\t\t}`,
      `\t}`,
      `}`,
      "",
    ].join("\n");
    writeFileSync(vdfPath, origVdf);

    const runJson = async (args: string[], extraPayloadDir?: string) => {
      const fullArgs = [
        exePath,
        ...args,
        "--steam-root",
        steamRoot,
        "--simulate-steam-stopped",
        "--json",
      ];
      if (extraPayloadDir) {
        fullArgs.push("--payload-dir", extraPayloadDir);
      }
      const res = await exec(fullArgs, { quiet: true });
      return JSON.parse(res.out) as Record<string, unknown>;
    };

    // When real Windows payloads aren't built in `outDir` (e.g. Linux cloud CI), stage isolated
    // synthetic payloads strictly inside `tmp/offline-payloads` (never in `outDir`) so the real
    // compiled `ark-patcher` binary ALWAYS proves full ASE hydration, readiness, & uninstall.
    let asePayloadOverride: string | undefined;
    let proveAseSigned = hasAseSignedPayload;
    if (!hasAsePayloads) {
      const off = path.join(tmp, "offline-payloads");
      mkdirSync(path.join(off, "ase", "ark-payload"), { recursive: true });
      writeFileSync(path.join(off, "ase", "d3d11.dll"), "OFFLINE-TEST-ASE-LOADER");
      writeFileSync(path.join(off, "ase", "ark_vk_pipeline.dll"), "OFFLINE-TEST-ASE-VK-PIPELINE");
      writeFileSync(path.join(off, "ase", "ark_symbols.bin"), "OFFLINE-TEST-ARKSYMV1");
      const dllBytes = Buffer.from("OFFLINE-TEST-ASE-SIGNED-V1");
      const dllSha = createHash("sha256").update(dllBytes).digest("hex");
      writeFileSync(path.join(off, "ase", "ark-payload", "payload-v1.dll"), dllBytes);
      writeFileSync(
        path.join(off, "ase", "ark-payload", "payload-v1.manifest.json"),
        JSON.stringify({
          version: 1,
          sha256: dllSha,
          size: dllBytes.length,
          abi: 1,
          min_loader: 1,
          sig: "ab".repeat(64),
        }) + "\n",
      );
      writeFileSync(
        path.join(off, "ase", "ark-payload", "state.json"),
        '{"highest_version":1,"active_version":1,"prev_version":0,"pending_probe":0,"failed_versions":[]}\n',
      );
      asePayloadOverride = off;
      proveAseSigned = true;
    }

    {
      const aseBefore = JSON.stringify(snapshotTree(aseDir));
      const vdfBeforeAse = readFileSync(vdfPath, "utf8");
      const aseStreamWin64 = path.join(aseStreamDir, "ShooterGame", "Binaries", "Win64");
      const aseStreamJsonPath = path.join(aseStreamWin64, "ark-stream.json");
      const aseStreamPayloadDir = path.join(aseStreamWin64, "ark-payload");

      // 1. Tiny Install (Stream) -> hydrates minimal core into separate ARK (Stream) dir; existing full ASE Steam install byte-for-byte UNTOUCHED!
      const e1 = await runJson(["install", "--game", "ase", "--stream"], asePayloadOverride);
      const e1Readiness = e1.stream_readiness as Record<string, unknown> | undefined;
      await verify("ASE Tiny Install hydrates runnable core into separate folder (no .pdb/.sm4/SeekFreeContent)", () =>
        e1.perf_installed === false &&
        e1.stream_installed === true &&
        e1Readiness?.runnable_ready === true &&
        e1Readiness?.core_hydrated === true &&
        existsSync(path.join(aseStreamDir, "Launch ARK (Stream).cmd")) &&
        existsSync(path.join(aseStreamWin64, "ShooterGame.exe")) &&
        existsSync(path.join(aseStreamWin64, "d3d11.dll")) &&
        existsSync(path.join(aseStreamWin64, "ark_vk_pipeline.dll")) &&
        existsSync(path.join(aseStreamWin64, "ark_symbols.bin")) &&
        existsSync(path.join(aseStreamWin64, "ark-stream-manifest.json")) &&
        existsSync(path.join(aseStreamDir, "PackageInfo.bin")) &&
        !existsSync(path.join(aseStreamWin64, "ark_payload.dll")) &&
        !existsSync(path.join(aseStreamWin64, "ShooterGame.pdb")) &&
        !existsSync(path.join(aseStreamDir, "ShooterGame", "SeekFreeContent")) &&
        !existsSync(path.join(aseStreamDir, "ShooterGame", "Content", "Paks")),
      );
      await verify(
        "ASE full Steam install byte-for-byte UNTOUCHED by Tiny Install",
        () => JSON.stringify(snapshotTree(aseDir)) === aseBefore && readFileSync(vdfPath, "utf8") === vdfBeforeAse,
      );
      if (proveAseSigned) {
        await verify(
          "ASE signed ark-payload/ staged inside separate stream folder",
          () =>
            existsSync(path.join(aseStreamPayloadDir, "payload-v1.dll")) &&
            existsSync(path.join(aseStreamPayloadDir, "payload-v1.manifest.json")) &&
            existsSync(path.join(aseStreamPayloadDir, "state.json")),
        );
      }
      const sc1 = JSON.parse(readFileSync(aseStreamJsonPath, "utf8")) as Record<string, unknown>;
      await verify(
        "ASE separate ark-stream.json sets separate_install=true and perf_hooks_enabled=false",
        () =>
          sc1.schema_version === 1 &&
          sc1.game === "ase" &&
          sc1.separate_install === true &&
          sc1.stream_enabled === true &&
          sc1.perf_hooks_enabled === false,
      );

      // 2. Add Perf on full ASE Steam install -> both coexist cleanly
      const e2 = await runJson(["install", "--game", "ase", "--perf"], asePayloadOverride);
      await verify("ASE perf+stream coexistence", () => e2.perf_installed === true && e2.stream_installed === true);
      await verify(
        "ASE perf stages Vulkan pipeline DLL in Steam Win64",
        () => existsSync(path.join(aseDir, "ShooterGame", "Binaries", "Win64", "ark_vk_pipeline.dll")),
      );

      // 3. Remove Perf -> full ASE Steam tree restored byte-for-byte; separate stream folder untouched!
      const e3 = await runJson(["uninstall", "--game", "ase", "--perf"], asePayloadOverride);
      await verify("ASE perf uninstall leaves separate Tiny Install intact", () =>
        e3.perf_installed === false &&
        e3.stream_installed === true &&
        JSON.stringify(snapshotTree(aseDir)) === aseBefore &&
        existsSync(path.join(aseStreamWin64, "ark_symbols.bin")),
      );

      // 4. Remove Stream -> separate ARK (Stream) folder deleted with 0 leftovers, full ASE Steam still untouched!
      const e4 = await runJson(["uninstall", "--game", "ase", "--stream"], asePayloadOverride);
      await verify("ASE Tiny Install remove deletes separate dir with 0 leftovers", () =>
        e4.perf_installed === false &&
        e4.stream_installed === false &&
        !existsSync(aseStreamDir) &&
        JSON.stringify(snapshotTree(aseDir)) === aseBefore &&
        readFileSync(vdfPath, "utf8").includes(`"-nomansky"`),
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
          env: { ...process.env },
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
    await verify(
      `dry-run plan ready (${files.length} files, zero forbidden game names)`,
      () =>
        files.every(
          (f) =>
            !FORBIDDEN_GAME_EXTENSIONS.has(path.extname(f.relPath).toLowerCase()) &&
            !FORBIDDEN_GAME_FILENAMES.has(path.basename(f.relPath).toLowerCase()) &&
            !FORBIDDEN_LEGACY_FILENAMES.has(path.basename(f.relPath).toLowerCase()),
        ),
    );
    return {
      outDir: opts.outDir,
      dryRun: true,
      binaryBytes,
      files,
      missingOptional,
      totalBytes: files.reduce((a, b) => a + b.bytes, 0),
      checksumFile: path.join(opts.outDir, "SHA256SUMS.txt"),
      zipPath: opts.zip ? opts.zipOutPath : null,
      zipBytes: null,
      zipSha256: null,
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

  // Generate ASE compact `ark_symbols.bin` (~23 KB) if not pre-built on disk.
  const hasSymbols = await ensureAseSymbolsBin(opts.outDir, ASE_REPO_ROOT, opts.json);
  if (hasSymbols) {
    for (let i = missingOptional.length - 1; i >= 0; i--) {
      if (missingOptional[i].includes("ark_symbols.bin")) missingOptional.splice(i, 1);
    }
  }

  // Stage real Ed25519-signed ASE `ark-payload/payload-vN.{dll,manifest.json}` + `state.json` if signing key & DLL exist.
  const signedAseRels = await ensureSignedAsePayload(opts.outDir, ASE_REPO_ROOT, opts.json);
  const hasAseSignedPayload =
    signedAseRels.some((r) => /payload-v\d+\.dll$/i.test(r)) &&
    signedAseRels.some((r) => /payload-v\d+\.manifest\.json$/i.test(r));
  if (!hasAseSignedPayload) {
    missingOptional.push(
      "ASE Ed25519-signed ark-payload/ (no pre-signed ark-payload/ or ~/.ark-render/signing-key.pem; d3d11.dll fetches over HTTPS)",
    );
  }

  const stagedRels = walkFilesSorted(opts.outDir).filter(
    (r) => r !== "SHA256SUMS.txt" && r !== "README.txt",
  );
  const readmePath = path.join(opts.outDir, "README.txt");
  writeFileSync(readmePath, generateReadme(stagedRels, missingOptional), "utf8");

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
  await verify(
    `bundle contains 0 copyrighted game files (${compliance.checked} files checked)`,
    () => compliance.ok,
  );

  let zipPath: string | null = null;
  let zipBytes: number | null = null;
  let zipSha256: string | null = null;
  if (opts.zip) {
    await step("package-release-zip", async () => {
      const built = writeReleaseZip(opts.outDir, opts.zipOutPath);
      zipPath = opts.zipOutPath;
      zipBytes = built.bytes;
      zipSha256 = sha256File(opts.zipOutPath);
      await verifyReleaseZip(opts.zipOutPath, files, checksumFile);
    });
  }

  let e2eProved = false;
  if (!opts.skipProve) {
    const hasAse =
      existsSync(path.join(opts.outDir, "payloads", "ase", "d3d11.dll")) &&
      existsSync(path.join(opts.outDir, "payloads", "ase", "ark_symbols.bin"));
    await step("prove-packaged-ark-patcher-e2e", () =>
      provePackagedBinary(opts.outDir, hasAse, hasAseSignedPayload),
    );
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
    zipPath,
    zipBytes,
    zipSha256,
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
      if (res.zipPath && res.zipBytes !== null) {
        console.log(
          `  Release ZIP:                ${res.zipPath} (${(res.zipBytes / (1024 * 1024)).toFixed(2)} MB)`,
        );
      }
      console.log(`  Zero-game-files compliance: ${res.complianceOk ? "PASS" : "FAIL"}`);
      console.log(`  Isolated Steam E2E proof:   ${res.e2eProved ? "PASS" : "skipped"}`);
    }
  });
}
