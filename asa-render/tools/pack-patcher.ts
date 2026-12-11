// pack-patcher.ts — Self-contained `OpenARK.exe` packager & isolated-Steam E2E prover.
// Stages real built ASA/ASE loader/payload/stream artifacts (zero copyrighted game files), embeds them
// directly into `OpenARK.exe` at compile time (`OPENARK_EMBED_PAYLOAD_DIR`), emits ONLY `OpenARK.exe`
// + `OpenARK.exe.sha256`, and proves the standalone binary in an empty folder against an isolated Steam tree.
//
// Usage:
//   bun tools/pack-patcher.ts [--out dist/openark] [--version 0.1.0] [--build-payloads] [--require-all-payloads] [--dry-run] [--skip-build] [--skip-prove] [--json]
//   bun tools/pack-patcher.ts --prove-only <path-to-OpenARK.exe> [--json]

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
export const DEFAULT_OUT_DIR = path.join(REPO_ROOT, "dist", "openark");
export const MAX_BINARY_BYTES = 20 * 1024 * 1024;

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
  version: string | null;
  buildPayloads: boolean;
  requireAllPayloads: boolean;
  proveOnlyExe: string | null;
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
  exePath: string;
  sha256Path: string;
  binaryBytes: number;
  binarySha256: string | null;
  embeddedPayloads: PackagedFileInfo[];
  missingOptional: string[];
  complianceOk: boolean;
  e2eProved: boolean;
}

export function parseArgs(argv: string[], repoRoot: string = REPO_ROOT): PackPatcherOptions {
  let outDir = path.join(repoRoot, "dist", "openark");
  let version: string | null = null;
  let buildPayloads = false;
  let requireAllPayloads = false;
  let proveOnlyExe: string | null = null;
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
    } else if (a === "--version") {
      const next = argv[++i];
      if (!next) throw new Failure("--version requires a semver string (e.g. 0.1.0)", 2);
      version = next.trim().replace(/^v/i, "");
    } else if (a === "--build-payloads") {
      buildPayloads = true;
    } else if (a === "--require-all-payloads") {
      requireAllPayloads = true;
    } else if (a === "--prove-only") {
      const next = argv[++i];
      if (!next) throw new Failure("--prove-only requires a path to OpenARK.exe", 2);
      proveOnlyExe = path.isAbsolute(next) ? next : path.resolve(process.cwd(), next);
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
        "Usage: bun tools/pack-patcher.ts [--out dist/openark] [--version X.Y.Z] [--build-payloads] [--require-all-payloads] [--prove-only <OpenARK.exe>] [--dry-run] [--skip-build] [--skip-prove] [--json]",
      );
      process.exit(0);
    } else {
      throw new Failure(`Unknown argument: ${a}`, 2);
    }
  }

  return {
    outDir,
    version,
    buildPayloads,
    requireAllPayloads,
    proveOnlyExe,
    dryRun,
    skipBuild,
    skipProve,
    json,
  };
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

// IEEE 802.3 CRC-32 matching `arkpdb/src/compact_symbols.rs::crc32_ieee`.
const CRC32_TABLE = (() => {
  const table = new Uint32Array(256);
  for (let i = 0; i < 256; i++) {
    let c = i;
    for (let k = 0; k < 8; k++) {
      c = (c & 1) !== 0 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    }
    table[i] = c >>> 0;
  }
  return table;
})();

function crc32Ieee(buf: Uint8Array): number {
  let c = 0xffffffff;
  for (let i = 0; i < buf.length; i++) {
    c = CRC32_TABLE[(c ^ buf[i]) & 0xff] ^ (c >>> 8);
  }
  return (c ^ 0xffffffff) >>> 0;
}

/** Encodes checked-in `ark_symbols.json` into the exact `ARKSYMV1` binary format (`ark_symbols.bin`). */
export function encodeCompactSymbolsBin(jsonPath: string, outBinPath: string): number {
  const raw = JSON.parse(readFileSync(jsonPath, "utf8")) as {
    version: number;
    pe_time_date_stamp: number;
    pe_size_of_image: number;
    symbols: Record<string, number>;
  };
  if (raw.version !== 1 || !raw.symbols || typeof raw.symbols !== "object") {
    throw new Failure(`Invalid ark_symbols.json schema at ${jsonPath}`, 1);
  }
  const pairs = Object.entries(raw.symbols)
    .map(([name, rva]) => ({ nameBuf: Buffer.from(name, "utf8"), rva: Number(rva) >>> 0 }))
    .sort((a, b) => Buffer.compare(a.nameBuf, b.nameBuf));

  const chunks: Buffer[] = [];
  let prev: Buffer = Buffer.alloc(0);
  for (const { nameBuf, rva } of pairs) {
    const maxShared = Math.min(255, prev.length, nameBuf.length);
    let shared = 0;
    while (shared < maxShared && prev[shared] === nameBuf[shared]) {
      shared++;
    }
    const suffix = nameBuf.subarray(shared);
    const recHdr = Buffer.alloc(7);
    recHdr.writeUInt32LE(rva, 0);
    recHdr.writeUInt8(shared, 4);
    recHdr.writeUInt16LE(suffix.length, 5);
    chunks.push(recHdr, suffix);
    prev = nameBuf;
  }

  const payload = Buffer.concat(chunks);
  const crc = crc32Ieee(payload);
  const header = Buffer.alloc(32);
  header.write("ARKSYMV1", 0, "ascii");
  header.writeUInt32LE(1, 8);
  header.writeUInt32LE(1, 12);
  header.writeUInt32LE(raw.pe_time_date_stamp >>> 0, 16);
  header.writeUInt32LE(raw.pe_size_of_image >>> 0, 20);
  header.writeUInt32LE(pairs.length >>> 0, 24);
  header.writeUInt32LE(crc >>> 0, 28);

  const encoded = Buffer.concat([header, payload]);
  mkdirSync(path.dirname(outBinPath), { recursive: true });
  writeFileSync(outBinPath, encoded);
  return encoded.length;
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

export function defaultPayloadEntries(
  repoRoot: string = REPO_ROOT,
  aseRepoRoot: string = ASE_REPO_ROOT,
): BundleEntry[] {
  const aseLoaderPath = firstExistingPath([
    path.join(aseRepoRoot, "target", "release", "d3d11.dll"),
    path.join(aseRepoRoot, "target", "x86_64-pc-windows-msvc", "release", "d3d11.dll"),
    path.join(aseRepoRoot, "target", "vps", "d3d11.dll"),
  ]);
  const aseSymbolsPath = firstExistingPath([
    path.join(aseRepoRoot, "target", "release", "ark_symbols.bin"),
    path.join(aseRepoRoot, "target", "vps", "ark_symbols.bin"),
    path.join(aseRepoRoot, "target", "x86_64-pc-windows-msvc", "release", "ark_symbols.bin"),
    path.join(aseRepoRoot, "dist", "ark_symbols.bin"),
  ]);

  const entries: BundleEntry[] = [
    {
      label: "ASA VERSION.dll hot-reload loader",
      srcPath: path.join(repoRoot, "client", "target", "release", "asa_client_loader.dll"),
      destRel: "asa/VERSION.dll",
      required: false,
    },
    {
      label: "ASA performance & bug-fix payload",
      srcPath: path.join(repoRoot, "client", "target", "release", "asa_client_prof.dll"),
      destRel: "asa/asa_client_prof.dll",
      required: false,
    },
    {
      label: "ASA thin-client world streaming proxy",
      srcPath: path.join(repoRoot, "client-stream", "target", "release", "asa-client-stream.exe"),
      destRel: "asa/asa-client-stream.exe",
      required: false,
    },
    {
      label: "ASE d3d11.dll signed-update loader (ark-loader)",
      srcPath: aseLoaderPath,
      destRel: "ase/d3d11.dll",
      required: false,
    },
    {
      label: "ASE compact PE-keyed symbol table (ark_symbols.bin)",
      srcPath: aseSymbolsPath,
      destRel: "ase/ark_symbols.bin",
      required: false,
    },
  ];

  const preSigned = findPreSignedAsePayload(aseRepoRoot);
  if (preSigned) {
    entries.push(
      {
        label: `ASE Ed25519-signed payload v${preSigned.version} DLL`,
        srcPath: preSigned.dllPath,
        destRel: `ase/ark-payload/payload-v${preSigned.version}.dll`,
        required: false,
      },
      {
        label: `ASE Ed25519-signed payload v${preSigned.version} manifest`,
        srcPath: preSigned.manifestPath,
        destRel: `ase/ark-payload/payload-v${preSigned.version}.manifest.json`,
        required: false,
      },
    );
    if (preSigned.statePath) {
      entries.push({
        label: "ASE ark-loader state.json",
        srcPath: preSigned.statePath,
        destRel: "ase/ark-payload/state.json",
        required: false,
      });
    }
  }

  return entries;
}

/** Generate `ase/ark_symbols.bin` (~23 KB) from checked-in `ark_symbols.json` or `pdbscan.exe`. */
async function ensureAseSymbolsBin(
  stageDir: string,
  aseRepoRoot: string,
  quiet: boolean,
): Promise<boolean> {
  const dst = path.join(stageDir, "ase", "ark_symbols.bin");
  if (existsSync(dst)) return true;

  const checkedInJson = path.join(
    aseRepoRoot,
    "crates",
    "ark-render",
    "generated",
    "ark_symbols.json",
  );
  if (existsSync(checkedInJson)) {
    const written = encodeCompactSymbolsBin(checkedInJson, dst);
    return written > 0;
  }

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

/** Sign `ark_payload.dll` into `ase/ark-payload/payload-v1.{dll,manifest.json}` + `state.json` via `ARK_SIGNING_KEY_PEM` or `~/.ark-render/signing-key.pem`. */
async function ensureSignedAsePayload(
  stageDir: string,
  aseRepoRoot: string,
  quiet: boolean,
): Promise<string[]> {
  const dstDir = path.join(stageDir, "ase", "ark-payload");
  if (existsSync(dstDir)) {
    const existing = readdirSync(dstDir);
    if (
      existing.some((f) => /^payload-v\d+\.dll$/i.test(f)) &&
      existing.some((f) => /^payload-v\d+\.manifest\.json$/i.test(f))
    ) {
      return existing.map((f) => `ase/ark-payload/${f}`);
    }
  }

  const hasEnvKey = Boolean(process.env.ARK_SIGNING_KEY_PEM?.trim());
  const signingKeyPath = path.join(homedir(), ".ark-render", "signing-key.pem");
  const publishScript = path.join(aseRepoRoot, "tools", "publish-client-dll.ts");
  const payloadDll = firstExistingPath([
    path.join(aseRepoRoot, "target", "release", "ark_payload.dll"),
    path.join(aseRepoRoot, "target", "x86_64-pc-windows-msvc", "release", "ark_payload.dll"),
    path.join(aseRepoRoot, "target", "vps", "ark_payload.dll"),
  ]);

  if ((!hasEnvKey && !existsSync(signingKeyPath)) || !existsSync(publishScript) || !existsSync(payloadDll)) {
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
      "OpenARK bundled payload",
    ],
    { cwd: aseRepoRoot, quiet },
  );

  return readdirSync(dstDir)
    .sort()
    .map((f) => `ase/ark-payload/${f}`);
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

/** Build all ASA and ASE Windows release payloads from source (zero game files needed). */
async function buildAllPayloads(quiet: boolean): Promise<void> {
  await step("build-asa-client-payloads", async () => {
    await exec(
      [
        "cargo",
        "build",
        "--release",
        "--manifest-path",
        path.join(REPO_ROOT, "client", "Cargo.toml"),
        "-p",
        "asa-client-loader",
        "-p",
        "asa-client-prof",
      ],
      { cwd: REPO_ROOT, quiet },
    );
    await exec(
      [
        "cargo",
        "build",
        "--release",
        "--manifest-path",
        path.join(REPO_ROOT, "client-stream", "Cargo.toml"),
      ],
      { cwd: REPO_ROOT, quiet },
    );
  });

  await step("build-ase-client-payloads", async () => {
    await exec(
      [
        "cargo",
        "build",
        "--release",
        "--manifest-path",
        path.join(ASE_REPO_ROOT, "Cargo.toml"),
        "-p",
        "ark-loader",
        "-p",
        "ark-render",
      ],
      { cwd: ASE_REPO_ROOT, quiet },
    );
  });
}

/**
 * Copies ONLY `sourceExePath` into a completely EMPTY temp folder and proves standalone execution:
 * `--version`, `status --json`, ASA + ASE Tiny Install + Perf coexistence, selective uninstall,
 * and full uninstall with zero leftovers against an isolated temp Steam tree.
 */
export async function proveStandaloneBinary(
  sourceExePath: string,
  opts?: { expectedVersion?: string | null },
): Promise<void> {
  if (!existsSync(sourceExePath)) {
    throw new Failure(`Standalone binary not found at ${sourceExePath}`, 1);
  }
  const tmp = mkdtempSync(path.join(tmpdir(), "openark-standalone-prove-"));
  try {
    const emptyAppDir = path.join(tmp, "empty-app");
    mkdirSync(emptyAppDir, { recursive: true });
    const exeName = path.basename(sourceExePath);
    const exePath = path.join(emptyAppDir, exeName);
    copyFileSync(sourceExePath, exePath);

    // Verify version command works from empty folder
    const verRes = await exec([exePath, "--version"], { cwd: emptyAppDir, quiet: true });
    await verify(
      `standalone ${exeName} --version reports OpenARK version (${verRes.out.trim()})`,
      () =>
        verRes.out.trim().startsWith("OpenARK ") &&
        (!opts?.expectedVersion || verRes.out.trim() === `OpenARK ${opts.expectedVersion}`),
    );

    const steamRoot = path.join(tmp, "Steam");
    const asaDir = path.join(steamRoot, "steamapps", "common", "ARK Survival Ascended");
    const aseDir = path.join(steamRoot, "steamapps", "common", "ARK");
    const asaStreamDir = path.join(steamRoot, "steamapps", "common", "ARK Survival Ascended (Stream)");
    const aseStreamDir = path.join(steamRoot, "steamapps", "common", "ARK (Stream)");

    // Populate realistic minimal core + virtualized .ucas/.pak + excluded bloat in isolated temp Steam trees
    mkdirSync(path.join(asaDir, "ShooterGame", "Binaries", "Win64", "RedpointEOS"), { recursive: true });
    mkdirSync(path.join(asaDir, "ShooterGame", "Binaries", "Win64", "BattlEye"), { recursive: true });
    mkdirSync(path.join(asaDir, "ShooterGame", "Config"), { recursive: true });
    mkdirSync(path.join(asaDir, "ShooterGame", "Content", "Paks"), { recursive: true });
    mkdirSync(path.join(asaDir, "ShooterGame", "Saved", "Cache", "Movies"), { recursive: true });
    mkdirSync(path.join(asaDir, "Engine", "Plugins", "Runtime", "Nvidia", "DLSS"), { recursive: true });
    mkdirSync(path.join(asaDir, "Engine", "Binaries", "Win64"), { recursive: true });
    writeFileSync(path.join(asaDir, "ShooterGame", "Binaries", "Win64", "ArkAscended.exe"), "DUMMY-ASA");
    writeFileSync(
      path.join(asaDir, "ShooterGame", "Binaries", "Win64", "RedpointEOS", "EOSSDK-Win64-Shipping.dll"),
      "DUMMY-EOS-DLL",
    );
    writeFileSync(
      path.join(asaDir, "ShooterGame", "Binaries", "Win64", "BattlEye", "BEService_x64.exe"),
      "DUMMY-BE-EXCLUDED",
    );
    writeFileSync(
      path.join(asaDir, "Engine", "Plugins", "Runtime", "Nvidia", "DLSS", "nvngx_dlss.dll"),
      "DUMMY-DLSS-DLL",
    );
    writeFileSync(
      path.join(asaDir, "Engine", "Binaries", "Win64", "CrashReportClient.exe"),
      "DUMMY-CRASH-EXCLUDED",
    );
    writeFileSync(path.join(asaDir, "ShooterGame", "Config", "DefaultEngine.ini"), "[Core.System]\n");
    writeFileSync(path.join(asaDir, "Manifest_UFSFiles_Win64.txt"), "DUMMY-MANIFEST-EXCLUDED");
    writeFileSync(
      path.join(asaDir, "ShooterGame", "Saved", "Cache", "Movies", "ModSpot99.bk2"),
      "DUMMY-MOVIE-EXCLUDED",
    );
    const asaPaks = path.join(asaDir, "ShooterGame", "Content", "Paks");
    writeFileSync(path.join(asaPaks, "global.ucas"), "DUMMY-GLOBAL-UCAS");
    writeFileSync(path.join(asaPaks, "global.utoc"), "DUMMY-GLOBAL-UTOC");
    writeFileSync(path.join(asaPaks, "pakchunk0-Windows.utoc"), "DUMMY-PAK0-UTOC");
    writeFileSync(path.join(asaPaks, "pakchunk99-Windows.utoc"), "DUMMY-PAK99-UTOC");
    const sidecarBin = Buffer.from("DUMMY-PAK0-HEADER-BLOCK");
    const sidecarSha = createHash("sha256").update(sidecarBin).digest("hex");
    writeFileSync(path.join(asaPaks, "pakchunk0-Windows.header-blocks.bin"), sidecarBin);
    writeFileSync(
      path.join(asaPaks, "pakchunk0-Windows.header-blocks.json"),
      JSON.stringify({
        version: 1,
        container: "pakchunk0-Windows",
        entries: [{ blockIdx: 0, offset: 0, compressedSize: sidecarBin.length, binOffset: 0, sha256: sidecarSha }],
      }),
    );
    writeFileSync(path.join(asaPaks, "pakchunk0-Windows.ucas"), "DUMMY-PAK0-UCAS-23GB");
    writeFileSync(path.join(asaPaks, "pakchunk99-Windows.ucas"), "DUMMY-PAK99-UCAS-55GB");
    writeFileSync(path.join(asaPaks, "pakchunk0-Windows.pak"), "DUMMY-PAK0-1509MB");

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
    ].join("\n");
    writeFileSync(vdfPath, origVdf);

    const runJson = async (args: string[]) => {
      const fullArgs = [
        exePath,
        ...args,
        "--steam-root",
        steamRoot,
        "--simulate-steam-stopped",
        "--json",
      ];
      const res = await exec(fullArgs, { cwd: emptyAppDir, quiet: true });
      return JSON.parse(res.out) as Record<string, unknown>;
    };

    const asaStatus = await runJson(["status", "--game", "asa"]);
    const aseStatus = await runJson(["status", "--game", "ase"]);
    const asaPayloads = asaStatus.payloads as Record<string, unknown>;
    const asePayloads = aseStatus.payloads as Record<string, unknown>;

    await verify(
      "standalone OpenARK in empty folder reports embedded ASA + ASE payloads ready",
      () =>
        asaPayloads?.embedded === true &&
        asaPayloads?.perf_ready === true &&
        asaPayloads?.stream_ready === true &&
        asePayloads?.embedded === true &&
        asePayloads?.perf_ready === true &&
        asePayloads?.stream_ready === true,
    );

    // ASA E2E: Stream -> Perf coexistence -> Stream remove -> Perf remove (zero leftovers)
    {
      const asaBefore = JSON.stringify(snapshotTree(asaDir));
      const s1 = await runJson(["install", "--game", "asa", "--stream"]);
      const s1Readiness = s1.stream_readiness as Record<string, unknown> | undefined;
      const asaStreamWin64 = path.join(asaStreamDir, "ShooterGame", "Binaries", "Win64");
      const asaStreamPaks = path.join(asaStreamDir, "ShooterGame", "Content", "Paks");
      await verify("ASA Tiny Install hydrates runnable core from embedded payloads (no .pak/.ucas leakage)", () =>
        s1.perf_installed === false &&
        s1.stream_installed === true &&
        s1Readiness?.runnable_ready === true &&
        s1Readiness?.core_hydrated === true &&
        existsSync(path.join(asaStreamDir, "Launch ARK (Stream).cmd")) &&
        existsSync(path.join(asaStreamDir, ".ark-patcher-stream.json")) &&
        existsSync(path.join(asaStreamWin64, "ArkAscended.exe")) &&
        existsSync(path.join(asaStreamWin64, "VERSION.dll")) &&
        existsSync(path.join(asaStreamWin64, "asa-client-stream.exe")) &&
        existsSync(path.join(asaStreamWin64, "ark-stream.json")) &&
        existsSync(path.join(asaStreamWin64, "ark-stream-manifest.json")) &&
        existsSync(path.join(asaStreamPaks, "global.ucas")) &&
        existsSync(path.join(asaStreamPaks, "pakchunk0-Windows.utoc")) &&
        !existsSync(path.join(asaStreamPaks, "pakchunk0-Windows.ucas")) &&
        !existsSync(path.join(asaStreamPaks, "pakchunk99-Windows.ucas")) &&
        !existsSync(path.join(asaStreamPaks, "pakchunk0-Windows.pak")) &&
        !existsSync(path.join(asaStreamWin64, "BattlEye")),
      );
      await verify(
        "ASA full Steam install byte-for-byte UNTOUCHED by Tiny Install",
        () => JSON.stringify(snapshotTree(asaDir)) === asaBefore && readFileSync(vdfPath, "utf8") === origVdf,
      );

      const r2 = await runJson(["install", "--game", "asa", "--perf"]);
      await verify("ASA perf+stream coexistence", () =>
        r2.perf_installed === true &&
        r2.stream_installed === true &&
        existsSync(path.join(asaDir, "ShooterGame", "Binaries", "Win64", "VERSION.dll")) &&
        existsSync(path.join(asaDir, "ShooterGame", "Binaries", "Win64", "asa_client_prof.dll")) &&
        existsSync(path.join(asaDir, "ShooterGame", "Binaries", "Win64", "ark-perf.json")),
      );

      const r3 = await runJson(["uninstall", "--game", "asa", "--stream"]);
      await verify("ASA Tiny Install remove deletes separate dir cleanly", () =>
        r3.perf_installed === true &&
        r3.stream_installed === false &&
        !existsSync(asaStreamDir),
      );

      const r4 = await runJson(["uninstall", "--game", "asa", "--perf"]);
      await verify("ASA perf uninstall restores exact original Steam tree & VDF (0 leftovers)", () =>
        r4.perf_installed === false &&
        r4.stream_installed === false &&
        JSON.stringify(snapshotTree(asaDir)) === asaBefore &&
        readFileSync(vdfPath, "utf8").includes(`"-d3d12 -ResX=1920"`),
      );
    }

    // ASE E2E: Stream -> Perf coexistence -> Perf remove -> Stream remove (zero leftovers)
    {
      const aseBefore = JSON.stringify(snapshotTree(aseDir));
      const vdfBeforeAse = readFileSync(vdfPath, "utf8");
      const aseStreamWin64 = path.join(aseStreamDir, "ShooterGame", "Binaries", "Win64");
      const aseStreamPayloadDir = path.join(aseStreamWin64, "ark-payload");

      const e1 = await runJson(["install", "--game", "ase", "--stream"]);
      const e1Readiness = e1.stream_readiness as Record<string, unknown> | undefined;
      await verify("ASE Tiny Install hydrates runnable core + Ed25519-signed payload from embedded binary", () =>
        e1.perf_installed === false &&
        e1.stream_installed === true &&
        e1Readiness?.runnable_ready === true &&
        e1Readiness?.core_hydrated === true &&
        existsSync(path.join(aseStreamDir, "Launch ARK (Stream).cmd")) &&
        existsSync(path.join(aseStreamWin64, "ShooterGame.exe")) &&
        existsSync(path.join(aseStreamWin64, "d3d11.dll")) &&
        existsSync(path.join(aseStreamWin64, "ark_symbols.bin")) &&
        existsSync(path.join(aseStreamPayloadDir, "payload-v1.dll")) &&
        existsSync(path.join(aseStreamPayloadDir, "payload-v1.manifest.json")) &&
        existsSync(path.join(aseStreamPayloadDir, "state.json")) &&
        !existsSync(path.join(aseStreamWin64, "ShooterGame.pdb")) &&
        !existsSync(path.join(aseStreamDir, "ShooterGame", "SeekFreeContent")),
      );
      await verify(
        "ASE full Steam install byte-for-byte UNTOUCHED by Tiny Install",
        () => JSON.stringify(snapshotTree(aseDir)) === aseBefore && readFileSync(vdfPath, "utf8") === vdfBeforeAse,
      );

      const e2 = await runJson(["install", "--game", "ase", "--perf"]);
      await verify("ASE perf+stream coexistence", () => e2.perf_installed === true && e2.stream_installed === true);

      const e3 = await runJson(["uninstall", "--game", "ase", "--perf"]);
      await verify("ASE perf uninstall leaves separate Tiny Install intact", () =>
        e3.perf_installed === false &&
        e3.stream_installed === true &&
        JSON.stringify(snapshotTree(aseDir)) === aseBefore,
      );

      const e4 = await runJson(["uninstall", "--game", "ase", "--stream"]);
      await verify("ASE Tiny Install remove deletes separate dir with 0 leftovers", () =>
        e4.perf_installed === false &&
        e4.stream_installed === false &&
        !existsSync(aseStreamDir) &&
        JSON.stringify(snapshotTree(aseDir)) === aseBefore &&
        readFileSync(vdfPath, "utf8").includes(`"-nomansky"`),
      );
    }

    // Confirm the empty app folder still contains ONLY OpenARK.exe (zero stray files written next to it)
    const appDirAfter = walkFilesSorted(emptyAppDir);
    await verify(
      "empty app folder still contains ONLY the single OpenARK binary after E2E",
      () => appDirAfter.length === 1 && appDirAfter[0] === exeName,
    );
  } finally {
    rmSync(tmp, { recursive: true, force: true });
  }
}

export async function runPackPatcher(opts: PackPatcherOptions): Promise<PackPatcherResult> {
  const exeName = process.platform === "win32" ? "OpenARK.exe" : "OpenARK";

  if (opts.proveOnlyExe) {
    await step("prove-standalone-openark-e2e", () =>
      proveStandaloneBinary(opts.proveOnlyExe!, { expectedVersion: opts.version }),
    );
    const bytes = statSync(opts.proveOnlyExe).size;
    return {
      outDir: path.dirname(opts.proveOnlyExe),
      dryRun: false,
      exePath: opts.proveOnlyExe,
      sha256Path: `${opts.proveOnlyExe}.sha256`,
      binaryBytes: bytes,
      binarySha256: sha256File(opts.proveOnlyExe),
      embeddedPayloads: [],
      missingOptional: [],
      complianceOk: true,
      e2eProved: true,
    };
  }

  if (opts.buildPayloads && !opts.dryRun) {
    await buildAllPayloads(opts.json);
  }

  const stageDir = mkdtempSync(path.join(tmpdir(), "openark-embed-stage-"));
  try {
    const entries = defaultPayloadEntries();
    const missingOptional: string[] = [];

    for (const e of entries) {
      if (existsSync(e.srcPath)) {
        const dst = path.join(stageDir, e.destRel);
        mkdirSync(path.dirname(dst), { recursive: true });
        copyFileSync(e.srcPath, dst);
      } else {
        missingOptional.push(`${e.label} (${e.srcPath})`);
      }
    }

    const hasSymbols = await ensureAseSymbolsBin(stageDir, ASE_REPO_ROOT, opts.json);
    if (hasSymbols) {
      for (let i = missingOptional.length - 1; i >= 0; i--) {
        if (missingOptional[i].includes("ark_symbols.bin")) missingOptional.splice(i, 1);
      }
    }

    const signedAseRels = await ensureSignedAsePayload(stageDir, ASE_REPO_ROOT, opts.json);
    const hasAseSignedPayload =
      signedAseRels.some((r) => /payload-v\d+\.dll$/i.test(r)) &&
      signedAseRels.some((r) => /payload-v\d+\.manifest\.json$/i.test(r));
    if (!hasAseSignedPayload) {
      missingOptional.push(
        "ASE Ed25519-signed ark-payload/ (missing ark_payload.dll or ARK_SIGNING_KEY_PEM / ~/.ark-render/signing-key.pem)",
      );
    }

    const stagedRels = walkFilesSorted(stageDir);
    const embeddedPayloads: PackagedFileInfo[] = stagedRels.map((relPath) => {
      const full = path.join(stageDir, relPath);
      return {
        relPath,
        bytes: statSync(full).size,
        sha256: sha256File(full),
      };
    });

    if (opts.requireAllPayloads && missingOptional.length > 0) {
      throw new Failure(
        `Missing required payloads for release build:\n  - ${missingOptional.join("\n  - ")}`,
        1,
      );
    }

    const compliance =
      stagedRels.length > 0
        ? auditZeroCopyrightedGameFiles(stageDir)
        : { ok: true, checked: 0, violations: [] };
    if (!compliance.ok) {
      throw new Failure(`Payload compliance violation: ${compliance.violations.join("; ")}`, 1);
    }

    const outExePath = path.join(opts.outDir, exeName);
    const outShaPath = path.join(opts.outDir, `${exeName}.sha256`);

    if (opts.dryRun) {
      await verify(
        `dry-run plan ready (${embeddedPayloads.length} embedded payloads, 0 forbidden game files)`,
        () => compliance.ok,
      );
      return {
        outDir: opts.outDir,
        dryRun: true,
        exePath: outExePath,
        sha256Path: outShaPath,
        binaryBytes: 0,
        binarySha256: null,
        embeddedPayloads,
        missingOptional,
        complianceOk: compliance.ok,
        e2eProved: false,
      };
    }

    await verify(
      `staged payloads contain 0 copyrighted game files (${compliance.checked} files checked)`,
      () => compliance.ok,
    );

    if (!opts.skipBuild) {
      await step("build-openark-self-contained-release", async () => {
        const buildEnv: Record<string, string> = {};
        for (const [k, v] of Object.entries(process.env)) {
          if (v !== undefined) buildEnv[k] = v;
        }
        buildEnv.CARGO_TARGET_DIR = PATCHER_TARGET_DIR;
        if (stagedRels.length > 0) buildEnv.OPENARK_EMBED_PAYLOAD_DIR = stageDir;
        if (opts.version) buildEnv.OPENARK_VERSION = opts.version;
        await exec(
          ["cargo", "build", "--release", "--manifest-path", PATCHER_MANIFEST],
          { cwd: REPO_ROOT, env: buildEnv, quiet: opts.json },
        );
      });
    }

    const builtExe = path.join(PATCHER_TARGET_DIR, "release", exeName);
    if (!existsSync(builtExe)) {
      throw new Failure(`Built binary not found at ${builtExe}`, 1);
    }

    rmSync(opts.outDir, { recursive: true, force: true });
    mkdirSync(opts.outDir, { recursive: true });
    copyFileSync(builtExe, outExePath);

    const binaryBytes = statSync(outExePath).size;
    const binarySha256 = sha256File(outExePath);
    writeFileSync(outShaPath, `${binarySha256}  ${exeName}\n`, "utf8");

    await verify(
      `${exeName} size (${(binaryBytes / (1024 * 1024)).toFixed(2)} MB) < ${(MAX_BINARY_BYTES / (1024 * 1024)).toFixed(0)} MB`,
      () => binaryBytes > 0 && binaryBytes < MAX_BINARY_BYTES,
    );

    let e2eProved = false;
    if (!opts.skipProve) {
      const allPresent =
        stagedRels.includes("asa/VERSION.dll") &&
        stagedRels.includes("asa/asa_client_prof.dll") &&
        stagedRels.includes("asa/asa-client-stream.exe") &&
        stagedRels.includes("ase/d3d11.dll") &&
        stagedRels.includes("ase/ark_symbols.bin") &&
        hasAseSignedPayload;
      if (!allPresent) {
        throw new Failure(
          `Cannot prove standalone ${exeName} in an empty folder without all ASA+ASE payloads embedded. Pass --build-payloads or --skip-prove. Missing: ${missingOptional.join(", ")}`,
          1,
        );
      }
      await step("prove-standalone-openark-e2e", () =>
        proveStandaloneBinary(outExePath, { expectedVersion: opts.version }),
      );
      e2eProved = true;
    }

    return {
      outDir: opts.outDir,
      dryRun: false,
      exePath: outExePath,
      sha256Path: outShaPath,
      binaryBytes,
      binarySha256,
      embeddedPayloads,
      missingOptional,
      complianceOk: compliance.ok,
      e2eProved,
    };
  } finally {
    rmSync(stageDir, { recursive: true, force: true });
  }
}

if (import.meta.main) {
  main("pack-patcher", async (args) => {
    const opts = parseArgs(args);
    const res = await runPackPatcher(opts);
    if (opts.json) {
      console.log(JSON.stringify(res, null, 2));
    } else {
      console.log(
        `Built self-contained ${path.basename(res.exePath)} (${(res.binaryBytes / (1024 * 1024)).toFixed(2)} MB, ${res.embeddedPayloads.length} embedded payloads) -> ${res.exePath}`,
      );
      if (res.binarySha256) {
        console.log(`  SHA-256:                    ${res.binarySha256} (${res.sha256Path})`);
      }
      console.log(`  Zero-game-files compliance: ${res.complianceOk ? "PASS" : "FAIL"}`);
      console.log(`  Empty-folder Steam E2E:     ${res.e2eProved ? "PASS" : "skipped"}`);
    }
  });
}
