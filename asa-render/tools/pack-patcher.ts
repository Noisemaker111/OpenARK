// pack-patcher.ts — Standalone bundler, release ZIP packager (`dist/ark-patcher-win64.zip`), & E2E isolated-Steam prover for `ark-patcher`.
// Bundles release `ark-patcher.exe` + real built ASA/ASE loader/payload/stream artifacts + `SHA256SUMS.txt` + plain-English `README.txt` (zero copyrighted game files).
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
  realpathSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { homedir, tmpdir } from "node:os";
import path from "node:path";
import { deflateRawSync, inflateRawSync } from "node:zlib";
import { exec, Failure, main, step, verify } from "../lib/run";

export const REPO_ROOT = path.resolve(import.meta.dir, "..");
export const ASE_REPO_ROOT = path.resolve(REPO_ROOT, "..", "ark-render");
export const PATCHER_MANIFEST = path.join(REPO_ROOT, "crates", "ark-patcher", "Cargo.toml");
export const PATCHER_TARGET_DIR = path.join(REPO_ROOT, "crates", "ark-patcher", "target");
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
 * `ark_renderer_host.dll` is NO LONGER forbidden: it is the first-class ASA Performance
 * payload for the clean-sheet Rust Vulkan renderer (`--cutover`), staged reversibly and
 * never into Tiny Install. The set stays empty by default so the mechanism remains auditable.
 */
export const FORBIDDEN_LEGACY_FILENAMES: ReadonlySet<string> = new Set([]);

/** ASA renderer-host DLL bundled for ASA Performance (`--cutover`); never staged into Tiny Install. */
export const RENDERER_HOST_DLL_NAME = "ark_renderer_host.dll";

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
      label: "ASA Rust Vulkan renderer host (ark_renderer_host.dll)",
      srcPath: firstExistingPath([
        path.join(repoRoot, "target", "release", "ark_renderer_host.dll"),
        path.join(repoRoot, "target", "x86_64-pc-windows-msvc", "release", "ark_renderer_host.dll"),
        path.join(repoRoot, "crates", "ark-renderer-host", "target", "release", "ark_renderer_host.dll"),
        path.join(
          repoRoot,
          "crates",
          "ark-renderer-host",
          "target",
          "x86_64-pc-windows-msvc",
          "release",
          "ark_renderer_host.dll",
        ),
      ]),
      destRel: "payloads/asa/ark_renderer_host.dll",
      required: false,
    },
    {
      label: "ASA Vulkan 1.3 real-shader pipeline (ark_vk_pipeline.dll)",
      srcPath: firstExistingPath([
        path.join(repoRoot, "crates", "ark-vk-pipeline", "target", "x86_64-pc-windows-msvc", "release", "ark_vk_pipeline.dll"),
        path.join(repoRoot, "crates", "ark-vk-pipeline", "target", "release", "ark_vk_pipeline.dll"),
        path.join(repoRoot, "target", "x86_64-pc-windows-msvc", "release", "ark_vk_pipeline.dll"),
        path.join(repoRoot, "target", "release", "ark_vk_pipeline.dll"),
      ]),
      destRel: "payloads/asa/ark_vk_pipeline.dll",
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
      label: "ASE Vulkan 1.3 real-shader pipeline (ark_vk_pipeline.dll)",
      srcPath: firstExistingPath([
        path.join(repoRoot, "crates", "ark-vk-pipeline", "target", "x86_64-pc-windows-msvc", "release", "ark_vk_pipeline.dll"),
        path.join(repoRoot, "crates", "ark-vk-pipeline", "target", "release", "ark_vk_pipeline.dll"),
        path.join(aseRepoRoot, "target", "vps", "ark_vk_pipeline.dll"),
        path.join(aseRepoRoot, "target", "x86_64-pc-windows-msvc", "release", "ark_vk_pipeline.dll"),
        path.join(aseRepoRoot, "target", "release", "ark_vk_pipeline.dll"),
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

function walkFilesSorted(root: string, dir: string = root, visited: Set<string> = new Set()): string[] {
  if (!existsSync(dir)) return [];
  // Follow symlinks (a linked `.pak` must be audited by its link name, not
  // skipped) while refusing to recurse through a directory cycle.
  try {
    const real = realpathSync(dir);
    if (visited.has(real)) return [];
    visited.add(real);
  } catch { /* dangling/unreadable dir: fall through to readdir failure below */ }
  const out: string[] = [];
  for (const ent of readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, ent.name);
    let isDir = ent.isDirectory();
    let isFile = ent.isFile();
    if (ent.isSymbolicLink()) {
      try {
        const st = statSync(full);
        isDir = st.isDirectory();
        isFile = st.isFile();
      } catch {
        continue; // dangling link: no file content to package or audit
      }
    }
    if (isDir) {
      out.push(...walkFilesSorted(root, full, visited));
    } else if (isFile) {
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

// IEEE 802.3 CRC-32 lookup table for deterministic standard ZIP archives.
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

function crc32(buf: Uint8Array): number {
  let c = 0xffffffff;
  for (let i = 0; i < buf.length; i++) {
    c = CRC32_TABLE[(c ^ buf[i]) & 0xff] ^ (c >>> 8);
  }
  return (c ^ 0xffffffff) >>> 0;
}

/** Write a deterministic standard Deflate ZIP archive of all files inside `sourceDir` (forward-slash paths). */
export function writeReleaseZip(sourceDir: string, zipOutPath: string): {
  bytes: number;
  entries: string[];
} {
  const rels = walkFilesSorted(sourceDir);
  if (rels.length === 0) {
    throw new Failure(`Cannot create empty ZIP from ${sourceDir}`, 1);
  }

  const localParts: Buffer[] = [];
  const centralParts: Buffer[] = [];
  let offset = 0;

  // Deterministic DOS timestamp (2026-01-01 00:00:00) for reproducible release builds.
  const dosTime = 0;
  const dosDate = ((2026 - 1980) << 9) | (1 << 5) | 1;

  for (const rel of rels) {
    const raw = readFileSync(path.join(sourceDir, rel));
    const nameBuf = Buffer.from(rel.replace(/\\/g, "/"), "utf8");
    const checksum = crc32(raw);
    const deflated = deflateRawSync(raw, { level: 9 });
    const useDeflate = deflated.length < raw.length;
    const method = useDeflate ? 8 : 0;
    const payload = useDeflate ? deflated : raw;

    const localHdr = Buffer.alloc(30);
    localHdr.writeUInt32LE(0x04034b50, 0); // local file header signature
    localHdr.writeUInt16LE(20, 4); // version needed to extract (2.0)
    localHdr.writeUInt16LE(0x0800, 6); // UTF-8 filename flag
    localHdr.writeUInt16LE(method, 8);
    localHdr.writeUInt16LE(dosTime, 10);
    localHdr.writeUInt16LE(dosDate, 12);
    localHdr.writeUInt32LE(checksum, 14);
    localHdr.writeUInt32LE(payload.length, 18);
    localHdr.writeUInt32LE(raw.length, 22);
    localHdr.writeUInt16LE(nameBuf.length, 26);
    localHdr.writeUInt16LE(0, 28); // extra field length

    localParts.push(localHdr, nameBuf, payload);

    const centralHdr = Buffer.alloc(46);
    centralHdr.writeUInt32LE(0x02014b50, 0); // central file header signature
    centralHdr.writeUInt16LE(20, 4); // version made by
    centralHdr.writeUInt16LE(20, 6); // version needed
    centralHdr.writeUInt16LE(0x0800, 8); // UTF-8 filename flag
    centralHdr.writeUInt16LE(method, 10);
    centralHdr.writeUInt16LE(dosTime, 12);
    centralHdr.writeUInt16LE(dosDate, 14);
    centralHdr.writeUInt32LE(checksum, 16);
    centralHdr.writeUInt32LE(payload.length, 20);
    centralHdr.writeUInt32LE(raw.length, 24);
    centralHdr.writeUInt16LE(nameBuf.length, 28);
    centralHdr.writeUInt16LE(0, 30); // extra len
    centralHdr.writeUInt16LE(0, 32); // comment len
    centralHdr.writeUInt16LE(0, 34); // disk start
    centralHdr.writeUInt16LE(0, 36); // internal attrs
    centralHdr.writeUInt32LE(0, 38); // external attrs
    centralHdr.writeUInt32LE(offset, 42);

    centralParts.push(centralHdr, nameBuf);
    offset += localHdr.length + nameBuf.length + payload.length;
  }

  const centralDirBuf = Buffer.concat(centralParts);
  const eocd = Buffer.alloc(22);
  eocd.writeUInt32LE(0x06054b50, 0); // end of central dir signature
  eocd.writeUInt16LE(0, 4);
  eocd.writeUInt16LE(0, 6);
  eocd.writeUInt16LE(rels.length, 8);
  eocd.writeUInt16LE(rels.length, 10);
  eocd.writeUInt32LE(centralDirBuf.length, 12);
  eocd.writeUInt32LE(offset, 16);
  eocd.writeUInt16LE(0, 20);

  mkdirSync(path.dirname(zipOutPath), { recursive: true });
  const zipBuf = Buffer.concat([...localParts, centralDirBuf, eocd]);
  writeFileSync(zipOutPath, zipBuf);
  return { bytes: zipBuf.length, entries: rels };
}

/** Pure-TS standard ZIP extractor (reads EOCD -> Central Directory -> Local File Headers + CRC-32 check). */
function extractZipPortable(zipOutPath: string, destDir: string): void {
  const buf = readFileSync(zipOutPath);
  // Locate End of Central Directory (0x06054b50)
  let eocdOff = -1;
  for (let i = buf.length - 22; i >= Math.max(0, buf.length - 65557); i--) {
    if (buf.readUInt32LE(i) === 0x06054b50) {
      eocdOff = i;
      break;
    }
  }
  if (eocdOff < 0) throw new Failure(`Invalid ZIP (missing EOCD): ${zipOutPath}`, 1);

  const entryCount = buf.readUInt16LE(eocdOff + 10);
  let cdOff = buf.readUInt32LE(eocdOff + 16);

  for (let i = 0; i < entryCount; i++) {
    if (buf.readUInt32LE(cdOff) !== 0x02014b50) {
      throw new Failure(`Invalid ZIP central directory header at ${cdOff}`, 1);
    }
    const method = buf.readUInt16LE(cdOff + 10);
    const expectedCrc = buf.readUInt32LE(cdOff + 16);
    const compSize = buf.readUInt32LE(cdOff + 20);
    const uncompSize = buf.readUInt32LE(cdOff + 24);
    const nameLen = buf.readUInt16LE(cdOff + 28);
    const extraLen = buf.readUInt16LE(cdOff + 30);
    const commentLen = buf.readUInt16LE(cdOff + 32);
    const localOff = buf.readUInt32LE(cdOff + 42);
    const relName = buf.subarray(cdOff + 46, cdOff + 46 + nameLen).toString("utf8");
    cdOff += 46 + nameLen + extraLen + commentLen;

    if (buf.readUInt32LE(localOff) !== 0x04034b50) {
      throw new Failure(`Invalid ZIP local header for ${relName}`, 1);
    }
    const lNameLen = buf.readUInt16LE(localOff + 26);
    const lExtraLen = buf.readUInt16LE(localOff + 28);
    const dataStart = localOff + 30 + lNameLen + lExtraLen;
    const compData = buf.subarray(dataStart, dataStart + compSize);
    const rawData =
      method === 0
        ? compData
        : method === 8
          ? inflateRawSync(compData)
          : (() => {
              throw new Failure(`Unsupported ZIP compression method ${method} for ${relName}`, 1);
            })();
    if (rawData.length !== uncompSize || crc32(rawData) !== expectedCrc) {
      throw new Failure(`ZIP CRC/size mismatch for ${relName}`, 1);
    }
    const outPath = path.join(destDir, relName);
    mkdirSync(path.dirname(outPath), { recursive: true });
    writeFileSync(outPath, rawData);
  }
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
    "ARK Patcher — Companion Patcher for ASA & ASE",
    "==============================================",
    "",
    "How to use:",
    "1. Extract this entire ZIP folder somewhere convenient.",
    "2. Double-click ark-patcher.exe (no runtime or installer needed).",
    "3. Pick ASA (ARK: Survival Ascended) or ASE (ARK: Survival Evolved).",
    "4. Choose either or both:",
    "   - Performance & Bug Fixes: patches your existing Steam install cleanly",
    "     (restart Steam once if it was open, then launch ARK normally from Steam).",
    "     The new Vulkan graphics path ships alongside but stays OFF by default",
    "     (safe mode). Advanced ASA opt-in: install --game asa --perf --cutover",
    "     (alias --real-shader-cutover; records renderer=ark-vk-renderer,",
    "     renderer_host_dll=ark_renderer_host.dll, cutover=true in ark-perf.json).",
    "   - Tiny Install (Streaming): hydrates ONLY the minimal runnable core",
    "     (~0.64 GB ASA / ~0.37 GB ASE) into its own separate folder",
    "     (ARK Survival Ascended (Stream) or ARK (Stream)) — never modifies,",
    "     shrinks, or deletes your existing Steam game files. Safe to uninstall",
    "     your full Steam copy after joining a streamed server.",
    "5. Click Remove anytime to revert cleanly (Tiny Install removes only its",
    "   managed separate folder and never touches your full Steam install or saves).",
    "",
    "CLI mode (same engine):",
    "  ark-patcher.exe status --game asa",
    "  ark-patcher.exe install --game asa --perf",
    "  ark-patcher.exe install --game asa --stream [--stream-dir <folder>]",
    "  ark-patcher.exe uninstall --game asa --all",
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
  hasAsaPayloads: boolean,
  hasAsePayloads: boolean,
  hasAseSignedPayload: boolean,
  hasRendererHost: boolean = false,
): Promise<void> {
  const exePath = path.join(outDir, process.platform === "win32" ? "ark-patcher.exe" : "ark-patcher");
  const tmp = mkdtempSync(path.join(tmpdir(), "ark-patcher-pack-prove-"));
  try {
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
    // compiled `ark-patcher` binary ALWAYS proves full ASA + ASE hydration, readiness, & uninstall.
    let asaPayloadOverride: string | undefined;
    let proveRendererHost = hasRendererHost;
    if (!hasAsaPayloads) {
      const off = path.join(tmp, "offline-payloads");
      mkdirSync(path.join(off, "asa"), { recursive: true });
      writeFileSync(path.join(off, "asa", "VERSION.dll"), "OFFLINE-TEST-ASA-LOADER");
      writeFileSync(path.join(off, "asa", "asa_client_prof.dll"), "OFFLINE-TEST-ASA-PROF");
      writeFileSync(path.join(off, "asa", "ark_vk_pipeline.dll"), "OFFLINE-TEST-ASA-VK-PIPELINE");
      writeFileSync(path.join(off, "asa", RENDERER_HOST_DLL_NAME), "OFFLINE-TEST-ASA-RENDERER-HOST");
      writeFileSync(path.join(off, "asa", "asa-client-stream.exe"), "OFFLINE-TEST-ASA-STREAM");
      asaPayloadOverride = off;
      proveRendererHost = true;
    }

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
      const asaBefore = JSON.stringify(snapshotTree(asaDir));

      // 1. Install Tiny Install (Stream) -> hydrates minimal core into separate folder ONLY; existing full ASA Steam copy + VDF byte-for-byte UNTOUCHED!
      const s1 = await runJson(["install", "--game", "asa", "--stream"], asaPayloadOverride);
      const s1Readiness = s1.stream_readiness as Record<string, unknown> | undefined;
      const asaStreamWin64 = path.join(asaStreamDir, "ShooterGame", "Binaries", "Win64");
      const asaStreamPaks = path.join(asaStreamDir, "ShooterGame", "Content", "Paks");
      await verify("ASA Tiny Install hydrates runnable core into separate folder (no .pak/.ucas leakage)", () =>
        s1.perf_installed === false &&
        s1.stream_installed === true &&
        s1Readiness?.runnable_ready === true &&
        s1Readiness?.core_hydrated === true &&
        existsSync(path.join(asaStreamDir, "Launch ARK (Stream).cmd")) &&
        existsSync(path.join(asaStreamDir, ".ark-patcher-stream.json")) &&
        existsSync(path.join(asaStreamWin64, "ArkAscended.exe")) &&
        existsSync(path.join(asaStreamWin64, "VERSION.dll")) &&
        !existsSync(path.join(asaStreamWin64, "asa_client_prof.dll")) &&
        !existsSync(path.join(asaStreamWin64, "ark_vk_pipeline.dll")) &&
        !existsSync(path.join(asaStreamWin64, "ark_renderer_host.dll")) &&
        existsSync(path.join(asaStreamWin64, "asa-client-stream.exe")) &&
        existsSync(path.join(asaStreamWin64, "ark-stream.json")) &&
        existsSync(path.join(asaStreamWin64, "ark-stream-manifest.json")) &&
        existsSync(path.join(asaStreamPaks, "global.ucas")) &&
        existsSync(path.join(asaStreamPaks, "pakchunk0-Windows.utoc")) &&
        existsSync(path.join(asaStreamPaks, "pakchunk0-Windows.header-blocks.json")) &&
        !existsSync(path.join(asaStreamPaks, "pakchunk0-Windows.ucas")) &&
        !existsSync(path.join(asaStreamPaks, "pakchunk99-Windows.ucas")) &&
        !existsSync(path.join(asaStreamPaks, "pakchunk0-Windows.pak")) &&
        !existsSync(path.join(asaStreamDir, "Manifest_UFSFiles_Win64.txt")) &&
        !existsSync(path.join(asaStreamWin64, "BattlEye")),
      );
      await verify(
        "ASA full Steam install byte-for-byte UNTOUCHED by Tiny Install",
        () => JSON.stringify(snapshotTree(asaDir)) === asaBefore && readFileSync(vdfPath, "utf8") === origVdf,
      );

      // 2. Install Performance & Bug Fixes on existing Steam install -> coexists cleanly with Tiny Install
      const r2 = await runJson(["install", "--game", "asa", "--perf"], asaPayloadOverride);
      await verify("ASA perf+stream coexistence", () => r2.perf_installed === true && r2.stream_installed === true);
      await verify(
        "ASA perf files live in Steam Win64 without streaming flags",
        () =>
          existsSync(path.join(asaDir, "ShooterGame", "Binaries", "Win64", "asa_client_prof.dll")) &&
          existsSync(path.join(asaDir, "ShooterGame", "Binaries", "Win64", "ark_vk_pipeline.dll")) &&
          (!proveRendererHost ||
            existsSync(path.join(asaDir, "ShooterGame", "Binaries", "Win64", "ark_renderer_host.dll"))) &&
          !existsSync(path.join(asaDir, "ShooterGame", "Binaries", "Win64", "asa-client-stream.exe")),
      );

      // 2b. ASA Perf --cutover -> renderer host staged + ark-perf.json records the Rust renderer cutover.
      if (proveRendererHost) {
        const rCut = await runJson(
          ["install", "--game", "asa", "--perf", "--cutover"],
          asaPayloadOverride,
        );
        const perfCfg = JSON.parse(
          readFileSync(path.join(asaDir, "ShooterGame", "Binaries", "Win64", "ark-perf.json"), "utf8"),
        ) as Record<string, unknown>;
        await verify(
          "ASA perf --cutover stages ark_renderer_host.dll and records ark-vk-renderer cutover in ark-perf.json",
          () =>
            rCut.perf_installed === true &&
            (rCut.cutover === true || rCut.real_shader_cutover === true) &&
            existsSync(path.join(asaDir, "ShooterGame", "Binaries", "Win64", "ark_renderer_host.dll")) &&
            perfCfg.renderer === "ark-vk-renderer" &&
            perfCfg.renderer_host_dll === "ark_renderer_host.dll" &&
            perfCfg.cutover === true &&
            !existsSync(path.join(asaStreamWin64, "ark_renderer_host.dll")),
        );
      }

      // 3. Remove Tiny Install -> deletes ONLY separate stream folder (0 leftovers); Perf + full Steam untouched!
      const r3 = await runJson(["uninstall", "--game", "asa", "--stream"], asaPayloadOverride);
      await verify("ASA Tiny Install remove deletes separate dir cleanly", () =>
        r3.perf_installed === true &&
        r3.stream_installed === false &&
        !existsSync(asaStreamDir) &&
        existsSync(path.join(asaDir, "ShooterGame", "Binaries", "Win64", "asa_client_prof.dll")) &&
        (!proveRendererHost ||
          existsSync(path.join(asaDir, "ShooterGame", "Binaries", "Win64", "ark_renderer_host.dll"))),
      );

      // 4. Remove Perf -> full Steam install matches exact original snapshot & VDF restored!
      const r4 = await runJson(["uninstall", "--game", "asa", "--perf"], asaPayloadOverride);
      await verify("ASA perf uninstall restores exact original Steam tree & VDF", () =>
        r4.perf_installed === false &&
        r4.stream_installed === false &&
        JSON.stringify(snapshotTree(asaDir)) === asaBefore &&
        readFileSync(vdfPath, "utf8").includes(`"-d3d12 -ResX=1920"`),
      );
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
    const hasAsa =
      existsSync(path.join(opts.outDir, "payloads", "asa", "VERSION.dll")) &&
      existsSync(path.join(opts.outDir, "payloads", "asa", "asa_client_prof.dll")) &&
      existsSync(path.join(opts.outDir, "payloads", "asa", "asa-client-stream.exe"));
    const hasAse =
      existsSync(path.join(opts.outDir, "payloads", "ase", "d3d11.dll")) &&
      existsSync(path.join(opts.outDir, "payloads", "ase", "ark_symbols.bin"));
    const hasRendererHost = existsSync(
      path.join(opts.outDir, "payloads", "asa", "ark_renderer_host.dll"),
    );
    await step("prove-packaged-ark-patcher-e2e", () =>
      provePackagedBinary(opts.outDir, hasAsa, hasAse, hasAseSignedPayload, hasRendererHost),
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
