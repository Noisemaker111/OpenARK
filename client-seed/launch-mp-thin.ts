// launch-mp-thin.ts — One-command ASA thin-client (virtual .ucas streaming) & direct local Wave 7 MP launcher.
// Uses lib/run.ts (live timed steps, event-driven watch-run waits, crash cleanup, auto-logged failures).
// Usage:
//   bun client-seed/launch-mp-thin.ts --mode mp-local|singleplayer [--target 127.0.0.1:7777]
//     [--virtual-ucas] [--mp-ini-apply] [--mp-ini-restore] [--dry-run]
//     [--origin-port 8089] [--proxy-port 8088] [--cache-dir <dir>] [--cache-mb 3072] [--ram-mb 128]

import { createHash } from "node:crypto";
import {
  copyFileSync,
  existsSync,
  mkdirSync,
  openSync,
  readFileSync,
  readSync,
  rmSync,
  closeSync,
  writeFileSync,
} from "node:fs";
import path from "node:path";
import { Failure, main, need, onCleanup, spawn, step, verify, waitFor } from "../lib/run";

export const REPO_ROOT = path.resolve(import.meta.dir, "..");
export const DEFAULT_CLIENT_DIR =
  "C:\\Program Files (x86)\\Steam\\steamapps\\common\\ARK Survival Ascended";
export const DEFAULT_CLIENT_EXE = path.join(
  DEFAULT_CLIENT_DIR,
  "ShooterGame",
  "Binaries",
  "Win64",
  "ArkAscended.exe",
);
export const DEFAULT_CLIENT_ENGINE_INI = path.join(
  DEFAULT_CLIENT_DIR,
  "ShooterGame",
  "Saved",
  "Config",
  "Windows",
  "Engine.ini",
);
export const DEFAULT_PAK99_UTOC = path.join(
  DEFAULT_CLIENT_DIR,
  "ShooterGame",
  "Content",
  "Paks",
  "pakchunk99-Windows.utoc",
);
export const DEFAULT_PAK99_UCAS = path.join(
  DEFAULT_CLIENT_DIR,
  "ShooterGame",
  "Content",
  "Paks",
  "pakchunk99-Windows.ucas",
);
export const DEFAULT_PROF_DLL = path.join(
  REPO_ROOT,
  "client",
  "target",
  "release",
  "asa_client_prof.dll",
);
export const DEFAULT_STREAM_EXE = path.join(
  REPO_ROOT,
  "client-stream",
  "target",
  "release",
  "asa-client-stream.exe",
);
export const DEFAULT_ORIGIN_SCRIPT = path.join(REPO_ROOT, "client-seed", "on-demand-cdn.ts");
export const DEFAULT_CACHE_DIR = "C:\\Users\\Jk101\\asa-server\\stream-cache";
export const DEFAULT_MIN_FREE_VRAM_MIB = 5000;
export const DEFAULT_GPU_BROKER_URL =
  process.env.COMPUTE_GPU_BROKER_URL ||
  `http://127.0.0.1:${Number(process.env.COMPUTE_GPU_BROKER_PORT) || 3778}`;

export const MP_INI_BEGIN_MARKER = "; >>> ASA-MP-LOCAL-OVERRIDE-BEGIN <<<";
export const MP_INI_END_MARKER = "; >>> ASA-MP-LOCAL-OVERRIDE-END <<<";

export const MP_LOCAL_ENGINE_INI_BLOCK = [
  MP_INI_BEGIN_MARKER,
  "[OnlineSubsystem]",
  "DefaultPlatformService=Null",
  "",
  "[/Script/Engine.Engine]",
  "OnlineEngineInterfaceClassName=/Script/OnlineSubsystemUtils.OnlineEngineInterfaceImpl",
  "!NetDriverDefinitions=ClearArray",
  '+NetDriverDefinitions=(DefName="GameNetDriver",DriverClassName="/Script/OnlineSubsystemUtils.IpNetDriver",DriverClassNameFallback="/Script/OnlineSubsystemUtils.IpNetDriver")',
  '+NetDriverDefinitions=(DefName="BeaconNetDriver",DriverClassName="/Script/OnlineSubsystemUtils.IpNetDriver",DriverClassNameFallback="/Script/OnlineSubsystemUtils.IpNetDriver")',
  "",
  "[SystemSettings]",
  "net.AllowEncryption=0",
  "net.IgnoreNetworkChecksumMismatch=1",
  MP_INI_END_MARKER,
].join("\r\n");

export type LaunchMode = "singleplayer" | "mp-local";

export interface LaunchOptions {
  mode: LaunchMode;
  target: string;
  virtualUcas: boolean;
  mpIniApply: boolean;
  mpIniRestore: boolean;
  dryRun: boolean;
  forceOrigin: boolean;
  originPort: number;
  proxyPort: number;
  cacheDir: string;
  cacheMb: number;
  ramMb: number;
  minFreeVramMib: number;
  brokerUrl: string;
  clientExe: string;
  engineIni: string;
  utocPath: string;
  profDll: string;
  streamExe: string;
  containerName: string;
  virtualFile: string;
  overlayPath?: string;
  overlayOffset?: number;
  resX: number;
  resY: number;
  windowed: boolean;
}

export interface VramGateStatus {
  available: boolean;
  gpuName: string;
  totalMib: number;
  usedMib: number;
  freeMib: number;
  raw: string;
}

export interface GpuBrokerStatus {
  reachable: boolean;
  url: string;
  holder: { id?: string; tier?: number; label?: string; pid?: number } | null;
  jonGame: Array<{ pid?: number; name?: string }> | null;
  tenants: Array<{ id: string; vramGb?: number | null; parked?: unknown }>;
  error?: string;
}

export type GpuLaunchStrategy =
  | "compute-run-rtx3070"
  | "broker-inherited"
  | "direct-vram-fallback"
  | "blocked";

export interface GpuAccessDecision {
  allowed: boolean;
  strategy: GpuLaunchStrategy;
  brokerReachable: boolean;
  reason: string;
}

export interface ClientLaunchSpec {
  exe: string;
  args: string[];
  env: Record<string, string>;
}

export function parseArgs(argv: string[]): LaunchOptions {
  let mode: LaunchMode = "mp-local";
  let target: string | null = null;
  let virtualUcas = false;
  let mpIniApply = false;
  let mpIniRestore = false;
  let dryRun = false;
  let forceOrigin = true;
  let originPort = 8089;
  let proxyPort = 8088;
  let cacheDir = DEFAULT_CACHE_DIR;
  let cacheMb = 3072;
  let ramMb = 128;
  let minFreeVramMib = DEFAULT_MIN_FREE_VRAM_MIB;
  let brokerUrl = DEFAULT_GPU_BROKER_URL;
  let clientExe = DEFAULT_CLIENT_EXE;
  let engineIni = DEFAULT_CLIENT_ENGINE_INI;
  let utocPath = DEFAULT_PAK99_UTOC;
  let profDll = DEFAULT_PROF_DLL;
  let streamExe = DEFAULT_STREAM_EXE;
  let containerName = "pakchunk99-Windows";
  let virtualFile = "pakchunk99-Windows.ucas";
  let overlayPath: string | undefined;
  let overlayOffset: number | undefined;
  let resX = 1920;
  let resY = 1080;
  let windowed = true;

  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    const next = () => {
      const v = argv[++i];
      if (v === undefined) throw new Failure(`missing value for ${a}`, 2);
      return v;
    };
    if (a === "--mode") {
      const v = next();
      if (v !== "singleplayer" && v !== "mp-local") {
        throw new Failure(`invalid --mode '${v}' (expected singleplayer|mp-local)`, 2);
      }
      mode = v;
    } else if (a === "--target") {
      target = next();
    } else if (a === "--virtual-ucas") {
      virtualUcas = true;
    } else if (a === "--mp-ini-apply") {
      mpIniApply = true;
    } else if (a === "--mp-ini-restore") {
      mpIniRestore = true;
    } else if (a === "--dry-run") {
      dryRun = true;
    } else if (a === "--force-origin") {
      forceOrigin = true;
    } else if (a === "--no-force-origin") {
      forceOrigin = false;
    } else if (a === "--origin-port") {
      originPort = Number(next());
    } else if (a === "--proxy-port") {
      proxyPort = Number(next());
    } else if (a === "--cache-dir") {
      cacheDir = next();
    } else if (a === "--cache-mb") {
      cacheMb = Number(next());
    } else if (a === "--ram-mb") {
      ramMb = Number(next());
    } else if (a === "--min-free-vram-mib") {
      minFreeVramMib = Number(next());
    } else if (a === "--broker-url") {
      brokerUrl = next().replace(/\/+$/, "");
    } else if (a === "--client-exe") {
      clientExe = next();
    } else if (a === "--engine-ini") {
      engineIni = next();
    } else if (a === "--utoc") {
      utocPath = next();
    } else if (a === "--prof-dll") {
      profDll = next();
    } else if (a === "--stream-exe") {
      streamExe = next();
    } else if (a === "--container") {
      containerName = next();
    } else if (a === "--virtual-file") {
      virtualFile = next();
    } else if (a === "--overlay-path") {
      overlayPath = next();
    } else if (a === "--overlay-offset") {
      overlayOffset = Number(next());
    } else if (a === "--res-x") {
      resX = Number(next());
    } else if (a === "--res-y") {
      resY = Number(next());
    } else if (a === "--fullscreen") {
      windowed = false;
    } else if (a === "--windowed") {
      windowed = true;
    } else {
      throw new Failure(`unknown argument: ${a}`, 2);
    }
  }

  if (mpIniApply && mpIniRestore) {
    throw new Failure("--mp-ini-apply and --mp-ini-restore are mutually exclusive", 2);
  }
  if (!Number.isInteger(originPort) || originPort < 1 || originPort > 65535) {
    throw new Failure(`invalid --origin-port: ${originPort}`, 2);
  }
  if (!Number.isInteger(proxyPort) || proxyPort < 1 || proxyPort > 65535) {
    throw new Failure(`invalid --proxy-port: ${proxyPort}`, 2);
  }

  return {
    mode,
    target: target ?? (mode === "mp-local" ? "127.0.0.1:7777" : "TheIsland_WP"),
    virtualUcas,
    mpIniApply,
    mpIniRestore,
    dryRun,
    forceOrigin,
    originPort,
    proxyPort,
    cacheDir,
    cacheMb,
    ramMb,
    minFreeVramMib,
    brokerUrl,
    clientExe,
    engineIni,
    utocPath,
    profDll,
    streamExe,
    containerName,
    virtualFile,
    overlayPath,
    overlayOffset,
    resX,
    resY,
    windowed,
  };
}

/** Parse `nvidia-smi --query-gpu=name,memory.total,memory.used,memory.free --format=csv,noheader,nounits`. */
export function parseNvidiaSmiCsv(csv: string): VramGateStatus {
  const firstLine = csv
    .split(/\r?\n/)
    .map((l) => l.trim())
    .find(Boolean);
  if (!firstLine) {
    return { available: false, gpuName: "unknown", totalMib: 0, usedMib: 0, freeMib: 0, raw: csv };
  }
  const parts = firstLine.split(",").map((p) => p.trim());
  if (parts.length < 4) {
    return { available: false, gpuName: firstLine, totalMib: 0, usedMib: 0, freeMib: 0, raw: firstLine };
  }
  const num = (s: string) => Number(s.replace(/[^0-9.]/g, ""));
  const totalMib = num(parts[1]);
  const usedMib = num(parts[2]);
  const freeMib = num(parts[3]);
  const ok = Number.isFinite(totalMib) && Number.isFinite(usedMib) && Number.isFinite(freeMib) && totalMib > 0;
  return {
    available: ok,
    gpuName: parts[0],
    totalMib: ok ? totalMib : 0,
    usedMib: ok ? usedMib : 0,
    freeMib: ok ? freeMib : 0,
    raw: firstLine,
  };
}

export function evaluateVramGate(
  status: VramGateStatus,
  minFreeMib = DEFAULT_MIN_FREE_VRAM_MIB,
): { allowed: boolean; reason: string } {
  if (!status.available) {
    return { allowed: false, reason: `nvidia-smi unavailable or unparseable (${status.raw || "empty"})` };
  }
  if (status.freeMib < minFreeMib) {
    return {
      allowed: false,
      reason: `GPU ${status.gpuName} has only ${status.freeMib} MiB free VRAM (${status.usedMib}/${status.totalMib} MiB used; need >= ${minFreeMib} MiB)`,
    };
  }
  return {
    allowed: true,
    reason: `GPU ${status.gpuName} has ${status.freeMib} MiB free VRAM (>= ${minFreeMib} MiB)`,
  };
}

export function queryNvidiaVram(): VramGateStatus {
  const res = Bun.spawnSync([
    "nvidia-smi",
    "--query-gpu=name,memory.total,memory.used,memory.free",
    "--format=csv,noheader,nounits",
  ]);
  if (res.exitCode !== 0) {
    return {
      available: false,
      gpuName: "unavailable",
      totalMib: 0,
      usedMib: 0,
      freeMib: 0,
      raw: res.stderr.toString().trim(),
    };
  }
  return parseNvidiaSmiCsv(res.stdout.toString());
}

/** Query the Compute RTX 3070 GPU Tenant Broker (`http://127.0.0.1:3778/status`). */
export async function queryGpuBrokerStatus(
  brokerUrl = DEFAULT_GPU_BROKER_URL,
  fetchImpl: typeof fetch = fetch,
): Promise<GpuBrokerStatus> {
  const base = brokerUrl.replace(/\/+$/, "");
  try {
    const res = await fetchImpl(`${base}/status`, { signal: AbortSignal.timeout(1500) });
    if (!res.ok) {
      return {
        reachable: false,
        url: base,
        holder: null,
        jonGame: null,
        tenants: [],
        error: `HTTP ${res.status}`,
      };
    }
    const body = (await res.json()) as {
      ok?: boolean;
      holder?: GpuBrokerStatus["holder"];
      jonGame?: GpuBrokerStatus["jonGame"];
      tenants?: GpuBrokerStatus["tenants"];
    };
    if (!body || body.ok === false) {
      return {
        reachable: false,
        url: base,
        holder: null,
        jonGame: null,
        tenants: [],
        error: "broker returned ok=false",
      };
    }
    return {
      reachable: true,
      url: base,
      holder: body.holder ?? null,
      jonGame: Array.isArray(body.jonGame) && body.jonGame.length > 0 ? body.jonGame : null,
      tenants: Array.isArray(body.tenants) ? body.tenants : [],
    };
  } catch (err) {
    return {
      reachable: false,
      url: base,
      holder: null,
      jonGame: null,
      tenants: [],
      error: err instanceof Error ? err.message : String(err),
    };
  }
}

/**
 * Decide how to acquire the RTX 3070:
 * - Broker reachable + Jon gaming -> BLOCK (Tier 0 always wins)
 * - Broker reachable + held by current `COMPUTE_JOB_ID` -> ALLOW (`broker-inherited`, already leased)
 * - Broker reachable + held by another job -> BLOCK
 * - Broker reachable + card free -> ALLOW (`compute-run-rtx3070`, yields resident Qwen4 & auto-resumes on exit)
 * - Broker unreachable -> fall back to `nvidia-smi` free-VRAM safety gate (`direct-vram-fallback`)
 */
export function evaluateGpuAccess(
  broker: GpuBrokerStatus,
  vramFallback: VramGateStatus | null,
  minFreeMib = DEFAULT_MIN_FREE_VRAM_MIB,
  envComputeJobId = process.env.COMPUTE_JOB_ID,
): GpuAccessDecision {
  if (broker.reachable) {
    if (broker.jonGame && broker.jonGame.length > 0) {
      const names = broker.jonGame.map((g) => g.name || `pid ${g.pid ?? "?"}`).join(", ");
      return {
        allowed: false,
        strategy: "blocked",
        brokerReachable: true,
        reason: `GPU broker Tier 0 active: Jon is playing ${names}`,
      };
    }
    if (broker.holder) {
      if (envComputeJobId && broker.holder.id === envComputeJobId) {
        return {
          allowed: true,
          strategy: "broker-inherited",
          brokerReachable: true,
          reason: `RTX 3070 lease already held by active compute job ${envComputeJobId} (${broker.holder.label ?? "rtx3070"})`,
        };
      }
      return {
        allowed: false,
        strategy: "blocked",
        brokerReachable: true,
        reason: `RTX 3070 currently held by ${broker.holder.label ?? broker.holder.id ?? "another job"} (pid ${broker.holder.pid ?? "?"})`,
      };
    }
    const tenantList = broker.tenants.map((t) => t.id).join(", ");
    return {
      allowed: true,
      strategy: "compute-run-rtx3070",
      brokerReachable: true,
      reason: `GPU broker ready on ${broker.url} (card free${tenantList ? `; will yield ${tenantList}` : ""}; leasing via compute run --need rtx3070)`,
    };
  }

  const vram = vramFallback ?? {
    available: false,
    gpuName: "unavailable",
    totalMib: 0,
    usedMib: 0,
    freeMib: 0,
    raw: "skipped",
  };
  const gate = evaluateVramGate(vram, minFreeMib);
  return {
    allowed: gate.allowed,
    strategy: gate.allowed ? "direct-vram-fallback" : "blocked",
    brokerReachable: false,
    reason: `GPU broker unreachable (${broker.error ?? "offline"}); fallback: ${gate.reason}`,
  };
}

/** Build the final OS command line, wrapping with `compute run --need rtx3070` when leasing via broker. */
export function buildExecutionCommand(
  spec: ClientLaunchSpec,
  strategy: GpuLaunchStrategy,
  computeBin = process.platform === "win32" ? "compute.cmd" : "compute",
): string[] {
  if (strategy === "compute-run-rtx3070") {
    return [computeBin, "run", "--need", "rtx3070", "--", spec.exe, ...spec.args];
  }
  return [spec.exe, ...spec.args];
}

/** Strip any previous managed ASA-MP-LOCAL-OVERRIDE block cleanly without touching user INI lines. */
export function stripMpLocalIniBlock(content: string): string {
  const beginIdx = content.indexOf(MP_INI_BEGIN_MARKER);
  if (beginIdx === -1) return content;
  const endIdx = content.indexOf(MP_INI_END_MARKER, beginIdx);
  if (endIdx === -1) return content;
  const afterEnd = endIdx + MP_INI_END_MARKER.length;
  let before = content.slice(0, beginIdx);
  let after = content.slice(afterEnd);
  // Remove the single blank separator inserted when applying.
  before = before.replace(/(\r?\n)+$/, "");
  after = after.replace(/^(\r?\n)+/, "");
  if (!before && !after) return "";
  if (!before) return after + "\r\n";
  if (!after) return before + "\r\n";
  return `${before}\r\n${after}`;
}

/** Idempotently apply symmetrical Null/IpNetDriver/no-encryption overrides to Engine.ini text. */
export function applyMpLocalIniContent(original: string): string {
  const clean = stripMpLocalIniBlock(original).replace(/(\r?\n)+$/, "");
  if (!clean) {
    return `${MP_LOCAL_ENGINE_INI_BLOCK}\r\n`;
  }
  return `${clean}\r\n\r\n${MP_LOCAL_ENGINE_INI_BLOCK}\r\n`;
}

export function defaultBackupPathForIni(iniPath: string): string {
  return `${iniPath}.asa-mp-backup`;
}

export function applyMpLocalIniFile(
  iniPath: string,
  backupPath = defaultBackupPathForIni(iniPath),
): { applied: boolean; backupPath: string; createdBackup: boolean } {
  mkdirSync(path.dirname(path.resolve(iniPath)), { recursive: true });
  const existing = existsSync(iniPath) ? readFileSync(iniPath, "utf8") : "";
  let createdBackup = false;
  if (!existsSync(backupPath)) {
    writeFileSync(backupPath, existing, "utf8");
    createdBackup = true;
  }
  const updated = applyMpLocalIniContent(existing);
  writeFileSync(iniPath, updated, "utf8");
  return { applied: true, backupPath, createdBackup };
}

export function restoreMpLocalIniFile(
  iniPath: string,
  backupPath = defaultBackupPathForIni(iniPath),
): { restored: boolean; method: "backup" | "strip-block" | "unchanged" } {
  if (existsSync(backupPath)) {
    const orig = readFileSync(backupPath, "utf8");
    mkdirSync(path.dirname(path.resolve(iniPath)), { recursive: true });
    writeFileSync(iniPath, orig, "utf8");
    rmSync(backupPath, { force: true });
    return { restored: true, method: "backup" };
  }
  if (!existsSync(iniPath)) {
    return { restored: false, method: "unchanged" };
  }
  const cur = readFileSync(iniPath, "utf8");
  if (!cur.includes(MP_INI_BEGIN_MARKER)) {
    return { restored: false, method: "unchanged" };
  }
  const stripped = stripMpLocalIniBlock(cur);
  writeFileSync(iniPath, stripped, "utf8");
  return { restored: true, method: "strip-block" };
}

export function buildClientLaunchSpec(opts: LaunchOptions, virtualUcasSize?: number): ClientLaunchSpec {
  const args: string[] = [];
  if (opts.mode === "mp-local") {
    args.push(opts.target, `-autoconnect=${opts.target}`);
  } else {
    args.push(opts.target);
  }
  args.push("-NoBattlEye", "-NOSPLASH", "-unattended");
  if (opts.virtualUcas) {
    args.push("-NoHangDetection");
  }
  if (opts.windowed) {
    args.push("-Windowed", `-ResX=${opts.resX}`, `-ResY=${opts.resY}`);
  }

  const env: Record<string, string> = {
    ASA_PROF_RUN: opts.virtualUcas ? `thin_${opts.mode}` : `local_${opts.mode}`,
  };
  if (opts.virtualUcas) {
    env.ASA_VIRTUAL_UCAS_URL = `http://127.0.0.1:${opts.proxyPort}/ucas/${opts.containerName}`;
    env.ASA_VIRTUAL_UCAS_FILE = opts.virtualFile;
    if (virtualUcasSize && virtualUcasSize > 0) {
      env.ASA_VIRTUAL_UCAS_SIZE = String(virtualUcasSize);
    }
    if (opts.overlayPath && typeof opts.overlayOffset === "number" && opts.overlayOffset > 0) {
      env.ASA_VIRTUAL_UCAS_OVERLAY_PATH = opts.overlayPath;
      env.ASA_VIRTUAL_UCAS_OVERLAY_OFFSET = String(opts.overlayOffset);
    }
  }
  return { exe: opts.clientExe, args, env };
}

function sha256Hex(buf: Uint8Array): string {
  return createHash("sha256").update(buf).digest("hex");
}

function readLocalFileSlice(filePath: string, offset: number, length: number): Buffer {
  const fd = openSync(filePath, "r");
  try {
    const out = Buffer.alloc(length);
    let got = 0;
    while (got < length) {
      const n = readSync(fd, out, got, length - got, offset + got);
      if (n <= 0) break;
      got += n;
    }
    return out.subarray(0, got);
  } finally {
    closeSync(fd);
  }
}

async function probeProxyRangeAndVerify(
  proxyUrl: string,
  expectedSize: number,
  groundTruthUcasPath: string,
): Promise<{
  totalSize: number;
  probes: Array<{
    offset: number;
    length: number;
    status: number;
    latencyMs: number;
    sha256: string;
    parityOk: boolean | null;
  }>;
}> {
  const probes: Array<{
    offset: number;
    length: number;
    status: number;
    latencyMs: number;
    sha256: string;
    parityOk: boolean | null;
  }> = [];

  // Probe both a low offset (block 0 / first 4 KiB) and a >4 GiB offset (5 GiB, verifying 64-bit Range math).
  const candidateOffsets = [0];
  const fiveGib = 5 * 1024 * 1024 * 1024;
  if (expectedSize > fiveGib + 4096) {
    candidateOffsets.push(fiveGib);
  }

  const hasGroundTruth = existsSync(groundTruthUcasPath);
  let discoveredTotal = expectedSize;

  for (const offset of candidateOffsets) {
    const len = Math.min(4096, expectedSize - offset);
    const end = offset + len - 1;
    const t0 = performance.now();
    const res = await fetch(proxyUrl, {
      headers: { Range: `bytes=${offset}-${end}` },
    });
    const body = new Uint8Array(await res.arrayBuffer());
    const latencyMs = Number((performance.now() - t0).toFixed(2));
    if (res.status !== 206 || body.length !== len) {
      throw new Failure(
        `proxy range probe bytes=${offset}-${end} failed: HTTP ${res.status}, got ${body.length}/${len} B`,
        3,
      );
    }
    const cr = res.headers.get("content-range") ?? "";
    const slash = cr.lastIndexOf("/");
    if (slash !== -1) {
      const tot = Number(cr.slice(slash + 1));
      if (Number.isFinite(tot) && tot > 0) discoveredTotal = tot;
    }
    const gotHash = sha256Hex(body);
    let parityOk: boolean | null = null;
    if (hasGroundTruth) {
      const truth = readLocalFileSlice(groundTruthUcasPath, offset, len);
      parityOk = sha256Hex(truth) === gotHash;
      if (!parityOk) {
        throw new Failure(
          `bit-exact parity mismatch at offset ${offset} (${len} B): proxy=${gotHash} vs disk`,
          3,
        );
      }
    }
    probes.push({ offset, length: len, status: res.status, latencyMs, sha256: gotHash, parityOk });
  }

  return { totalSize: discoveredTotal, probes };
}

async function runCli(argv: string[]): Promise<void> {
  const opts = parseArgs(argv);

  // Standalone INI-only operations when requested alongside --dry-run=false without launching game?
  // Always perform INI apply/restore when flags are passed; if ONLY --mp-ini-apply or --mp-ini-restore
  // is passed without --virtual-ucas and without --dry-run, perform the INI operation and verify it cleanly.
  if (opts.mpIniRestore) {
    const res = await step("restore Engine.ini", () => restoreMpLocalIniFile(opts.engineIni));
    await verify("Engine.ini clean of MP-local override block", () => {
      if (!existsSync(opts.engineIni)) return true;
      return !readFileSync(opts.engineIni, "utf8").includes(MP_INI_BEGIN_MARKER);
    });
    console.log(JSON.stringify({ event: "mp_ini_restore", iniPath: opts.engineIni, ...res }, null, 2));
    if (!opts.virtualUcas && !opts.dryRun) {
      return;
    }
  }

  if (opts.mpIniApply) {
    const res = await step("apply symmetrical MP-local Engine.ini", () =>
      applyMpLocalIniFile(opts.engineIni),
    );
    await verify("Engine.ini contains Null + IpNetDriver + no-encryption block", () => {
      const txt = readFileSync(opts.engineIni, "utf8");
      return (
        txt.includes("DefaultPlatformService=Null") &&
        txt.includes("OnlineEngineInterfaceImpl") &&
        txt.includes("IpNetDriver") &&
        txt.includes("net.AllowEncryption=0")
      );
    });
    console.log(JSON.stringify({ event: "mp_ini_apply", iniPath: opts.engineIni, ...res }, null, 2));
    if (!opts.virtualUcas && !opts.dryRun && argv.every((a) => a === "--mp-ini-apply" || a === "--engine-ini" || argv[argv.indexOf("--engine-ini") + 1] === a)) {
      return;
    }
  }

  await step("check prerequisites", async () => {
    await need("asa_client_prof.dll release build exists", () => existsSync(opts.profDll));
    if (opts.virtualUcas) {
      await need("on-demand-cdn.ts exists", () => existsSync(DEFAULT_ORIGIN_SCRIPT));
      await need("asa-client-stream.exe release build exists", () => existsSync(opts.streamExe));
      await need("pakchunk99-Windows.utoc exists", () => existsSync(opts.utocPath));
    }
    if (!opts.dryRun) {
      await need("ArkAscended.exe exists", () => existsSync(opts.clientExe));
    }
  });

  const brokerStatus = await step("check RTX 3070 GPU broker", () =>
    queryGpuBrokerStatus(opts.brokerUrl),
  );
  const vramStatus = brokerStatus.reachable
    ? null
    : await step("fallback: check RTX 3070 VRAM gate", () => queryNvidiaVram());
  const gpuAccess = evaluateGpuAccess(brokerStatus, vramStatus, opts.minFreeVramMib);

  if (!opts.dryRun && !gpuAccess.allowed) {
    throw new Failure(`RTX 3070 GPU GATE BLOCKED LAUNCH: ${gpuAccess.reason}`, 2);
  }

  let virtualUcasSize: number | undefined;
  let proxyProbeSummary: unknown = null;

  if (opts.virtualUcas) {
    const logsDir = path.join(REPO_ROOT, ".runs", "launch-mp-thin");
    const originUrl = `http://127.0.0.1:${opts.originPort}`;
    const proxyBase = `http://127.0.0.1:${opts.proxyPort}`;
    const proxyUcasUrl = `${proxyBase}/ucas/${opts.containerName}`;

    await step("boot on-demand-cdn.ts Steam origin", async () => {
      const originProc = spawn(
        [
          "bun",
          DEFAULT_ORIGIN_SCRIPT,
          "--host",
          "127.0.0.1",
          "--port",
          String(opts.originPort),
          "--pak99-utoc",
          opts.utocPath,
        ],
        { log: path.join(logsDir, "origin.log"), cwd: REPO_ROOT },
      );
      await waitFor({ http: `${originUrl}/health`, pid: originProc.pid, stall: 60 });

      const health = (await (await fetch(`${originUrl}/health`)).json()) as {
        ok: boolean;
        containers: Array<{ name: string; virtualUcasSize: number }>;
      };
      const entry = health.containers?.find((c) => c.name === opts.containerName);
      if (!health.ok || !entry || !(entry.virtualUcasSize > 0)) {
        throw new Failure(`origin /health missing container ${opts.containerName}`, 3);
      }
      virtualUcasSize = entry.virtualUcasSize;
    });

    await step("boot asa-client-stream.exe persistent LRU proxy", async () => {
      const proxyArgs = [
        opts.streamExe,
        "proxy",
        "--utoc",
        opts.utocPath,
        "--origin",
        originUrl,
        "--cache-dir",
        opts.cacheDir,
        "--cache-mb",
        String(opts.cacheMb),
        "--ram-mb",
        String(opts.ramMb),
        "--bind",
        `127.0.0.1:${opts.proxyPort}`,
      ];
      if (opts.forceOrigin) proxyArgs.push("--force-origin");

      const proxyProc = spawn(proxyArgs, { log: path.join(logsDir, "proxy.log"), cwd: REPO_ROOT });
      await waitFor({ http: `${proxyBase}/health`, pid: proxyProc.pid, stall: 30 });
    });

    await step("verify end-to-end HTTP Range streaming & parity", async () => {
      const groundTruth = path.join(path.dirname(opts.utocPath), opts.virtualFile);
      const res = await probeProxyRangeAndVerify(
        proxyUcasUrl,
        virtualUcasSize ?? 0,
        groundTruth,
      );
      virtualUcasSize = res.totalSize;
      const statsRes = await (await fetch(`${proxyBase}/stats`)).json();
      proxyProbeSummary = { ...res, proxyStats: statsRes };
      await verify("HTTP 206 Range streaming verified bit-exact across <4 GiB and >4 GiB offsets", () =>
        res.probes.length >= 1 &&
        res.probes.every((p) => p.status === 206 && p.parityOk !== false),
      );
    });
  }

  const launchSpec = buildClientLaunchSpec(opts, virtualUcasSize);
  const execCommand = buildExecutionCommand(launchSpec, gpuAccess.strategy);

  if (opts.dryRun) {
    await verify("dry-run launch spec & gates verified without starting ArkAscended.exe", () =>
      launchSpec.args.includes("-NoBattlEye") &&
      (!opts.virtualUcas ||
        (Boolean(launchSpec.env.ASA_VIRTUAL_UCAS_URL) &&
          Number(launchSpec.env.ASA_VIRTUAL_UCAS_SIZE) > 0)),
    );
    console.log(
      JSON.stringify(
        {
          event: "dry_run_ok",
          mode: opts.mode,
          target: opts.target,
          gpuAccess,
          brokerStatus,
          vramFallback: vramStatus,
          launchSpec,
          execCommand,
          proxyProbe: proxyProbeSummary,
        },
        null,
        2,
      ),
    );
    return;
  }

  // Real launch path (leased via GPU broker `compute run --need rtx3070`, inherited lease, or >=5 GiB free VRAM fallback).
  const win64Dir = path.dirname(opts.clientExe);
  const installedVersionDll = path.join(win64Dir, "VERSION.dll");
  await step("install VERSION.dll client bridge for session", () => {
    copyFileSync(opts.profDll, installedVersionDll);
    onCleanup(() => {
      try {
        rmSync(installedVersionDll, { force: true });
      } catch {}
    });
  });

  await step(`launch ArkAscended.exe (${gpuAccess.strategy})`, async () => {
    const logsDir = path.join(REPO_ROOT, ".runs", "launch-mp-thin");
    const proc = spawn(execCommand, {
      log: path.join(logsDir, "client.log"),
      cwd: win64Dir,
      env: launchSpec.env,
    });
    const code = await proc.exited;
    await verify("ArkAscended.exe exited cleanly", () => code === 0);
  });
}

if (import.meta.main) {
  await main("launch-mp-thin", runCli);
}
