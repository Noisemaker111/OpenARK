#!/usr/bin/env bun
// install-ase-thin.ts — Standalone zero-game-files 1-click ASE thin-client bundler & friend installer (AppID 346110, 338.5 -> 0.54-3.2 GB via ark-stream + ark_symbols.bin + ark-loader/ark_payload.dll).
// Packages ONLY our non-copyrighted scripts & runtime DLLs into dist/ase-installer/ (fail-closed SHA-256 + zero-game-file compliance gate) and configures:
//   1. Preflight (Windows x64, >= 6 GiB free disk vs 338.5 GiB stock, GPU/VRAM, Steam/DepotDownloader)
//   2. Steam Ownership & 0.54 GB PDB-less Core Pull Plan (friend's own Steam account, AppID 346110 / Depot 346111)
//   3. Verified Runtime Install (fail-closed SHA-256 check on SHA256SUMS.txt -> d3d11.dll loader, ark_payload.dll, optional ark_symbols.bin)
//   4. Thin Streaming Config (-arkstream=<origin>, -arkstreamcachemb=3072 persistent L2 ring, -arkstreamrammb=256)
//   5. 1-Click Launcher Generation (Play-Jon-ASE.cmd) & Ready-to-Play Invariant Verification
// Usage:
//   bun tools/install-ase-thin.ts pack --server 147.135.6.166:7777 --origin https://<origin> [--out dist/ase-installer] [--cache-mb 3072] [--ram-mb 256] [--panel-url https://play.ark.noisemakerjon.com] [--dry-run] [--json]
//   bun tools/install-ase-thin.ts setup --config <path> --install-dir <dir> [--bundle-dir <dir>] [--dry-run] [--skip-steam] [--skip-preflight-disk] [--steam-user <user>] [--depot-downloader <path>] [--json]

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
import os from "node:os";
import path from "node:path";

export const REPO_ROOT = path.resolve(import.meta.dir, "..");
export const DEFAULT_PACK_OUT_DIR = path.join(REPO_ROOT, "dist", "ase-installer");
export const DEFAULT_PANEL_URL = "https://play.ark.noisemakerjon.com";

export const ASE_STEAM_APP_ID = 346110;
export const ASE_STEAM_DEPOT_ID = 346111;
export const ASE_MIN_FREE_DISK_GIB = 6;
export const ASE_THIN_CORE_GIB = 0.54;
export const ASE_THIN_TOTAL_GIB = 3.2;
export const ASE_STOCK_INSTALL_GIB = 338.5;
export const ASE_SYMBOLS_KB = 22.8;
export const ASE_DEFAULT_CACHE_MB = 3072;
export const ASE_DEFAULT_RAM_MB = 256;

export class InstallerError extends Error {
  constructor(
    message: string,
    public readonly code: number = 1,
  ) {
    super(message);
    this.name = "InstallerError";
  }
}

export interface AseInstallerConfig {
  schemaVersion: 1;
  game: "ase";
  steamAppId: number;
  depotId: number;
  serverHost: string;
  originUrl: string;
  panelUrl: string;
  cacheMb: number;
  ramMb: number;
  minFreeDiskGib: number;
  thinCoreGib: number;
  thinTotalGib: number;
  stockInstallGib: number;
  symbolsKb: number;
}

export interface AseBinarySpec {
  id: string;
  label: string;
  candidateSrcRels: readonly string[];
  bundleRel: string;
  installFileName: string;
  requiredForSetup: boolean;
}

export const ASE_RUNTIME_BINARIES: readonly AseBinarySpec[] = [
  {
    id: "ark_loader",
    label: "ASE one-time signed-update D3D11 proxy loader (crates/ark-loader)",
    candidateSrcRels: [
      "target/x86_64-pc-windows-msvc/release/d3d11.dll",
      "target/release/d3d11.dll",
    ],
    bundleRel: "bin/d3d11.dll",
    installFileName: "d3d11.dll",
    requiredForSetup: true,
  },
  {
    id: "ark_payload",
    label: "ASE hot-swappable performance, [!CanSee] & -arkstream payload (crates/ark-render)",
    candidateSrcRels: [
      "target/x86_64-pc-windows-msvc/release/ark_payload.dll",
      "target/release/ark_payload.dll",
    ],
    bundleRel: "bin/ark_payload.dll",
    installFileName: "ark_payload.dll",
    requiredForSetup: true,
  },
  {
    id: "ark_symbols",
    label: "Compact PE-keyed RVA symbol table (22.8 KiB replacing 336 MB ShooterGame.pdb)",
    candidateSrcRels: [
      "target/release/ark_symbols.bin",
      "target/x86_64-pc-windows-msvc/release/ark_symbols.bin",
      "dist/ark_symbols.bin",
    ],
    bundleRel: "bin/ark_symbols.bin",
    installFileName: "ark_symbols.bin",
    requiredForSetup: false,
  },
] as const;

export const ALLOWED_ASE_BUNDLE_PATHS: ReadonlySet<string> = new Set([
  "ark-installer.cmd",
  "Play-Jon-ASE.cmd",
  "config.json",
  "SHA256SUMS.txt",
  "README.txt",
  "ase-thin-filelist.txt",
  ...ASE_RUNTIME_BINARIES.map((b) => b.bundleRel),
]);

export const FORBIDDEN_ASE_GAME_EXTENSIONS: ReadonlySet<string> = new Set([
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
  ".bik",
  ".mp4",
  ".sm4",
  ".upk",
  ".ogg",
  ".wav",
]);

export const FORBIDDEN_ASE_GAME_FILENAMES: ReadonlySet<string> = new Set([
  "shootergame.exe",
  "shootergameserver.exe",
  "shootergame_be.exe",
  "arkascended.exe",
  "arkascendedserver.exe",
  "arkascended_be.exe",
  "steam_api64.dll",
  "steamclient64.dll",
  "tier0_s64.dll",
  "vstdlib_s64.dll",
  "physx3_x64.dll",
  "physx3common_x64.dll",
  "physx3cooking_x64.dll",
  "apexframework_x64.dll",
  "apex_clothing_x64.dll",
  "apex_destructible_x64.dll",
  "bink2w64.dll",
  "oo2core_3_win64.dll",
  "beclient_x64.dll",
  "beservice_x64.exe",
  "nvngx_dlss.dll",
]);

export interface PackOptions {
  command: "pack";
  serverHost: string;
  originUrl: string;
  panelUrl: string;
  outDir: string;
  cacheMb: number;
  ramMb: number;
  dryRun: boolean;
  json: boolean;
  repoRoot: string;
}

export interface SetupOptions {
  command: "setup";
  configPath: string;
  installDir: string;
  bundleDir?: string;
  dryRun: boolean;
  skipSteam: boolean;
  skipPreflightDisk: boolean;
  steamUser?: string;
  depotDownloaderPath?: string;
  json: boolean;
}

export type InstallAseThinCommand = PackOptions | SetupOptions;

export interface PackagedFileInfo {
  relPath: string;
  bytes: number;
  sha256: string;
}

export interface PackResult {
  outDir: string;
  dryRun: boolean;
  config: AseInstallerConfig;
  files: PackagedFileInfo[];
  missingRequiredBinaries: string[];
  missingOptionalBinaries: string[];
  totalBytes: number;
  checksumFile: string;
  compliance: { ok: boolean; checked: number; violations: string[] };
}

export interface PreflightProbeDeps {
  platform?: string;
  arch?: string;
  freeDiskBytes?: number | null;
  gpuInfo?: { available: boolean; name: string; vramMib: number; detail: string };
  steamPath?: string | null;
  depotDownloaderPath?: string | null;
}

export interface PreflightReport {
  ok: boolean;
  errors: string[];
  warnings: string[];
  os: { platform: string; arch: string; ok: boolean };
  disk: {
    targetPath: string;
    freeGib: number | null;
    requiredGib: number;
    stockGib: number;
    savedGib: number;
    ok: boolean;
  };
  gpu: { available: boolean; name: string; vramMib: number; detail: string };
  steam: { found: boolean; path: string | null };
  depotDownloader: { found: boolean; path: string | null };
}

export interface AseSteamPullPlan {
  steamAppId: number;
  depotId: number;
  filelistPath: string;
  filelistEntries: number;
  installDir: string;
  depotDownloaderExe: string;
  argv: string[];
  footprintBreakdown: {
    thinCoreGib: number;
    l2CacheGib: number;
    totalThinGib: number;
    stockFullGib: number;
    symbolsKb: number;
    savedPercent: number;
  };
}

export interface RuntimeInstallResult {
  dryRun: boolean;
  runtimeDir: string;
  cacheDir: string;
  checksumPath: string;
  installedFiles: PackagedFileInfo[];
}

export interface ReadyInvariantReport {
  ok: boolean;
  checks: Array<{ name: string; ok: boolean; detail: string }>;
  errors: string[];
}

export interface SetupResult {
  dryRun: boolean;
  skipSteam: boolean;
  installDir: string;
  bundleDir: string;
  config: AseInstallerConfig;
  preflight: PreflightReport;
  steamPull: { skipped: boolean; executed: boolean; plan: AseSteamPullPlan };
  runtime: RuntimeInstallResult;
  launcherPath: string;
  launchArgsPreview: string[];
  ready: ReadyInvariantReport;
}

export interface SetupDeps {
  preflightDeps?: PreflightProbeDeps;
  execImpl?: (
    argv: string[],
    opts?: { cwd?: string; quiet?: boolean },
  ) => Promise<{ code: number; out: string; ms: number }>;
}

const USAGE = `install-ase-thin — Standalone zero-game-files 1-click ASE thin-client bundler & friend installer

USAGE:
  bun tools/install-ase-thin.ts pack --server 147.135.6.166:7777 --origin <https://...|http://...|tcp://...|host:port> [--out dist/ase-installer] [--cache-mb 3072] [--ram-mb 256] [--panel-url https://play.ark.noisemakerjon.com] [--dry-run] [--json]
  bun tools/install-ase-thin.ts setup --config <path> --install-dir <dir> [--bundle-dir <dir>] [--dry-run] [--skip-steam] [--skip-preflight-disk] [--steam-user <user>] [--depot-downloader <path>] [--json]
`;

// ============================================================================
// Validation & Parsing Helpers
// ============================================================================

/** Normalize <host>[:port] with strict port range validation. */
export function normalizeServerHost(raw: string, defaultPort = 7777): string {
  const trimmed = raw.trim();
  if (!trimmed) {
    throw new InstallerError("--server cannot be empty (expected <ip:7777>)", 2);
  }
  const hasPort = /:\d+$/.test(trimmed);
  const full = hasPort ? trimmed : `${trimmed}:${defaultPort}`;
  const colon = full.lastIndexOf(":");
  const host = full.slice(0, colon).trim();
  const port = Number(full.slice(colon + 1));
  if (!host || /\s/.test(host) || !Number.isInteger(port) || port < 1 || port > 65535) {
    throw new InstallerError(
      `Invalid --server '${raw}' (expected <ip_or_host>[:port], e.g. 147.135.6.166:7777)`,
      2,
    );
  }
  return `${host}:${port}`;
}

/** Validate an HTTP(S) URL (used for --panel-url and http(s):// origins). */
export function validateHttpUrl(raw: string, flagName: string): string {
  const trimmed = raw.trim().replace(/\/+$/, "");
  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    throw new InstallerError(`Invalid ${flagName} '${raw}' (expected https://... or http://...)`, 2);
  }
  if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
    throw new InstallerError(
      `Invalid ${flagName} '${raw}' (only http:// and https:// supported)`,
      2,
    );
  }
  if (!parsed.hostname) {
    throw new InstallerError(`Invalid ${flagName} '${raw}' (missing hostname)`, 2);
  }
  return trimmed;
}

/**
 * Validate an ASE `-arkstream=` origin URL.
 * Supports every transport implemented in `crates/ark-render/src/loadfix/stream_file.rs`:
 *   - `https://...` (Cloudflare R2 / CDN Range origin via WinHTTP TLS 1.3)
 *   - `http://...`  (HTTP/1.1 Keep-Alive 206 Range origin)
 *   - `tcp://host:port` or bare `host:port` (fast binary TCP RPC `ark-stream serve`)
 */
export function validateOriginUrl(raw: string, flagName = "--origin"): string {
  const trimmed = raw.trim().replace(/\/+$/, "");
  if (!trimmed || /\s/.test(trimmed)) {
    throw new InstallerError(
      `Invalid ${flagName} '${raw}' (expected https://<origin>, http://<host:port>, tcp://<host:port>, or <host:port>)`,
      2,
    );
  }
  if (trimmed.startsWith("https://") || trimmed.startsWith("http://")) {
    return validateHttpUrl(trimmed, flagName);
  }
  if (trimmed.startsWith("tcp://")) {
    const hostPort = trimmed.slice("tcp://".length);
    if (!/:\d+$/.test(hostPort)) {
      throw new InstallerError(
        `Invalid ${flagName} '${raw}' (tcp:// origin requires explicit :port, e.g. tcp://147.135.6.166:17780)`,
        2,
      );
    }
    return `tcp://${normalizeServerHost(hostPort, 17780)}`;
  }
  if (trimmed.includes("://")) {
    throw new InstallerError(
      `Unsupported protocol in ${flagName} '${raw}' (use https://, http://, tcp://, or host:port)`,
      2,
    );
  }
  if (!/:\d+$/.test(trimmed)) {
    throw new InstallerError(
      `Invalid ${flagName} '${raw}' (bare TCP origin requires explicit :port, e.g. 147.135.6.166:17780)`,
      2,
    );
  }
  return normalizeServerHost(trimmed, 17780);
}

export function buildAseInstallerConfig(opts: {
  serverHost: string;
  originUrl: string;
  panelUrl?: string;
  cacheMb?: number;
  ramMb?: number;
}): AseInstallerConfig {
  const serverHost = normalizeServerHost(opts.serverHost, 7777);
  const originUrl = validateOriginUrl(opts.originUrl, "--origin");
  const panelUrl = validateHttpUrl(opts.panelUrl ?? DEFAULT_PANEL_URL, "--panel-url");
  const cacheMb = opts.cacheMb ?? ASE_DEFAULT_CACHE_MB;
  const ramMb = opts.ramMb ?? ASE_DEFAULT_RAM_MB;
  if (!Number.isFinite(cacheMb) || cacheMb < 256 || cacheMb > 65536) {
    throw new InstallerError(`Invalid cacheMb '${cacheMb}' (expected 256..65536)`, 2);
  }
  if (!Number.isFinite(ramMb) || ramMb < 64 || ramMb > 8192) {
    throw new InstallerError(`Invalid ramMb '${ramMb}' (expected 64..8192)`, 2);
  }
  const thinTotalGib = Number(
    Math.max(ASE_THIN_TOTAL_GIB, ASE_THIN_CORE_GIB + cacheMb / 1024).toFixed(2),
  );
  return {
    schemaVersion: 1,
    game: "ase",
    steamAppId: ASE_STEAM_APP_ID,
    depotId: ASE_STEAM_DEPOT_ID,
    serverHost,
    originUrl,
    panelUrl,
    cacheMb,
    ramMb,
    minFreeDiskGib: ASE_MIN_FREE_DISK_GIB,
    thinCoreGib: ASE_THIN_CORE_GIB,
    thinTotalGib,
    stockInstallGib: ASE_STOCK_INSTALL_GIB,
    symbolsKb: ASE_SYMBOLS_KB,
  };
}

export function validateAseInstallerConfig(raw: unknown): AseInstallerConfig {
  if (!raw || typeof raw !== "object") {
    throw new InstallerError("config.json must be a JSON object", 2);
  }
  const c = raw as Record<string, unknown>;
  if (c.game !== undefined && c.game !== "ase") {
    throw new InstallerError(
      `config.json targets game '${String(c.game)}' — install-ase-thin only handles ASE (AppID 346110)`,
      2,
    );
  }
  if (typeof c.serverHost !== "string" || !c.serverHost.trim()) {
    throw new InstallerError("config.json missing valid 'serverHost'", 2);
  }
  if (typeof c.originUrl !== "string" || !c.originUrl.trim()) {
    throw new InstallerError("config.json missing valid 'originUrl'", 2);
  }
  const serverHost = normalizeServerHost(c.serverHost, 7777);
  const originUrl = validateOriginUrl(c.originUrl, "config.originUrl");
  const panelUrl = validateHttpUrl(
    typeof c.panelUrl === "string" && c.panelUrl.trim() ? c.panelUrl : DEFAULT_PANEL_URL,
    "config.panelUrl",
  );
  const numOr = (v: unknown, def: number, label: string): number => {
    if (v === undefined) return def;
    const n = Number(v);
    if (!Number.isFinite(n) || n <= 0) {
      throw new InstallerError(`config.json invalid numeric field '${label}': ${String(v)}`, 2);
    }
    return n;
  };
  const cacheMb = numOr(c.cacheMb, ASE_DEFAULT_CACHE_MB, "cacheMb");
  const ramMb = numOr(c.ramMb, ASE_DEFAULT_RAM_MB, "ramMb");
  const base = buildAseInstallerConfig({ serverHost, originUrl, panelUrl, cacheMb, ramMb });
  return {
    ...base,
    steamAppId: numOr(c.steamAppId, ASE_STEAM_APP_ID, "steamAppId"),
    depotId: numOr(c.depotId, ASE_STEAM_DEPOT_ID, "depotId"),
    minFreeDiskGib: numOr(c.minFreeDiskGib, ASE_MIN_FREE_DISK_GIB, "minFreeDiskGib"),
    thinCoreGib: numOr(c.thinCoreGib, ASE_THIN_CORE_GIB, "thinCoreGib"),
    thinTotalGib: numOr(c.thinTotalGib, base.thinTotalGib, "thinTotalGib"),
    stockInstallGib: numOr(c.stockInstallGib, ASE_STOCK_INSTALL_GIB, "stockInstallGib"),
    symbolsKb: numOr(c.symbolsKb, ASE_SYMBOLS_KB, "symbolsKb"),
  };
}

export function parseInstallAseThinArgs(
  argv: string[],
  repoRoot: string = REPO_ROOT,
): InstallAseThinCommand {
  if (argv.length === 0 || argv[0] === "-h" || argv[0] === "--help") {
    throw new InstallerError(USAGE, 0);
  }
  const sub = argv[0];
  const rest = argv.slice(1);

  if (sub === "pack") {
    let serverRaw = "";
    let originRaw = "";
    let panelRaw = DEFAULT_PANEL_URL;
    let outDir = path.join(repoRoot, "dist", "ase-installer");
    let cacheMb = ASE_DEFAULT_CACHE_MB;
    let ramMb = ASE_DEFAULT_RAM_MB;
    let dryRun = false;
    let json = false;

    for (let i = 0; i < rest.length; i++) {
      const a = rest[i];
      const next = () => {
        const v = rest[++i];
        if (v === undefined) throw new InstallerError(`Missing value for ${a}`, 2);
        return v;
      };
      if (a === "--server") serverRaw = next();
      else if (a === "--origin") originRaw = next();
      else if (a === "--panel-url") panelRaw = next();
      else if (a === "--out") {
        const v = next();
        outDir = path.isAbsolute(v) ? v : path.resolve(repoRoot, v);
      } else if (a === "--cache-mb") cacheMb = Number(next());
      else if (a === "--ram-mb") ramMb = Number(next());
      else if (a === "--dry-run") dryRun = true;
      else if (a === "--json") json = true;
      else if (a === "-h" || a === "--help") throw new InstallerError(USAGE, 0);
      else throw new InstallerError(`Unknown pack argument: ${a}`, 2);
    }

    if (!serverRaw) {
      throw new InstallerError("pack requires --server <ip:7777>", 2);
    }
    if (!originRaw) {
      throw new InstallerError(
        "pack requires --origin <https://<r2-or-cdn>|http://<host:port>|tcp://<host:port>|<host:port>>",
        2,
      );
    }

    const cfg = buildAseInstallerConfig({
      serverHost: serverRaw,
      originUrl: originRaw,
      panelUrl: panelRaw,
      cacheMb,
      ramMb,
    });

    return {
      command: "pack",
      serverHost: cfg.serverHost,
      originUrl: cfg.originUrl,
      panelUrl: cfg.panelUrl,
      outDir,
      cacheMb: cfg.cacheMb,
      ramMb: cfg.ramMb,
      dryRun,
      json,
      repoRoot,
    };
  }

  if (sub === "setup") {
    let configPath = "";
    let installDir = "";
    let bundleDir: string | undefined;
    let dryRun = false;
    let skipSteam = false;
    let skipPreflightDisk = false;
    let steamUser: string | undefined;
    let depotDownloaderPath: string | undefined;
    let json = false;

    for (let i = 0; i < rest.length; i++) {
      const a = rest[i];
      const next = () => {
        const v = rest[++i];
        if (v === undefined) throw new InstallerError(`Missing value for ${a}`, 2);
        return v;
      };
      if (a === "--config") configPath = path.resolve(next());
      else if (a === "--install-dir") installDir = path.resolve(next());
      else if (a === "--bundle-dir") bundleDir = path.resolve(next());
      else if (a === "--dry-run") dryRun = true;
      else if (a === "--skip-steam") skipSteam = true;
      else if (a === "--skip-preflight-disk") skipPreflightDisk = true;
      else if (a === "--steam-user") steamUser = next();
      else if (a === "--depot-downloader") depotDownloaderPath = path.resolve(next());
      else if (a === "--json") json = true;
      else if (a === "-h" || a === "--help") throw new InstallerError(USAGE, 0);
      else throw new InstallerError(`Unknown setup argument: ${a}`, 2);
    }

    if (!configPath) throw new InstallerError("setup requires --config <path>", 2);
    if (!installDir) throw new InstallerError("setup requires --install-dir <dir>", 2);

    return {
      command: "setup",
      configPath,
      installDir,
      bundleDir,
      dryRun,
      skipSteam,
      skipPreflightDisk,
      steamUser,
      depotDownloaderPath,
      json,
    };
  }

  throw new InstallerError(
    `Unknown subcommand '${sub}' (expected 'pack' or 'setup')\n\n${USAGE}`,
    2,
  );
}

// ============================================================================
// Hashing, Checksums & Zero-Game-Files Legal Compliance Gate
// ============================================================================

export function sha256Buffer(buf: Uint8Array): string {
  return createHash("sha256").update(buf).digest("hex");
}

export function sha256File(filePath: string): string {
  return sha256Buffer(readFileSync(filePath));
}

export function walkFilesSorted(root: string, dir: string = root): string[] {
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

export function parseSha256Sums(content: string): {
  entries: Array<{ sha256: string; relPath: string }>;
  errors: string[];
} {
  const entries: Array<{ sha256: string; relPath: string }> = [];
  const errors: string[] = [];
  const seen = new Set<string>();
  const lines = content
    .split(/\r?\n/)
    .map((l) => l.trim())
    .filter(Boolean);

  for (const line of lines) {
    const match = /^([0-9a-f]{64})\s+(.+)$/i.exec(line);
    if (!match) {
      errors.push(`Malformed SHA256SUMS line: '${line}'`);
      continue;
    }
    const sha256 = match[1].toLowerCase();
    const relPath = match[2].trim().replace(/\\/g, "/");
    if (
      relPath.startsWith("/") ||
      /^[A-Za-z]:/.test(relPath) ||
      relPath.split("/").includes("..")
    ) {
      errors.push(`Unsafe path in SHA256SUMS: '${relPath}'`);
      continue;
    }
    if (seen.has(relPath)) {
      errors.push(`Duplicate entry in SHA256SUMS: '${relPath}'`);
      continue;
    }
    seen.add(relPath);
    entries.push({ sha256, relPath });
  }

  return { entries, errors };
}

/** Fail-closed verification of SHA256SUMS.txt against files on disk. */
export function verifySha256SumsFile(
  rootDir: string,
  checksumFile: string = path.join(rootDir, "SHA256SUMS.txt"),
  requiredRels: string[] = [],
): { ok: boolean; checked: number; errors: string[] } {
  if (!existsSync(checksumFile)) {
    return { ok: false, checked: 0, errors: [`Missing checksum file: ${checksumFile}`] };
  }
  const parsed = parseSha256Sums(readFileSync(checksumFile, "utf8"));
  const errors = [...parsed.errors];
  const byRel = new Map(parsed.entries.map((e) => [e.relPath, e.sha256]));
  let checked = 0;

  for (const req of requiredRels) {
    const norm = req.replace(/\\/g, "/");
    if (!byRel.has(norm)) {
      errors.push(`Required file missing from SHA256SUMS.txt: ${norm}`);
    }
  }

  for (const { sha256, relPath } of parsed.entries) {
    const full = path.join(rootDir, relPath);
    if (!existsSync(full)) {
      errors.push(`Missing checksummed file: ${relPath}`);
      continue;
    }
    const actual = sha256File(full);
    if (actual !== sha256) {
      errors.push(`SHA-256 mismatch for ${relPath}: expected ${sha256}, got ${actual}`);
    }
    checked++;
  }

  return { ok: errors.length === 0 && checked > 0, checked, errors };
}

/** Strict legal compliance gate: proves ZERO copyrighted ASE/Unreal game files exist in the bundle. */
export function auditAseBundleZeroGameFiles(bundleDir: string): {
  ok: boolean;
  checked: number;
  violations: string[];
} {
  const rels = walkFilesSorted(bundleDir);
  const violations: string[] = [];

  for (const rel of rels) {
    const base = path.basename(rel).toLowerCase();
    const ext = path.extname(rel).toLowerCase();
    if (FORBIDDEN_ASE_GAME_EXTENSIONS.has(ext)) {
      violations.push(`Forbidden copyrighted game asset extension '${ext}': ${rel}`);
    }
    if (FORBIDDEN_ASE_GAME_FILENAMES.has(base)) {
      violations.push(`Forbidden copyrighted game binary '${base}': ${rel}`);
    }
    if (!ALLOWED_ASE_BUNDLE_PATHS.has(rel)) {
      violations.push(`Unexpected non-allowlisted file in redistributable bundle: ${rel}`);
    }
  }

  return { ok: violations.length === 0 && rels.length > 0, checked: rels.length, violations };
}

// ============================================================================
// Script & Manifest Generators
// ============================================================================

/**
 * Generates the DepotDownloader `-filelist` regex manifest for the `~0.54 GB` PDB-less ASE thin core.
 * Pulls ONLY binaries/Engine/Config/Shaders/Splash/PackageInfo directly from Steam (zero SeekFreeContent,
 * zero Maps, zero PrimalEarth, zero Mods, zero 336 MB ShooterGame.pdb — replaced by 22.8 KiB ark_symbols.bin).
 */
export function generateAseThinFilelist(): string {
  return (
    [
      "regex:^ShooterGame/Binaries/Win64/(?!.*\\.pdb$).+$",
      "regex:^Engine/Binaries/.+$",
      "regex:^Engine/Config/.+$",
      "regex:^Engine/Shaders/.+$",
      "regex:^ShooterGame/Config/.+$",
      "regex:^ShooterGame/Content/Splash/.+$",
      "ShooterGame/PackageInfo.bin",
      "ShooterGame/Cookinfo.bin",
    ].join("\n") + "\n"
  );
}

/** Build the exact ShooterGame.exe thin-client launch arguments. */
export function buildAseLaunchArgs(config: AseInstallerConfig, cacheDir: string): string[] {
  return [
    "+connect",
    config.serverHost,
    `-arkstream=${config.originUrl}`,
    `-arkstreamcache=${cacheDir}`,
    `-arkstreamcachemb=${config.cacheMb}`,
    `-arkstreamrammb=${config.ramMb}`,
    "-NoBattlEye",
    "-NOSPLASH",
  ];
}

/** Generate the 1 double-click Windows friend installer entrypoint (`ark-installer.cmd`). */
export function generateAseInstallerCmd(config: AseInstallerConfig): string {
  const psCheckDisk = `$p = $env:INSTALL_DIR; $drive = $p.Substring(0,1).ToUpper(); $freeGib = [math]::Round(((Get-PSDrive -Name $drive).Free / 1GB), 2); if ($freeGib -lt ${config.minFreeDiskGib}) { Write-Error ('Insufficient disk space on ' + $drive + ':: ' + $freeGib + ' GiB free, need >= ${config.minFreeDiskGib} GiB (vs ${config.stockInstallGib} GiB stock)'); exit 2 }; Write-Host ('  OK: ' + $freeGib + ' GiB free on ' + $drive + ': (need >= ${config.minFreeDiskGib} GiB vs ${config.stockInstallGib} GiB stock)')`;

  const psVerifyBundle = `$sha = [System.Security.Cryptography.SHA256]::Create(); $root = $env:BUNDLE_DIR; $sum = Join-Path $root 'SHA256SUMS.txt'; if (!(Test-Path $sum)) { Write-Error 'Missing SHA256SUMS.txt'; exit 2 }; $n = 0; foreach ($l in Get-Content $sum) { if ($l -match '^([0-9a-fA-F]{64})\\s+(.+)$') { $exp = $matches[1].ToLower(); $rel = $matches[2].Trim(); if ($rel -match '(^/|\\.\\.)') { Write-Error ('Unsafe path ' + $rel); exit 3 }; $full = Join-Path $root $rel; if (!(Test-Path $full)) { Write-Error ('Missing ' + $rel); exit 3 }; $fs = [System.IO.File]::OpenRead($full); try { $got = ([System.BitConverter]::ToString($sha.ComputeHash($fs))).Replace('-','').ToLower() } finally { $fs.Dispose() }; if ($got -ne $exp) { Write-Error ('SHA-256 mismatch on ' + $rel); exit 3 }; $n++ } }; if ($n -eq 0) { Write-Error 'Empty SHA256SUMS.txt'; exit 3 }; Write-Host ('  OK: Verified ' + $n + ' installer files bit-exact.')`;

  const psWriteRuntimeSums = `$sha = [System.Security.Cryptography.SHA256]::Create(); $dst = Join-Path $env:INSTALL_DIR 'ark-live'; $lines = @(); foreach ($f in (Get-ChildItem -File $dst | Where-Object { $_.Name -ne 'SHA256SUMS.txt' } | Sort-Object Name)) { $fs = [System.IO.File]::OpenRead($f.FullName); try { $h = ([System.BitConverter]::ToString($sha.ComputeHash($fs))).Replace('-','').ToLower() } finally { $fs.Dispose() }; $lines += ($h + '  ' + $f.Name) }; Set-Content -Path (Join-Path $dst 'SHA256SUMS.txt') -Value ($lines -join [Environment]::NewLine) -Encoding Ascii`;

  return [
    "@echo off",
    "setlocal EnableExtensions EnableDelayedExpansion",
    "title Jon's ASE Thin-Client 1-Click Installer",
    'set "BUNDLE_DIR=%~dp0"',
    'if "%BUNDLE_DIR:~-1%"=="\\" set "BUNDLE_DIR=%BUNDLE_DIR:~0,-1%"',
    'set "DEFAULT_INSTALL=%USERPROFILE%\\Games\\ARK-ASE-Thin"',
    "",
    "echo ============================================================",
    "echo   ARK: Survival Evolved (ASE) Thin-Client 1-Click Installer",
    "echo ============================================================",
    `echo   Server:       ${config.serverHost}`,
    `echo   Origin:       ${config.originUrl}`,
    `echo   L2 Ring Cap:  ${config.cacheMb} MiB (persistent single-file ring)`,
    `echo   Disk needed:  >= ${config.minFreeDiskGib} GiB (~${config.thinCoreGib}-${config.thinTotalGib} GiB vs ${config.stockInstallGib} GiB stock)`,
    `echo   Steam AppID:  ${config.steamAppId} (YOUR own Steam account - zero pirated files)`,
    "echo ============================================================",
    "echo.",
    "",
    "where powershell >nul 2>&1",
    "if errorlevel 1 (",
    "  echo [ERROR] Windows PowerShell is required.",
    "  pause",
    "  exit /b 1",
    ")",
    "",
    'set "INSTALL_DIR=%~1"',
    'if "%INSTALL_DIR%"=="" (',
    '  set /p "INSTALL_DIR=Install folder [%DEFAULT_INSTALL%]: "',
    ")",
    'if "%INSTALL_DIR%"=="" set "INSTALL_DIR=%DEFAULT_INSTALL%"',
    "",
    "echo.",
    `echo [1/4] Checking free disk space (>= ${config.minFreeDiskGib} GiB required vs ${config.stockInstallGib} GiB stock)...`,
    `powershell -NoProfile -ExecutionPolicy Bypass -Command "${psCheckDisk}"`,
    "if errorlevel 1 (",
    "  pause",
    "  exit /b 2",
    ")",
    "",
    "echo [2/4] Verifying installer bundle SHA-256 checksums (fail-closed)...",
    `powershell -NoProfile -ExecutionPolicy Bypass -Command "${psVerifyBundle}"`,
    "if errorlevel 1 (",
    "  echo [ERROR] Checksum verification failed. Do NOT run a tampered bundle.",
    "  pause",
    "  exit /b 3",
    ")",
    "",
    "echo [3/4] Installing verified ASE loader, payload, and thin-stream config...",
    'if not exist "%INSTALL_DIR%\\ark-live" mkdir "%INSTALL_DIR%\\ark-live"',
    'if not exist "%INSTALL_DIR%\\ark-stream-cache" mkdir "%INSTALL_DIR%\\ark-stream-cache"',
    'if exist "%BUNDLE_DIR%\\bin\\*" copy /Y "%BUNDLE_DIR%\\bin\\*" "%INSTALL_DIR%\\ark-live\\" >nul',
    'copy /Y "%BUNDLE_DIR%\\config.json" "%INSTALL_DIR%\\ark-live\\config.json" >nul',
    'copy /Y "%BUNDLE_DIR%\\Play-Jon-ASE.cmd" "%INSTALL_DIR%\\Play-Jon-ASE.cmd" >nul',
    `powershell -NoProfile -ExecutionPolicy Bypass -Command "${psWriteRuntimeSums}"`,
    "",
    "echo [4/4] Checking ASE ~0.54 GB Steam core files (AppID 346110)...",
    'if not exist "%INSTALL_DIR%\\ShooterGame\\Binaries\\Win64\\ShooterGame.exe" (',
    "  where DepotDownloader >nul 2>&1",
    "  if errorlevel 1 (",
    "    echo.",
    "    echo   Next: Pull the ~0.54 GB ASE core using YOUR own Steam account via DepotDownloader:",
    `    echo     DepotDownloader -app ${config.steamAppId} -depot ${config.depotId} -filelist "%BUNDLE_DIR%\\ase-thin-filelist.txt" -dir "%INSTALL_DIR%" -max-downloads 16`,
    "  ) else (",
    "    echo   Launching DepotDownloader with your own Steam account...",
    `    DepotDownloader -app ${config.steamAppId} -depot ${config.depotId} -filelist "%BUNDLE_DIR%\\ase-thin-filelist.txt" -dir "%INSTALL_DIR%" -max-downloads 16`,
    "  )",
    ")",
    "",
    "echo.",
    "echo ============================================================",
    'echo   READY! Double-click "%INSTALL_DIR%\\Play-Jon-ASE.cmd" to play!',
    "echo ============================================================",
    "pause",
    "endlocal",
    "",
  ].join("\r\n");
}

/** Generate the 1-click daily ASE thin-client launcher (`Play-Jon-ASE.cmd`). */
export function generatePlayJonAseCmd(
  config: AseInstallerConfig,
  installDirOverride?: string,
): string {
  const installDirInit = installDirOverride
    ? `set "INSTALL_DIR=${installDirOverride}"`
    : [
        'set "INSTALL_DIR=%~dp0"',
        'if "%INSTALL_DIR:~-1%"=="\\" set "INSTALL_DIR=%INSTALL_DIR:~0,-1%"',
        'if not exist "%INSTALL_DIR%\\ark-live\\config.json" if exist "%USERPROFILE%\\Games\\ARK-ASE-Thin\\ark-live\\config.json" set "INSTALL_DIR=%USERPROFILE%\\Games\\ARK-ASE-Thin"',
      ].join("\r\n");

  const psVerifyRuntime = `$sha = [System.Security.Cryptography.SHA256]::Create(); $root = $env:ARK_LIVE_DIR; $sum = Join-Path $root 'SHA256SUMS.txt'; if (!(Test-Path $sum)) { Write-Error 'Missing runtime SHA256SUMS.txt'; exit 3 }; $n = 0; foreach ($l in Get-Content $sum) { if ($l -match '^([0-9a-fA-F]{64})\\s+(.+)$') { $f = Join-Path $root $matches[2].Trim(); if (!(Test-Path $f)) { Write-Error ('Missing ' + $f); exit 3 }; $fs = [System.IO.File]::OpenRead($f); try { $got = ([System.BitConverter]::ToString($sha.ComputeHash($fs))).Replace('-','').ToLower() } finally { $fs.Dispose() }; if ($got -ne $matches[1].ToLower()) { Write-Error ('Tampered ' + $f); exit 3 }; $n++ } }; if ($n -eq 0) { Write-Error 'Empty SHA256SUMS.txt'; exit 3 }`;

  return [
    "@echo off",
    "setlocal EnableExtensions EnableDelayedExpansion",
    "title Play Jon's ASE Cluster (Thin Streaming + Hot-Reload)",
    installDirInit,
    'set "ARK_LIVE_DIR=%INSTALL_DIR%\\ark-live"',
    'set "CACHE_DIR=%INSTALL_DIR%\\ark-stream-cache"',
    'set "WIN64_DIR=%INSTALL_DIR%\\ShooterGame\\Binaries\\Win64"',
    'set "GAME_EXE=%WIN64_DIR%\\ShooterGame.exe"',
    `set "SERVER_HOST=${config.serverHost}"`,
    `set "ORIGIN_URL=${config.originUrl}"`,
    `set "PANEL_URL=${config.panelUrl}"`,
    `set "CACHE_MB=${config.cacheMb}"`,
    `set "RAM_MB=${config.ramMb}"`,
    'set "GAME_EXIT=0"',
    "",
    "echo ============================================================",
    "echo   Play Jon's ASE Cluster (Thin Client + Signed Hot-Reload)",
    "echo   Server:  %SERVER_HOST%",
    "echo   Origin:  %ORIGIN_URL%",
    "echo   L2 Ring: %CACHE_MB% MiB @ %CACHE_DIR%",
    "echo ============================================================",
    "",
    "echo [1/3] Verifying ASE runtime SHA-256 integrity (fail-closed)...",
    `powershell -NoProfile -ExecutionPolicy Bypass -Command "${psVerifyRuntime}"`,
    "if errorlevel 1 (",
    "  echo [ERROR] Runtime integrity check failed! Re-run ark-installer.cmd.",
    "  pause",
    "  exit /b 3",
    ")",
    "",
    'if not exist "%GAME_EXE%" (',
    '  echo [ERROR] ShooterGame.exe not found at "%GAME_EXE%". Run ark-installer.cmd first.',
    "  pause",
    "  exit /b 2",
    ")",
    "",
    "echo [2/3] Staging signed ark-loader (d3d11.dll), ark_payload.dll, and ark_symbols.bin...",
    'if not exist "%CACHE_DIR%" mkdir "%CACHE_DIR%"',
    'copy /Y "%ARK_LIVE_DIR%\\d3d11.dll" "%WIN64_DIR%\\d3d11.dll" >nul',
    'copy /Y "%ARK_LIVE_DIR%\\ark_payload.dll" "%WIN64_DIR%\\ark_payload.dll" >nul',
    'if exist "%ARK_LIVE_DIR%\\ark_symbols.bin" copy /Y "%ARK_LIVE_DIR%\\ark_symbols.bin" "%WIN64_DIR%\\ark_symbols.bin" >nul',
    "",
    'set "ARK_STREAM_URL=%ORIGIN_URL%"',
    'set "ARK_STREAM_CACHE_DIR=%CACHE_DIR%"',
    'set "ARK_STREAM_L2_MB=%CACHE_MB%"',
    'set "ARK_STREAM_RAM_MB=%RAM_MB%"',
    'set "ARK_UPDATE_URL=%PANEL_URL%"',
    "",
    "echo [3/3] Launching ShooterGame.exe into %SERVER_HOST%...",
    'pushd "%WIN64_DIR%"',
    `"%GAME_EXE%" +connect %SERVER_HOST% -arkstream=%ORIGIN_URL% -arkstreamcache="%CACHE_DIR%" -arkstreamcachemb=%CACHE_MB% -arkstreamrammb=%RAM_MB% -NoBattlEye -NOSPLASH`,
    "set GAME_EXIT=%ERRORLEVEL%",
    "popd",
    "",
    "echo Cleaning up session loader DLLs (keeping persistent L2 ring cache)...",
    'if exist "%WIN64_DIR%\\d3d11.dll" del /F /Q "%WIN64_DIR%\\d3d11.dll" >nul 2>&1',
    'if exist "%WIN64_DIR%\\ark_payload.dll" del /F /Q "%WIN64_DIR%\\ark_payload.dll" >nul 2>&1',
    "endlocal",
    "exit /b %GAME_EXIT%",
    "",
  ].join("\r\n");
}

export function generateAseBundleReadmeTxt(
  config: AseInstallerConfig,
  includedBins: string[],
  missingBins: string[],
): string {
  const savedGib = (config.stockInstallGib - config.thinTotalGib).toFixed(1);
  const lines = [
    "ARK: Survival Evolved (ASE) Thin-Client 1-Click Friend Installer",
    "================================================================",
    "",
    `Server:       ${config.serverHost}`,
    `Stream Origin:${config.originUrl}`,
    `Hot-Reload:   ${config.panelUrl} (signed ark_payload.dll)`,
    `Steam AppID:  ${config.steamAppId} (Depot ${config.depotId})`,
    `Install Size: ~${config.thinCoreGib} GiB core + ${config.cacheMb} MiB persistent L2 ring = ~${config.thinTotalGib} GiB`,
    `              (saves ~${savedGib} GiB vs ${config.stockInstallGib} GiB stock Steam install!)`,
    `Symbols:      ark_symbols.bin (~${config.symbolsKb} KiB replacing 336 MB ShooterGame.pdb)`,
    "",
    "3-Step Quick Start:",
    "  1. Unzip this folder anywhere on your PC.",
    "  2. Double-click ark-installer.cmd (verifies SHA-256 and pulls the ~0.54 GB core via YOUR Steam account).",
    "  3. Double-click Play-Jon-ASE.cmd whenever you want to play (streams assets on demand into a capped 3.0 GiB L2 ring).",
    "",
    "Included Runtime Files (all verified via SHA256SUMS.txt):",
    ...includedBins.map((b) => `  - ${b}`),
  ];
  if (missingBins.length > 0) {
    lines.push("", "Not Present at Pack Time:", ...missingBins.map((b) => `  - ${b}`));
  }
  lines.push(
    "",
    "Legal Notice:",
    "  This bundle contains ZERO copyrighted ARK/Wildcard/Unreal game files.",
    "  All game executables and core files are downloaded directly from Valve Steam CDN using your own Steam license.",
    "",
  );
  return lines.join("\r\n");
}

// ============================================================================
// Subcommand 1: Pack Clean Zero-Game-Files Redistributable Bundle
// ============================================================================

function findExistingBinary(repoRoot: string, spec: AseBinarySpec): string | null {
  for (const rel of spec.candidateSrcRels) {
    const full = path.join(repoRoot, rel);
    if (existsSync(full)) return full;
  }
  return null;
}

export function packAseInstallerBundle(opts: PackOptions): PackResult {
  const config = buildAseInstallerConfig({
    serverHost: opts.serverHost,
    originUrl: opts.originUrl,
    panelUrl: opts.panelUrl,
    cacheMb: opts.cacheMb,
    ramMb: opts.ramMb,
  });

  const presentBins: Array<{ spec: AseBinarySpec; srcPath: string }> = [];
  const missingRequiredBinaries: string[] = [];
  const missingOptionalBinaries: string[] = [];

  for (const spec of ASE_RUNTIME_BINARIES) {
    const found = findExistingBinary(opts.repoRoot, spec);
    if (found) {
      presentBins.push({ spec, srcPath: found });
    } else if (spec.requiredForSetup) {
      missingRequiredBinaries.push(`${spec.bundleRel} (${spec.candidateSrcRels.join(" | ")})`);
    } else {
      missingOptionalBinaries.push(`${spec.bundleRel} (${spec.candidateSrcRels.join(" | ")})`);
    }
  }

  const configJsonText = JSON.stringify(config, null, 2) + "\n";
  const installerCmdText = generateAseInstallerCmd(config);
  const playCmdText = generatePlayJonAseCmd(config);
  const filelistText = generateAseThinFilelist();
  const readmeText = generateAseBundleReadmeTxt(
    config,
    presentBins.map((b) => b.spec.bundleRel),
    [...missingRequiredBinaries, ...missingOptionalBinaries],
  );
  const checksumFile = path.join(opts.outDir, "SHA256SUMS.txt");

  if (opts.dryRun) {
    const planned: PackagedFileInfo[] = [
      {
        relPath: "Play-Jon-ASE.cmd",
        bytes: Buffer.byteLength(playCmdText, "utf8"),
        sha256: sha256Buffer(Buffer.from(playCmdText, "utf8")),
      },
      {
        relPath: "README.txt",
        bytes: Buffer.byteLength(readmeText, "utf8"),
        sha256: sha256Buffer(Buffer.from(readmeText, "utf8")),
      },
      {
        relPath: "ark-installer.cmd",
        bytes: Buffer.byteLength(installerCmdText, "utf8"),
        sha256: sha256Buffer(Buffer.from(installerCmdText, "utf8")),
      },
      {
        relPath: "ase-thin-filelist.txt",
        bytes: Buffer.byteLength(filelistText, "utf8"),
        sha256: sha256Buffer(Buffer.from(filelistText, "utf8")),
      },
      ...presentBins.map(({ spec, srcPath }) => ({
        relPath: spec.bundleRel,
        bytes: statSync(srcPath).size,
        sha256: sha256File(srcPath),
      })),
      {
        relPath: "config.json",
        bytes: Buffer.byteLength(configJsonText, "utf8"),
        sha256: sha256Buffer(Buffer.from(configJsonText, "utf8")),
      },
    ].sort((a, b) => a.relPath.localeCompare(b.relPath));

    return {
      outDir: opts.outDir,
      dryRun: true,
      config,
      files: planned,
      missingRequiredBinaries,
      missingOptionalBinaries,
      totalBytes: planned.reduce((acc, f) => acc + f.bytes, 0),
      checksumFile,
      compliance: { ok: true, checked: planned.length, violations: [] },
    };
  }

  if (existsSync(opts.outDir)) {
    rmSync(opts.outDir, { recursive: true, force: true });
  }
  mkdirSync(path.join(opts.outDir, "bin"), { recursive: true });

  writeFileSync(path.join(opts.outDir, "config.json"), configJsonText, "utf8");
  writeFileSync(path.join(opts.outDir, "ark-installer.cmd"), installerCmdText, "utf8");
  writeFileSync(path.join(opts.outDir, "Play-Jon-ASE.cmd"), playCmdText, "utf8");
  writeFileSync(path.join(opts.outDir, "ase-thin-filelist.txt"), filelistText, "utf8");
  writeFileSync(path.join(opts.outDir, "README.txt"), readmeText, "utf8");

  for (const { spec, srcPath } of presentBins) {
    const dest = path.join(opts.outDir, spec.bundleRel);
    mkdirSync(path.dirname(dest), { recursive: true });
    copyFileSync(srcPath, dest);
  }

  const allRels = walkFilesSorted(opts.outDir).filter((r) => r !== "SHA256SUMS.txt");
  const files: PackagedFileInfo[] = allRels.map((relPath) => {
    const full = path.join(opts.outDir, relPath);
    return {
      relPath,
      bytes: statSync(full).size,
      sha256: sha256File(full),
    };
  });

  const sums = files.map((f) => `${f.sha256}  ${f.relPath}`).join("\n") + "\n";
  writeFileSync(checksumFile, sums, "utf8");

  const compliance = auditAseBundleZeroGameFiles(opts.outDir);
  if (!compliance.ok) {
    throw new InstallerError(
      `Zero-game-files compliance gate FAILED:\n  - ${compliance.violations.join("\n  - ")}`,
      4,
    );
  }

  return {
    outDir: opts.outDir,
    dryRun: false,
    config,
    files,
    missingRequiredBinaries,
    missingOptionalBinaries,
    totalBytes: files.reduce((acc, f) => acc + f.bytes, 0),
    checksumFile,
    compliance,
  };
}

// ============================================================================
// Subcommand 2: Deterministic 5-Stage ASE Thin-Client Setup
// ============================================================================

function nearestExistingDir(targetPath: string): string {
  let cur = path.resolve(targetPath);
  while (!existsSync(cur)) {
    const parent = path.dirname(cur);
    if (parent === cur) break;
    cur = parent;
  }
  return cur;
}

function probeFreeDiskBytes(targetPath: string): number | null {
  const existing = nearestExistingDir(targetPath);
  if (process.platform === "win32") {
    const driveMatch = /^([A-Za-z]):/.exec(existing);
    if (!driveMatch) return null;
    const drive = driveMatch[1].toUpperCase();
    const res = Bun.spawnSync([
      "powershell",
      "-NoProfile",
      "-NonInteractive",
      "-Command",
      `(Get-PSDrive -Name '${drive}').Free`,
    ]);
    if (res.exitCode !== 0) return null;
    const bytes = Number(res.stdout.toString().trim());
    return Number.isFinite(bytes) && bytes >= 0 ? bytes : null;
  }
  const res = Bun.spawnSync(["df", "-k", existing]);
  if (res.exitCode !== 0) return null;
  const lines = res.stdout.toString().trim().split(/\r?\n/);
  if (lines.length < 2) return null;
  const cols = lines[lines.length - 1].trim().split(/\s+/);
  const availKb = Number(cols[3]);
  return Number.isFinite(availKb) ? availKb * 1024 : null;
}

function probeGpuVram(): { available: boolean; name: string; vramMib: number; detail: string } {
  const nv = Bun.spawnSync([
    "nvidia-smi",
    "--query-gpu=name,memory.total",
    "--format=csv,noheader,nounits",
  ]);
  if (nv.exitCode === 0) {
    const first = nv.stdout
      .toString()
      .split(/\r?\n/)
      .map((l) => l.trim())
      .find(Boolean);
    if (first) {
      const parts = first.split(",").map((p) => p.trim());
      const vram = Number(parts[1] ?? "0");
      if (parts[0] && Number.isFinite(vram) && vram > 0) {
        return {
          available: true,
          name: parts[0],
          vramMib: vram,
          detail: `${parts[0]} (${vram} MiB VRAM via nvidia-smi)`,
        };
      }
    }
  }
  return {
    available: false,
    name: "unknown",
    vramMib: 0,
    detail: "nvidia-smi not detected (non-NVIDIA or headless check)",
  };
}

function probeSteamPath(): string | null {
  const candidates = [
    process.env.STEAM_EXE,
    "C:\\Program Files (x86)\\Steam\\steam.exe",
    "C:\\Program Files\\Steam\\steam.exe",
  ].filter(Boolean) as string[];
  for (const c of candidates) {
    if (existsSync(c)) return c;
  }
  return null;
}

function probeDepotDownloaderPath(explicit?: string): string | null {
  const candidates = [
    explicit,
    process.env.DEPOT_DOWNLOADER,
    Bun.which("DepotDownloader.exe"),
    Bun.which("DepotDownloader"),
  ].filter(Boolean) as string[];
  for (const c of candidates) {
    if (existsSync(c)) return c;
  }
  return null;
}

/** Stage 1: Deterministic system & disk preflight (>= 6 GiB free vs 338.5 GiB stock). */
export function probeAsePreflight(
  installDir: string,
  config: AseInstallerConfig,
  opts: { skipSteam?: boolean; skipPreflightDisk?: boolean; depotDownloaderPath?: string } = {},
  deps: PreflightProbeDeps = {},
): PreflightReport {
  const platform = deps.platform ?? process.platform;
  const arch = deps.arch ?? os.arch();
  const osOk = platform === "win32" && arch === "x64";

  const freeBytes =
    deps.freeDiskBytes !== undefined ? deps.freeDiskBytes : probeFreeDiskBytes(installDir);
  const freeGib = freeBytes !== null ? Number((freeBytes / 1024 ** 3).toFixed(2)) : null;
  const diskOk =
    opts.skipPreflightDisk === true ||
    (freeGib !== null && freeGib >= config.minFreeDiskGib);

  const gpu = deps.gpuInfo ?? probeGpuVram();
  const steamPath = deps.steamPath !== undefined ? deps.steamPath : probeSteamPath();
  const depotPath =
    deps.depotDownloaderPath !== undefined
      ? deps.depotDownloaderPath
      : probeDepotDownloaderPath(opts.depotDownloaderPath);

  const errors: string[] = [];
  const warnings: string[] = [];

  if (!osOk) {
    errors.push(`Unsupported OS/arch: ${platform}/${arch} (Windows x64 required)`);
  }
  if (!diskOk) {
    errors.push(
      `Insufficient free disk space at ${installDir}: ${freeGib ?? "unknown"} GiB free, need >= ${config.minFreeDiskGib} GiB (vs ${config.stockInstallGib} GiB stock ASE install)`,
    );
  }
  if (!gpu.available) {
    warnings.push(`GPU probe unavailable: ${gpu.detail}`);
  } else if (gpu.vramMib < 4096) {
    warnings.push(`GPU ${gpu.name} reports ${gpu.vramMib} MiB VRAM (< 4096 MiB recommended for ASE)`);
  }
  if (!steamPath) {
    warnings.push("Steam executable not found in standard location (still works via DepotDownloader login)");
  }
  if (!depotPath && !opts.skipSteam) {
    errors.push(
      "DepotDownloader not found on PATH or --depot-downloader (required to pull the 0.54 GB ASE core with your Steam account; pass --skip-steam if core files are already present)",
    );
  }

  return {
    ok: errors.length === 0,
    errors,
    warnings,
    os: { platform, arch, ok: osOk },
    disk: {
      targetPath: installDir,
      freeGib,
      requiredGib: config.minFreeDiskGib,
      stockGib: config.stockInstallGib,
      savedGib: Number((config.stockInstallGib - config.thinTotalGib).toFixed(1)),
      ok: diskOk,
    },
    gpu,
    steam: { found: steamPath !== null, path: steamPath },
    depotDownloader: { found: depotPath !== null, path: depotPath },
  };
}

/** Stage 2: Build deterministic DepotDownloader plan for the ~0.54 GB PDB-less ASE core. */
export function planAseSteamPull(
  config: AseInstallerConfig,
  installDir: string,
  bundleDir: string,
  opts: { steamUser?: string; depotDownloaderPath?: string } = {},
): AseSteamPullPlan {
  const filelistPath = path.join(bundleDir, "ase-thin-filelist.txt");
  const filelistEntries = existsSync(filelistPath)
    ? readFileSync(filelistPath, "utf8")
        .split(/\r?\n/)
        .map((l) => l.trim())
        .filter(Boolean).length
    : 0;
  const depotExe = opts.depotDownloaderPath ?? "DepotDownloader.exe";
  const argv = [
    depotExe,
    "-app",
    String(config.steamAppId),
    "-depot",
    String(config.depotId),
    "-filelist",
    filelistPath,
    "-dir",
    installDir,
    "-max-downloads",
    "16",
  ];
  if (opts.steamUser) {
    argv.push("-username", opts.steamUser, "-remember-password");
  }

  const l2CacheGib = Number((config.cacheMb / 1024).toFixed(2));
  const savedPercent = Number(
    (((config.stockInstallGib - config.thinTotalGib) / config.stockInstallGib) * 100).toFixed(1),
  );

  return {
    steamAppId: config.steamAppId,
    depotId: config.depotId,
    filelistPath,
    filelistEntries,
    installDir,
    depotDownloaderExe: depotExe,
    argv,
    footprintBreakdown: {
      thinCoreGib: config.thinCoreGib,
      l2CacheGib,
      totalThinGib: config.thinTotalGib,
      stockFullGib: config.stockInstallGib,
      symbolsKb: config.symbolsKb,
      savedPercent,
    },
  };
}

/** Stage 3: Fail-closed SHA-256 verification + copy of ASE runtime files into <install-dir>\ark-live\. */
export function installAseRuntimeBinaries(
  bundleDir: string,
  installDir: string,
  dryRun: boolean,
): RuntimeInstallResult {
  const requiredBundleRels = [
    "config.json",
    "Play-Jon-ASE.cmd",
    ...ASE_RUNTIME_BINARIES.filter((b) => b.requiredForSetup).map((b) => b.bundleRel),
  ];

  const check = verifySha256SumsFile(
    bundleDir,
    path.join(bundleDir, "SHA256SUMS.txt"),
    requiredBundleRels,
  );
  if (!check.ok) {
    throw new InstallerError(
      `Bundle SHA-256 verification FAILED (fail-closed, zero files copied):\n  - ${check.errors.join("\n  - ")}`,
      3,
    );
  }

  const runtimeDir = path.join(installDir, "ark-live");
  const cacheDir = path.join(installDir, "ark-stream-cache");
  const checksumPath = path.join(runtimeDir, "SHA256SUMS.txt");

  const binsToInstall = ASE_RUNTIME_BINARIES.filter((b) =>
    existsSync(path.join(bundleDir, b.bundleRel)),
  );

  if (dryRun) {
    const planned: PackagedFileInfo[] = binsToInstall.map((b) => {
      const src = path.join(bundleDir, b.bundleRel);
      return {
        relPath: b.installFileName,
        bytes: statSync(src).size,
        sha256: sha256File(src),
      };
    });
    return { dryRun: true, runtimeDir, cacheDir, checksumPath, installedFiles: planned };
  }

  mkdirSync(runtimeDir, { recursive: true });
  mkdirSync(cacheDir, { recursive: true });

  const installedFiles: PackagedFileInfo[] = [];
  for (const bin of binsToInstall) {
    const src = path.join(bundleDir, bin.bundleRel);
    const dest = path.join(runtimeDir, bin.installFileName);
    const expectedHash = sha256File(src);
    copyFileSync(src, dest);
    const copiedHash = sha256File(dest);
    if (copiedHash !== expectedHash) {
      throw new InstallerError(
        `Post-copy SHA-256 mismatch for ${bin.installFileName}: expected ${expectedHash}, got ${copiedHash}`,
        3,
      );
    }
    installedFiles.push({
      relPath: bin.installFileName,
      bytes: statSync(dest).size,
      sha256: copiedHash,
    });
  }

  const cfgSrc = path.join(bundleDir, "config.json");
  if (existsSync(cfgSrc)) {
    const cfgDest = path.join(runtimeDir, "config.json");
    copyFileSync(cfgSrc, cfgDest);
    installedFiles.push({
      relPath: "config.json",
      bytes: statSync(cfgDest).size,
      sha256: sha256File(cfgDest),
    });
  }

  installedFiles.sort((a, b) => a.relPath.localeCompare(b.relPath));
  const sums = installedFiles.map((f) => `${f.sha256}  ${f.relPath}`).join("\n") + "\n";
  writeFileSync(checksumPath, sums, "utf8");

  return { dryRun: false, runtimeDir, cacheDir, checksumPath, installedFiles };
}

/** Stage 5: Verify every ready-to-play invariant on disk. */
export function verifyAseReadyInvariants(
  installDir: string,
  config: AseInstallerConfig,
): ReadyInvariantReport {
  const checks: Array<{ name: string; ok: boolean; detail: string }> = [];
  const runtimeDir = path.join(installDir, "ark-live");
  const cacheDir = path.join(installDir, "ark-stream-cache");
  const requiredInstallFiles = ASE_RUNTIME_BINARIES.filter((b) => b.requiredForSetup).map(
    (b) => b.installFileName,
  );

  // 1. Required runtime DLLs present
  const missingRuntime = requiredInstallFiles.filter(
    (f) => !existsSync(path.join(runtimeDir, f)),
  );
  checks.push({
    name: "ASE runtime DLLs present",
    ok: missingRuntime.length === 0,
    detail:
      missingRuntime.length === 0
        ? `${requiredInstallFiles.length}/${requiredInstallFiles.length} required DLLs present (d3d11.dll + ark_payload.dll)`
        : `missing: ${missingRuntime.join(", ")}`,
  });

  // 2. Installed runtime SHA-256 verification
  const shaCheck = verifySha256SumsFile(
    runtimeDir,
    path.join(runtimeDir, "SHA256SUMS.txt"),
    [...requiredInstallFiles, "config.json"],
  );
  checks.push({
    name: "runtime SHA-256 valid",
    ok: shaCheck.ok,
    detail: shaCheck.ok
      ? `${shaCheck.checked} files verified against ark-live/SHA256SUMS.txt`
      : shaCheck.errors.join("; "),
  });

  // 3. Persistent L2 ring cache dir present
  const cacheOk = existsSync(cacheDir);
  checks.push({
    name: "L2 stream cache dir ready",
    ok: cacheOk,
    detail: cacheOk ? `${cacheDir} ready (${config.cacheMb} MiB ring cap)` : `missing ${cacheDir}`,
  });

  // 4. Play-Jon-ASE.cmd generated & configured with -arkstream + -arkstreamcachemb + serverHost
  const launcherPath = path.join(installDir, "Play-Jon-ASE.cmd");
  let launcherOk = false;
  let launcherDetail = `missing ${launcherPath}`;
  if (existsSync(launcherPath)) {
    const txt = readFileSync(launcherPath, "utf8");
    const hasArkStream = txt.includes("-arkstream=");
    const hasOrigin = txt.includes(config.originUrl);
    const hasCacheMb = txt.includes(`-arkstreamcachemb=%CACHE_MB%`) && txt.includes(`CACHE_MB=${config.cacheMb}`);
    const hasServer = txt.includes(config.serverHost);
    const hasNoBe = txt.includes("-NoBattlEye");
    launcherOk = hasArkStream && hasOrigin && hasCacheMb && hasServer && hasNoBe;
    launcherDetail = launcherOk
      ? `Play-Jon-ASE.cmd verified (server=${config.serverHost}, origin=${config.originUrl}, cacheMb=${config.cacheMb})`
      : `Play-Jon-ASE.cmd missing required thin-streaming directives`;
  }
  checks.push({ name: "Play-Jon-ASE.cmd valid", ok: launcherOk, detail: launcherDetail });

  const errors = checks.filter((c) => !c.ok).map((c) => `${c.name}: ${c.detail}`);
  return { ok: errors.length === 0, checks, errors };
}

async function defaultExec(
  argv: string[],
  opts: { cwd?: string; quiet?: boolean } = {},
): Promise<{ code: number; out: string; ms: number }> {
  const t0 = performance.now();
  const proc = Bun.spawn(argv, {
    cwd: opts.cwd,
    stdout: opts.quiet ? "pipe" : "inherit",
    stderr: opts.quiet ? "pipe" : "inherit",
  });
  const [out, code] = await Promise.all([
    opts.quiet && proc.stdout ? new Response(proc.stdout).text() : Promise.resolve(""),
    proc.exited,
  ]);
  const ms = Math.round(performance.now() - t0);
  if (code !== 0) {
    throw new InstallerError(`Command failed (exit ${code}): ${argv.join(" ")}`, code);
  }
  return { code, out, ms };
}

/** Execute deterministic 5-stage ASE thin-client setup flow. */
export async function runAseSetupFlow(
  opts: SetupOptions,
  deps: SetupDeps = {},
): Promise<SetupResult> {
  if (!existsSync(opts.configPath)) {
    throw new InstallerError(`Missing config file: ${opts.configPath}`, 2);
  }
  let rawConfig: unknown;
  try {
    rawConfig = JSON.parse(readFileSync(opts.configPath, "utf8"));
  } catch (err) {
    throw new InstallerError(
      `Failed to parse ${opts.configPath}: ${err instanceof Error ? err.message : String(err)}`,
      2,
    );
  }
  const config = validateAseInstallerConfig(rawConfig);
  const bundleDir = opts.bundleDir ?? path.dirname(opts.configPath);

  // Stage 1: Preflight (>= 6 GiB free disk vs 338.5 GiB stock)
  const preflight = probeAsePreflight(
    opts.installDir,
    config,
    {
      skipSteam: opts.skipSteam || opts.dryRun,
      skipPreflightDisk: opts.skipPreflightDisk,
      depotDownloaderPath: opts.depotDownloaderPath,
    },
    deps.preflightDeps,
  );
  if (!preflight.ok) {
    throw new InstallerError(
      `Preflight checks failed:\n  - ${preflight.errors.join("\n  - ")}`,
      2,
    );
  }

  // Stage 2: Steam Ownership & ~0.54 GB Core Pull Plan
  const steamPlan = planAseSteamPull(config, opts.installDir, bundleDir, {
    steamUser: opts.steamUser,
    depotDownloaderPath: preflight.depotDownloader.path ?? opts.depotDownloaderPath,
  });
  let steamExecuted = false;
  if (!opts.skipSteam && !opts.dryRun) {
    if (!existsSync(steamPlan.filelistPath)) {
      throw new InstallerError(
        `Missing ASE thin filelist for DepotDownloader: ${steamPlan.filelistPath}`,
        2,
      );
    }
    mkdirSync(opts.installDir, { recursive: true });
    const runner = deps.execImpl ?? defaultExec;
    await runner(steamPlan.argv, { cwd: opts.installDir, quiet: false });
    steamExecuted = true;
  }

  // Stage 3: Fail-Closed SHA-256 Verified Runtime Install
  const runtime = installAseRuntimeBinaries(bundleDir, opts.installDir, opts.dryRun);

  // Stage 4: Configure -arkstream + -arkstreamcachemb & Generate Play-Jon-ASE.cmd
  const launcherPath = path.join(opts.installDir, "Play-Jon-ASE.cmd");
  const launchArgsPreview = buildAseLaunchArgs(config, runtime.cacheDir);
  if (!opts.dryRun) {
    const launcherContent = generatePlayJonAseCmd(config);
    writeFileSync(launcherPath, launcherContent, "utf8");
  }

  // Stage 5: Verify Ready Invariants
  const ready = opts.dryRun
    ? {
        ok: true,
        checks: [{ name: "dry-run validated", ok: true, detail: "no files written" }],
        errors: [],
      }
    : verifyAseReadyInvariants(opts.installDir, config);

  if (!opts.dryRun && !ready.ok) {
    throw new InstallerError(
      `Ready-to-play invariant verification failed:\n  - ${ready.errors.join("\n  - ")}`,
      3,
    );
  }

  return {
    dryRun: opts.dryRun,
    skipSteam: opts.skipSteam,
    installDir: opts.installDir,
    bundleDir,
    config,
    preflight,
    steamPull: {
      skipped: opts.skipSteam || opts.dryRun,
      executed: steamExecuted,
      plan: steamPlan,
    },
    runtime,
    launcherPath,
    launchArgsPreview,
    ready,
  };
}

// ============================================================================
// CLI Entrypoint
// ============================================================================

async function runCli(argv: string[]): Promise<void> {
  let cmd: InstallAseThinCommand;
  try {
    cmd = parseInstallAseThinArgs(argv, REPO_ROOT);
  } catch (err) {
    if (err instanceof InstallerError && err.code === 0) {
      console.log(err.message);
      process.exit(0);
    }
    throw err;
  }

  if (cmd.command === "pack") {
    const result = packAseInstallerBundle(cmd);
    if (!cmd.dryRun) {
      const sha = verifySha256SumsFile(result.outDir);
      if (!sha.ok) {
        throw new InstallerError(
          `Post-pack SHA256SUMS verification failed: ${sha.errors.join("; ")}`,
          3,
        );
      }
    }
    if (cmd.json) {
      console.log(JSON.stringify(result, null, 2));
    } else {
      const mib = (result.totalBytes / (1024 * 1024)).toFixed(2);
      console.log(
        `ase-installer ${cmd.dryRun ? "(dry-run)" : "ready"}: ${result.outDir} (${result.files.length} files, ${mib} MiB, 0 game files)`,
      );
      for (const f of result.files) {
        console.log(`  ${f.sha256.slice(0, 12)}  ${String(f.bytes).padStart(9)} B  ${f.relPath}`);
      }
      if (result.missingRequiredBinaries.length > 0) {
        console.log(`  missing required DLLs: ${result.missingRequiredBinaries.join(", ")}`);
      }
      if (result.missingOptionalBinaries.length > 0) {
        console.log(`  missing optional files: ${result.missingOptionalBinaries.join(", ")}`);
      }
    }
    return;
  }

  const res = await runAseSetupFlow(cmd);
  if (cmd.json) {
    console.log(JSON.stringify(res, null, 2));
  } else {
    console.log(`ASE thin-client setup ${cmd.dryRun ? "(dry-run)" : "COMPLETE"}: ${res.installDir}`);
    console.log(`  Server:   ${res.config.serverHost}`);
    console.log(`  Origin:   ${res.config.originUrl}`);
    console.log(`  L2 Cache: ${res.config.cacheMb} MiB @ ${res.runtime.cacheDir}`);
    console.log(`  Runtime:  ${res.runtime.installedFiles.length} verified files in ${res.runtime.runtimeDir}`);
    console.log(`  Launcher: ${res.launcherPath}`);
  }
}

if (import.meta.main) {
  runCli(process.argv.slice(2)).catch((err) => {
    const code = err instanceof InstallerError ? err.code : 1;
    console.error(`ERROR: ${err instanceof Error ? err.message : String(err)}`);
    process.exit(code);
  });
}
