// thin-core.ts — Shared install-thin core for the ASA (asa-render/tools/install-thin.ts) and
// ASE (ark-render/tools/install-ase-thin.ts) thin-client installers.
// SHA-256 hashing/tree-walk reuse tools/kit/fs.ts. Fail-closed SHA verification semantics are
// preserved per engine: parseSha256SumsCore takes a variant because ASA rejects any ".." substring
// in a path while ASE rejects drive-letter prefixes and ".." path segments. Error factories keep
// each engine's error type (ASA Failure vs ASE InstallerError) and exact message texts.
import { existsSync, readFileSync, statfsSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { sha256Buffer, sha256File, walkFilesSorted } from "./fs.ts";
export { sha256Buffer, sha256File, walkFilesSorted };

export interface PackagedFileInfo {
  relPath: string;
  bytes: number;
  sha256: string;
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

export interface ReadyInvariantReport {
  ok: boolean;
  checks: Array<{ name: string; ok: boolean; detail: string }>;
  errors: string[];
}

export type ThinErrorFactory = (message: string, code: number) => Error;

/** Normalize <host>[:port] with validation. `makeError` preserves the engine error type. */
export function normalizeServerHostCore(
  raw: string,
  opts: { defaultPort: number; emptyHint: string; invalidExample: string; makeError: ThinErrorFactory },
): string {
  const trimmed = raw.trim();
  if (!trimmed) {
    throw opts.makeError(`--server cannot be empty (${opts.emptyHint})`, 2);
  }
  const hasPort = /:\d+$/.test(trimmed);
  const full = hasPort ? trimmed : `${trimmed}:${opts.defaultPort}`;
  const colon = full.lastIndexOf(":");
  const host = full.slice(0, colon).trim();
  const port = Number(full.slice(colon + 1));
  if (!host || /\s/.test(host) || !Number.isInteger(port) || port < 1 || port > 65535) {
    throw opts.makeError(`Invalid --server '${raw}' (expected <ip_or_host>[:port], e.g. ${opts.invalidExample})`, 2);
  }
  return `${host}:${port}`;
}

export function validateHttpUrlCore(
  raw: string,
  flagName: string,
  opts: { invalidHint: string; requireHostname: boolean; makeError: ThinErrorFactory },
): string {
  const trimmed = raw.trim().replace(/\/+$/, "");
  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    throw opts.makeError(`Invalid ${flagName} '${raw}' (${opts.invalidHint})`, 2);
  }
  if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
    throw opts.makeError(`Invalid ${flagName} '${raw}' (only http:// and https:// supported)`, 2);
  }
  if (opts.requireHostname && !parsed.hostname) {
    throw opts.makeError(`Invalid ${flagName} '${raw}' (missing hostname)`, 2);
  }
  return trimmed;
}

export function parseSha256SumsCore(
  content: string,
  variant: "asa" | "ase",
): {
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
    const unsafe =
      variant === "ase"
        ? relPath.startsWith("/") || /^[A-Za-z]:/.test(relPath) || relPath.split("/").includes("..")
        : relPath.startsWith("/") || relPath.includes("..");
    if (unsafe) {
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

export function verifySha256SumsFileCore(
  rootDir: string,
  checksumFile: string,
  requiredRels: string[],
  variant: "asa" | "ase",
): { ok: boolean; checked: number; errors: string[] } {
  if (!existsSync(checksumFile)) {
    return { ok: false, checked: 0, errors: [`Missing checksum file: ${checksumFile}`] };
  }
  const parsed = parseSha256SumsCore(readFileSync(checksumFile, "utf8"), variant);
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

export function auditBundleZeroGameFilesCore(
  bundleDir: string,
  opts: {
    allowedBundlePaths: ReadonlySet<string>;
    forbiddenExtensions: ReadonlySet<string>;
    forbiddenFilenames: ReadonlySet<string>;
    extensionViolation: (ext: string, rel: string) => string;
  },
): {
  ok: boolean;
  checked: number;
  violations: string[];
} {
  const rels = walkFilesSorted(bundleDir);
  const violations: string[] = [];

  for (const rel of rels) {
    const base = path.basename(rel).toLowerCase();
    const ext = path.extname(rel).toLowerCase();
    if (opts.forbiddenExtensions.has(ext)) {
      violations.push(opts.extensionViolation(ext, rel));
    }
    if (opts.forbiddenFilenames.has(base)) {
      violations.push(`Forbidden copyrighted game binary '${base}': ${rel}`);
    }
    if (!opts.allowedBundlePaths.has(rel)) {
      violations.push(`Unexpected non-allowlisted file in redistributable bundle: ${rel}`);
    }
  }

  return { ok: violations.length === 0 && rels.length > 0, checked: rels.length, violations };
}

export function nearestExistingDir(targetPath: string): string {
  let cur = path.resolve(targetPath);
  while (!existsSync(cur)) {
    const parent = path.dirname(cur);
    if (parent === cur) break;
    cur = parent;
  }
  return cur;
}

export function probeFreeDiskBytesCore(targetPath: string, impl: "spawn" | "statfs"): number | null {
  const existing = nearestExistingDir(targetPath);
  if (impl === "statfs") {
    // In-process statfs (GetDiskFreeSpaceExW on Windows, statfs on Linux): same number as
    // `(Get-PSDrive).Free` / `df`, without a ~0.5 s PowerShell spawn.
    try {
      const s = statfsSync(existing);
      const bytes = Number(s.bavail) * Number(s.bsize);
      return Number.isFinite(bytes) && bytes >= 0 ? bytes : null;
    } catch {
      return null;
    }
  }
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

export function probeGpuVram(): { available: boolean; name: string; vramMib: number; detail: string } {
  // Bun.spawnSync throws ENOENT for a missing executable: a PC without the NVIDIA driver (or Linux CI)
  // is "no NVIDIA GPU detected", not a crash of the whole preflight.
  const nv = Bun.which("nvidia-smi") ? Bun.spawnSync([
    "nvidia-smi",
    "--query-gpu=name,memory.total",
    "--format=csv,noheader,nounits",
  ]) : null;
  if (nv?.exitCode === 0) {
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

export function probeSteamPath(): string | null {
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

export function probeDepotDownloaderPathCore(explicit?: string, extraCandidates: string[] = []): string | null {
  const candidates = [
    explicit,
    process.env.DEPOT_DOWNLOADER,
    Bun.which("DepotDownloader.exe"),
    Bun.which("DepotDownloader"),
    ...extraCandidates,
  ].filter(Boolean) as string[];
  for (const c of candidates) {
    if (existsSync(c)) return c;
  }
  return null;
}

/** Stage 1: Deterministic system & disk preflight check. */
export function probePreflightCore(
  installDir: string,
  config: { minFreeDiskGib: number; stockInstallGib: number; savedGib: number },
  opts: { skipSteam?: boolean; skipPreflightDisk?: boolean; depotDownloaderPath?: string },
  deps: PreflightProbeDeps,
  variant: {
    freeDiskImpl: "spawn" | "statfs";
    depotExtraCandidates?: string[];
    vramWarnBelow: number;
    vramWarnMessage: (name: string, vramMib: number) => string;
    diskMessage: (freeGib: number | null) => string;
    depotMissingMessage: string;
  },
): PreflightReport {
  const platform = deps.platform ?? process.platform;
  const arch = deps.arch ?? os.arch();
  const osOk = platform === "win32" && arch === "x64";

  const freeBytes =
    deps.freeDiskBytes !== undefined ? deps.freeDiskBytes : probeFreeDiskBytesCore(installDir, variant.freeDiskImpl);
  const freeGib = freeBytes !== null ? Number((freeBytes / 1024 ** 3).toFixed(2)) : null;
  const diskOk =
    opts.skipPreflightDisk === true ||
    (freeGib !== null && freeGib >= config.minFreeDiskGib);

  const gpu = deps.gpuInfo ?? probeGpuVram();
  const steamPath = deps.steamPath !== undefined ? deps.steamPath : probeSteamPath();
  const depotPath =
    deps.depotDownloaderPath !== undefined
      ? deps.depotDownloaderPath
      : probeDepotDownloaderPathCore(opts.depotDownloaderPath, variant.depotExtraCandidates ?? []);

  const errors: string[] = [];
  const warnings: string[] = [];

  if (!osOk) {
    errors.push(`Unsupported OS/arch: ${platform}/${arch} (Windows x64 required)`);
  }
  if (!diskOk) {
    errors.push(variant.diskMessage(freeGib));
  }
  if (!gpu.available) {
    warnings.push(`GPU probe unavailable: ${gpu.detail}`);
  } else if (gpu.vramMib < variant.vramWarnBelow) {
    warnings.push(variant.vramWarnMessage(gpu.name, gpu.vramMib));
  }
  if (!steamPath) {
    warnings.push("Steam executable not found in standard location (still works via DepotDownloader login)");
  }
  if (!depotPath && !opts.skipSteam) {
    errors.push(variant.depotMissingMessage);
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
      savedGib: config.savedGib,
      ok: diskOk,
    },
    gpu,
    steam: { found: steamPath !== null, path: steamPath },
    depotDownloader: { found: depotPath !== null, path: depotPath },
  };
}
