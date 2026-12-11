// e2e-steam-clean.ts — Clean separate-dir Steam E2E proof for BOTH ASA & ASE using REAL compiled PE64 binaries.
// Builds an isolated mock Steam tree under %TEMP%\opencode\openark-steam-e2e-<id> (never Jon's real Steam),
// snapshots SHA-256 of every original file, then drives the real ark-patcher.exe through:
//   1. Tiny Install (<Game> (Stream)) — separate dir only, original Steam tree + localconfig.vdf untouched
//   2. Performance install — ASA with --real-shader-cutover (real ark_vk_pipeline.dll), ASE normal perf
//      (ASE --real-shader-cutover must fail closed: ASA-only today)
//   3. Selective uninstall (perf, stream still intact) then stream uninstall — 0 leftovers, byte-identical restore
// Every staged payload binary is verified REAL PE64 (MZ + PE\0\0 + machine 0x8664 + PE32+ magic + exports)
// with SHA-256 equality to the compiled artifact on disk. Zero synthetic payload fallback.
//
// Usage:
//   bun tools/e2e-steam-clean.ts [--keep] [--json] [--receipt <path>] [--temp-root <path>]
// Requires previously built real binaries (see resolveBinaryCandidates for exact paths + build commands).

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
import { FORBIDDEN_LEGACY_FILENAMES } from "./pack-patcher.ts";

export const REPO_ROOT = path.resolve(import.meta.dir, "..");
export const ASE_REPO_ROOT = path.resolve(REPO_ROOT, "..", "ark-render");

export interface CleanSteamOptions {
  keep: boolean;
  json: boolean;
  receiptPath: string | null;
  tempRoot: string | null;
}

export function parseArgs(argv: string[], repoRoot: string = REPO_ROOT): CleanSteamOptions {
  let keep = false;
  let json = false;
  let receiptPath: string | null = null;
  let tempRoot: string | null = null;
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === "--keep") keep = true;
    else if (a === "--json") json = true;
    else if (a === "--receipt") {
      const next = argv[++i];
      if (!next) throw new Failure("--receipt requires a file path", 2);
      receiptPath = path.isAbsolute(next) ? next : path.resolve(repoRoot, next);
    } else if (a === "--temp-root") {
      const next = argv[++i];
      if (!next) throw new Failure("--temp-root requires a directory path", 2);
      tempRoot = path.isAbsolute(next) ? next : path.resolve(repoRoot, next);
    } else if (a === "-h" || a === "--help") {
      console.log(
        "Usage: bun tools/e2e-steam-clean.ts [--keep] [--json] [--receipt <path>] [--temp-root <path>]",
      );
      process.exit(0);
    } else {
      throw new Failure(`Unknown argument: ${a}`, 2);
    }
  }
  return { keep, json, receiptPath, tempRoot };
}

// ---------------------------------------------------------------------------
// PE64 inspection (pure — unit tested against synthetic + real binaries)
// ---------------------------------------------------------------------------

export interface Pe64Info {
  isPe64: boolean;
  machine: string;
  exports: string[];
  problems: string[];
}

/** Parse a Windows PE image: DOS MZ, PE\0\0 signature, COFF machine, PE32+ optional magic, export names. */
export function inspectPe64(bytes: Uint8Array): Pe64Info {
  const problems: string[] = [];
  const fail = (p: string): Pe64Info => {
    problems.push(p);
    return { isPe64: false, machine: "", exports: [], problems };
  };
  if (bytes.length < 64) return fail(`too small (${bytes.length} B)`);
  if (bytes[0] !== 0x4d || bytes[1] !== 0x5a) return fail("missing MZ DOS header");
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const peOff = view.getUint32(0x3c, true);
  if (peOff + 24 > bytes.length) return fail(`PE header offset ${peOff} out of range`);
  if (!(bytes[peOff] === 0x50 && bytes[peOff + 1] === 0x45 && bytes[peOff + 2] === 0 && bytes[peOff + 3] === 0)) {
    return fail("missing PE\\0\\0 signature");
  }
  const machine = view.getUint16(peOff + 4, true);
  const machineHex = machine.toString(16).padStart(4, "0");
  if (machine !== 0x8664) problems.push(`machine 0x${machineHex} is not x86_64 (0x8664)`);
  const optSize = view.getUint16(peOff + 20, true);
  const magic = view.getUint16(peOff + 24, true);
  if (magic !== 0x20b) problems.push(`optional-header magic 0x${magic.toString(16)} is not PE32+ (0x20b)`);
  const exports: string[] = [];
  const numSections = view.getUint16(peOff + 6, true);
  const secOff = peOff + 24 + optSize;
  const sections: Array<[number, number, number]> = [];
  for (let i = 0; i < numSections; i++) {
    const o = secOff + i * 40;
    if (o + 40 > bytes.length) break;
    sections.push([
      view.getUint32(o + 12, true),
      Math.max(view.getUint32(o + 8, true), view.getUint32(o + 16, true)),
      view.getUint32(o + 20, true),
    ]);
  }
  const rvaToOff = (rva: number): number => {
    for (const [va, sz, raw] of sections) if (rva >= va && rva < va + sz) return raw + (rva - va);
    return -1;
  };
  if (magic === 0x20b && optSize >= 112) {
    const expRva = view.getUint32(peOff + 24 + 112, true); // PE32+ DataDirectory[0]
    if (expRva !== 0) {
      const eo = rvaToOff(expRva);
      if (eo < 0) {
        problems.push("export directory RVA not mapped by any section");
      } else {
        const count = view.getUint32(eo + 24, true);
        const namesOff = rvaToOff(view.getUint32(eo + 32, true));
        if (namesOff >= 0) {
          for (let i = 0; i < count; i++) {
            const so = rvaToOff(view.getUint32(namesOff + i * 4, true));
            if (so < 0) continue;
            let e = so;
            while (e < bytes.length && bytes[e] !== 0) e++;
            exports.push(new TextDecoder().decode(bytes.subarray(so, e)));
          }
        } else {
          problems.push("export name table RVA not mapped by any section");
        }
      }
    }
  }
  return { isPe64: problems.length === 0, machine: machineHex, exports, problems };
}

export interface BinaryProof {
  label: string;
  path: string;
  bytes: number;
  sha256: string;
  machine: string;
  isPe64: boolean;
  exportCount: number;
  requiredExportsPresent: boolean;
  problems: string[];
}

export function sha256File(filePath: string): string {
  return createHash("sha256").update(readFileSync(filePath)).digest("hex");
}

export function proveBinaryFile(
  label: string,
  filePath: string,
  requiredExports: string[] = [],
): BinaryProof {
  const bytes = readFileSync(filePath);
  const info = inspectPe64(bytes);
  const problems = [...info.problems];
  for (const name of requiredExports) {
    if (!info.exports.includes(name)) problems.push(`missing required export '${name}'`);
  }
  return {
    label,
    path: filePath,
    bytes: bytes.length,
    sha256: createHash("sha256").update(bytes).digest("hex"),
    machine: info.machine,
    isPe64: problems.length === 0,
    exportCount: info.exports.length,
    requiredExportsPresent: requiredExports.every((n) => info.exports.includes(n)),
    problems,
  };
}

// ---------------------------------------------------------------------------
// Tree snapshots / leftover scan (pure filesystem helpers)
// ---------------------------------------------------------------------------

export function walkFilesSorted(root: string, dir: string = root): string[] {
  if (!existsSync(dir)) return [];
  const out: string[] = [];
  for (const ent of readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, ent.name);
    if (ent.isDirectory()) out.push(...walkFilesSorted(root, full));
    else if (ent.isFile()) out.push(path.relative(root, full).replace(/\\/g, "/"));
  }
  out.sort();
  return out;
}

export function snapshotTree(root: string): Record<string, string> {
  const out: Record<string, string> = {};
  for (const rel of walkFilesSorted(root)) out[rel] = sha256File(path.join(root, rel));
  return out;
}

export interface SnapshotDiff {
  added: string[];
  removed: string[];
  modified: string[];
}

export function diffSnapshots(
  before: Record<string, string>,
  after: Record<string, string>,
): SnapshotDiff {
  const added = Object.keys(after).filter((k) => !(k in before)).sort();
  const removed = Object.keys(before).filter((k) => !(k in after)).sort();
  const modified = Object.keys(before).filter((k) => k in after && before[k] !== after[k]).sort();
  return { added, removed, modified };
}

export function snapshotsEqual(a: Record<string, string>, b: Record<string, string>): boolean {
  const d = diffSnapshots(a, b);
  return d.added.length === 0 && d.removed.length === 0 && d.modified.length === 0;
}

/** Filenames the patcher stages/restores — any of these left in a game dir after uninstall is a leftover. */
export const MANAGED_LEFTOVER_FILENAMES: ReadonlySet<string> = new Set([
  "version.dll",
  "asa_client_prof.dll",
  "asa-client-stream.exe",
  "ark_vk_pipeline.dll",
  "ark-perf.json",
  "ark-stream.json",
  "ark-stream-manifest.json",
  "d3d11.dll",
  "ark_payload.dll",
  "ark_symbols.bin",
  "ark-stream.exe",
  ".ark-patcher-state.json",
  ".ark-patcher-stream.json",
  "launch ark (stream).cmd",
]);

export function findOpenarkLeftovers(root: string): string[] {
  const out: string[] = [];
  for (const rel of walkFilesSorted(root)) {
    const base = path.basename(rel).toLowerCase();
    if (
      MANAGED_LEFTOVER_FILENAMES.has(base) ||
      base.endsWith(".ark-patcher.bak") ||
      rel.toLowerCase().includes("ark-payload/")
    ) {
      out.push(rel);
    }
  }
  return out;
}

/** Hard guard: the E2E Steam root must be an isolated temp tree, never a real Steam install. */
export function assertIsolatedSteamRoot(steamRoot: string): void {
  const norm = path.resolve(steamRoot).replace(/\//g, "\\").toLowerCase();
  if (norm.includes("program files")) {
    throw new Failure(`Refusing to run against a Program Files Steam root: ${steamRoot}`, 2);
  }
  if (!path.basename(norm).startsWith("openark-steam-e2e-") && !norm.includes("openark-steam-e2e-")) {
    throw new Failure(`Steam root is not an isolated openark-steam-e2e temp tree: ${steamRoot}`, 2);
  }
}

// ---------------------------------------------------------------------------
// Launcher dry-validation (parse "Launch ARK (Stream).cmd", resolve %WIN64% refs)
// ---------------------------------------------------------------------------

export interface LauncherValidation {
  refs: string[];
  missing: string[];
  optionalMissing: string[];
  hasGameExeRef: boolean;
}

/**
 * Refs a launcher may legitimately omit: ASE's standalone `ark-stream.exe` origin
 * helper is guarded by `if exist` in the .cmd and only staged when bundled
 * (see payloads.rs) — a dry launch works without it.
 */
export const OPTIONAL_LAUNCHER_REFS: ReadonlySet<string> = new Set(["ark-stream.exe"]);

/** Extract every `%WIN64%\<name>` reference from a launcher .cmd and check each exists under win64Dir. Never executes it. */
export function validateLauncherCmd(cmdText: string, win64Dir: string, gameExeName: string): LauncherValidation {
  const refs: string[] = [];
  const re = /%WIN64%\\([A-Za-z0-9_.() -]+)/gi;
  let m: RegExpExecArray | null;
  while ((m = re.exec(cmdText)) !== null) {
    const name = m[1].trim();
    if (name) refs.push(name);
  }
  const unique = [...new Set(refs)];
  const absent = unique.filter((n) => !existsSync(path.join(win64Dir, n)));
  return {
    refs: unique,
    missing: absent.filter((n) => !OPTIONAL_LAUNCHER_REFS.has(n.toLowerCase())),
    optionalMissing: absent.filter((n) => OPTIONAL_LAUNCHER_REFS.has(n.toLowerCase())),
    hasGameExeRef: unique.some((n) => n.toLowerCase() === gameExeName.toLowerCase()),
  };
}

// ---------------------------------------------------------------------------
// Real binary resolution (fail closed — no synthetic fallback)
// ---------------------------------------------------------------------------

export interface BinaryCandidate {
  label: string;
  destRel: string;
  candidates: string[];
  requiredExports: string[];
  buildHint: string;
}

export function binaryCandidates(repoRoot: string = REPO_ROOT, aseRepoRoot: string = ASE_REPO_ROOT): BinaryCandidate[] {
  const exe = process.platform === "win32" ? ".exe" : "";
  return [
    {
      label: "ark-patcher",
      destRel: "",
      candidates: [path.join(repoRoot, "crates", "ark-patcher", "target", "release", `ark-patcher${exe}`)],
      requiredExports: [],
      buildHint: "cargo build --release --manifest-path asa-render/crates/ark-patcher/Cargo.toml",
    },
    {
      label: "ASA VERSION.dll loader (asa_client_loader.dll)",
      destRel: "payloads/asa/VERSION.dll",
      candidates: [
        path.join(repoRoot, "client", "target", "release", "asa_client_loader.dll"),
        path.join(repoRoot, "client", "target", "fast", "asa_client_loader.dll"),
      ],
      requiredExports: [],
      buildHint: "cargo build --release --manifest-path asa-render/client/Cargo.toml -p asa-client-loader --lib",
    },
    {
      label: "ASA asa_client_prof.dll",
      destRel: "payloads/asa/asa_client_prof.dll",
      candidates: [
        path.join(repoRoot, "client", "target", "fast", "asa_client_prof.dll"),
        path.join(repoRoot, "client", "target", "release", "asa_client_prof.dll"),
      ],
      requiredExports: [],
      buildHint: "cargo build --profile fast --manifest-path asa-render/client/Cargo.toml -p asa-client-prof --lib",
    },
    {
      label: "ark_vk_pipeline.dll",
      destRel: "payloads/asa/ark_vk_pipeline.dll",
      candidates: [
        path.join(repoRoot, "crates", "ark-vk-pipeline", "target", "release", "ark_vk_pipeline.dll"),
        path.join(repoRoot, "crates", "ark-vk-pipeline", "target", "x86_64-pc-windows-msvc", "release", "ark_vk_pipeline.dll"),
        path.join(repoRoot, "target", "release", "ark_vk_pipeline.dll"),
      ],
      requiredExports: ["ark_vk_pipeline_abi_version"],
      buildHint:
        '$env:ARK_DXIL_SPIRV_LIB_DIR="C:\\Users\\Jk101\\.cache\\openark\\dxil-spirv-win64-lib"; cargo build --release --manifest-path asa-render/crates/ark-vk-pipeline/Cargo.toml --lib',
    },
    {
      label: "asa-client-stream.exe",
      destRel: "payloads/asa/asa-client-stream.exe",
      candidates: [path.join(repoRoot, "client-stream", "target", "release", `asa-client-stream${exe}`)],
      requiredExports: [],
      buildHint: "cargo build --release --manifest-path asa-render/client-stream/Cargo.toml",
    },
    {
      label: "ASE d3d11.dll loader (ark-loader)",
      destRel: "payloads/ase/d3d11.dll",
      candidates: [
        path.join(aseRepoRoot, "target", "release", "d3d11.dll"),
        path.join(aseRepoRoot, "target", "vps", "d3d11.dll"),
        path.join(aseRepoRoot, "target", "x86_64-pc-windows-msvc", "release", "d3d11.dll"),
      ],
      requiredExports: ["D3D11CreateDevice"],
      buildHint: "cargo build --release --manifest-path ark-render/crates/ark-loader/Cargo.toml -p ark-loader --lib",
    },
    {
      label: "ASE ark_payload.dll (signed at staging time)",
      destRel: "",
      candidates: [
        path.join(aseRepoRoot, "target", "release", "ark_payload.dll"),
        path.join(aseRepoRoot, "target", "vps", "ark_payload.dll"),
      ],
      requiredExports: ["ark_payload_activate_v1"],
      buildHint: "cargo build --release --manifest-path ark-render/crates/ark-render/Cargo.toml -p ark-render --lib",
    },
  ];
}

export interface ResolvedBinary extends BinaryCandidate {
  srcPath: string | null;
  proof: BinaryProof | null;
}

export function resolveRealBinaries(
  repoRoot: string = REPO_ROOT,
  aseRepoRoot: string = ASE_REPO_ROOT,
): ResolvedBinary[] {
  return binaryCandidates(repoRoot, aseRepoRoot).map((c) => {
    const srcPath = c.candidates.find((p) => existsSync(p)) ?? null;
    return {
      ...c,
      srcPath,
      proof: srcPath ? proveBinaryFile(c.label, srcPath, c.requiredExports) : null,
    };
  });
}

// ---------------------------------------------------------------------------
// Mock Steam tree (originals are dummy game files; payloads are the real deal)
// ---------------------------------------------------------------------------

export function buildMockLocalconfigVdf(): string {
  // Canonical serializer form (tab-indented, \t\t leaf separator) so a patcher
  // install -> uninstall round-trip is byte-for-byte identical.
  return [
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
}

interface MockSteamLayout {
  steamRoot: string;
  asaDir: string;
  aseDir: string;
  asaStreamDir: string;
  aseStreamDir: string;
  vdfPath: string;
  vdfBakPath: string;
  origVdf: string;
}

function buildMockSteamTree(steamRoot: string): MockSteamLayout {
  const asaDir = path.join(steamRoot, "steamapps", "common", "ARK Survival Ascended");
  const aseDir = path.join(steamRoot, "steamapps", "common", "ARK");
  const asaStreamDir = path.join(steamRoot, "steamapps", "common", "ARK Survival Ascended (Stream)");
  const aseStreamDir = path.join(steamRoot, "steamapps", "common", "ARK (Stream)");

  mkdirSync(path.join(asaDir, "ShooterGame", "Binaries", "Win64", "RedpointEOS"), { recursive: true });
  mkdirSync(path.join(asaDir, "ShooterGame", "Binaries", "Win64", "BattlEye"), { recursive: true });
  mkdirSync(path.join(asaDir, "ShooterGame", "Config"), { recursive: true });
  mkdirSync(path.join(asaDir, "ShooterGame", "Content", "Paks"), { recursive: true });
  mkdirSync(path.join(asaDir, "ShooterGame", "Saved", "Cache", "Movies"), { recursive: true });
  mkdirSync(path.join(asaDir, "Engine", "Plugins", "Runtime", "Nvidia", "DLSS"), { recursive: true });
  mkdirSync(path.join(asaDir, "Engine", "Binaries", "Win64"), { recursive: true });
  writeFileSync(path.join(asaDir, "ShooterGame", "Binaries", "Win64", "ArkAscended.exe"), "DUMMY-ASA");
  writeFileSync(path.join(asaDir, "ShooterGame", "Binaries", "Win64", "RedpointEOS", "EOSSDK-Win64-Shipping.dll"), "DUMMY-EOS-DLL");
  writeFileSync(path.join(asaDir, "ShooterGame", "Binaries", "Win64", "BattlEye", "BEService_x64.exe"), "DUMMY-BE-EXCLUDED");
  writeFileSync(path.join(asaDir, "Engine", "Plugins", "Runtime", "Nvidia", "DLSS", "nvngx_dlss.dll"), "DUMMY-DLSS-DLL");
  writeFileSync(path.join(asaDir, "Engine", "Binaries", "Win64", "CrashReportClient.exe"), "DUMMY-CRASH-EXCLUDED");
  writeFileSync(path.join(asaDir, "ShooterGame", "Config", "DefaultEngine.ini"), "[Core.System]\n");
  writeFileSync(path.join(asaDir, "Manifest_UFSFiles_Win64.txt"), "DUMMY-MANIFEST-EXCLUDED");
  writeFileSync(path.join(asaDir, "ShooterGame", "Saved", "Cache", "Movies", "ModSpot99.bk2"), "DUMMY-MOVIE-EXCLUDED");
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
  writeFileSync(path.join(aseDir, "ShooterGame", "Binaries", "Win64", "BattlEye", "BEService_x64.exe"), "DUMMY-BE-EXCLUDED");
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
  const origVdf = buildMockLocalconfigVdf();
  writeFileSync(vdfPath, origVdf);

  return {
    steamRoot,
    asaDir,
    aseDir,
    asaStreamDir,
    aseStreamDir,
    vdfPath,
    vdfBakPath: path.join(cfgDir, "localconfig.vdf.ark-patcher.bak"),
    origVdf,
  };
}

// ---------------------------------------------------------------------------
// Receipt
// ---------------------------------------------------------------------------

export interface GameProof {
  game: "asa" | "ase";
  streamInstalled: boolean;
  launcher: LauncherValidation | null;
  perfInstalled: boolean;
  realShaderCutoverRecorded: boolean | null;
  aseCutoverFailsClosed: boolean | null;
  vdfBackupRecorded: boolean;
  streamDirRemoved: boolean;
  originalTreeRestored: boolean;
  leftovers: string[];
}

export interface CleanSteamReceipt {
  ok: boolean;
  syntheticFallback: false;
  tempRoot: string;
  steamRoot: string;
  kept: boolean;
  binaries: BinaryProof[];
  aseSymbols: { path: string; bytes: number; sha256: string } | null;
  aseSignedPayload: { status: "staged" | "unavailable"; detail: string; dll: BinaryProof | null };
  games: GameProof[];
  finalVdfByteIdentical: boolean;
  forbiddenLegacyPresent: string[];
  checks: string[];
}

// ---------------------------------------------------------------------------
// Runner
// ---------------------------------------------------------------------------

export async function runCleanSteamE2e(opts: CleanSteamOptions): Promise<CleanSteamReceipt> {
  const checks: string[] = [];
  const check = async (what: string, fn: () => unknown) => {
    await verify(what, fn);
    checks.push(what);
  };

  // 1. Resolve + prove every real binary up front (fail closed, zero synthetic fallback).
  const resolved = await step("resolve-real-binaries", async () => {
    const bins = resolveRealBinaries();
    const missing = bins.filter((b) => !b.srcPath);
    if (missing.length > 0) {
      throw new Failure(
        `Missing real built binaries:\n${missing.map((b) => `  - ${b.label}: tried ${b.candidates.join(", ")}\n    build: ${b.buildHint}`).join("\n")}`,
        2,
      );
    }
    const bad = bins.filter((b) => !b.proof?.isPe64);
    if (bad.length > 0) {
      throw new Failure(
        `Built artifacts failed PE64 verification:\n${bad.map((b) => `  - ${b.label} (${b.srcPath}): ${b.proof?.problems.join("; ")}`).join("\n")}`,
        2,
      );
    }
    return bins;
  });
  const byLabel = new Map(resolved.map((b) => [b.label, b]));
  const patcherExe = byLabel.get("ark-patcher")!.srcPath!;
  const vkSrc = byLabel.get("ark_vk_pipeline.dll")!.srcPath!;

  const symbolsSrc = [
    path.join(ASE_REPO_ROOT, "target", "release", "ark_symbols.bin"),
    path.join(ASE_REPO_ROOT, "target", "vps", "ark_symbols.bin"),
  ].find((p) => existsSync(p));
  if (!symbolsSrc) {
    throw new Failure(
      "Missing ASE ark_symbols.bin. Build pdbscan and export symbols (see pack-patcher ensureAseSymbolsBin), or: " +
        "cargo build --release -p pdbscan (ark-render) then `pdbscan client export-symbols <dst> --src crates/ark-render/src ...`",
      2,
    );
  }
  const aseSymbols = {
    path: symbolsSrc,
    bytes: statSync(symbolsSrc).size,
    sha256: sha256File(symbolsSrc),
  };
  await check(`ASE ark_symbols.bin present (${aseSymbols.bytes} B)`, () => aseSymbols.bytes > 0);

  // 2. Isolated temp root + mock Steam trees + before-snapshots.
  const tmpBase = path.join(tmpdir(), "opencode");
  mkdirSync(tmpBase, { recursive: true });
  const tempRoot = opts.tempRoot ?? mkdtempSync(path.join(tmpBase, "openark-steam-e2e-"));
  const steamRoot = path.join(tempRoot, "Steam");
  assertIsolatedSteamRoot(tempRoot);

  let receipt: CleanSteamReceipt | null = null;
  try {
    const layout = await step("build-clean-mock-steam", async () => {
      mkdirSync(steamRoot, { recursive: true });
      return buildMockSteamTree(steamRoot);
    });
    const asaBefore = snapshotTree(layout.asaDir);
    const aseBefore = snapshotTree(layout.aseDir);
    await check("mock Steam snapshot captured (ASA + ASE + localconfig.vdf)", () =>
      Object.keys(asaBefore).length > 0 &&
      Object.keys(aseBefore).length > 0 &&
      sha256File(layout.vdfPath) === createHash("sha256").update(layout.origVdf).digest("hex"),
    );

    // 3. Stage REAL payloads into the temp payload root (copies of compiled artifacts only).
    const payloadRoot = path.join(tempRoot, "payloads");
    const stageCopy = (src: string, destRel: string) => {
      const dst = path.join(payloadRoot, destRel);
      mkdirSync(path.dirname(dst), { recursive: true });
      copyFileSync(src, dst);
      return dst;
    };
    stageCopy(byLabel.get("ASA VERSION.dll loader (asa_client_loader.dll)")!.srcPath!, "asa/VERSION.dll");
    stageCopy(byLabel.get("ASA asa_client_prof.dll")!.srcPath!, "asa/asa_client_prof.dll");
    stageCopy(vkSrc, "asa/ark_vk_pipeline.dll");
    stageCopy(byLabel.get("asa-client-stream.exe")!.srcPath!, "asa/asa-client-stream.exe");
    stageCopy(byLabel.get("ASE d3d11.dll loader (ark-loader)")!.srcPath!, "ase/d3d11.dll");
    stageCopy(vkSrc, "ase/ark_vk_pipeline.dll");
    stageCopy(symbolsSrc, "ase/ark_symbols.bin");

    // ASE Ed25519-signed payload: sign the real ark_payload.dll locally into the staging dir.
    // Optional by design (loader can fetch over HTTPS); recorded honestly either way.
    let signedStatus: CleanSteamReceipt["aseSignedPayload"] = {
      status: "unavailable",
      detail: "not attempted",
      dll: null,
    };
    await step("sign-ase-payload-local", async () => {
      const payloadDll = byLabel.get("ASE ark_payload.dll (signed at staging time)")!.srcPath!;
      const dstDir = path.join(payloadRoot, "ase", "ark-payload");
      try {
        await exec(
          [
            "bun",
            path.join(ASE_REPO_ROOT, "tools", "publish-client-dll.ts"),
            "--sign-local",
            dstDir,
            "--dll",
            payloadDll,
            "--version",
            "1",
            "--note",
            "e2e-steam-clean real-binary proof",
          ],
          { cwd: ASE_REPO_ROOT, quiet: true },
        );
        const stagedDll = path.join(dstDir, "payload-v1.dll");
        const proof = proveBinaryFile("ASE signed payload-v1.dll", stagedDll, ["ark_payload_activate_v1"]);
        if (!proof.isPe64) throw new Failure(`signed payload failed PE64 check: ${proof.problems.join("; ")}`);
        if (proof.sha256 !== byLabel.get("ASE ark_payload.dll (signed at staging time)")!.proof!.sha256) {
          throw new Failure("signed payload sha256 differs from built ark_payload.dll");
        }
        signedStatus = { status: "staged", detail: `signed payload-v1.dll (${proof.bytes} B)`, dll: proof };
      } catch (e) {
        signedStatus = {
          status: "unavailable",
          detail: `sign-local failed: ${e instanceof Error ? e.message.split("\n")[0] : String(e)}`,
          dll: null,
        };
      }
    });

    const runJson = async (args: string[]) => {
      const res = await exec(
        [patcherExe, ...args, "--steam-root", steamRoot, "--simulate-steam-stopped", "--payload-dir", payloadRoot, "--json"],
        { quiet: true },
      );
      return JSON.parse(res.out) as Record<string, unknown>;
    };
    const runJsonExpectFail = async (args: string[]) => {
      const res = await exec(
        [patcherExe, ...args, "--steam-root", steamRoot, "--simulate-steam-stopped", "--payload-dir", payloadRoot, "--json"],
        { quiet: true, ok: [0, 1, 2, 3] },
      );
      return res.code;
    };

    const stagedIsReal = (stagedPath: string, srcProof: BinaryProof) =>
      existsSync(stagedPath) &&
      statSync(stagedPath).size === srcProof.bytes &&
      sha256File(stagedPath) === srcProof.sha256 &&
      proveBinaryFile(path.basename(stagedPath), stagedPath, []).isPe64;

    const games: GameProof[] = [];

    // ---- ASA lifecycle -----------------------------------------------------
    {
      const proof: GameProof = {
        game: "asa",
        streamInstalled: false,
        launcher: null,
        perfInstalled: false,
        realShaderCutoverRecorded: null,
        aseCutoverFailsClosed: null,
        vdfBackupRecorded: false,
        streamDirRemoved: false,
        originalTreeRestored: false,
        leftovers: [],
      };
      const win64 = (root: string) => path.join(root, "ShooterGame", "Binaries", "Win64");

      await step("asa-tiny-stream-install", async () => {
        const r = await runJson(["install", "--game", "asa", "--stream"]);
        const readiness = r.stream_readiness as Record<string, unknown> | undefined;
        await check("ASA Tiny Install hydrates separate <Game> (Stream) dir", () =>
          r.stream_installed === true && r.perf_installed === false && readiness?.runnable_ready === true,
        );
        proof.streamInstalled = true;
        const sw = win64(layout.asaStreamDir);
        await check("ASA stream dir stages REAL PE64 VERSION.dll + asa-client-stream.exe, no perf/vk DLLs", () =>
          stagedIsReal(path.join(sw, "VERSION.dll"), byLabel.get("ASA VERSION.dll loader (asa_client_loader.dll)")!.proof!) &&
          typeof statSync(path.join(sw, "asa-client-stream.exe")).size === "number" &&
          sha256File(path.join(sw, "asa-client-stream.exe")) ===
            byLabel.get("asa-client-stream.exe")!.proof!.sha256 &&
          !existsSync(path.join(sw, "asa_client_prof.dll")) &&
          !existsSync(path.join(sw, "ark_vk_pipeline.dll")),
        );
        await check("ASA stream dir has zero copyrighted game containers (.pak / pakchunk*.ucas leakage)", () => {
          const rels = walkFilesSorted(layout.asaStreamDir);
          return rels.every((rel) => {
            const base = path.basename(rel).toLowerCase();
            if (base.endsWith(".pak")) return false;
            if (/^pakchunk.*\.ucas$/i.test(base)) return false;
            return true;
          });
        });
        const cmdText = readFileSync(path.join(layout.asaStreamDir, "Launch ARK (Stream).cmd"), "utf8");
        proof.launcher = validateLauncherCmd(cmdText, sw, "ArkAscended.exe");
        await check("ASA launcher dry-validation: every %WIN64% ref exists, game exe ref present", () =>
          proof.launcher!.hasGameExeRef && proof.launcher!.missing.length === 0,
        );
        await check("ASA original Steam tree + localconfig.vdf byte-for-byte untouched by Tiny Install", () =>
          snapshotsEqual(snapshotTree(layout.asaDir), asaBefore) && readFileSync(layout.vdfPath, "utf8") === layout.origVdf,
        );
      });

      await step("asa-status-dry-run", async () => {
        const st = await runJson(["status", "--game", "asa"]);
        await check("ASA status dry-run reports stream installed, perf not installed", () =>
          st.stream_installed === true && st.perf_installed === false,
        );
      });

      await step("asa-perf-real-shader-cutover-install", async () => {
        const r = await runJson(["install", "--game", "asa", "--perf", "--real-shader-cutover"]);
        const aw = win64(layout.asaDir);
        const vkProof = byLabel.get("ark_vk_pipeline.dll")!.proof!;
        await check("ASA perf+cutover stages REAL PE64 prof + vk pipeline (sha == built artifacts)", () =>
          r.perf_installed === true &&
          r.real_shader_cutover === true &&
          stagedIsReal(path.join(aw, "asa_client_prof.dll"), byLabel.get("ASA asa_client_prof.dll")!.proof!) &&
          stagedIsReal(path.join(aw, "ark_vk_pipeline.dll"), vkProof) &&
          proveBinaryFile("staged vk", path.join(aw, "ark_vk_pipeline.dll"), ["ark_vk_pipeline_abi_version"]).isPe64,
        );
        const perfCfg = JSON.parse(readFileSync(path.join(aw, "ark-perf.json"), "utf8")) as Record<string, unknown>;
        await check("ASA ark-perf.json records real_shader_cutover + env", () =>
          perfCfg.real_shader_cutover === true && perfCfg.real_shader_cutover_env === "ASA_REAL_SHADER_CUTOVER=1",
        );
        proof.perfInstalled = true;
        proof.realShaderCutoverRecorded = true;
        proof.vdfBackupRecorded = existsSync(layout.vdfBakPath);
        await check("ASA perf install records localconfig.vdf backup", () =>
          proof.vdfBackupRecorded && readFileSync(layout.vdfBakPath, "utf8") === layout.origVdf,
        );
        await check("ASA perf coexistence: stream dir still present", () => existsSync(layout.asaStreamDir));
      });

      await step("asa selective uninstall", async () => {
        const r1 = await runJson(["uninstall", "--game", "asa", "--perf"]);
        const aw = win64(layout.asaDir);
        await check("ASA perf uninstall removes perf files, stream Tiny Install intact", () =>
          r1.perf_installed === false &&
          r1.stream_installed === true &&
          !existsSync(path.join(aw, "asa_client_prof.dll")) &&
          !existsSync(path.join(aw, "ark_vk_pipeline.dll")) &&
          !existsSync(path.join(aw, "ark-perf.json")) &&
          existsSync(layout.asaStreamDir),
        );
        proof.perfInstalled = false;
        await check("ASA tree restored after perf uninstall + VDF byte-identical", () =>
          snapshotsEqual(snapshotTree(layout.asaDir), asaBefore) &&
          readFileSync(layout.vdfPath, "utf8") === layout.origVdf,
        );
        const r2 = await runJson(["uninstall", "--game", "asa", "--stream"]);
        await check("ASA stream uninstall removes separate dir cleanly", () =>
          r2.stream_installed === false && !existsSync(layout.asaStreamDir),
        );
        proof.streamDirRemoved = !existsSync(layout.asaStreamDir);
        proof.streamInstalled = false;
        proof.originalTreeRestored =
          snapshotsEqual(snapshotTree(layout.asaDir), asaBefore) &&
          readFileSync(layout.vdfPath, "utf8") === layout.origVdf;
        proof.leftovers = findOpenarkLeftovers(layout.asaDir);
        await check("ASA final: original tree byte-identical, 0 OpenARK leftovers in game dir", () =>
          proof.originalTreeRestored && proof.leftovers.length === 0,
        );
      });
      games.push(proof);
    }

    // ---- ASE lifecycle -----------------------------------------------------
    {
      const proof: GameProof = {
        game: "ase",
        streamInstalled: false,
        launcher: null,
        perfInstalled: false,
        realShaderCutoverRecorded: null,
        aseCutoverFailsClosed: null,
        vdfBackupRecorded: false,
        streamDirRemoved: false,
        originalTreeRestored: false,
        leftovers: [],
      };
      const win64 = (root: string) => path.join(root, "ShooterGame", "Binaries", "Win64");

      await step("ase-cutover-fails-closed", async () => {
        const code = await runJsonExpectFail(["install", "--game", "ase", "--perf", "--real-shader-cutover"]);
        proof.aseCutoverFailsClosed = code !== 0;
        await check("ASE --real-shader-cutover fails closed (ASA-only) with no files written", () =>
          proof.aseCutoverFailsClosed === true &&
          snapshotsEqual(snapshotTree(layout.aseDir), aseBefore) &&
          !existsSync(path.join(win64(layout.aseDir), "ark-perf.json")),
        );
      });

      await step("ase-tiny-stream-install", async () => {
        const r = await runJson(["install", "--game", "ase", "--stream"]);
        const readiness = r.stream_readiness as Record<string, unknown> | undefined;
        const sw = win64(layout.aseStreamDir);
        await check("ASE Tiny Install hydrates separate ARK (Stream) dir with REAL PE64 loader+vk", () =>
          r.stream_installed === true &&
          r.perf_installed === false &&
          readiness?.runnable_ready === true &&
          stagedIsReal(path.join(sw, "d3d11.dll"), byLabel.get("ASE d3d11.dll loader (ark-loader)")!.proof!) &&
          stagedIsReal(path.join(sw, "ark_vk_pipeline.dll"), byLabel.get("ark_vk_pipeline.dll")!.proof!) &&
          existsSync(path.join(sw, "ark_symbols.bin")) &&
          statSync(path.join(sw, "ark_symbols.bin")).size === aseSymbols.bytes &&
          sha256File(path.join(sw, "ark_symbols.bin")) === aseSymbols.sha256 &&
          !existsSync(path.join(sw, "ark_payload.dll")) &&
          !existsSync(path.join(sw, "ShooterGame.pdb")) &&
          !existsSync(path.join(layout.aseStreamDir, "ShooterGame", "SeekFreeContent")),
        );
        proof.streamInstalled = true;
        if (signedStatus.status === "staged") {
          await check("ASE signed ark-payload/ staged in stream dir (real PE64 payload-v1.dll)", () => {
            const p = path.join(sw, "ark-payload", "payload-v1.dll");
            return existsSync(p) && sha256File(p) === signedStatus.dll!.sha256 && existsSync(path.join(sw, "ark-payload", "state.json"));
          });
        }
        const cmdText = readFileSync(path.join(layout.aseStreamDir, "Launch ARK (Stream).cmd"), "utf8");
        proof.launcher = validateLauncherCmd(cmdText, sw, "ShooterGame.exe");
        await check("ASE launcher dry-validation: every %WIN64% ref exists, game exe ref present", () =>
          proof.launcher!.hasGameExeRef && proof.launcher!.missing.length === 0,
        );
        await check("ASE original Steam tree + localconfig.vdf byte-for-byte untouched by Tiny Install", () =>
          snapshotsEqual(snapshotTree(layout.aseDir), aseBefore) && readFileSync(layout.vdfPath, "utf8") === layout.origVdf,
        );
      });

      await step("ase-perf-install", async () => {
        const r = await runJson(["install", "--game", "ase", "--perf"]);
        const aw = win64(layout.aseDir);
        await check("ASE perf stages REAL PE64 d3d11.dll + ark_vk_pipeline.dll in Steam Win64", () =>
          r.perf_installed === true &&
          r.stream_installed === true &&
          stagedIsReal(path.join(aw, "d3d11.dll"), byLabel.get("ASE d3d11.dll loader (ark-loader)")!.proof!) &&
          stagedIsReal(path.join(aw, "ark_vk_pipeline.dll"), byLabel.get("ark_vk_pipeline.dll")!.proof!),
        );
        const perfCfg = JSON.parse(readFileSync(path.join(aw, "ark-perf.json"), "utf8")) as Record<string, unknown>;
        await check("ASE ark-perf.json records no cutover (safe mode) + vk_pipeline_dll", () =>
          perfCfg.game === "ase" &&
          perfCfg.real_shader_cutover === false &&
          perfCfg.vk_pipeline_dll === "ark_vk_pipeline.dll",
        );
        proof.perfInstalled = true;
        proof.realShaderCutoverRecorded = false;
        proof.vdfBackupRecorded = existsSync(layout.vdfBakPath);
        await check("ASE perf install: localconfig.vdf backup recorded", () => proof.vdfBackupRecorded === true);
      });

      await step("ase selective uninstall", async () => {
        const r1 = await runJson(["uninstall", "--game", "ase", "--perf"]);
        await check("ASE perf uninstall restores Steam tree byte-for-byte, stream intact", () =>
          r1.perf_installed === false &&
          r1.stream_installed === true &&
          snapshotsEqual(snapshotTree(layout.aseDir), aseBefore) &&
          existsSync(layout.aseStreamDir),
        );
        proof.perfInstalled = false;
        const r2 = await runJson(["uninstall", "--game", "ase", "--stream"]);
        await check("ASE stream uninstall removes separate dir with 0 leftovers", () =>
          r2.stream_installed === false &&
          !existsSync(layout.aseStreamDir) &&
          snapshotsEqual(snapshotTree(layout.aseDir), aseBefore) &&
          readFileSync(layout.vdfPath, "utf8") === layout.origVdf,
        );
        proof.streamDirRemoved = !existsSync(layout.aseStreamDir);
        proof.streamInstalled = false;
        proof.originalTreeRestored =
          snapshotsEqual(snapshotTree(layout.aseDir), aseBefore) &&
          readFileSync(layout.vdfPath, "utf8") === layout.origVdf;
        proof.leftovers = findOpenarkLeftovers(layout.aseDir);
        await check("ASE final: original tree byte-identical, 0 OpenARK leftovers in game dir", () =>
          proof.originalTreeRestored && proof.leftovers.length === 0,
        );
      });
      games.push(proof);
    }

    const forbiddenLegacyPresent = [
      ...walkFilesSorted(layout.steamRoot).filter((rel) =>
        FORBIDDEN_LEGACY_FILENAMES.has(path.basename(rel).toLowerCase()),
      ),
    ];
    const finalVdfByteIdentical = readFileSync(layout.vdfPath, "utf8") === layout.origVdf;
    await check("FORBIDDEN_LEGACY_FILENAMES absent everywhere; final localconfig.vdf byte-identical", () =>
      forbiddenLegacyPresent.length === 0 && finalVdfByteIdentical,
    );

    receipt = {
      ok: true,
      syntheticFallback: false,
      tempRoot,
      steamRoot: layout.steamRoot,
      kept: opts.keep,
      binaries: resolved.map((b) => b.proof!),
      aseSymbols,
      aseSignedPayload: signedStatus,
      games,
      finalVdfByteIdentical,
      forbiddenLegacyPresent,
      checks,
    };
    return receipt;
  } finally {
    if (!opts.keep && existsSync(tempRoot)) {
      rmSync(tempRoot, { recursive: true, force: true });
    }
  }
}

if (import.meta.main) {
  main("e2e-steam-clean", async (args) => {
    const opts = parseArgs(args);
    const receipt = await runCleanSteamE2e(opts);
    const receiptPath =
      opts.receiptPath ?? path.join(path.dirname(receipt.tempRoot), `${path.basename(receipt.tempRoot)}-receipt.json`);
    mkdirSync(path.dirname(receiptPath), { recursive: true });
    writeFileSync(receiptPath, JSON.stringify(receipt, null, 2) + "\n", "utf8");
    if (opts.json) {
      console.log(JSON.stringify(receipt, null, 2));
    } else {
      console.log(`Receipt: ${receiptPath}`);
      console.log(
        `Clean Steam E2E (${receipt.games.length} games, ${receipt.checks.length} checks, ` +
          `${receipt.binaries.length} real PE64 binaries, signedPayload=${receipt.aseSignedPayload.status}) -> ${receipt.tempRoot}${receipt.kept ? " (kept)" : ""}`,
      );
    }
  });
}
