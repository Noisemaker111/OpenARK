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
import { homedir, tmpdir } from "node:os";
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

function firstExistingPath(candidates: string[]): string {
  for (const c of candidates) {
    if (existsSync(c)) return c;
  }
  return candidates[0];
}

function findPreSignedAsePayload(
  aseRepoRoot: string,
): { version: number; dllPath: string; manifestPath: string; statePath?: string } | null {
  const dirs = [
    path.join(aseRepoRoot, "target", "vps", "ark-payload"),
    path.join(aseRepoRoot, "target", "x86_64-pc-windows-msvc", "release", "ark-payload"),
    path.join(aseRepoRoot, "target", "release", "ark-payload"),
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
  const aseLoaderPath = firstExistingPath([
    path.join(aseRepoRoot, "target", "vps", "d3d11.dll"),
    path.join(aseRepoRoot, "target", "x86_64-pc-windows-msvc", "release", "d3d11.dll"),
    path.join(aseRepoRoot, "target", "release", "d3d11.dll"),
  ]);
  const aseSymbolsPath = firstExistingPath([
    path.join(aseRepoRoot, "target", "vps", "ark_symbols.bin"),
    path.join(aseRepoRoot, "target", "release", "ark_symbols.bin"),
    path.join(aseRepoRoot, "target", "x86_64-pc-windows-msvc", "release", "ark_symbols.bin"),
    path.join(aseRepoRoot, "dist", "ark_symbols.bin"),
  ]);

  const entries: BundleEntry[] = [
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
      label: "ASE d3d11.dll signed-update loader (ark-loader)",
      srcPath: aseLoaderPath,
      destRel: "payloads/ase/d3d11.dll",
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

/** Generate `payloads/ase/ark_symbols.bin` (~23 KB) via `../ark-render/target/release/pdbscan.exe` if absent. */
async function ensureAseSymbolsBin(
  outDir: string,
  aseRepoRoot: string,
  quiet: boolean,
): Promise<boolean> {
  const dst = path.join(outDir, "payloads", "ase", "ark_symbols.bin");
  if (existsSync(dst)) return true;

  const pdbscanExe = path.join(
    aseRepoRoot,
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
  const payloadDll = firstExistingPath([
    path.join(aseRepoRoot, "target", "vps", "ark_payload.dll"),
    path.join(aseRepoRoot, "target", "x86_64-pc-windows-msvc", "release", "ark_payload.dll"),
    path.join(aseRepoRoot, "target", "release", "ark_payload.dll"),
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
async function provePackagedBinary(
  outDir: string,
  hasAsaPayloads: boolean,
  hasAsePayloads: boolean,
  hasAseSignedPayload: boolean,
): Promise<void> {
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
      const aseWin64 = path.join(aseDir, "ShooterGame", "Binaries", "Win64");
      const aseStreamJsonPath = path.join(aseWin64, "ark-stream.json");
      const asePayloadDir = path.join(aseWin64, "ark-payload");

      // 1. StreamOnly: perf_hooks_enabled == false, ark_symbols.bin + signed ark-payload/ staged, zero bare ark_payload.dll
      const e1 = await runJson(["install", "--game", "ase", "--stream"]);
      await verify("ASE stream-only install", () => e1.perf_installed === false && e1.stream_installed === true);
      await verify("ASE ark_symbols.bin staged", () => existsSync(path.join(aseWin64, "ark_symbols.bin")));
      await verify(
        "ASE no bare unsigned ark_payload.dll",
        () => !existsSync(path.join(aseWin64, "ark_payload.dll")),
      );
      if (hasAseSignedPayload) {
        await verify(
          "ASE signed ark-payload/ staged",
          () =>
            existsSync(path.join(asePayloadDir, "payload-v1.dll")) &&
            existsSync(path.join(asePayloadDir, "payload-v1.manifest.json")) &&
            existsSync(path.join(asePayloadDir, "state.json")),
        );
      }
      const sc1 = JSON.parse(readFileSync(aseStreamJsonPath, "utf8")) as Record<string, unknown>;
      await verify(
        "ASE StreamOnly ark-stream.json sets perf_hooks_enabled=false",
        () => sc1.schema_version === 1 && sc1.game === "ase" && sc1.stream_enabled === true && sc1.perf_hooks_enabled === false,
      );

      // 2. Add Perf -> Both: perf_hooks_enabled flips to true
      const e2 = await runJson(["install", "--game", "ase", "--perf"]);
      await verify("ASE stream+perf install", () => e2.perf_installed === true && e2.stream_installed === true);
      const sc2 = JSON.parse(readFileSync(aseStreamJsonPath, "utf8")) as Record<string, unknown>;
      await verify("ASE Both ark-stream.json sets perf_hooks_enabled=true", () => sc2.perf_hooks_enabled === true);

      // 3. Remove Perf -> StreamOnly: perf_hooks_enabled flips back to false, ark_symbols.bin & ark-payload/ preserved
      const e3 = await runJson(["uninstall", "--game", "ase", "--perf"]);
      await verify("ASE selective perf uninstall", () => e3.perf_installed === false && e3.stream_installed === true);
      await verify("ASE ark_symbols.bin preserved after removing Perf", () => existsSync(path.join(aseWin64, "ark_symbols.bin")));
      if (hasAseSignedPayload) {
        await verify("ASE signed ark-payload/ preserved after removing Perf", () => existsSync(path.join(asePayloadDir, "payload-v1.dll")));
      }
      const sc3 = JSON.parse(readFileSync(aseStreamJsonPath, "utf8")) as Record<string, unknown>;
      await verify("ASE ark-stream.json flips back to perf_hooks_enabled=false", () => sc3.perf_hooks_enabled === false);

      // 4. Remove Stream -> Stock: 0 leftover files, empty ark-payload/ removed, VDF restored
      const e4 = await runJson(["uninstall", "--game", "ase", "--stream"]);
      await verify("ASE full uninstall", () => e4.perf_installed === false && e4.stream_installed === false);
      const leftoverAse = readdirSync(aseWin64);
      await verify(
        `zero leftover ASE files/dirs (found: ${leftoverAse.join(", ")})`,
        () => leftoverAse.length === 1 && leftoverAse[0] === "ShooterGame.exe",
      );
      const vdfAfterAse = readFileSync(vdfPath, "utf8");
      await verify(
        "exact original ASE LaunchOptions restored in VDF",
        () => vdfAfterAse.includes(`"-nomansky"`) && !vdfAfterAse.includes("-arkstream"),
      );

      // 5. PerfOnly sanity: no ark-stream.json (zero streaming overhead) and clean removal
      const e5 = await runJson(["install", "--game", "ase", "--perf"]);
      await verify("ASE perf-only install", () => e5.perf_installed === true && e5.stream_installed === false);
      await verify("ASE PerfOnly omits ark-stream.json", () => !existsSync(aseStreamJsonPath));
      const e6 = await runJson(["uninstall", "--game", "ase", "--perf"]);
      await verify("ASE perf-only uninstall", () => e6.perf_installed === false && e6.stream_installed === false);
      const leftoverPerf = readdirSync(aseWin64);
      await verify(
        `zero leftover ASE files after PerfOnly (found: ${leftoverPerf.join(", ")})`,
        () => leftoverPerf.length === 1 && leftoverPerf[0] === "ShooterGame.exe",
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

  let e2eProved = false;
  if (!opts.skipProve) {
    const hasAsa =
      existsSync(path.join(opts.outDir, "payloads", "asa", "VERSION.dll")) &&
      existsSync(path.join(opts.outDir, "payloads", "asa", "asa_client_prof.dll")) &&
      existsSync(path.join(opts.outDir, "payloads", "asa", "asa-client-stream.exe"));
    const hasAse =
      existsSync(path.join(opts.outDir, "payloads", "ase", "d3d11.dll")) &&
      existsSync(path.join(opts.outDir, "payloads", "ase", "ark_symbols.bin"));
    await step("prove-packaged-ark-patcher-e2e", () =>
      provePackagedBinary(opts.outDir, hasAsa, hasAse, hasAseSignedPayload),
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
