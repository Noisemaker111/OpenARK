// install-thin.ts — Clean, legal 1-click "From Nothing to Playing" thin-client installer & bundler for ASA/ASE.
// Packages zero copyrighted game files into dist/ark-installer/ and orchestrates deterministic 5-stage friend onboarding:
//   1. Preflight (Windows x64, >=32 GiB free disk vs 220 GiB stock, GPU/VRAM, Steam/DepotDownloader)
//   2. Steam Ownership & Slim Base Pull (friend's own Steam login -> ~25.6 GiB thin base vs 212.5 GiB stock)
//   3. Verified Runtime Install (SHA-256 checked asa_client_loader/prof, asa-client-stream, ark-modsync -> fail-closed)
//   4. Live Auto-Sync Server Mods (ark-modsync sync -> <install-dir>\mods\)
//   5. Generate 1-Click Play Launcher (Play-Jon-ARK.cmd) & Verify Ready Invariants
// Usage:
//   bun tools/install-thin.ts pack [--server 147.135.6.166:7877] [--modsync http://147.135.6.166:8790] [--out dist/ark-installer] [--game asa|ase] [--dry-run] [--json]
//   bun tools/install-thin.ts setup --config <path> --install-dir <dir> [--bundle-dir <dir>] [--dry-run] [--skip-steam] [--steam-user <user>] [--json]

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
import { exec, Failure, main, step, verify } from "../lib/run";
import {
  auditGameUserSettingsIni,
  fixGameUserSettingsIniContent,
  type IniVisualIssue,
} from "./play";

export const REPO_ROOT = path.resolve(import.meta.dir, "..");
export const DEFAULT_ASA_GAME_PORT = 7877;
export const DEFAULT_ASE_GAME_PORT = 7777;
export const DEFAULT_ASA_SERVER_HOST = "147.135.6.166:7877";
export const DEFAULT_MODSYNC_URL = "http://147.135.6.166:8790";
export const DEFAULT_PACK_OUT_DIR = path.join(REPO_ROOT, "dist", "ark-installer");
export const DEFAULT_SLIM_FILELIST_SRC = path.join(
  REPO_ROOT,
  "client-seed",
  "small-files.filelist.txt",
);

export type SupportedGame = "asa" | "ase";

export interface InstallerConfig {
  schemaVersion: 1;
  serverHost: string;
  modsyncUrl: string;
  game: SupportedGame;
  steamAppId: number;
  depotId: number;
  cacheMb: number;
  ramMb: number;
  originPort: number;
  proxyPort: number;
  minFreeDiskGib: number;
  slimInstallGib: number;
  stockInstallGib: number;
  headerSidecarKb: number;
}

export interface BinarySpec {
  id: string;
  label: string;
  srcRel: string;
  bundleRel: string;
  installFileName: string;
  requiredForSetup: boolean;
}

export const RUNTIME_BINARIES: readonly BinarySpec[] = [
  {
    id: "client_loader",
    label: "ASA hot-reload client loader",
    srcRel: "client/target/release/asa_client_loader.dll",
    bundleRel: "bin/asa_client_loader.dll",
    installFileName: "asa_client_loader.dll",
    requiredForSetup: true,
  },
  {
    id: "client_prof",
    label: "ASA client performance & thin-stream payload",
    srcRel: "client/target/release/asa_client_prof.dll",
    bundleRel: "bin/asa_client_prof.dll",
    installFileName: "asa_client_prof.dll",
    requiredForSetup: true,
  },
  {
    id: "client_stream",
    label: "ASA local SteamPipe LRU proxy & mmap CAS",
    srcRel: "client-stream/target/release/asa-client-stream.exe",
    bundleRel: "bin/asa-client-stream.exe",
    installFileName: "asa-client-stream.exe",
    requiredForSetup: true,
  },
  {
    id: "ark_modsync",
    label: "ARK live mod auto-sync CLI",
    srcRel: "target/release/ark-modsync.exe",
    bundleRel: "bin/ark-modsync.exe",
    installFileName: "ark-modsync.exe",
    requiredForSetup: true,
  },
] as const;

export const ALLOWED_BUNDLE_PATHS: ReadonlySet<string> = new Set([
  "ark-installer.cmd",
  "config.json",
  "Play-Jon-ARK.cmd",
  "README.txt",
  "SHA256SUMS.txt",
  "slim-filelist.txt",
  ...RUNTIME_BINARIES.map((b) => b.bundleRel),
]);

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
  "nvngx_dlssd.dll",
  "nvngx_dlssg.dll",
  "sl.interposer.dll",
  "tbbmalloc.dll",
  "d3d12core.dll",
  "directml.dll",
  "onnxruntime.dll",
  "discord_partner_sdk.dll",
]);

export interface PackOptions {
  command: "pack";
  serverHost: string;
  modsyncUrl: string;
  outDir: string;
  game: SupportedGame;
  cacheMb: number;
  ramMb: number;
  originPort: number;
  proxyPort: number;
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

export type InstallThinCommand = PackOptions | SetupOptions;

export interface PackagedFileInfo {
  relPath: string;
  bytes: number;
  sha256: string;
}

export interface PackResult {
  outDir: string;
  dryRun: boolean;
  config: InstallerConfig;
  files: PackagedFileInfo[];
  missingBinaries: string[];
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

export interface SteamPullPlan {
  steamAppId: number;
  depotId: number;
  filelistPath: string;
  filelistEntries: number;
  installDir: string;
  depotDownloaderExe: string;
  argv: string[];
  footprintBreakdown: {
    coreFilesGib: number;
    pakchunk0BaseGib: number;
    headerSidecarKb: number;
    totalThinGib: number;
    stockFullGib: number;
    savedPercent: number;
  };
}

export interface RuntimeInstallResult {
  dryRun: boolean;
  runtimeDir: string;
  checksumPath: string;
  installedFiles: PackagedFileInfo[];
}

export interface ModsyncSyncSummary {
  eventsCount: number;
  modsCount: number;
  filesDownloaded: number;
  casHits: number;
  bytesDownloaded: number;
  generation: number | null;
  manifestSha256: string | null;
  mountedMods: string[];
  errors: string[];
}

export interface ModsyncSyncResult {
  dryRun: boolean;
  modsyncUrl: string;
  modsOutDir: string;
  argv: string[];
  summary: ModsyncSyncSummary;
}

export interface IniHealthResult {
  iniPath: string;
  exists: boolean;
  healthy: boolean;
  issuesBefore: IniVisualIssue[];
  fixedKeys: string[];
  issuesAfter: IniVisualIssue[];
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
  config: InstallerConfig;
  preflight: PreflightReport;
  steamPull: { skipped: boolean; executed: boolean; plan: SteamPullPlan };
  runtime: RuntimeInstallResult;
  modsync: ModsyncSyncResult;
  launcherPath: string;
  iniHealth: IniHealthResult;
  ready: ReadyInvariantReport;
}

export interface SetupDeps {
  preflightDeps?: PreflightProbeDeps;
  execImpl?: (argv: string[], opts?: { cwd?: string; quiet?: boolean }) => Promise<{ code: number; out: string; ms: number }>;
}

const USAGE = `install-thin — 1-click "From Nothing to Playing" thin-client bundler & friend installer (ASA / ASE)

USAGE:
  bun tools/install-thin.ts pack [--server ${DEFAULT_ASA_SERVER_HOST}] [--modsync ${DEFAULT_MODSYNC_URL}] [--out dist/ark-installer] [--game asa|ase] [--cache-mb 3072] [--ram-mb 512] [--dry-run] [--json]
  bun tools/install-thin.ts setup --config <path> --install-dir <dir> [--bundle-dir <dir>] [--dry-run] [--skip-steam] [--steam-user <user>] [--depot-downloader <path>] [--json]
`;

/** Normalize <host>[:port] with validation. */
export function normalizeServerHost(raw: string, defaultPort = DEFAULT_ASA_GAME_PORT): string {
  const trimmed = raw.trim();
  if (!trimmed) {
    throw new Failure(`--server cannot be empty (expected <ip:${defaultPort}>)`, 2);
  }
  const hasPort = /:\d+$/.test(trimmed);
  const full = hasPort ? trimmed : `${trimmed}:${defaultPort}`;
  const colon = full.lastIndexOf(":");
  const host = full.slice(0, colon).trim();
  const port = Number(full.slice(colon + 1));
  if (!host || /\s/.test(host) || !Number.isInteger(port) || port < 1 || port > 65535) {
    throw new Failure(`Invalid --server '${raw}' (expected <ip_or_host>[:port], e.g. ${DEFAULT_ASA_SERVER_HOST})`, 2);
  }
  return `${host}:${port}`;
}

export function defaultModsyncUrlForServer(serverHost: string): string {
  const host = serverHost.slice(0, serverHost.lastIndexOf(":"));
  return `http://${host}:8790`;
}

export function validateHttpUrl(raw: string, flagName: string): string {
  const trimmed = raw.trim().replace(/\/+$/, "");
  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    throw new Failure(`Invalid ${flagName} '${raw}' (expected http://host:port)`, 2);
  }
  if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
    throw new Failure(`Invalid ${flagName} '${raw}' (only http:// and https:// supported)`, 2);
  }
  return trimmed;
}

export function buildInstallerConfig(opts: {
  serverHost: string;
  modsyncUrl?: string;
  game?: SupportedGame;
  cacheMb?: number;
  ramMb?: number;
  originPort?: number;
  proxyPort?: number;
}): InstallerConfig {
  const game: SupportedGame = opts.game ?? "asa";
  const defaultPort = game === "asa" ? DEFAULT_ASA_GAME_PORT : DEFAULT_ASE_GAME_PORT;
  const serverHost = normalizeServerHost(opts.serverHost, defaultPort);
  const modsyncUrl = validateHttpUrl(
    opts.modsyncUrl ?? defaultModsyncUrlForServer(serverHost),
    "--modsync",
  );
  const isAsa = game === "asa";
  return {
    schemaVersion: 1,
    serverHost,
    modsyncUrl,
    game,
    steamAppId: isAsa ? 2399830 : 346110,
    depotId: isAsa ? 2399831 : 346111,
    cacheMb: opts.cacheMb ?? 3072,
    ramMb: opts.ramMb ?? 512,
    originPort: opts.originPort ?? 8089,
    proxyPort: opts.proxyPort ?? 8088,
    minFreeDiskGib: isAsa ? 32 : 8,
    slimInstallGib: isAsa ? 25.6 : 3.2,
    stockInstallGib: isAsa ? 212.5 : 338.5,
    headerSidecarKb: 700,
  };
}

export function validateInstallerConfig(raw: unknown): InstallerConfig {
  if (!raw || typeof raw !== "object") {
    throw new Failure("config.json must be a JSON object", 2);
  }
  const c = raw as Record<string, unknown>;
  if (typeof c.serverHost !== "string" || !c.serverHost.trim()) {
    throw new Failure("config.json missing valid 'serverHost'", 2);
  }
  if (typeof c.modsyncUrl !== "string" || !c.modsyncUrl.trim()) {
    throw new Failure("config.json missing valid 'modsyncUrl'", 2);
  }
  const game = c.game === "ase" ? "ase" : "asa";
  const defaultPort = game === "asa" ? DEFAULT_ASA_GAME_PORT : DEFAULT_ASE_GAME_PORT;
  const serverHost = normalizeServerHost(c.serverHost, defaultPort);
  const modsyncUrl = validateHttpUrl(c.modsyncUrl, "config.modsyncUrl");
  const numOr = (v: unknown, def: number, label: string): number => {
    if (v === undefined) return def;
    const n = Number(v);
    if (!Number.isFinite(n) || n <= 0) {
      throw new Failure(`config.json invalid numeric field '${label}': ${String(v)}`, 2);
    }
    return n;
  };
  const defaults = buildInstallerConfig({ serverHost, modsyncUrl, game });
  return {
    schemaVersion: 1,
    serverHost,
    modsyncUrl,
    game,
    steamAppId: numOr(c.steamAppId, defaults.steamAppId, "steamAppId"),
    depotId: numOr(c.depotId, defaults.depotId, "depotId"),
    cacheMb: numOr(c.cacheMb, defaults.cacheMb, "cacheMb"),
    ramMb: numOr(c.ramMb, defaults.ramMb, "ramMb"),
    originPort: numOr(c.originPort, defaults.originPort, "originPort"),
    proxyPort: numOr(c.proxyPort, defaults.proxyPort, "proxyPort"),
    minFreeDiskGib: numOr(c.minFreeDiskGib, defaults.minFreeDiskGib, "minFreeDiskGib"),
    slimInstallGib: numOr(c.slimInstallGib, defaults.slimInstallGib, "slimInstallGib"),
    stockInstallGib: numOr(c.stockInstallGib, defaults.stockInstallGib, "stockInstallGib"),
    headerSidecarKb: numOr(c.headerSidecarKb, defaults.headerSidecarKb, "headerSidecarKb"),
  };
}

export function parseInstallThinArgs(
  argv: string[],
  repoRoot: string = REPO_ROOT,
): InstallThinCommand {
  if (argv.length === 0 || argv[0] === "-h" || argv[0] === "--help") {
    throw new Failure(USAGE, 0);
  }
  const sub = argv[0];
  const rest = argv.slice(1);

  if (sub === "pack") {
    let serverRaw = "";
    let modsyncRaw: string | undefined;
    let outDir = path.join(repoRoot, "dist", "ark-installer");
    let game: SupportedGame = "asa";
    let cacheMb = 3072;
    let ramMb = 512;
    let originPort = 8089;
    let proxyPort = 8088;
    let dryRun = false;
    let json = false;

    for (let i = 0; i < rest.length; i++) {
      const a = rest[i];
      const next = () => {
        const v = rest[++i];
        if (v === undefined) throw new Failure(`Missing value for ${a}`, 2);
        return v;
      };
      if (a === "--server") serverRaw = next();
      else if (a === "--modsync") modsyncRaw = next();
      else if (a === "--out") {
        const v = next();
        outDir = path.isAbsolute(v) ? v : path.resolve(repoRoot, v);
      } else if (a === "--game") {
        const g = next().toLowerCase();
        if (g !== "asa" && g !== "ase") {
          throw new Failure(`Invalid --game '${g}' (expected asa|ase)`, 2);
        }
        game = g;
      } else if (a === "--cache-mb") cacheMb = Number(next());
      else if (a === "--ram-mb") ramMb = Number(next());
      else if (a === "--origin-port") originPort = Number(next());
      else if (a === "--proxy-port") proxyPort = Number(next());
      else if (a === "--dry-run") dryRun = true;
      else if (a === "--json") json = true;
      else if (a === "-h" || a === "--help") throw new Failure(USAGE, 0);
      else throw new Failure(`Unknown pack argument: ${a}`, 2);
    }

    const defaultPort = game === "asa" ? DEFAULT_ASA_GAME_PORT : DEFAULT_ASE_GAME_PORT;
    const serverHost = normalizeServerHost(serverRaw || DEFAULT_ASA_SERVER_HOST, defaultPort);
    const modsyncUrl = validateHttpUrl(
      modsyncRaw ?? defaultModsyncUrlForServer(serverHost),
      "--modsync",
    );
    if (!Number.isFinite(cacheMb) || cacheMb < 256) {
      throw new Failure(`Invalid --cache-mb '${cacheMb}' (must be >= 256)`, 2);
    }
    if (!Number.isFinite(ramMb) || ramMb < 64) {
      throw new Failure(`Invalid --ram-mb '${ramMb}' (must be >= 64)`, 2);
    }

    return {
      command: "pack",
      serverHost,
      modsyncUrl,
      outDir,
      game,
      cacheMb,
      ramMb,
      originPort,
      proxyPort,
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
        if (v === undefined) throw new Failure(`Missing value for ${a}`, 2);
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
      else if (a === "-h" || a === "--help") throw new Failure(USAGE, 0);
      else throw new Failure(`Unknown setup argument: ${a}`, 2);
    }

    if (!configPath) throw new Failure("setup requires --config <path>", 2);
    if (!installDir) throw new Failure("setup requires --install-dir <dir>", 2);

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

  throw new Failure(`Unknown subcommand '${sub}' (expected 'pack' or 'setup')\n\n${USAGE}`, 2);
}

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
    if (relPath.startsWith("/") || relPath.includes("..")) {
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

/** Strict legal compliance gate: proves ZERO copyrighted game files exist inside the installer bundle. */
export function auditBundleZeroGameFiles(bundleDir: string): {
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
    if (!ALLOWED_BUNDLE_PATHS.has(rel)) {
      violations.push(`Unexpected non-allowlisted file in redistributable bundle: ${rel}`);
    }
  }

  return { ok: violations.length === 0 && rels.length > 0, checked: rels.length, violations };
}

function loadSlimFilelistText(repoRoot: string): string {
  const src = path.join(repoRoot, "client-seed", "small-files.filelist.txt");
  if (existsSync(src)) {
    return readFileSync(src, "utf8").replace(/\r\n/g, "\n").trimEnd() + "\n";
  }
  return (
    [
      "ShooterGame/Binaries/Win64/ArkAscended.exe",
      "ShooterGame/Content/Paks/global.ucas",
      "ShooterGame/Content/Paks/global.utoc",
      "ShooterGame/Content/Paks/pakchunk0-Windows.pak",
      "ShooterGame/Content/Paks/pakchunk0-Windows.utoc",
      "ShooterGame/Content/Paks/pakchunk0optional-Windows.pak",
      "ShooterGame/Content/Paks/pakchunk0optional-Windows.ucas",
      "ShooterGame/Content/Paks/pakchunk0optional-Windows.utoc",
    ].join("\n") + "\n"
  );
}

/** Generate the 1 double-click Windows friend installer entrypoint (`ark-installer.cmd`). */
export function generateArkInstallerCmd(config: InstallerConfig): string {
  const psVerifyBundle =
    `$sha = [System.Security.Cryptography.SHA256]::Create(); $root = $env:BUNDLE_DIR; $sum = Join-Path $root 'SHA256SUMS.txt'; if (!(Test-Path $sum)) { Write-Error 'Missing SHA256SUMS.txt'; exit 2 }; $n = 0; foreach ($l in Get-Content $sum) { if ($l -match '^([0-9a-fA-F]{64})\\s+(.+)$') { $exp = $matches[1].ToLower(); $rel = $matches[2].Trim(); $full = Join-Path $root $rel; if (!(Test-Path $full)) { Write-Error ('Missing ' + $rel); exit 3 }; $fs = [System.IO.File]::OpenRead($full); try { $got = ([System.BitConverter]::ToString($sha.ComputeHash($fs))).Replace('-','').ToLower() } finally { $fs.Dispose() }; if ($got -ne $exp) { Write-Error ('SHA-256 mismatch on ' + $rel); exit 3 }; $n++ } }; if ($n -eq 0) { Write-Error 'Empty SHA256SUMS.txt'; exit 3 }; Write-Host ('  OK: Verified ' + $n + ' installer files bit-exact.')`;

  const psWriteRuntimeSums =
    `$sha = [System.Security.Cryptography.SHA256]::Create(); $dst = Join-Path $env:INSTALL_DIR 'ark-live'; $lines = @(); foreach ($f in (Get-ChildItem -File $dst | Where-Object { $_.Name -ne 'SHA256SUMS.txt' } | Sort-Object Name)) { $fs = [System.IO.File]::OpenRead($f.FullName); try { $h = ([System.BitConverter]::ToString($sha.ComputeHash($fs))).Replace('-','').ToLower() } finally { $fs.Dispose() }; $lines += ($h + '  ' + $f.Name) }; Set-Content -Path (Join-Path $dst 'SHA256SUMS.txt') -Value ($lines -join [Environment]::NewLine) -Encoding Ascii`;

  return [
    "@echo off",
    "setlocal EnableExtensions EnableDelayedExpansion",
    "title Jon's ARK Thin-Client 1-Click Installer",
    'set "BUNDLE_DIR=%~dp0"',
    'if "%BUNDLE_DIR:~-1%"=="\\" set "BUNDLE_DIR=%BUNDLE_DIR:~0,-1%"',
    'set "DEFAULT_INSTALL=%USERPROFILE%\\Games\\ARK-Thin"',
    "",
    "echo ============================================================",
    "echo   ARK Thin-Client 1-Click Installer (Zero-Piracy Steam Slim)",
    "echo ============================================================",
    `echo   Server:       ${config.serverHost}`,
    `echo   ModSync:      ${config.modsyncUrl}`,
    `echo   Disk needed:  ~${config.slimInstallGib} GiB (vs ${config.stockInstallGib} GiB stock Steam)`,
    "echo   Steam login:  Uses YOUR own Steam account (DepotDownloader)",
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
    "echo [1/4] Verifying installer bundle SHA-256 checksums...",
    `powershell -NoProfile -ExecutionPolicy Bypass -Command "${psVerifyBundle}"`,
    "if errorlevel 1 (",
    "  echo [ERROR] Checksum verification failed. Do NOT run a tampered bundle.",
    "  pause",
    "  exit /b 3",
    ")",
    "",
    "echo [2/4] Installing verified runtime binaries to %INSTALL_DIR%\\ark-live ...",
    'if not exist "%INSTALL_DIR%\\ark-live" mkdir "%INSTALL_DIR%\\ark-live"',
    'if not exist "%INSTALL_DIR%\\mods" mkdir "%INSTALL_DIR%\\mods"',
    'if not exist "%INSTALL_DIR%\\stream-cache" mkdir "%INSTALL_DIR%\\stream-cache"',
    'copy /Y "%BUNDLE_DIR%\\bin\\*" "%INSTALL_DIR%\\ark-live\\" >nul',
    'copy /Y "%BUNDLE_DIR%\\config.json" "%INSTALL_DIR%\\ark-live\\config.json" >nul',
    'copy /Y "%BUNDLE_DIR%\\Play-Jon-ARK.cmd" "%INSTALL_DIR%\\Play-Jon-ARK.cmd" >nul',
    `powershell -NoProfile -ExecutionPolicy Bypass -Command "${psWriteRuntimeSums}"`,
    "",
    "echo [3/4] Syncing active server mods via ark-modsync...",
    `"%INSTALL_DIR%\\ark-live\\ark-modsync.exe" sync --server "${config.modsyncUrl}" --out "%INSTALL_DIR%\\mods"`,
    "if errorlevel 1 (",
    "  echo [WARN] Could not reach mod sync server right now. Play-Jon-ARK.cmd will retry before launch.",
    ")",
    "",
    "echo [4/4] Checking Steam slim base files...",
    'if not exist "%INSTALL_DIR%\\ShooterGame\\Binaries\\Win64\\ArkAscended.exe" (',
    "  where DepotDownloader >nul 2>&1",
    "  if errorlevel 1 (",
    "    echo.",
    "    echo   Next: Sign into your Steam account with DepotDownloader (or copy from Steam) using:",
    `    echo     DepotDownloader -app ${config.steamAppId} -depot ${config.depotId} -filelist "%BUNDLE_DIR%\\slim-filelist.txt" -dir "%INSTALL_DIR%" -max-downloads 16`,
    "  ) else (",
    "    echo   Launching DepotDownloader with your own Steam account...",
    `    DepotDownloader -app ${config.steamAppId} -depot ${config.depotId} -filelist "%BUNDLE_DIR%\\slim-filelist.txt" -dir "%INSTALL_DIR%" -max-downloads 16`,
    "  )",
    ")",
    "",
    "echo.",
    "echo ============================================================",
    'echo   READY! Double-click "%INSTALL_DIR%\\Play-Jon-ARK.cmd" to play!',
    "echo ============================================================",
    "pause",
    "endlocal",
    "",
  ].join("\r\n");
}

/** Generate the 1-click daily launcher (`Play-Jon-ARK.cmd`) that syncs mods, checks INI, starts proxy, injects loader+payload, launches game, and cleans up on exit. */
export function generatePlayJonArkCmd(config: InstallerConfig, installDirOverride?: string): string {
  const installDirInit = installDirOverride
    ? `set "INSTALL_DIR=${installDirOverride}"`
    : [
        'set "INSTALL_DIR=%~dp0"',
        'if "%INSTALL_DIR:~-1%"=="\\" set "INSTALL_DIR=%INSTALL_DIR:~0,-1%"',
        'if not exist "%INSTALL_DIR%\\ark-live\\ark-modsync.exe" if exist "%USERPROFILE%\\Games\\ARK-Thin\\ark-live\\ark-modsync.exe" set "INSTALL_DIR=%USERPROFILE%\\Games\\ARK-Thin"',
      ].join("\r\n");

  const gameExe = config.game === "asa" ? "ArkAscended.exe" : "ShooterGame.exe";

  const psVerifyRuntime =
    `$sha = [System.Security.Cryptography.SHA256]::Create(); $root = $env:ARK_LIVE_DIR; $sum = Join-Path $root 'SHA256SUMS.txt'; foreach ($l in Get-Content $sum) { if ($l -match '^([0-9a-fA-F]{64})\\s+(.+)$') { $f = Join-Path $root $matches[2].Trim(); if (!(Test-Path $f)) { Write-Error ('Missing ' + $f); exit 3 }; $fs = [System.IO.File]::OpenRead($f); try { $got = ([System.BitConverter]::ToString($sha.ComputeHash($fs))).Replace('-','').ToLower() } finally { $fs.Dispose() }; if ($got -ne $matches[1].ToLower()) { Write-Error ('Tampered ' + $f); exit 3 } } }`;

  const psFixIni =
    `$p = $env:GUS_INI; $txt = Get-Content -Raw $p; $changed = $false; if ($txt -match '(?im)^bEnableFluidInteraction=False\\s*$') { $txt = $txt -replace '(?im)^bEnableFluidInteraction=False\\s*$', 'bEnableFluidInteraction=True'; $changed = $true }; foreach ($k in @('FoliageInteractionDistance','FoliageInteractionDistanceLimit','FoliageInteractionQuantityLimit')) { $txt = [regex]::Replace($txt, ('(?im)^(' + $k + ')=([0-9.]+)\\s*$'), { param($m) if ([double]$m.Groups[2].Value -lt 0.5) { $script:changed = $true; $m.Groups[1].Value + '=1.000000' } else { $m.Value } }) }; if ($changed) { Copy-Item $p ($p + '.bak') -Force; Set-Content -Path $p -Value $txt -NoNewline; Write-Host '  Fixed fluid/foliage INI settings.' } else { Write-Host '  OK: GameUserSettings.ini healthy.' }`;

  return [
    "@echo off",
    "setlocal EnableExtensions EnableDelayedExpansion",
    "title Play Jon's ARK Server",
    installDirInit,
    'set "ARK_LIVE_DIR=%INSTALL_DIR%\\ark-live"',
    'set "MODS_DIR=%INSTALL_DIR%\\mods"',
    'set "CACHE_DIR=%INSTALL_DIR%\\stream-cache"',
    'set "WIN64_DIR=%INSTALL_DIR%\\ShooterGame\\Binaries\\Win64"',
    `set "GAME_EXE=%WIN64_DIR%\\${gameExe}"`,
    'set "GUS_INI=%INSTALL_DIR%\\ShooterGame\\Saved\\Config\\Windows\\GameUserSettings.ini"',
    'set "UTOC_PATH=%INSTALL_DIR%\\ShooterGame\\Content\\Paks\\pakchunk99-Windows.utoc"',
    `set "SERVER_HOST=${config.serverHost}"`,
    `set "MODSYNC_URL=${config.modsyncUrl}"`,
    `set "ORIGIN_PORT=${config.originPort}"`,
    `set "PROXY_PORT=${config.proxyPort}"`,
    `set "CACHE_MB=${config.cacheMb}"`,
    `set "RAM_MB=${config.ramMb}"`,
    'set "PROXY_PID="',
    'set "GAME_EXIT=0"',
    "",
    "echo ============================================================",
    "echo   Play Jon's ARK Server (Thin Streaming + Live Auto-Mods)",
    "echo   Server:  %SERVER_HOST%",
    "echo   ModSync: %MODSYNC_URL%",
    "echo ============================================================",
    "",
    'if exist "%ARK_LIVE_DIR%\\SHA256SUMS.txt" (',
    "  echo [1/5] Verifying runtime binary SHA-256 integrity...",
    `  powershell -NoProfile -ExecutionPolicy Bypass -Command "${psVerifyRuntime}"`,
    "  if errorlevel 1 (",
    "    echo [ERROR] Runtime integrity check failed! Re-run ark-installer.cmd.",
    "    pause",
    "    exit /b 3",
    "  )",
    ")",
    "",
    "echo [2/5] Syncing server mods via ark-modsync...",
    'if not exist "%MODS_DIR%" mkdir "%MODS_DIR%"',
    '"%ARK_LIVE_DIR%\\ark-modsync.exe" sync --server "%MODSYNC_URL%" --out "%MODS_DIR%"',
    "if errorlevel 1 (",
    "  echo [ERROR] Mod sync failed! Check your connection to %MODSYNC_URL%.",
    "  pause",
    "  exit /b 1",
    ")",
    "",
    "echo [3/5] Checking GameUserSettings.ini fluid and foliage settings...",
    'if exist "%GUS_INI%" (',
    `  powershell -NoProfile -ExecutionPolicy Bypass -Command "${psFixIni}"`,
    ")",
    "",
    "echo [4/5] Starting local SteamPipe CDN proxy + 4.7us mmap CAS...",
    'if not exist "%CACHE_DIR%" mkdir "%CACHE_DIR%"',
    'if exist "%UTOC_PATH%" (',
    '  for /f "usebackq delims=" %%P in (`powershell -NoProfile -ExecutionPolicy Bypass -Command "$p = Start-Process -FilePath \'%ARK_LIVE_DIR%\\asa-client-stream.exe\' -ArgumentList @(\'proxy\',\'--utoc\',\'%UTOC_PATH%\',\'--origin\',\'http://127.0.0.1:%ORIGIN_PORT%\',\'--cache-dir\',\'%CACHE_DIR%\',\'--cache-mb\',\'%CACHE_MB%\',\'--ram-mb\',\'%RAM_MB%\',\'--bind\',\'127.0.0.1:%PROXY_PORT%\',\'--force-origin\') -WindowStyle Hidden -PassThru; Write-Output $p.Id"`) do set "PROXY_PID=%%P"',
    '  powershell -NoProfile -ExecutionPolicy Bypass -Command "$deadline = (Get-Date).AddSeconds(20); while ((Get-Date) -lt $deadline) { try { $r = Invoke-WebRequest -UseBasicParsing -Uri \'http://127.0.0.1:%PROXY_PORT%/health\' -TimeoutSec 2; if ($r.StatusCode -eq 200) { exit 0 } } catch {}; Start-Sleep -Milliseconds 100 }; exit 1"',
    "  if errorlevel 1 (",
    "    echo [WARN] Local stream proxy did not report healthy on port %PROXY_PORT% (continuing).",
    "  )",
    ")",
    "",
    "echo [5/5] Installing hot-reload loader + launching game into %SERVER_HOST%...",
    'if not exist "%GAME_EXE%" (',
    `  echo [ERROR] ${gameExe} not found at "%GAME_EXE%". Run ark-installer.cmd first.`,
    '  set "GAME_EXIT=2"',
    "  goto :cleanup",
    ")",
    'copy /Y "%ARK_LIVE_DIR%\\asa_client_loader.dll" "%WIN64_DIR%\\VERSION.dll" >nul',
    'copy /Y "%ARK_LIVE_DIR%\\asa_client_prof.dll" "%WIN64_DIR%\\asa_client_payload.dll" >nul',
    "",
    'set "ASA_ALLOW_LOCAL_MP=1"',
    'set "ASA_CONNECT_URL=%SERVER_HOST%"',
    'set "ASA_VIRTUAL_UCAS_URL=http://127.0.0.1:%PROXY_PORT%/ucas/pakchunk99-Windows"',
    'set "ASA_VIRTUAL_UCAS_FILE=pakchunk99-Windows.ucas"',
    'set "ASA_VIRTUAL_UCAS_CACHE_DIR=%CACHE_DIR%"',
    'set "ASA_VIRTUAL_UCAS_UTOC_PATH=%UTOC_PATH%"',
    "",
    'pushd "%WIN64_DIR%"',
    `"%GAME_EXE%" -NoBattlEye -NOSPLASH -NoHangDetection`,
    "set GAME_EXIT=%ERRORLEVEL%",
    "popd",
    "",
    ":cleanup",
    "echo Cleaning up session loader and local proxy...",
    'if not "%PROXY_PID%"=="" taskkill /PID %PROXY_PID% /T /F >nul 2>&1',
    'if exist "%WIN64_DIR%\\VERSION.dll" del /F /Q "%WIN64_DIR%\\VERSION.dll" >nul 2>&1',
    'if exist "%WIN64_DIR%\\asa_client_payload.dll" del /F /Q "%WIN64_DIR%\\asa_client_payload.dll" >nul 2>&1',
    'del /F /Q "%WIN64_DIR%\\asa_client_payload.active.*.dll" >nul 2>&1',
    "endlocal",
    "exit /b %GAME_EXIT%",
    "",
  ].join("\r\n");
}

export function generateBundleReadmeTxt(
  config: InstallerConfig,
  includedBins: string[],
  missingBins: string[],
): string {
  const lines = [
    "ARK Thin-Client 1-Click Friend Installer",
    "========================================",
    "",
    `Server:       ${config.serverHost}`,
    `Mod Sync:     ${config.modsyncUrl}`,
    `Game:         ${config.game.toUpperCase()} (Steam AppID ${config.steamAppId}, Depot ${config.depotId})`,
    `Install Size: ~${config.slimInstallGib} GiB (saves ~${(config.stockInstallGib - config.slimInstallGib).toFixed(1)} GiB vs ${config.stockInstallGib} GiB stock)`,
    "",
    "3-Step Quick Start:",
    "  1. Unzip this folder anywhere on your PC.",
    "  2. Double-click ark-installer.cmd (uses YOUR own Steam account — zero pirated game files).",
    "  3. Double-click Play-Jon-ARK.cmd whenever you want to play (auto-syncs mods & connects).",
    "",
    "Included Runtime Binaries (all verified via SHA256SUMS.txt):",
    ...includedBins.map((b) => `  - ${b}`),
  ];
  if (missingBins.length > 0) {
    lines.push("", "Not Present at Pack Time:", ...missingBins.map((b) => `  - ${b}`));
  }
  lines.push(
    "",
    "Legal Notice:",
    "  This bundle contains ZERO copyrighted ARK/Unreal game files.",
    "  All game files are downloaded directly from Valve Steam CDN with your own Steam license.",
    "",
  );
  return lines.join("\r\n");
}

/** Subcommand 1: Assemble the clean, zero-game-file redistributable installer bundle. */
export function packInstallerBundle(opts: PackOptions): PackResult {
  const config = buildInstallerConfig({
    serverHost: opts.serverHost,
    modsyncUrl: opts.modsyncUrl,
    game: opts.game,
    cacheMb: opts.cacheMb,
    ramMb: opts.ramMb,
    originPort: opts.originPort,
    proxyPort: opts.proxyPort,
  });

  const presentBins: Array<{ spec: BinarySpec; srcPath: string }> = [];
  const missingBinaries: string[] = [];

  for (const spec of RUNTIME_BINARIES) {
    const srcPath = path.join(opts.repoRoot, spec.srcRel);
    if (existsSync(srcPath)) {
      presentBins.push({ spec, srcPath });
    } else {
      missingBinaries.push(`${spec.bundleRel} (${srcPath})`);
    }
  }

  const configJsonText = JSON.stringify(config, null, 2) + "\n";
  const installerCmdText = generateArkInstallerCmd(config);
  const playCmdText = generatePlayJonArkCmd(config);
  const slimFilelistText = loadSlimFilelistText(opts.repoRoot);
  const readmeText = generateBundleReadmeTxt(
    config,
    presentBins.map((b) => b.spec.bundleRel),
    missingBinaries,
  );
  const checksumFile = path.join(opts.outDir, "SHA256SUMS.txt");

  if (opts.dryRun) {
    const planned: PackagedFileInfo[] = [
      {
        relPath: "Play-Jon-ARK.cmd",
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
      {
        relPath: "slim-filelist.txt",
        bytes: Buffer.byteLength(slimFilelistText, "utf8"),
        sha256: sha256Buffer(Buffer.from(slimFilelistText, "utf8")),
      },
    ].sort((a, b) => a.relPath.localeCompare(b.relPath));

    return {
      outDir: opts.outDir,
      dryRun: true,
      config,
      files: planned,
      missingBinaries,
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
  writeFileSync(path.join(opts.outDir, "Play-Jon-ARK.cmd"), playCmdText, "utf8");
  writeFileSync(path.join(opts.outDir, "slim-filelist.txt"), slimFilelistText, "utf8");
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

  const compliance = auditBundleZeroGameFiles(opts.outDir);

  return {
    outDir: opts.outDir,
    dryRun: false,
    config,
    files,
    missingBinaries,
    totalBytes: files.reduce((acc, f) => acc + f.bytes, 0),
    checksumFile,
    compliance,
  };
}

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
    "C:\\Users\\Jk101\\asa-server\\depotdownloader\\DepotDownloader.exe",
  ].filter(Boolean) as string[];
  for (const c of candidates) {
    if (existsSync(c)) return c;
  }
  return null;
}

/** Stage 1: Deterministic system & disk preflight check. */
export function probePreflight(
  installDir: string,
  config: InstallerConfig,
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
      `Insufficient free disk space at ${installDir}: ${freeGib ?? "unknown"} GiB free, need >= ${config.minFreeDiskGib} GiB (vs ${config.stockInstallGib} GiB stock)`,
    );
  }
  if (!gpu.available) {
    warnings.push(`GPU probe unavailable: ${gpu.detail}`);
  } else if (gpu.vramMib < 6000) {
    warnings.push(`GPU ${gpu.name} reports ${gpu.vramMib} MiB VRAM (< 6144 MiB recommended for ASA)`);
  }
  if (!steamPath) {
    warnings.push("Steam executable not found in standard location (still works via DepotDownloader login)");
  }
  if (!depotPath && !opts.skipSteam) {
    errors.push(
      "DepotDownloader not found on PATH or --depot-downloader (required to pull slim base with your Steam account; pass --skip-steam if game files are already present)",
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
      savedGib: Number((config.stockInstallGib - config.slimInstallGib).toFixed(1)),
      ok: diskOk,
    },
    gpu,
    steam: { found: steamPath !== null, path: steamPath },
    depotDownloader: { found: depotPath !== null, path: depotPath },
  };
}

/** Stage 2: Build exact DepotDownloader slim base pull plan (100% friend's own Steam account). */
export function planSteamSlimPull(
  config: InstallerConfig,
  installDir: string,
  bundleDir: string,
  opts: { steamUser?: string; depotDownloaderPath?: string } = {},
): SteamPullPlan {
  const filelistPath = path.join(bundleDir, "slim-filelist.txt");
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

  const coreFilesGib = config.game === "asa" ? 2.74 : 0.54;
  const pakchunk0BaseGib = config.game === "asa" ? 22.86 : 2.66;
  const totalThinGib = config.slimInstallGib;
  const stockFullGib = config.stockInstallGib;
  const savedPercent = Number((((stockFullGib - totalThinGib) / stockFullGib) * 100).toFixed(1));

  return {
    steamAppId: config.steamAppId,
    depotId: config.depotId,
    filelistPath,
    filelistEntries,
    installDir,
    depotDownloaderExe: depotExe,
    argv,
    footprintBreakdown: {
      coreFilesGib,
      pakchunk0BaseGib,
      headerSidecarKb: config.headerSidecarKb,
      totalThinGib,
      stockFullGib,
      savedPercent,
    },
  };
}

/** Stage 3: Fail-closed verification of bundle SHA256SUMS.txt + verified copy into <install-dir>\ark-live\. */
export function installRuntimeBinaries(
  bundleDir: string,
  installDir: string,
  dryRun: boolean,
): RuntimeInstallResult {
  const requiredBundleRels = RUNTIME_BINARIES.filter((b) => b.requiredForSetup).map(
    (b) => b.bundleRel,
  );
  const check = verifySha256SumsFile(
    bundleDir,
    path.join(bundleDir, "SHA256SUMS.txt"),
    requiredBundleRels,
  );
  if (!check.ok) {
    throw new Failure(
      `Bundle SHA-256 verification FAILED (fail-closed, zero files copied):\n  - ${check.errors.join("\n  - ")}`,
      3,
    );
  }

  const runtimeDir = path.join(installDir, "ark-live");
  const checksumPath = path.join(runtimeDir, "SHA256SUMS.txt");

  if (dryRun) {
    const planned: PackagedFileInfo[] = RUNTIME_BINARIES.map((b) => {
      const src = path.join(bundleDir, b.bundleRel);
      return {
        relPath: b.installFileName,
        bytes: statSync(src).size,
        sha256: sha256File(src),
      };
    });
    return { dryRun: true, runtimeDir, checksumPath, installedFiles: planned };
  }

  mkdirSync(runtimeDir, { recursive: true });
  mkdirSync(path.join(installDir, "mods"), { recursive: true });
  mkdirSync(path.join(installDir, "stream-cache"), { recursive: true });

  const installedFiles: PackagedFileInfo[] = [];
  for (const bin of RUNTIME_BINARIES) {
    const src = path.join(bundleDir, bin.bundleRel);
    const dest = path.join(runtimeDir, bin.installFileName);
    const expectedHash = sha256File(src);
    copyFileSync(src, dest);
    const copiedHash = sha256File(dest);
    if (copiedHash !== expectedHash) {
      throw new Failure(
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

  return { dryRun: false, runtimeDir, checksumPath, installedFiles };
}

/** Parse structured JSONL output emitted by `ark-modsync sync`. */
export function parseModsyncJsonl(stdout: string): ModsyncSyncSummary {
  let eventsCount = 0;
  let modsCount = 0;
  let filesDownloaded = 0;
  let casHits = 0;
  let bytesDownloaded = 0;
  let generation: number | null = null;
  let manifestSha256: string | null = null;
  const mountedMods: string[] = [];
  const errors: string[] = [];

  for (const rawLine of stdout.split(/\r?\n/)) {
    const line = rawLine.trim();
    if (!line.startsWith("{")) continue;
    let obj: Record<string, unknown>;
    try {
      obj = JSON.parse(line) as Record<string, unknown>;
    } catch {
      continue;
    }
    eventsCount++;
    const ev = obj.event;
    if (ev === "mounted" && typeof obj.mod_id === "string") {
      mountedMods.push(obj.mod_id);
    } else if (ev === "up_to_date") {
      modsCount = Number(obj.mods ?? mountedMods.length);
      filesDownloaded = Number(obj.files_downloaded ?? 0);
      casHits = Number(obj.cas_hits ?? 0);
      bytesDownloaded = Number(obj.bytes_downloaded ?? 0);
      generation = typeof obj.generation === "number" ? obj.generation : null;
      manifestSha256 = typeof obj.manifest_sha256 === "string" ? obj.manifest_sha256 : null;
    } else if (ev === "error") {
      errors.push(`${String(obj.stage ?? "sync")}: ${String(obj.message ?? "unknown error")}`);
    }
  }

  if (modsCount === 0 && mountedMods.length > 0) {
    modsCount = mountedMods.length;
  }

  return {
    eventsCount,
    modsCount,
    filesDownloaded,
    casHits,
    bytesDownloaded,
    generation,
    manifestSha256,
    mountedMods,
    errors,
  };
}

/** Stage 4: Run verified `ark-modsync.exe sync` against the server's modsync endpoint. */
export async function syncServerMods(opts: {
  arkModsyncExe: string;
  modsyncUrl: string;
  modsOutDir: string;
  dryRun: boolean;
  execImpl?: SetupDeps["execImpl"];
}): Promise<ModsyncSyncResult> {
  const argv = [opts.arkModsyncExe, "sync", "--server", opts.modsyncUrl, "--out", opts.modsOutDir];
  if (opts.dryRun) {
    return {
      dryRun: true,
      modsyncUrl: opts.modsyncUrl,
      modsOutDir: opts.modsOutDir,
      argv,
      summary: {
        eventsCount: 0,
        modsCount: 0,
        filesDownloaded: 0,
        casHits: 0,
        bytesDownloaded: 0,
        generation: null,
        manifestSha256: null,
        mountedMods: [],
        errors: [],
      },
    };
  }

  mkdirSync(opts.modsOutDir, { recursive: true });
  const runner = opts.execImpl ?? ((a, o) => exec(a, o));
  const res = await runner(argv, { quiet: true });
  const summary = parseModsyncJsonl(res.out);
  if (summary.errors.length > 0) {
    throw new Failure(`ark-modsync reported sync errors: ${summary.errors.join("; ")}`, 1);
  }
  return {
    dryRun: false,
    modsyncUrl: opts.modsyncUrl,
    modsOutDir: opts.modsOutDir,
    argv,
    summary,
  };
}

/** Stage 5a: Audit and auto-repair GameUserSettings.ini fluid/foliage visual settings. */
export function verifyAndRepairGameUserSettings(
  installDir: string,
  dryRun: boolean,
): IniHealthResult {
  const iniPath = path.join(
    installDir,
    "ShooterGame",
    "Saved",
    "Config",
    "Windows",
    "GameUserSettings.ini",
  );
  if (!existsSync(iniPath)) {
    return {
      iniPath,
      exists: false,
      healthy: true,
      issuesBefore: [],
      fixedKeys: [],
      issuesAfter: [],
    };
  }
  const raw = readFileSync(iniPath, "utf8");
  const issuesBefore = auditGameUserSettingsIni(raw);
  if (issuesBefore.length === 0) {
    return {
      iniPath,
      exists: true,
      healthy: true,
      issuesBefore: [],
      fixedKeys: [],
      issuesAfter: [],
    };
  }
  if (dryRun) {
    return {
      iniPath,
      exists: true,
      healthy: false,
      issuesBefore,
      fixedKeys: [],
      issuesAfter: issuesBefore,
    };
  }
  const backupPath = `${iniPath}.ark-installer-backup`;
  if (!existsSync(backupPath)) {
    writeFileSync(backupPath, raw, "utf8");
  }
  const fixed = fixGameUserSettingsIniContent(raw, issuesBefore);
  writeFileSync(iniPath, fixed.updated, "utf8");
  const issuesAfter = auditGameUserSettingsIni(fixed.updated);
  return {
    iniPath,
    exists: true,
    healthy: issuesAfter.length === 0,
    issuesBefore,
    fixedKeys: fixed.fixedKeys,
    issuesAfter,
  };
}

/** Stage 5b: Verify every ready-to-play invariant on disk. */
export function verifyReadyInvariants(
  installDir: string,
  config: InstallerConfig,
  expectModsSynced: boolean,
  modsyncSummary?: ModsyncSyncSummary,
): ReadyInvariantReport {
  const checks: Array<{ name: string; ok: boolean; detail: string }> = [];
  const runtimeDir = path.join(installDir, "ark-live");
  const requiredInstallFiles = RUNTIME_BINARIES.map((b) => b.installFileName);

  // 1. All runtime binaries present
  const missingRuntime = requiredInstallFiles.filter(
    (f) => !existsSync(path.join(runtimeDir, f)),
  );
  checks.push({
    name: "runtime binaries present",
    ok: missingRuntime.length === 0,
    detail:
      missingRuntime.length === 0
        ? `${requiredInstallFiles.length}/${requiredInstallFiles.length} runtime files present`
        : `missing: ${missingRuntime.join(", ")}`,
  });

  // 2. Installed runtime SHA-256 verification
  const shaCheck = verifySha256SumsFile(
    runtimeDir,
    path.join(runtimeDir, "SHA256SUMS.txt"),
    requiredInstallFiles,
  );
  checks.push({
    name: "runtime SHA-256 valid",
    ok: shaCheck.ok,
    detail: shaCheck.ok
      ? `${shaCheck.checked} files verified against ark-live/SHA256SUMS.txt`
      : shaCheck.errors.join("; "),
  });

  // 3. Play-Jon-ARK.cmd generated & well-formed
  const launcherPath = path.join(installDir, "Play-Jon-ARK.cmd");
  let launcherOk = false;
  let launcherDetail = `missing ${launcherPath}`;
  if (existsSync(launcherPath)) {
    const txt = readFileSync(launcherPath, "utf8");
    const hasModsync = txt.includes("ark-modsync.exe");
    const hasStream = txt.includes("asa-client-stream.exe");
    const hasNoBe = txt.includes("-NoBattlEye");
    const hasServer = txt.includes(config.serverHost);
    launcherOk = hasModsync && hasStream && hasNoBe && hasServer;
    launcherDetail = launcherOk
      ? `Play-Jon-ARK.cmd verified (server=${config.serverHost}, modsync+stream+NoBattlEye)`
      : `Play-Jon-ARK.cmd missing required directives`;
  }
  checks.push({ name: "Play-Jon-ARK.cmd valid", ok: launcherOk, detail: launcherDetail });

  // 4. Mods directory, ark-modsync CAS/active structure, and mounted mod folders
  const modsDir = path.join(installDir, "mods");
  const modsActiveDir = path.join(modsDir, "active");
  const modsCasDir = path.join(modsDir, ".cas");
  let modsOk = existsSync(modsDir);
  let modsDetail = `mods/ directory ready`;
  if (expectModsSynced) {
    const missingMounted = (modsyncSummary?.mountedMods ?? []).filter(
      (id) => !existsSync(path.join(modsActiveDir, id)),
    );
    const hasCasAndActive = existsSync(modsActiveDir) && existsSync(modsCasDir);
    const hasManifestSha = !modsyncSummary || modsyncSummary.manifestSha256 !== null;
    modsOk = hasCasAndActive && hasManifestSha && missingMounted.length === 0;
    if (modsOk) {
      modsDetail = `ark-modsync verified (${modsyncSummary?.modsCount ?? 0} mods in mods/active + .cas, manifest=${(modsyncSummary?.manifestSha256 ?? "ok").slice(0, 12)})`;
    } else if (!hasCasAndActive) {
      modsDetail = `missing ark-modsync directories (${modsActiveDir} or ${modsCasDir})`;
    } else if (!hasManifestSha) {
      modsDetail = `ark-modsync did not emit up_to_date manifest_sha256`;
    } else {
      modsDetail = `missing mounted mod dirs: ${missingMounted.join(", ")}`;
    }
  }
  checks.push({
    name: "mods synced & verified",
    ok: modsOk,
    detail: modsDetail,
  });

  // 5. GameUserSettings.ini visual health
  const iniPath = path.join(
    installDir,
    "ShooterGame",
    "Saved",
    "Config",
    "Windows",
    "GameUserSettings.ini",
  );
  let iniOk = true;
  let iniDetail = "stock defaults (file not yet created)";
  if (existsSync(iniPath)) {
    const issues = auditGameUserSettingsIni(readFileSync(iniPath, "utf8"));
    iniOk = issues.length === 0;
    iniDetail = iniOk
      ? "0 fluid/foliage regressions"
      : `${issues.length} visual issue(s): ${issues.map((i) => i.key).join(", ")}`;
  }
  checks.push({ name: "GameUserSettings.ini healthy", ok: iniOk, detail: iniDetail });

  const errors = checks.filter((c) => !c.ok).map((c) => `${c.name}: ${c.detail}`);
  return { ok: errors.length === 0, checks, errors };
}

/** Subcommand 2: Execute deterministic 5-stage friend onboarding flow. */
export async function runSetupFlow(
  opts: SetupOptions,
  deps: SetupDeps = {},
): Promise<SetupResult> {
  if (!existsSync(opts.configPath)) {
    throw new Failure(`Missing config file: ${opts.configPath}`, 2);
  }
  let rawConfig: unknown;
  try {
    rawConfig = JSON.parse(readFileSync(opts.configPath, "utf8"));
  } catch (err) {
    throw new Failure(
      `Failed to parse ${opts.configPath}: ${err instanceof Error ? err.message : String(err)}`,
      2,
    );
  }
  const config = validateInstallerConfig(rawConfig);
  const bundleDir = opts.bundleDir ?? path.dirname(opts.configPath);

  // Stage 1: Preflight
  const preflight = probePreflight(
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
    throw new Failure(`Preflight checks failed:\n  - ${preflight.errors.join("\n  - ")}`, 2);
  }

  // Stage 2: Steam Ownership & Slim Base Pull
  const steamPlan = planSteamSlimPull(config, opts.installDir, bundleDir, {
    steamUser: opts.steamUser,
    depotDownloaderPath: preflight.depotDownloader.path ?? opts.depotDownloaderPath,
  });
  let steamExecuted = false;
  if (!opts.skipSteam && !opts.dryRun) {
    if (!existsSync(steamPlan.filelistPath)) {
      throw new Failure(`Missing slim filelist for DepotDownloader: ${steamPlan.filelistPath}`, 2);
    }
    mkdirSync(opts.installDir, { recursive: true });
    const runner = deps.execImpl ?? ((a, o) => exec(a, o));
    await runner(steamPlan.argv, { cwd: opts.installDir, quiet: false });
    steamExecuted = true;
  }

  // Stage 3: Install Thin Streaming + Live Hot-Reload Runtime (fail-closed SHA-256)
  const runtime = installRuntimeBinaries(bundleDir, opts.installDir, opts.dryRun);

  // Stage 4: Auto-Sync Server Mods
  const installedModsyncExe = path.join(opts.installDir, "ark-live", "ark-modsync.exe");
  const modsOutDir = path.join(opts.installDir, "mods");
  const modsync = await syncServerMods({
    arkModsyncExe: installedModsyncExe,
    modsyncUrl: config.modsyncUrl,
    modsOutDir,
    dryRun: opts.dryRun,
    execImpl: deps.execImpl,
  });

  // Stage 5: Create 1-Click Play Launcher & Verify Ready
  const launcherPath = path.join(opts.installDir, "Play-Jon-ARK.cmd");
  if (!opts.dryRun) {
    const launcherContent = generatePlayJonArkCmd(config);
    writeFileSync(launcherPath, launcherContent, "utf8");
  }
  const iniHealth = verifyAndRepairGameUserSettings(opts.installDir, opts.dryRun);
  const ready = opts.dryRun
    ? {
        ok: true,
        checks: [{ name: "dry-run validated", ok: true, detail: "no files written" }],
        errors: [],
      }
    : verifyReadyInvariants(opts.installDir, config, true, modsync.summary);

  if (!opts.dryRun && !ready.ok) {
    throw new Failure(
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
    steamPull: { skipped: opts.skipSteam || opts.dryRun, executed: steamExecuted, plan: steamPlan },
    runtime,
    modsync,
    launcherPath,
    iniHealth,
    ready,
  };
}

if (import.meta.main) {
  await main("install-thin", async (argv) => {
    let cmd: InstallThinCommand;
    try {
      cmd = parseInstallThinArgs(argv, REPO_ROOT);
    } catch (e) {
      if (e instanceof Failure && e.code === 0) {
        console.log(e.message);
        process.exit(0);
      }
      throw e;
    }

    if (cmd.command === "pack") {
      const result = await step(
        cmd.dryRun ? "plan dist/ark-installer (--dry-run)" : "pack dist/ark-installer bundle",
        () => packInstallerBundle(cmd),
      );

      if (cmd.dryRun) {
        await verify("dry-run bundle plan validated with zero game files", () =>
          result.compliance.ok ? true : result.compliance.violations.join("; "),
        );
      } else {
        const sha = await step("verify bundle SHA256SUMS.txt", () =>
          verifySha256SumsFile(result.outDir),
        );
        await verify("all bundled files match SHA256SUMS.txt", () =>
          sha.ok ? true : sha.errors.join("; "),
        );
        await verify("bundle contains ZERO copyrighted game files", () =>
          result.compliance.ok ? true : result.compliance.violations.join("; "),
        );
      }

      if (cmd.json) {
        console.log(JSON.stringify(result, null, 2));
      } else {
        const mib = (result.totalBytes / (1024 * 1024)).toFixed(2);
        console.log(
          `\nark-installer ${cmd.dryRun ? "(dry-run)" : "ready"}: ${result.outDir} (${result.files.length} files, ${mib} MiB, 0 game files)`,
        );
        for (const f of result.files) {
          console.log(`  ${f.sha256.slice(0, 12)}  ${String(f.bytes).padStart(9)} B  ${f.relPath}`);
        }
        if (result.missingBinaries.length > 0) {
          console.log(`  missing optional release binaries: ${result.missingBinaries.join(", ")}`);
        }
      }
      return;
    }

    // setup subcommand
    const res = await step("run 5-stage thin-client setup", () => runSetupFlow(cmd));
    await verify("thin-client installation verified ready to play", () =>
      res.ready.ok ? true : res.ready.errors.join("; "),
    );

    if (cmd.json) {
      console.log(JSON.stringify(res, null, 2));
    } else {
      console.log(`\nARK thin-client setup ${cmd.dryRun ? "(dry-run)" : "COMPLETE"}: ${res.installDir}`);
      console.log(`  Server:   ${res.config.serverHost}`);
      console.log(`  ModSync:  ${res.config.modsyncUrl} (${res.modsync.summary.modsCount} mods, ${res.modsync.summary.filesDownloaded} files downloaded)`);
      console.log(`  Runtime:  ${res.runtime.installedFiles.length} verified files in ${res.runtime.runtimeDir}`);
      console.log(`  Launcher: ${res.launcherPath}`);
    }
  });
}
