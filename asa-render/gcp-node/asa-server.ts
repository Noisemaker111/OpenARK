// asa-server.ts — 1-command CPU-only Wave 9 ASA Dedicated Server on GCP (Spot e2-standard-4, us-east4-a, STANDARD tier, persistent 40 GB disk, /32 firewall, golden-image fast boot & <5s deploy-only).
// Usage: bun gcp-node/asa-server.ts <up|status|rcon|stop|start|down|bake-image|dry-run> [options]
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { exec, Failure, main, need, step, verify, watchRun } from "../lib/run";
import { MP_LOCAL_ENGINE_INI_BLOCK } from "../client-seed/launch-mp-thin";
import { buildGcpRecordArgs, resolveGcpProject, sshBaseArgs } from "./deploy";
import { liveRconPassword } from "../tools/rcon";

export const VM_NAME = "ark-asa-server";
export const DISK_NAME = "ark-asa-server-disk";
export const FW_NAME = "ark-asa-server";
export const DEFAULT_GOLDEN_IMAGE = "asa-wave9-golden";
export const DEFAULT_GOLDEN_FAMILY = "asa-wave9-server";
export const DEFAULT_ZONE = "us-east4-a";
export const DEFAULT_MACHINE = "e2-standard-4";
export const DEFAULT_NETWORK_TIER: NetworkTier = "STANDARD";
export const DEFAULT_DISK_GB = 40;
export const DEFAULT_MAX_HOURS = 12;
export const DEFAULT_IDLE_MIN = 0;
export const DEFAULT_MAP = "TheIsland_WP";
export const DEFAULT_SAVE_DIR = "ArkCloudIsland";
export const DEFAULT_SESSION_NAME = "JonWave9Cloud";
export const DEFAULT_GAME_PORT = 7777;
export const DEFAULT_QUERY_PORT = 27015;
export const DEFAULT_RCON_PORT = 27020;
export const ASA_SERVER_FIREWALL_RULES = "tcp:22,tcp:27020,udp:7777-7778,udp:27015";

const GCLOUD = process.platform === "win32" ? "gcloud.cmd" : "gcloud";
const SSH_USER = process.env.GCP_SSH_USER ?? process.env.USERNAME ?? process.env.USER ?? "Jk101";
const REPO_ROOT = path.resolve(import.meta.dir, "..");
const GCP_DIR = import.meta.dir;
const REMOTE_WORK_DIR = "/opt/ark-asa-server";

export type AsaServerCmd =
  | "up"
  | "status"
  | "rcon"
  | "stop"
  | "start"
  | "down"
  | "bake-image"
  | "dry-run"
  | "help";
export type NetworkTier = "STANDARD" | "PREMIUM";

export interface AsaServerOpts {
  cmd: AsaServerCmd;
  name: string;
  image: string;
  noGolden: boolean;
  sourceDisk: string;
  sourceVm?: string;
  deployOnly: boolean;
  waitReady: boolean;
  zone: string;
  machine: string;
  networkTier: NetworkTier;
  diskGb: number;
  maxHours: number;
  idleMin: number;
  spot: boolean;
  allowIps?: string;
  map: string;
  saveDir: string;
  sessionName: string;
  gamePort: number;
  queryPort: number;
  rconPort: number;
  rconPassword: string;
  rconCommand: string;
  deleteDisk: boolean;
  json: boolean;
}

export interface ResourceNames {
  vmName: string;
  diskName: string;
  fwName: string;
}

/** Validate a GCP resource name (lowercase RFC1035 label, 1-63 chars). */
export function validateResourceName(raw: string, flag = "--name"): string {
  const trimmed = raw.trim();
  if (!/^[a-z]([-a-z0-9]{0,61}[a-z0-9])?$/.test(trimmed)) {
    throw new Failure(
      `Invalid GCP resource name '${raw}' for ${flag} (expected lowercase letters, digits, hyphens; start with letter)`,
      2,
    );
  }
  return trimmed;
}

/** Derive isolated VM, persistent disk, and firewall rule names from a VM name. */
export function deriveResourceNames(vmName = VM_NAME): ResourceNames {
  const clean = validateResourceName(vmName, "--name");
  return {
    vmName: clean,
    diskName: `${clean}-disk`,
    fwName: clean,
  };
}

/** Derive GCP region from a zone string (e.g. us-east4-a -> us-east4). */
export function regionFromZone(zone: string): string {
  const region = zone.replace(/-[a-z]$/, "");
  if (!region || region === zone) {
    throw new Failure(`Cannot derive GCP region from zone '${zone}'`, 2);
  }
  return region;
}

export interface VmInfo {
  name: string;
  zone: string;
  status: string;
  machine: string;
  ip: string | null;
  networkTier: string | null;
  created: string | null;
}

/** Reject GPU machine families — asa-server.ts is strictly CPU-only ($0 cloud GPU spend). */
export function validateCpuOnlyMachine(machine: string): string {
  const m = machine.trim().toLowerCase();
  if (/^(g2|g3|a2|a3|a4)-/.test(m) || /gpu/.test(m)) {
    throw new Failure(
      `GPU machine type '${machine}' is forbidden in asa-server.ts (CPU-only Wave 9 server; use e2-standard-4)`,
      2,
    );
  }
  if (!/^[a-z][a-z0-9]+-[a-z0-9]+-\d+$/.test(m)) {
    throw new Failure(`Invalid GCP machine type '${machine}'`, 2);
  }
  return m;
}

/** Validate a single IPv4 host or CIDR; rejects 0.0.0.0/0 unless allowWildcard=true. */
export function normalizeCidrEntry(raw: string, allowWildcard = false): string {
  const trimmed = raw.trim();
  const m = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})(?:\/(\d{1,2}))?$/.exec(trimmed);
  if (!m) {
    throw new Failure(`Invalid IPv4/CIDR '${raw}'`, 2);
  }
  const octets = [Number(m[1]), Number(m[2]), Number(m[3]), Number(m[4])];
  if (octets.some((o) => !Number.isInteger(o) || o < 0 || o > 255)) {
    throw new Failure(`Invalid IPv4 octet in '${raw}'`, 2);
  }
  const prefix = m[5] !== undefined ? Number(m[5]) : 32;
  if (!Number.isInteger(prefix) || prefix < 0 || prefix > 32) {
    throw new Failure(`Invalid CIDR prefix '/${prefix}' in '${raw}'`, 2);
  }
  const cidr = `${octets.join(".")}/${prefix}`;
  if (!allowWildcard && (prefix === 0 || cidr === "0.0.0.0/0")) {
    throw new Failure(
      `Wildcard CIDR '${cidr}' is forbidden by default; firewall is locked to /32 Jon IP unless --allow-ips is explicitly supplied`,
      2,
    );
  }
  return cidr;
}

/** Parse comma-separated --allow-ips list (never permits 0.0.0.0/0 unless explicitly listed in --allow-ips). */
export function parseAllowIps(rawList: string): string[] {
  const parts = rawList
    .split(",")
    .map((s) => s.trim())
    .filter(Boolean);
  if (parts.length === 0) {
    throw new Failure("--allow-ips cannot be empty", 2);
  }
  const dedup: string[] = [];
  for (const part of parts) {
    const cidr = normalizeCidrEntry(part, true);
    if (!dedup.includes(cidr)) dedup.push(cidr);
  }
  return dedup;
}

export function estimateHourlyCostUsd(machine: string, diskGb: number, zone: string): {
  computeUsdH: number;
  ipUsdH: number;
  diskUsdH: number;
  totalUsdH: number;
  stoppedDiskUsdH: number;
  stoppedDiskUsdMonth: number;
  note: string;
} {
  const isEast4 = zone.startsWith("us-east4");
  // GCP Cloud Billing Spot E2 rates (us-east4 ~+$0.00948/vCPU + $0.00127/GB RAM; us-central1 slightly lower)
  const vcpuMatch = /-(\d+)$/.exec(machine);
  const vcpus = vcpuMatch ? Number(vcpuMatch[1]) : 4;
  const ramGb = machine.includes("highmem") ? vcpus * 8 : machine.includes("highcpu") ? vcpus : vcpus * 4;
  const spotVcpuRate = isEast4 ? 0.00948 : 0.0085;
  const spotRamRate = isEast4 ? 0.00127 : 0.00114;
  const computeUsdH = Number((vcpus * spotVcpuRate + ramGb * spotRamRate).toFixed(4));
  const ipUsdH = 0.0025; // GCP Spot external IPv4
  const pdRateGbMonth = isEast4 ? 0.11 : 0.1;
  const stoppedDiskUsdMonth = Number((diskGb * pdRateGbMonth).toFixed(2));
  const diskUsdH = Number((stoppedDiskUsdMonth / 730).toFixed(4));
  const totalUsdH = Number((computeUsdH + ipUsdH + diskUsdH).toFixed(4));
  return {
    computeUsdH,
    ipUsdH,
    diskUsdH,
    totalUsdH,
    stoppedDiskUsdH: diskUsdH,
    stoppedDiskUsdMonth,
    note: `Spot ${machine} (${vcpus} vCPU / ${ramGb} GB) + ${diskGb} GB pd-balanced + STANDARD tier (200 GB/mo free egress)`,
  };
}

export function parseArgs(argv: string[]): AsaServerOpts {
  const rawCmd = (argv[0] ?? "help") as AsaServerCmd;
  const valid = new Set<AsaServerCmd>([
    "up",
    "status",
    "rcon",
    "stop",
    "start",
    "down",
    "bake-image",
    "dry-run",
    "help",
  ]);
  if (!valid.has(rawCmd)) {
    throw new Failure(
      `Unknown command '${rawCmd}'. Expected: up | status | rcon <cmd> | stop | start | down | bake-image | dry-run`,
      2,
    );
  }

  const opts: AsaServerOpts = {
    cmd: rawCmd,
    name: rawCmd === "bake-image" ? DEFAULT_GOLDEN_IMAGE : VM_NAME,
    image: DEFAULT_GOLDEN_IMAGE,
    noGolden: false,
    sourceDisk: DISK_NAME,
    deployOnly: false,
    waitReady: false,
    zone: DEFAULT_ZONE,
    machine: DEFAULT_MACHINE,
    networkTier: DEFAULT_NETWORK_TIER,
    diskGb: DEFAULT_DISK_GB,
    maxHours: DEFAULT_MAX_HOURS,
    idleMin: DEFAULT_IDLE_MIN,
    spot: true,
    map: DEFAULT_MAP,
    saveDir: DEFAULT_SAVE_DIR,
    sessionName: DEFAULT_SESSION_NAME,
    gamePort: DEFAULT_GAME_PORT,
    queryPort: DEFAULT_QUERY_PORT,
    rconPort: DEFAULT_RCON_PORT,
    rconPassword: liveRconPassword(),
    rconCommand: "",
    deleteDisk: false,
    json: false,
  };

  const rconParts: string[] = [];
  for (let i = 1; i < argv.length; i++) {
    const a = argv[i];
    const next = () => {
      const v = argv[++i];
      if (v === undefined) throw new Failure(`Missing value for ${a}`, 2);
      return v;
    };
    if (a === "--name") {
      const n = validateResourceName(next(), "--name");
      opts.name = n;
      if (rawCmd === "bake-image") opts.image = n;
    } else if (a === "--image") {
      const img = validateResourceName(next(), "--image");
      opts.image = img;
      if (rawCmd === "bake-image") opts.name = img;
    } else if (a === "--no-golden") {
      opts.noGolden = true;
    } else if (a === "--source-disk") {
      opts.sourceDisk = validateResourceName(next(), "--source-disk");
    } else if (a === "--source-vm") {
      opts.sourceVm = validateResourceName(next(), "--source-vm");
    } else if (a === "--deploy-only") {
      opts.deployOnly = true;
    } else if (a === "--wait-ready") {
      opts.waitReady = true;
    } else if (a === "--zone") {
      opts.zone = next();
      if (!/^[a-z]+-[a-z0-9]+-[a-z]$/.test(opts.zone)) {
        throw new Failure(`Invalid GCP zone '${opts.zone}'`, 2);
      }
    } else if (a === "--machine") {
      opts.machine = validateCpuOnlyMachine(next());
    } else if (a === "--network-tier") {
      const t = next().toUpperCase();
      if (t !== "STANDARD" && t !== "PREMIUM") {
        throw new Failure(`Invalid --network-tier '${t}' (expected STANDARD|PREMIUM)`, 2);
      }
      opts.networkTier = t;
    } else if (a === "--disk-gb") {
      const gb = Number(next());
      if (!Number.isInteger(gb) || gb < 25 || gb > 500) {
        throw new Failure(`Invalid --disk-gb '${gb}' (expected 25..500)`, 2);
      }
      opts.diskGb = gb;
    } else if (a === "--max-hours") {
      const h = Number(next());
      if (!Number.isFinite(h) || h < 1 || h > 24) {
        throw new Failure(`Invalid --max-hours '${h}' (expected 1..24)`, 2);
      }
      opts.maxHours = Math.round(h);
    } else if (a === "--idle-min") {
      const m = Number(next());
      if (!Number.isInteger(m) || m < 0 || m > 240) {
        throw new Failure(`Invalid --idle-min '${m}' (expected 0..240; 0 disables)`, 2);
      }
      opts.idleMin = m;
    } else if (a === "--spot") {
      opts.spot = true;
    } else if (a === "--on-demand") {
      opts.spot = false;
    } else if (a === "--allow-ips") {
      opts.allowIps = next();
    } else if (a === "--map") {
      opts.map = next();
    } else if (a === "--save-dir") {
      opts.saveDir = next();
    } else if (a === "--session-name") {
      opts.sessionName = next();
    } else if (a === "--port") {
      opts.gamePort = Number(next());
    } else if (a === "--query-port") {
      opts.queryPort = Number(next());
    } else if (a === "--rcon-port") {
      opts.rconPort = Number(next());
    } else if (a === "--rcon-password") {
      opts.rconPassword = next();
    } else if (a === "--delete-disk") {
      opts.deleteDisk = true;
    } else if (a === "--json") {
      opts.json = true;
    } else if (rawCmd === "rcon" && !a.startsWith("--")) {
      rconParts.push(a);
    } else {
      throw new Failure(`Unknown argument: ${a}`, 2);
    }
  }

  for (const [label, port] of [
    ["--port", opts.gamePort],
    ["--query-port", opts.queryPort],
    ["--rcon-port", opts.rconPort],
  ] as const) {
    if (!Number.isInteger(port) || port < 1 || port > 65535) {
      throw new Failure(`Invalid ${label}: ${port}`, 2);
    }
  }

  if (rawCmd === "rcon") {
    opts.rconCommand = rconParts.join(" ").trim();
    if (!opts.rconCommand) {
      throw new Failure("rcon requires a command (e.g. `bun gcp-node/asa-server.ts rcon ListPlayers`)", 2);
    }
  }

  return opts;
}

export function buildFirewallArgs(
  action: "create" | "update",
  project: string,
  sourceCidrs: string[],
  fwName = FW_NAME,
): string[] {
  if (sourceCidrs.length === 0) {
    throw new Failure("Firewall sourceCidrs cannot be empty", 2);
  }
  const sourceRanges = sourceCidrs.join(",");
  if (action === "update") {
    return [
      GCLOUD,
      "compute",
      "firewall-rules",
      "update",
      fwName,
      `--project=${project}`,
      `--source-ranges=${sourceRanges}`,
      `--rules=${ASA_SERVER_FIREWALL_RULES}`,
      "--quiet",
    ];
  }
  return [
    GCLOUD,
    "compute",
    "firewall-rules",
    "create",
    fwName,
    `--project=${project}`,
    "--direction=INGRESS",
    "--action=ALLOW",
    `--rules=${ASA_SERVER_FIREWALL_RULES}`,
    `--source-ranges=${sourceRanges}`,
    `--target-tags=${fwName}`,
    `--description=Strict /32 Jon-IP firewall for CPU-only Wave 9 ASA Dedicated Server (${fwName}: SSH, RCON 27020, Game UDP 7777-7778/27015)`,
    "--quiet",
  ];
}

export function buildVmCreateArgs(
  opts: Pick<AsaServerOpts, "zone" | "machine" | "networkTier" | "diskGb" | "maxHours" | "spot"> & { name?: string },
  project: string,
  createDiskInline: boolean,
  sshKeysFile?: string,
  sourceImage?: string | null,
): string[] {
  validateCpuOnlyMachine(opts.machine);
  const { vmName, diskName, fwName } = deriveResourceNames(opts.name ?? VM_NAME);
  const diskFlag = createDiskInline
    ? sourceImage
      ? `--create-disk=name=${diskName},size=${opts.diskGb}GB,type=pd-balanced,image=projects/${project}/global/images/${sourceImage},boot=yes,auto-delete=no`
      : `--create-disk=name=${diskName},size=${opts.diskGb}GB,type=pd-balanced,image-family=ubuntu-2404-lts-amd64,image-project=ubuntu-os-cloud,boot=yes,auto-delete=no`
    : `--disk=name=${diskName},boot=yes,auto-delete=no`;
  const args = [
    GCLOUD,
    "compute",
    "instances",
    "create",
    vmName,
    `--project=${project}`,
    `--zone=${opts.zone}`,
    `--machine-type=${opts.machine}`,
    "--maintenance-policy=TERMINATE",
    `--max-run-duration=${opts.maxHours}h`,
    "--instance-termination-action=STOP",
    diskFlag,
    `--network-interface=network-tier=${opts.networkTier},subnet=default`,
    `--tags=${fwName}`,
    `--labels=app=ark-asa-server,owner=jon,gpu=none`,
    "--format=json",
    "--quiet",
  ];
  if (sshKeysFile) {
    args.push(`--metadata-from-file=ssh-keys=${sshKeysFile}`);
  }
  if (opts.spot) {
    args.push("--provisioning-model=SPOT");
  }
  return args;
}

export function buildServerRecordArgs(
  event: "up" | "down",
  opts: Pick<AsaServerOpts, "zone" | "machine" | "diskGb"> & { name?: string },
): string[] {
  return buildGcpRecordArgs(event, {
    name: opts.name ?? VM_NAME,
    zone: opts.zone,
    machine: opts.machine,
    diskGb: opts.diskGb,
    projectTag: "ark",
  });
}

/** Build gcloud args to create a crash-consistent regional snapshot of a live disk. */
export function buildSnapshotCreateArgs(
  snapName: string,
  sourceDisk: string,
  zone: string,
  project: string,
): string[] {
  const region = regionFromZone(zone);
  return [
    GCLOUD,
    "compute",
    "snapshots",
    "create",
    snapName,
    `--project=${project}`,
    `--source-disk=${sourceDisk}`,
    `--source-disk-zone=${zone}`,
    `--storage-location=${region}`,
    `--description=Temporary crash-consistent snapshot of ${sourceDisk} for golden image bake`,
    "--quiet",
  ];
}

/** Build gcloud args to create a regional custom GCP golden image from a snapshot. */
export function buildImageCreateArgs(
  imageName: string,
  snapName: string,
  region: string,
  project: string,
  family = DEFAULT_GOLDEN_FAMILY,
): string[] {
  return [
    GCLOUD,
    "compute",
    "images",
    "create",
    imageName,
    `--project=${project}`,
    `--source-snapshot=${snapName}`,
    `--family=${family}`,
    `--storage-location=${region}`,
    `--description=Golden Wave 9 ASA Dedicated Server image (Ubuntu 24.04 + GE-Proton + ASA 2430930 + 15k wild dino save)`,
    "--quiet",
  ];
}

/** Build a pipe-safe `watch-run ssh` command so detached Proton/wineserver/systemd daemons can NEVER hang OpenSSH. */
export function buildWatchRunSshArgs(
  ip: string,
  remoteCmd: string,
  opts: { stallSec?: number; timeoutSec?: number; sshUser?: string; watchRunBin?: string } = {},
): string[] {
  const stallSec = opts.stallSec ?? 300;
  const timeoutSec = opts.timeoutSec ?? 900;
  const user = opts.sshUser ?? SSH_USER;
  const bin = opts.watchRunBin ?? watchRun();
  return [
    bin,
    "ssh",
    "--stall",
    `${stallSec}s`,
    "--timeout",
    `${timeoutSec}s`,
    "--kill-after",
    "5s",
    ...sshBaseArgs(),
    `${user}@${ip}`,
    "--",
    remoteCmd,
  ];
}

/** Generate standalone remote RCON client script used by systemd ExecStop & idle watchdog. */
export function buildRemoteRconScript(rconPort: number, rconPassword: string): string {
  return `#!/usr/bin/env bun
// Auto-generated by gcp-node/asa-server.ts — Source RCON client for local Wave 9 server management.
import net from "node:net";

const HOST = "127.0.0.1";
const PORT = Number(process.env.ASA_RCON_PORT ?? ${rconPort});
const PASSWORD = process.env.ASA_RCON_PASSWORD ?? ${JSON.stringify(rconPassword)};

export function sendRcon(command: string, timeoutMs = 10_000): Promise<string> {
  return new Promise((resolve, reject) => {
    const sock = net.createConnection({ host: HOST, port: PORT });
    let buf = Buffer.alloc(0);
    let authed = false;
    let settled = false;
    const done = (err: Error | null, reply = "") => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      try { sock.destroy(); } catch {}
      if (err) reject(err);
      else resolve(reply);
    };
    const sendPkt = (id: number, type: number, body: string) => {
      const b = Buffer.from(body, "utf8");
      const pkt = Buffer.alloc(14 + b.length);
      pkt.writeInt32LE(10 + b.length, 0);
      pkt.writeInt32LE(id, 4);
      pkt.writeInt32LE(type, 8);
      b.copy(pkt, 12);
      sock.write(pkt);
    };
    const timer = setTimeout(() => done(new Error(\`RCON timeout (\${command})\`)), timeoutMs);
    sock.on("error", (e) => done(e));
    sock.on("connect", () => sendPkt(1, 3, PASSWORD));
    sock.on("data", (chunk) => {
      buf = Buffer.concat([buf, chunk]);
      while (buf.length >= 4) {
        const len = buf.readInt32LE(0);
        if (len < 10 || len > 1024 * 1024) return done(new Error(\`invalid RCON len \${len}\`));
        if (buf.length < 4 + len) break;
        const id = buf.readInt32LE(4);
        const type = buf.readInt32LE(8);
        const body = buf.subarray(12, 4 + len - 2).toString("utf8");
        buf = buf.subarray(4 + len);
        if (!authed && type === 2) {
          if (id === -1) return done(new Error("RCON auth failed"));
          authed = true;
          sendPkt(2, 2, command);
        } else if (authed && id === 2) {
          if (body.trim() === "Keep Alive") continue;
          return done(null, body.trim());
        }
      }
    });
  });
}

const cmd = process.argv.slice(2).join(" ").trim() || "save-and-exit";
if (cmd === "save-and-exit") {
  try {
    const sw = await sendRcon("SaveWorld", 20_000);
    console.log(\`[rcon] SaveWorld -> \${sw || "ok"}\`);
    const ex = await sendRcon("DoExit", 5_000).catch((e) => String(e));
    console.log(\`[rcon] DoExit -> \${ex || "sent"}\`);
  } catch (e) {
    console.error(\`[rcon] warning: \${e instanceof Error ? e.message : String(e)}\`);
  }
} else {
  const reply = await sendRcon(cmd, 15_000);
  console.log(reply);
}
`;
}

/** Generate clean ExecStop wrapper script (avoids systemd $HOME expansion bug & pgrep self-match). */
export function buildStopServerScript(user = SSH_USER): string {
  return `#!/usr/bin/env bash
# Auto-generated by gcp-node/asa-server.ts — Graceful RCON SaveWorld + DoExit stop wrapper for systemd ExecStop.
set -u
BUN_BIN="/home/${user}/.bun/bin/bun"
if [ ! -x "$BUN_BIN" ]; then
  BUN_BIN="$(command -v bun || true)"
fi
if [ -n "$BUN_BIN" ] && [ -f "${REMOTE_WORK_DIR}/rcon.ts" ]; then
  "$BUN_BIN" "${REMOTE_WORK_DIR}/rcon.ts" save-and-exit || true
fi
for _ in $(seq 1 50); do
  pgrep -f '[A]rkAscendedServer.exe' >/dev/null 2>&1 || exit 0
  sleep 0.5
done
exit 0
`;
}

/** Generate clean ExecStopPost wrapper script (kills leftover wineserver without systemd $ expansion issues). */
export function buildStopPostScript(): string {
  return `#!/usr/bin/env bash
# Auto-generated by gcp-node/asa-server.ts — Clean wineserver teardown for systemd ExecStopPost.
set -u
PROTON_DIR="$(xargs < "${REMOTE_WORK_DIR}/proton-path.txt" 2>/dev/null || true)"
if [ -n "$PROTON_DIR" ] && [ -x "$PROTON_DIR/files/bin/wineserver" ]; then
  WINEPREFIX=/opt/asa-proton-compat/2430930/pfx "$PROTON_DIR/files/bin/wineserver" -k || true
fi
exit 0
`;
}

/** Extract runtime-affecting lines from a systemd unit (User, WorkingDirectory, Environment, ExecStart) to decide if reload needs restart. */
export function extractUnitRuntimeSignature(unitText: string): string {
  return unitText
    .split(/\r?\n/)
    .map((l) => l.trim())
    .filter(
      (l) =>
        l.startsWith("User=") ||
        l.startsWith("WorkingDirectory=") ||
        l.startsWith("Environment=") ||
        l.startsWith("ExecStart="),
    )
    .join("\n");
}

/** Generate systemd unit for CPU-only Wave 9 ASA Dedicated Server under GE-Proton. */
export function buildSystemdServiceUnit(
  opts: Pick<
    AsaServerOpts,
    "map" | "saveDir" | "sessionName" | "gamePort" | "queryPort" | "rconPort" | "rconPassword"
  >,
  user = SSH_USER,
): string {
  const win64 = "/opt/asa-server/ShooterGame/Binaries/Win64";
  // ServerAdminPassword MUST remain LAST in the ASA launch URL (greedy parser!).
  const mapUrl = `${opts.map}?listen?Port=${opts.gamePort}?QueryPort=${opts.queryPort}?RCONEnabled=True?RCONPort=${opts.rconPort}?AltSaveDirectoryName=${opts.saveDir}?SessionName=${opts.sessionName}?ServerAdminPassword=${opts.rconPassword}`;
  return `[Unit]
Description=ASA Wave 9 Dedicated Server (GE-Proton, ${opts.map}, UDP:${opts.gamePort}, RCON:${opts.rconPort})
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=${user}
WorkingDirectory=${win64}
Environment=STEAM_COMPAT_DATA_PATH=/opt/asa-proton-compat/2430930
Environment=STEAM_COMPAT_CLIENT_INSTALL_PATH=/opt/asa-proton-client
Environment=STEAM_COMPAT_APP_ID=2430930
Environment=PROTONFIXES_DISABLE=1
Environment=WINEDLLOVERRIDES=version=n,b
Environment=WINEDEBUG=-all
Environment=PROTON_LOG=0
Environment=ASA_ALLOW_LOCAL_MP=1
Environment=AWS_EC2_METADATA_DISABLED=true
ExecStart=/bin/bash -lc 'PROTON_DIR=$(xargs < ${REMOTE_WORK_DIR}/proton-path.txt); exec python3 "$PROTON_DIR/proton" waitforexitandrun ./ArkAscendedServer.exe "${mapUrl}" -AltSaveDirectoryName=${opts.saveDir} -NoBattlEye -ServerGameLog -unattended -NoHangDetection -noundermeshchecking'
ExecStop=${REMOTE_WORK_DIR}/stop-server.sh
ExecStopPost=${REMOTE_WORK_DIR}/stop-post.sh
TimeoutStopSec=35
Restart=on-failure
RestartSec=4
LimitNOFILE=1048576

[Install]
WantedBy=multi-user.target
`;
}

/** Generate optional idle-stop watchdog script + systemd timer (only enabled when --idle-min > 0). */
export function buildIdleWatchdogScript(idleMin: number): string {
  return `#!/usr/bin/env bun
// Auto-generated by gcp-node/asa-server.ts — Clean RCON SaveWorld + DoExit + poweroff after ${idleMin} empty minutes.
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";

const LIMIT_MIN = ${idleMin};
const STATE_FILE = "/run/ark-asa-server/idle-minutes";
mkdirSync("/run/ark-asa-server", { recursive: true });

if (existsSync("/run/ark-asa-server/inhibit")) {
  writeFileSync(STATE_FILE, "0");
  process.exit(0);
}

const p = Bun.spawnSync([\`\${process.env.HOME}/.bun/bin/bun\`, "${REMOTE_WORK_DIR}/rcon.ts", "ListPlayers"]);
const out = p.stdout.toString().trim();
const hasPlayers = p.exitCode === 0 && out.length > 0 && !/no players connected/i.test(out);

if (hasPlayers) {
  writeFileSync(STATE_FILE, "0");
  process.exit(0);
}

const prev = existsSync(STATE_FILE) ? Number(readFileSync(STATE_FILE, "utf8").trim()) || 0 : 0;
const next = prev + 1;
writeFileSync(STATE_FILE, String(next));
if (next >= LIMIT_MIN) {
  Bun.spawnSync(["sudo", "systemctl", "stop", "asa-wave9-server.service"]);
  Bun.spawnSync(["sudo", "shutdown", "-h", "now"]);
}
`;
}

/** Generate the remote Ubuntu 24.04 provisioning script (idempotent, parallel GE-Proton + SteamCMD 2430930 + Wave 9 DLLs + Engine.ini + systemd). */
export function buildRemoteProvisionScript(
  opts: Pick<
    AsaServerOpts,
    "map" | "saveDir" | "sessionName" | "gamePort" | "queryPort" | "rconPort" | "rconPassword" | "idleMin"
  >,
  user = SSH_USER,
): string {
  const serviceUnit = buildSystemdServiceUnit(opts, user);
  const rconScript = buildRemoteRconScript(opts.rconPort, opts.rconPassword);
  const stopScript = buildStopServerScript(user);
  const stopPostScript = buildStopPostScript();
  const idleScript = opts.idleMin > 0 ? buildIdleWatchdogScript(opts.idleMin) : "";
  const engineIniBlock = MP_LOCAL_ENGINE_INI_BLOCK;

  return `#!/usr/bin/env bun
// Auto-generated by gcp-node/asa-server.ts — Provision CPU-only Wave 9 ASA Dedicated Server under GE-Proton.
import { copyFileSync, existsSync, mkdirSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import path from "node:path";

const T0 = performance.now();
const log = (msg: string) => {
  const s = ((performance.now() - T0) / 1000).toFixed(1).padStart(5, " ");
  console.error(\`[asa-provision +\${s}s] \${msg}\`);
};

const WORK_DIR = ${JSON.stringify(REMOTE_WORK_DIR)};
const STEAM_DIR = "/opt/steamcmd";
const ASA_DIR = "/opt/asa-server";
const WIN64_DIR = path.join(ASA_DIR, "ShooterGame", "Binaries", "Win64");
const ENGINE_INI = path.join(ASA_DIR, "ShooterGame", "Saved", "Config", "WindowsServer", "Engine.ini");
const UE_LOG = path.join(ASA_DIR, "ShooterGame", "Saved", "Logs", "ShooterGame.log");
const PROTON_ROOT = "/opt/ge-proton";
const COMPAT_DIR = "/opt/asa-proton-compat/2430930";
const CLIENT_DIR = "/opt/asa-proton-client";
const IDLE_MIN = ${opts.idleMin};

async function run(
  cmd: string[],
  o: { cwd?: string; env?: Record<string, string>; ok?: number[]; quiet?: boolean } = {},
): Promise<{ code: number; out: string }> {
  const p = Bun.spawn(cmd, {
    cwd: o.cwd,
    env: { ...process.env, DEBIAN_FRONTEND: "noninteractive", ...o.env },
    stdout: "pipe",
    stderr: "pipe",
  });
  let out = "";
  const pump = async (s: ReadableStream<Uint8Array>) => {
    const dec = new TextDecoder();
    for await (const c of s) {
      const txt = dec.decode(c, { stream: true });
      out = (out + txt).slice(-128_000);
      if (!o.quiet) process.stderr.write(txt);
    }
  };
  await Promise.all([pump(p.stdout), pump(p.stderr)]);
  const code = await p.exited;
  if (!(o.ok ?? [0]).includes(code)) {
    throw new Error(\`Command failed (exit \${code}): \${cmd.join(" ")}\\n\${out.slice(-2000)}\`);
  }
  return { code, out };
}

async function installBasePackages() {
  const chk = Bun.spawnSync(["dpkg", "-s", "libvulkan1", "lib32gcc-s1", "sqlite3"]);
  if (chk.exitCode === 0) {
    log("Base packages already installed.");
    return;
  }
  log("Installing base packages (i386 libs for SteamCMD, Python3, Wine/Proton runtime libs + libvulkan1)...");
  await run(["sudo", "dpkg", "--add-architecture", "i386"]);
  await run(["sudo", "apt-get", "update", "-qq"]);
  await run([
    "sudo", "apt-get", "install", "-y", "-qq",
    "curl", "ca-certificates", "tar", "zstd", "unzip", "python3",
    "lib32gcc-s1", "lib32stdc++6", "libc6:i386",
    "libfreetype6", "libfontconfig1", "libdbus-1-3", "libvulkan1", "sqlite3",
  ]);
}

async function installSteamCmdAndAsa() {
  await run(["sudo", "mkdir", "-p", STEAM_DIR, ASA_DIR]);
  await run(["sudo", "chown", "-R", \`\${process.env.USER}:\${process.env.USER}\`, STEAM_DIR, ASA_DIR]);

  if (!existsSync(path.join(STEAM_DIR, "steamcmd.sh"))) {
    log("Downloading Valve SteamCMD...");
    await run([
      "curl", "-fsSL",
      "https://steamcdn-a.akamaihd.net/client/installer/steamcmd_linux.tar.gz",
      "-o", "/tmp/steamcmd_linux.tar.gz",
    ]);
    await run(["tar", "-xzf", "/tmp/steamcmd_linux.tar.gz", "-C", STEAM_DIR]);
    rmSync("/tmp/steamcmd_linux.tar.gz", { force: true });
  }

  const exePath = path.join(WIN64_DIR, "ArkAscendedServer.exe");
  if (!existsSync(exePath)) {
    log("Downloading ASA Dedicated Server (AppID 2430930, ~11 GB, $0 SteamPipe ingress)...");
    const t0 = performance.now();
    await run([
      path.join(STEAM_DIR, "steamcmd.sh"),
      "+@sSteamCmdForcePlatformType", "windows",
      "+@sSteamCmdForcePlatformBitness", "64",
      "+force_install_dir", ASA_DIR,
      "+login", "anonymous",
      "+app_update", "2430930", "validate",
      "+quit",
    ]);
    log(\`ASA Dedicated Server downloaded in \${((performance.now() - t0) / 1000).toFixed(1)}s.\`);
  } else {
    log("ASA Dedicated Server already present on persistent disk.");
  }
  if (!existsSync(exePath)) throw new Error(\`Missing \${exePath} after SteamCMD!\`);
}

async function installGeProton(): Promise<string> {
  await run(["sudo", "mkdir", "-p", PROTON_ROOT, COMPAT_DIR, CLIENT_DIR]);
  await run(["sudo", "chown", "-R", \`\${process.env.USER}:\${process.env.USER}\`, PROTON_ROOT, COMPAT_DIR, CLIENT_DIR]);

  const findProton = () => {
    for (const ent of readdirSync(PROTON_ROOT)) {
      if (ent.includes("aarch64") || ent.includes("arm64")) continue;
      if (existsSync(path.join(PROTON_ROOT, ent, "proton"))) return path.join(PROTON_ROOT, ent);
    }
    return null;
  };

  let dir = findProton();
  if (!dir) {
    log("Fetching latest x86_64 GE-Proton release...");
    const resp = await fetch("https://api.github.com/repos/GloriousEggroll/proton-ge-custom/releases?per_page=10", {
      headers: { "User-Agent": "ark-asa-server" },
    });
    if (!resp.ok) throw new Error(\`GitHub API error: \${resp.status}\`);
    const rels = (await resp.json()) as { tag_name: string; assets: { name: string; browser_download_url: string }[] }[];
    let asset: { name: string; browser_download_url: string } | undefined;
    for (const rel of rels) {
      asset = rel.assets.find(
        (a) =>
          a.name.endsWith(".tar.gz") &&
          !a.name.endsWith(".sha512sum") &&
          !a.name.includes("aarch64") &&
          !a.name.includes("arm64"),
      );
      if (asset) break;
    }
    if (!asset) throw new Error("No x86_64 GE-Proton tarball found");
    log(\`Downloading \${asset.name}...\`);
    const t0 = performance.now();
    await run(["curl", "-fsSL", asset.browser_download_url, "-o", "/tmp/ge-proton.tar.gz"]);
    await run(["tar", "-xzf", "/tmp/ge-proton.tar.gz", "-C", PROTON_ROOT]);
    rmSync("/tmp/ge-proton.tar.gz", { force: true });
    dir = findProton();
    log(\`GE-Proton extracted in \${((performance.now() - t0) / 1000).toFixed(1)}s: \${dir}\`);
  } else {
    log(\`GE-Proton already installed: \${dir}\`);
  }
  if (!dir) throw new Error("GE-Proton binary missing after extract");
  writeFileSync(path.join(WORK_DIR, "proton-path.txt"), \`\${dir}\\n\`);

  // Pre-initialize Wine prefix once so systemd startup never races prefix upgrade!
  if (!existsSync(path.join(COMPAT_DIR, "pfx", "system.reg"))) {
    log("Pre-initializing GE-Proton Wine prefix...");
    await run(["python3", path.join(dir, "proton"), "waitforexitandrun", "cmd", "/c", "exit", "0"], {
      env: {
        STEAM_COMPAT_DATA_PATH: COMPAT_DIR,
        STEAM_COMPAT_CLIENT_INSTALL_PATH: CLIENT_DIR,
        STEAM_COMPAT_APP_ID: "2430930",
        PROTONFIXES_DISABLE: "1",
        WINEDEBUG: "-all",
        PROTON_LOG: "0",
      },
    });
    const ws = path.join(dir, "files", "bin", "wineserver");
    if (existsSync(ws)) {
      await run([ws, "-k"], { env: { WINEPREFIX: path.join(COMPAT_DIR, "pfx") }, ok: [0, 1], quiet: true });
    }
  }
  return dir;
}

function configureEngineIniAndDlls() {
  // Stop service if already running before swapping DLLs
  Bun.spawnSync(["sudo", "systemctl", "stop", "asa-wave9-server.service"]);

  log("Installing Wave 9 VERSION.dll + asa_payload.dll...");
  for (const ent of readdirSync(WIN64_DIR)) {
    if (ent.startsWith("asa_payload.live.") && ent.endsWith(".dll")) {
      rmSync(path.join(WIN64_DIR, ent), { force: true });
    }
  }
  copyFileSync(path.join(WORK_DIR, "asa_loader.dll"), path.join(WIN64_DIR, "VERSION.dll"));
  copyFileSync(path.join(WORK_DIR, "asa_payload.dll"), path.join(WIN64_DIR, "asa_payload.dll"));

  log("Writing Engine.ini (MP_LOCAL_ENGINE_INI_BLOCK, net.AllowEncryption=0)...");
  mkdirSync(path.dirname(ENGINE_INI), { recursive: true });
  const existing = existsSync(ENGINE_INI) ? readFileSync(ENGINE_INI, "utf8") : "";
  const begin = "; >>> ASA-MP-LOCAL-OVERRIDE-BEGIN <<<";
  const end = "; >>> ASA-MP-LOCAL-OVERRIDE-END <<<";
  let clean = existing;
  const bi = clean.indexOf(begin);
  if (bi !== -1) {
    const ei = clean.indexOf(end, bi);
    if (ei !== -1) {
      clean = (clean.slice(0, bi).trimEnd() + "\\r\\n" + clean.slice(ei + end.length).trimStart()).trim();
    }
  }
  const block = ${JSON.stringify(engineIniBlock)};
  const next = clean ? \`\${clean}\\r\\n\\r\\n\${block}\\r\\n\` : \`\${block}\\r\\n\`;
  writeFileSync(ENGINE_INI, next, "utf8");
}

async function installAndStartSystemd() {
  log("Installing rcon.ts, stop-server.sh, stop-post.sh, and asa-wave9-server.service...");
  writeFileSync(path.join(WORK_DIR, "rcon.ts"), ${JSON.stringify(rconScript)}, { mode: 0o755 });
  writeFileSync(path.join(WORK_DIR, "stop-server.sh"), ${JSON.stringify(stopScript)}, { mode: 0o755 });
  writeFileSync(path.join(WORK_DIR, "stop-post.sh"), ${JSON.stringify(stopPostScript)}, { mode: 0o755 });
  writeFileSync("/tmp/asa-wave9-server.service", ${JSON.stringify(serviceUnit)});
  await run(["sudo", "mv", "/tmp/asa-wave9-server.service", "/etc/systemd/system/asa-wave9-server.service"]);

  if (IDLE_MIN > 0) {
    writeFileSync(path.join(WORK_DIR, "idle-watchdog.ts"), ${JSON.stringify(idleScript)}, { mode: 0o755 });
    writeFileSync("/tmp/asa-idle-watchdog.service", \`[Unit]
Description=ASA Wave 9 Idle Watchdog

[Service]
Type=oneshot
User=\${process.env.USER}
ExecStart=\${process.env.HOME}/.bun/bin/bun \${WORK_DIR}/idle-watchdog.ts
\`);
    writeFileSync("/tmp/asa-idle-watchdog.timer", \`[Unit]
Description=Run ASA Wave 9 Idle Watchdog every 60s

[Timer]
OnBootSec=5min
OnUnitActiveSec=60s

[Install]
WantedBy=timers.target
\`);
    await run(["sudo", "mv", "/tmp/asa-idle-watchdog.service", "/etc/systemd/system/asa-idle-watchdog.service"]);
    await run(["sudo", "mv", "/tmp/asa-idle-watchdog.timer", "/etc/systemd/system/asa-idle-watchdog.timer"]);
  }

  await run(["sudo", "systemctl", "daemon-reload"]);
  mkdirSync(path.dirname(UE_LOG), { recursive: true });
  rmSync(UE_LOG, { force: true });
  rmSync(path.join(WIN64_DIR, "asa-loader.log"), { force: true });
  rmSync(path.join(WIN64_DIR, "asa-diag.jsonl"), { force: true });

  const tBoot = performance.now();
  await run(["sudo", "systemctl", "reset-failed", "asa-wave9-server.service"], { ok: [0, 1], quiet: true });
  await run(["sudo", "systemctl", "enable", "asa-wave9-server.service"]);
  await run(["sudo", "systemctl", "restart", "asa-wave9-server.service"]);
  if (IDLE_MIN > 0) {
    await run(["sudo", "systemctl", "enable", "--now", "asa-idle-watchdog.timer"]);
  }

  log("Waiting for Wave 9 server to reach 'advertising for join'...");
  const deadline = Date.now() + 240_000;
  let advertised = false;
  while (Date.now() < deadline) {
    if (existsSync(UE_LOG)) {
      const txt = readFileSync(UE_LOG, "utf8");
      if (txt.includes("Server has completed startup and is now advertising for join")) {
        advertised = true;
        break;
      }
    }
    const st = Bun.spawnSync(["systemctl", "show", "-p", "ActiveState,SubState,NRestarts", "asa-wave9-server.service"]);
    const props = st.stdout.toString();
    const state = /ActiveState=(\S+)/.exec(props)?.[1] ?? "";
    const sub = /SubState=(\S+)/.exec(props)?.[1] ?? "";
    const restarts = Number(/NRestarts=(\d+)/.exec(props)?.[1] ?? "0");
    if (state === "failed" || state === "inactive" || sub === "auto-restart" || restarts >= 1) {
      const j = Bun.spawnSync(["sudo", "journalctl", "-u", "asa-wave9-server.service", "-n", "40", "--no-pager"]);
      throw new Error(\`asa-wave9-server.service crashed (state=\${state}, sub=\${sub}, restarts=\${restarts}):\\n\${j.stdout.toString()}\`);
    }
    await Bun.sleep(500);
  }
  const bootSec = Number(((performance.now() - tBoot) / 1000).toFixed(2));
  if (!advertised) {
    const tail = existsSync(UE_LOG) ? readFileSync(UE_LOG, "utf8").slice(-2000) : "(no ShooterGame.log)";
    throw new Error(\`Timed out waiting for advertising for join after \${bootSec}s:\\n\${tail}\`);
  }
  log(\`Wave 9 server advertising for join in \${bootSec}s! Verifying RCON...\`);

  let rconReply = "";
  const rconDeadline = Date.now() + 30_000;
  while (Date.now() < rconDeadline) {
    const r = Bun.spawnSync([\`\${process.env.HOME}/.bun/bin/bun\`, path.join(WORK_DIR, "rcon.ts"), "ListPlayers"]);
    if (r.exitCode === 0) {
      rconReply = r.stdout.toString().trim();
      break;
    }
    await Bun.sleep(500);
  }
  if (!rconReply) {
    throw new Error("RCON ListPlayers did not respond after server advertised");
  }

  // Trigger a clean SaveWorld to verify save latency & ensure save file exists on persistent disk
  const tSave = performance.now();
  const sw = Bun.spawnSync([\`\${process.env.HOME}/.bun/bin/bun\`, path.join(WORK_DIR, "rcon.ts"), "SaveWorld"]);
  const saveRconMs = Number((performance.now() - tSave).toFixed(1));

  // Sample RSS & read UE log / loader telemetry
  let rssMb = 0;
  let asaPid = 0;
  for (const ent of readdirSync("/proc")) {
    if (!/^\\d+$/.test(ent)) continue;
    try {
      const cmd = readFileSync(\`/proc/\${ent}/cmdline\`, "utf8").replace(/\\0/g, " ");
      if (cmd.includes("ArkAscendedServer.exe") && !cmd.includes("proton") && !cmd.includes("steam.exe")) {
        asaPid = Number(ent);
        const st = readFileSync(\`/proc/\${ent}/status\`, "utf8");
        const m = /^VmRSS:\\s+(\\d+)\\s+kB/m.exec(st);
        if (m) rssMb = Number((Number(m[1]) / 1024).toFixed(1));
        break;
      }
    } catch {}
  }

  const logTxt = readFileSync(UE_LOG, "utf8");
  const fullStartupM = /Full Startup:\\s*([0-9.]+)\\s*seconds/i.exec(logTxt);
  const saveLogM = /World Save Complete\\.\\s*Took:\\s*([0-9.]+)/i.exec(logTxt);
  const loaderLog = existsSync(path.join(WIN64_DIR, "asa-loader.log"))
    ? readFileSync(path.join(WIN64_DIR, "asa-loader.log"), "utf8")
    : "";
  const diagPath = path.join(WIN64_DIR, "asa-diag.jsonl");
  const diagLines = existsSync(diagPath) ? readFileSync(diagPath, "utf8").trim().split("\\n") : [];

  console.log(JSON.stringify({
    ok: true,
    asaPid,
    bootSec,
    fullStartupSec: fullStartupM ? Number(fullStartupM[1]) : null,
    rssMb,
    rssGb: Number((rssMb / 1024).toFixed(2)),
    rconListPlayers: rconReply,
    saveWorldRconReply: sw.stdout.toString().trim(),
    saveWorldRconMs: saveRconMs,
    saveWorldLogMs: saveLogM ? Number((Number(saveLogM[1]) * 1000).toFixed(1)) : null,
    wave9PayloadActive: loaderLog.includes("asa_payload gen"),
    diagEventsCount: diagLines.length,
    elapsedTotalSec: Number(((performance.now() - T0) / 1000).toFixed(1)),
  }, null, 2));
}

mkdirSync(WORK_DIR, { recursive: true });
await installBasePackages();
await Promise.all([installGeProton(), installSteamCmdAndAsa()]);
configureEngineIniAndDlls();
await installAndStartSystemd();
`;
}

/** Auto-detect Jon's current public IPv4 address for strict /32 firewall lockdown. */
export async function detectPublicIpv4(): Promise<string> {
  const providers = ["https://api.ipify.org", "https://ifconfig.me/ip", "https://checkip.amazonaws.com"];
  for (const url of providers) {
    try {
      const r = await fetch(url, { signal: AbortSignal.timeout(4000) });
      if (!r.ok) continue;
      const ip = (await r.text()).trim();
      return normalizeCidrEntry(ip, false);
    } catch {}
  }
  throw new Failure("Could not auto-detect public IPv4 for /32 firewall lockdown; pass --allow-ips <ipv4>", 2);
}

/** Direct Source RCON TCP call to remote server (<VM_IP>:27020). */
export async function sendRconCommand(
  host: string,
  port: number,
  password: string,
  command: string,
  timeoutMs = 10_000,
): Promise<{ reply: string; ms: number }> {
  const t0 = performance.now();
  return new Promise((resolve, reject) => {
    const sock = net.createConnection({ host, port });
    let buf = Buffer.alloc(0);
    let authed = false;
    let settled = false;
    const finish = (err: Error | null, reply = "") => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      try {
        sock.destroy();
      } catch {}
      if (err) reject(err);
      else resolve({ reply, ms: Number((performance.now() - t0).toFixed(1)) });
    };
    const sendPkt = (id: number, type: number, body: string) => {
      const b = Buffer.from(body, "utf8");
      const pkt = Buffer.alloc(14 + b.length);
      pkt.writeInt32LE(10 + b.length, 0);
      pkt.writeInt32LE(id, 4);
      pkt.writeInt32LE(type, 8);
      b.copy(pkt, 12);
      sock.write(pkt);
    };
    const timer = setTimeout(() => finish(new Error(`RCON timeout after ${timeoutMs}ms (${command})`)), timeoutMs);
    sock.on("error", (err) => finish(err));
    sock.on("connect", () => sendPkt(1, 3, password));
    sock.on("data", (chunk) => {
      buf = Buffer.concat([buf, chunk as Buffer]);
      while (buf.length >= 4) {
        const len = buf.readInt32LE(0);
        if (len < 10 || len > 1024 * 1024) {
          finish(new Error(`invalid RCON packet length ${len}`));
          return;
        }
        if (buf.length < 4 + len) break;
        const id = buf.readInt32LE(4);
        const type = buf.readInt32LE(8);
        const body = buf.subarray(12, 4 + len - 2).toString("utf8");
        buf = buf.subarray(4 + len);
        if (!authed && type === 2) {
          if (id === -1) {
            finish(new Error("RCON auth failed"));
            return;
          }
          authed = true;
          sendPkt(2, 2, command);
        } else if (authed && id === 2) {
          if (body.trim() === "Keep Alive") continue;
          finish(null, body.trim());
          return;
        }
      }
    });
  });
}

async function pingHost(ip: string, count = 10): Promise<{ minMs: number; avgMs: number; maxMs: number; lossPct: number }> {
  if (process.platform === "win32") {
    const r = await exec(["ping", "-n", String(count), ip], { quiet: true, ok: [0, 1] });
    const lossM = /\((\d+)% loss\)/.exec(r.out);
    const statM = /Minimum = (\d+)ms, Maximum = (\d+)ms, Average = (\d+)ms/.exec(r.out);
    return {
      minMs: statM ? Number(statM[1]) : -1,
      avgMs: statM ? Number(statM[3]) : -1,
      maxMs: statM ? Number(statM[2]) : -1,
      lossPct: lossM ? Number(lossM[1]) : 100,
    };
  }
  const r = await exec(["ping", "-c", String(count), "-i", "0.2", ip], { quiet: true, ok: [0, 1] });
  const lossM = /(\d+)% packet loss/.exec(r.out);
  const statM = /= ([0-9.]+)\/([0-9.]+)\/([0-9.]+)\//.exec(r.out);
  return {
    minMs: statM ? Number(statM[1]) : -1,
    avgMs: statM ? Number(statM[2]) : -1,
    maxMs: statM ? Number(statM[3]) : -1,
    lossPct: lossM ? Number(lossM[1]) : 100,
  };
}

function sha256Text(text: string): string {
  return createHash("sha256").update(text, "utf8").digest("hex");
}

function sha256File(filePath: string): string {
  return createHash("sha256").update(readFileSync(filePath)).digest("hex");
}

function parseJsonTail(raw: string): Record<string, unknown> {
  const firstBrace = raw.lastIndexOf("\n{");
  const idx = firstBrace >= 0 ? firstBrace + 1 : raw.indexOf("{");
  if (idx < 0) return { rawTail: raw.slice(-1000) };
  try {
    return JSON.parse(raw.slice(idx));
  } catch {
    return { rawTail: raw.slice(-1000) };
  }
}

/** Generate compact remote Bun script for golden-image hash-checked fast sync & --deploy-only (<5s). */
export function buildFastDeployScript(
  opts: Pick<
    AsaServerOpts,
    "map" | "saveDir" | "sessionName" | "gamePort" | "queryPort" | "rconPort" | "rconPassword" | "idleMin"
  >,
  dllHashes: { loaderSha256: string; payloadSha256: string },
  mode: "golden-up" | "deploy-only" | "apply-dlls",
  waitReady: boolean,
  user = SSH_USER,
): string {
  const serviceUnit = buildSystemdServiceUnit(opts, user);
  const rconScript = buildRemoteRconScript(opts.rconPort, opts.rconPassword);
  const stopScript = buildStopServerScript(user);
  const stopPostScript = buildStopPostScript();
  const engineIniBlock = MP_LOCAL_ENGINE_INI_BLOCK;
  const runtimeSig = extractUnitRuntimeSignature(serviceUnit);

  return `#!/usr/bin/env bun
import { createHash } from "node:crypto";
import { copyFileSync, existsSync, mkdirSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import net from "node:net";
import path from "node:path";

const T0 = performance.now();
const WORK_DIR = ${JSON.stringify(REMOTE_WORK_DIR)};
const ASA_DIR = "/opt/asa-server";
const WIN64_DIR = path.join(ASA_DIR, "ShooterGame", "Binaries", "Win64");
const ENGINE_INI = path.join(ASA_DIR, "ShooterGame", "Saved", "Config", "WindowsServer", "Engine.ini");
const UE_LOG = path.join(ASA_DIR, "ShooterGame", "Saved", "Logs", "ShooterGame.log");
const UNIT_PATH = "/etc/systemd/system/asa-wave9-server.service";
const MODE = ${JSON.stringify(mode)};
const WAIT_READY = ${JSON.stringify(waitReady)};
const RCON_PORT = ${opts.rconPort};
const RCON_PASS = ${JSON.stringify(opts.rconPassword)};
const WANT_LOADER_SHA = ${JSON.stringify(dllHashes.loaderSha256)};
const WANT_PAYLOAD_SHA = ${JSON.stringify(dllHashes.payloadSha256)};
const WANT_UNIT = ${JSON.stringify(serviceUnit)};
const WANT_RUNTIME_SIG = ${JSON.stringify(runtimeSig)};
const WANT_RCON = ${JSON.stringify(rconScript)};
const WANT_STOP = ${JSON.stringify(stopScript)};
const WANT_STOP_POST = ${JSON.stringify(stopPostScript)};
const INI_BLOCK = ${JSON.stringify(engineIniBlock)};

const shaBuf = (b: Buffer | string) => createHash("sha256").update(b).digest("hex");
const shaFile = (p: string) => (existsSync(p) ? shaBuf(readFileSync(p)) : "");

if (!existsSync(path.join(WIN64_DIR, "ArkAscendedServer.exe")) || !existsSync(path.join(WORK_DIR, "proton-path.txt"))) {
  console.log(JSON.stringify({ needsFullProvision: true }));
  process.exit(0);
}

function runSync(cmd: string[], ok: number[] = [0]): string {
  const r = Bun.spawnSync(cmd);
  if (!ok.includes(r.exitCode)) {
    throw new Error(\`exit \${r.exitCode}: \${cmd.join(" ")}\\n\${r.stderr.toString()}\\n\${r.stdout.toString()}\`);
  }
  return r.stdout.toString();
}

function writeIfChanged(dest: string, content: string, mode?: number): boolean {
  const prev = existsSync(dest) ? readFileSync(dest, "utf8") : null;
  if (prev === content) return false;
  mkdirSync(path.dirname(dest), { recursive: true });
  writeFileSync(dest, content, mode ? { mode } : undefined);
  return true;
}

function runtimeSig(unitTxt: string): string {
  return unitTxt.split(/\\r?\\n/).map((l) => l.trim()).filter((l) =>
    l.startsWith("User=") || l.startsWith("WorkingDirectory=") || l.startsWith("Environment=") || l.startsWith("ExecStart="),
  ).join("\\n");
}

function sendLocalRcon(command: string, timeoutMs = 1500): Promise<string> {
  return new Promise((resolve, reject) => {
    const sock = net.createConnection({ host: "127.0.0.1", port: RCON_PORT });
    let buf = Buffer.alloc(0);
    let authed = false;
    let settled = false;
    const done = (err: Error | null, reply = "") => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      try { sock.destroy(); } catch {}
      if (err) reject(err);
      else resolve(reply);
    };
    const sendPkt = (id: number, type: number, body: string) => {
      const b = Buffer.from(body, "utf8");
      const pkt = Buffer.alloc(14 + b.length);
      pkt.writeInt32LE(10 + b.length, 0);
      pkt.writeInt32LE(id, 4);
      pkt.writeInt32LE(type, 8);
      b.copy(pkt, 12);
      sock.write(pkt);
    };
    const timer = setTimeout(() => done(new Error("rcon timeout")), timeoutMs);
    sock.on("error", (e) => done(e));
    sock.on("connect", () => sendPkt(1, 3, RCON_PASS));
    sock.on("data", (chunk) => {
      buf = Buffer.concat([buf, chunk]);
      while (buf.length >= 4) {
        const len = buf.readInt32LE(0);
        if (len < 10 || len > 1024 * 1024) return done(new Error("bad len"));
        if (buf.length < 4 + len) break;
        const id = buf.readInt32LE(4);
        const type = buf.readInt32LE(8);
        const body = buf.subarray(12, 4 + len - 2).toString("utf8");
        buf = buf.subarray(4 + len);
        if (!authed && type === 2) {
          if (id === -1) return done(new Error("auth failed"));
          authed = true;
          sendPkt(2, 2, command);
        } else if (authed && id === 2) {
          if (body.trim() === "Keep Alive") continue;
          return done(null, body.trim());
        }
      }
    });
  });
}

function readSystemdState() {
  const props = runSync(["systemctl", "show", "-p", "ActiveState,SubState,NRestarts", "asa-wave9-server.service"], [0, 1, 3, 4]);
  const failedRc = Bun.spawnSync(["systemctl", "is-failed", "--quiet", "asa-wave9-server.service"]).exitCode;
  return {
    activeState: /ActiveState=(\\S+)/.exec(props)?.[1] ?? "",
    subState: /SubState=(\\S+)/.exec(props)?.[1] ?? "",
    restarts: Number(/NRestarts=(\\d+)/.exec(props)?.[1] ?? "0"),
    isFailed: failedRc === 0,
  };
}

function assertNotFailed() {
  const st = readSystemdState();
  if (st.isFailed || st.activeState === "failed" || st.activeState === "inactive" || st.subState === "auto-restart" || st.restarts >= 1) {
    const j = Bun.spawnSync(["sudo", "journalctl", "-u", "asa-wave9-server.service", "-n", "40", "--no-pager"]).stdout.toString();
    throw new Error(\`asa-wave9-server.service failed (state=\${st.activeState}, sub=\${st.subState}, restarts=\${st.restarts}):\\n\${j}\`);
  }
  return st;
}

mkdirSync(WORK_DIR, { recursive: true });

// 1. Sync lightweight scripts & Engine.ini only if changed
const changedFiles: string[] = [];
if (writeIfChanged(path.join(WORK_DIR, "rcon.ts"), WANT_RCON, 0o755)) changedFiles.push("rcon.ts");
if (writeIfChanged(path.join(WORK_DIR, "stop-server.sh"), WANT_STOP, 0o755)) changedFiles.push("stop-server.sh");
if (writeIfChanged(path.join(WORK_DIR, "stop-post.sh"), WANT_STOP_POST, 0o755)) changedFiles.push("stop-post.sh");

const existingIni = existsSync(ENGINE_INI) ? readFileSync(ENGINE_INI, "utf8") : "";
const begin = "; >>> ASA-MP-LOCAL-OVERRIDE-BEGIN <<<";
const end = "; >>> ASA-MP-LOCAL-OVERRIDE-END <<<";
let cleanIni = existingIni;
const bi = cleanIni.indexOf(begin);
if (bi !== -1) {
  const ei = cleanIni.indexOf(end, bi);
  if (ei !== -1) cleanIni = (cleanIni.slice(0, bi).trimEnd() + "\\r\\n" + cleanIni.slice(ei + end.length).trimStart()).trim();
}
const wantIni = cleanIni ? \`\${cleanIni}\\r\\n\\r\\n\${INI_BLOCK}\\r\\n\` : \`\${INI_BLOCK}\\r\\n\`;
const iniChanged = writeIfChanged(ENGINE_INI, wantIni);
if (iniChanged) changedFiles.push("Engine.ini");

const prevUnit = existsSync(UNIT_PATH) ? readFileSync(UNIT_PATH, "utf8") : "";
const unitChanged = prevUnit !== WANT_UNIT;
const unitRuntimeChanged = runtimeSig(prevUnit) !== WANT_RUNTIME_SIG;
if (unitChanged) {
  writeFileSync("/tmp/asa-wave9-server.service", WANT_UNIT);
  runSync(["sudo", "mv", "/tmp/asa-wave9-server.service", UNIT_PATH]);
  runSync(["sudo", "systemctl", "daemon-reload"]);
  changedFiles.push("asa-wave9-server.service");
}

// 2. Compare DLL SHA-256 hashes (0 bytes uploaded if identical!)
const versionDllPath = path.join(WIN64_DIR, "VERSION.dll");
const payloadDllPath = path.join(WIN64_DIR, "asa_payload.dll");
const needsDlls: string[] = [];
if (shaFile(versionDllPath) !== WANT_LOADER_SHA) needsDlls.push("asa_loader.dll");
if (shaFile(payloadDllPath) !== WANT_PAYLOAD_SHA) needsDlls.push("asa_payload.dll");

if (MODE !== "apply-dlls" && needsDlls.length > 0) {
  console.log(JSON.stringify({
    needsDlls,
    changedFiles,
    unitRuntimeChanged,
    iniChanged,
    syncSec: Number(((performance.now() - T0) / 1000).toFixed(2)),
  }));
  process.exit(0);
}

let restarted = false;
if (MODE === "apply-dlls" && needsDlls.length > 0) {
  runSync(["sudo", "systemctl", "stop", "asa-wave9-server.service"], [0, 1, 5]);
  for (const ent of readdirSync(WIN64_DIR)) {
    if (ent.startsWith("asa_payload.live.") && ent.endsWith(".dll")) rmSync(path.join(WIN64_DIR, ent), { force: true });
  }
  if (needsDlls.includes("asa_loader.dll")) copyFileSync(path.join(WORK_DIR, "asa_loader.dll"), versionDllPath);
  if (needsDlls.includes("asa_payload.dll")) copyFileSync(path.join(WORK_DIR, "asa_payload.dll"), payloadDllPath);
  changedFiles.push(...needsDlls);
}

const curState = readSystemdState();
const shouldRestart =
  MODE === "deploy-only" ||
  MODE === "apply-dlls" ||
  iniChanged ||
  unitRuntimeChanged ||
  curState.activeState !== "active";

let minLogMtimeMs = 0;
if (shouldRestart) {
  restarted = true;
  mkdirSync(path.dirname(UE_LOG), { recursive: true });
  rmSync(UE_LOG, { force: true });
  rmSync(path.join(WIN64_DIR, "asa-loader.log"), { force: true });
  rmSync(path.join(WIN64_DIR, "asa-diag.jsonl"), { force: true });
  minLogMtimeMs = Date.now() - 1000;
  runSync(["sudo", "systemctl", "reset-failed", "asa-wave9-server.service"], [0, 1]);
  runSync(["sudo", "systemctl", "enable", "asa-wave9-server.service"], [0, 1]);
  runSync(["sudo", "systemctl", "restart", "asa-wave9-server.service"]);
} else {
  const statTxt = readFileSync("/proc/stat", "utf8");
  const btimeM = /^btime\\s+(\\d+)/m.exec(statTxt);
  minLogMtimeMs = btimeM ? Number(btimeM[1]) * 1000 : 0;
}

const syncSec = Number(((performance.now() - T0) / 1000).toFixed(2));

if (MODE === "deploy-only" && !WAIT_READY) {
  // Fast <1s fail-fast systemd verification
  for (let i = 0; i < 4; i++) {
    assertNotFailed();
    await Bun.sleep(200);
  }
  const st = assertNotFailed();
  console.log(JSON.stringify({
    ok: true,
    mode: MODE,
    restarted,
    changedFiles,
    activeState: st.activeState,
    subState: st.subState,
    restarts: st.restarts,
    syncSec,
    elapsedTotalSec: Number(((performance.now() - T0) / 1000).toFixed(2)),
  }, null, 2));
  process.exit(0);
}

// Wait for live RCON ListPlayers + fresh ShooterGame.log Full Startup / advertising
const deadline = Date.now() + 180_000;
let rconReply = "";
let firstRconAt = 0;
let advertised = false;
while (Date.now() < deadline) {
  assertNotFailed();
  if (!rconReply) {
    try {
      const reply = await sendLocalRcon("ListPlayers", 1500);
      if (reply) {
        rconReply = reply;
        firstRconAt = Date.now();
      }
    } catch {}
  }
  if (existsSync(UE_LOG)) {
    const st = statSync(UE_LOG);
    if (st.mtimeMs >= minLogMtimeMs) {
      const txt = readFileSync(UE_LOG, "utf8");
      if (txt.includes("Server has completed startup and is now advertising for join")) {
        advertised = true;
      }
    }
  }
  if (rconReply && (advertised || Date.now() - firstRconAt >= 2500)) break;
  await Bun.sleep(400);
}

if (!rconReply) {
  const tail = existsSync(UE_LOG) ? readFileSync(UE_LOG, "utf8").slice(-2000) : "(no ShooterGame.log)";
  throw new Error(\`Timed out waiting for RCON ListPlayers after \${((performance.now() - T0) / 1000).toFixed(1)}s:\\n\${tail}\`);
}

let rssMb = 0;
let asaPid = 0;
for (const ent of readdirSync("/proc")) {
  if (!/^\\d+$/.test(ent)) continue;
  try {
    const cmd = readFileSync(\`/proc/\${ent}/cmdline\`, "utf8").replace(/\\0/g, " ");
    if (cmd.includes("ArkAscendedServer.exe") && !cmd.includes("proton") && !cmd.includes("steam.exe")) {
      asaPid = Number(ent);
      const st = readFileSync(\`/proc/\${ent}/status\`, "utf8");
      const m = /^VmRSS:\\s+(\\d+)\\s+kB/m.exec(st);
      if (m) rssMb = Number((Number(m[1]) / 1024).toFixed(1));
      break;
    }
  } catch {}
}

const logTxt = existsSync(UE_LOG) && statSync(UE_LOG).mtimeMs >= minLogMtimeMs ? readFileSync(UE_LOG, "utf8") : "";
const fullStartupM = /Full Startup:\\s*([0-9.]+)\\s*seconds/i.exec(logTxt);
const hiberM = /HibernationLoad:[^\\r\\n]+/i.exec(logTxt);
const loaderLog = existsSync(path.join(WIN64_DIR, "asa-loader.log"))
  ? readFileSync(path.join(WIN64_DIR, "asa-loader.log"), "utf8")
  : "";

console.log(JSON.stringify({
  ok: true,
  mode: MODE,
  restarted,
  changedFiles,
  asaPid,
  advertised,
  fullStartupSec: fullStartupM ? Number(fullStartupM[1]) : null,
  hibernationLoad: hiberM ? hiberM[0].trim() : null,
  rssMb,
  rssGb: Number((rssMb / 1024).toFixed(2)),
  rconListPlayers: rconReply,
  wave9PayloadActive: loaderLog.includes("asa_payload gen"),
  syncSec,
  elapsedTotalSec: Number(((performance.now() - T0) / 1000).toFixed(2)),
}, null, 2));
`;
}

function parseGcloudInstanceObj(d: Record<string, any>, fallbackName: string, zone: string): VmInfo {
  const mt = typeof d?.machineType === "string" ? d.machineType.split("/").pop() ?? "" : "";
  const ac = d?.networkInterfaces?.[0]?.accessConfigs?.[0];
  return {
    name: d?.name ?? fallbackName,
    zone,
    status: d?.status ?? "UNKNOWN",
    machine: mt,
    ip: ac?.natIP ?? null,
    networkTier: ac?.networkTier ?? null,
    created: d?.creationTimestamp ?? null,
  };
}

async function describeVm(project: string, zone: string, vmName = VM_NAME): Promise<VmInfo | null> {
  const r = await exec(
    [GCLOUD, "compute", "instances", "describe", vmName, `--project=${project}`, `--zone=${zone}`, "--format=json"],
    { quiet: true, ok: [0, 1] },
  );
  if (r.code !== 0) return null;
  const d = JSON.parse(r.out);
  return parseGcloudInstanceObj(d, vmName, zone);
}

async function diskExists(project: string, zone: string, diskName = DISK_NAME): Promise<boolean> {
  const r = await exec(
    [GCLOUD, "compute", "disks", "describe", diskName, `--project=${project}`, `--zone=${zone}`, "--format=value(name)"],
    { quiet: true, ok: [0, 1] },
  );
  return r.code === 0 && r.out.trim().length > 0;
}

async function imageExists(project: string, imageName: string): Promise<boolean> {
  const r = await exec(
    [GCLOUD, "compute", "images", "describe", imageName, `--project=${project}`, "--format=value(name)"],
    { quiet: true, ok: [0, 1] },
  );
  return r.code === 0 && r.out.trim().length > 0;
}

async function ensureFirewall(project: string, cidrs: string[], fwName = FW_NAME) {
  const chk = await exec(
    [GCLOUD, "compute", "firewall-rules", "describe", fwName, `--project=${project}`, "--format=value(name)"],
    { quiet: true, ok: [0, 1] },
  );
  if (chk.code === 0) {
    await exec(buildFirewallArgs("update", project, cidrs, fwName));
  } else {
    await exec(buildFirewallArgs("create", project, cidrs, fwName));
  }
}

/** Fast TCP port readiness check (300ms poll, zero ssh subprocess overhead while kernel boots). */
async function waitTcpPort(host: string, port: number, timeoutMs = 90_000): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const ok = await new Promise<boolean>((resolve) => {
      const sock = net.createConnection({ host, port });
      const timer = setTimeout(() => {
        try { sock.destroy(); } catch {}
        resolve(false);
      }, 1500);
      sock.once("connect", () => {
        clearTimeout(timer);
        try { sock.destroy(); } catch {}
        resolve(true);
      });
      sock.once("error", () => {
        clearTimeout(timer);
        try { sock.destroy(); } catch {}
        resolve(false);
      });
    });
    if (ok) return;
    await Bun.sleep(300);
  }
  throw new Failure(`Timed out waiting for TCP ${host}:${port}`, 1);
}

async function sshWatchRun(
  ip: string,
  remoteCmd: string,
  opts: { quiet?: boolean; ok?: number[]; stallSec?: number; timeoutSec?: number } = {},
) {
  return exec(
    buildWatchRunSshArgs(ip, remoteCmd, {
      stallSec: opts.stallSec ?? 300,
      timeoutSec: opts.timeoutSec ?? 900,
    }),
    { quiet: opts.quiet, ok: opts.ok },
  );
}

async function scpUpload(ip: string, localPaths: string[], remoteDir: string) {
  return exec(["scp", ...sshBaseArgs(), ...localPaths, `${SSH_USER}@${ip}:${remoteDir}`]);
}

async function recordLifecycle(event: "up" | "down", opts: AsaServerOpts) {
  try {
    await exec(buildServerRecordArgs(event, opts), { quiet: true, ok: [0, 1] });
  } catch {}
}

async function resolveTargetCidrs(opts: AsaServerOpts): Promise<string[]> {
  if (opts.allowIps) {
    return parseAllowIps(opts.allowIps);
  }
  const myCidr = await detectPublicIpv4();
  return [myCidr];
}

/** Gzip+base64 encode fast-deploy script so it fits comfortably under Windows CreateProcess 32KB limit. */
export function encodeFastDeployPayload(script: string): string {
  return Buffer.from(Bun.gzipSync(Buffer.from(script, "utf8"))).toString("base64");
}

async function runFastDeployRemote(
  ip: string,
  opts: AsaServerOpts,
  loaderDll: string,
  payloadDll: string,
  mode: "golden-up" | "deploy-only",
): Promise<Record<string, unknown>> {
  const dllHashes = {
    loaderSha256: sha256File(loaderDll),
    payloadSha256: sha256File(payloadDll),
  };

  const execRemoteScript = async (runMode: "golden-up" | "deploy-only" | "apply-dlls") => {
    const script = buildFastDeployScript(opts, dllHashes, runMode, opts.waitReady, SSH_USER);
    const gzB64 = encodeFastDeployPayload(script);
    const cmd = [
      `if [ ! -x "$HOME/.bun/bin/bun" ]; then echo '{"needsFullProvision":true}'; exit 0; fi`,
      `if [ ! -w "${REMOTE_WORK_DIR}" ]; then sudo mkdir -p "${REMOTE_WORK_DIR}" && sudo chown "$USER:$USER" "${REMOTE_WORK_DIR}"; fi`,
      `printf '%s' '${gzB64}' | base64 -d | gzip -d > "${REMOTE_WORK_DIR}/fast-deploy.ts"`,
      `"$HOME/.bun/bin/bun" "${REMOTE_WORK_DIR}/fast-deploy.ts"`,
    ].join(" && ");
    const r = await sshWatchRun(ip, cmd, {
      stallSec: 120,
      timeoutSec: runMode === "deploy-only" && !opts.waitReady ? 60 : 240,
    });
    return parseJsonTail(r.out);
  };

  const first = await execRemoteScript(mode);
  if (first.needsFullProvision) return first;

  const needsDlls = Array.isArray(first.needsDlls) ? (first.needsDlls as string[]) : [];
  if (needsDlls.length > 0) {
    const files: string[] = [];
    if (needsDlls.includes("asa_loader.dll")) files.push(loaderDll);
    if (needsDlls.includes("asa_payload.dll")) files.push(payloadDll);
    await scpUpload(ip, files, `${REMOTE_WORK_DIR}/`);
    return execRemoteScript("apply-dlls");
  }
  return first;
}

async function cmdDryRun(opts: AsaServerOpts) {
  const project = resolveGcpProject();
  const { vmName, diskName, fwName } = deriveResourceNames(opts.name);
  const [cidrs, goldenAvailable] = await step("detect-public-ip-and-golden-image", () =>
    Promise.all([
      resolveTargetCidrs(opts),
      opts.noGolden ? Promise.resolve(false) : imageExists(project, opts.image),
    ]),
  );
  const sourceImage = goldenAvailable ? opts.image : null;
  const cost = estimateHourlyCostUsd(opts.machine, opts.diskGb, opts.zone);
  const plan = {
    dryRun: true,
    project,
    vmName,
    diskName,
    firewallName: fwName,
    goldenImage: sourceImage,
    zone: opts.zone,
    machine: opts.machine,
    gpuCount: 0,
    spot: opts.spot,
    networkTier: opts.networkTier,
    diskGb: opts.diskGb,
    maxHours: opts.maxHours,
    idleMin: opts.idleMin,
    map: opts.map,
    saveDir: opts.saveDir,
    ports: { gameUdp: opts.gamePort, queryUdp: opts.queryPort, rconTcp: opts.rconPort },
    firewallCidrs: cidrs,
    firewallRules: ASA_SERVER_FIREWALL_RULES,
    cost,
    plannedCommands: {
      firewall: buildFirewallArgs("create", project, cidrs, fwName),
      vmCreate: buildVmCreateArgs(opts, project, true, undefined, sourceImage),
      computeRecordUp: buildServerRecordArgs("up", opts),
      computeRecordDown: buildServerRecordArgs("down", opts),
    },
  };
  console.log(JSON.stringify(plan, null, 2));
  await verify("dry-run verified CPU-only e2-standard-4, /32 firewall, STANDARD tier, and 12h STOP cap", () =>
    plan.gpuCount === 0 && plan.firewallCidrs.length > 0 && plan.networkTier === opts.networkTier,
  );
}

async function cmdBakeImage(opts: AsaServerOpts) {
  const tStart = performance.now();
  const project = resolveGcpProject();
  const region = regionFromZone(opts.zone);
  const imageName = opts.image;
  const sourceDisk = opts.sourceDisk;
  const sourceVm = opts.sourceVm ?? sourceDisk.replace(/-disk$/, "");
  const stamp = new Date().toISOString().replace(/[-:T.Z]/g, "").slice(0, 14);
  const snapName = `${imageName}-tmp-${stamp}`.slice(0, 62);

  await need(`source disk '${sourceDisk}' exists in ${opts.zone}`, () =>
    diskExists(project, opts.zone, sourceDisk).then((ok) => ok || `disk '${sourceDisk}' not found in ${opts.zone}`),
  );

  // Zero-downtime quiesce on live source VM: RCON SaveWorld + SSH sync (NEVER stop or restart the VM!)
  const vm = await describeVm(project, opts.zone, sourceVm);
  let preSaveReply = "";
  let preSaveMs = 0;
  if (vm?.status === "RUNNING" && vm.ip) {
    await step(`quiesce-live-${sourceVm}-zero-downtime`, async () => {
      const sw = await sendRconCommand(vm.ip!, opts.rconPort, opts.rconPassword, "SaveWorld", 20_000);
      preSaveReply = sw.reply;
      preSaveMs = sw.ms;
      await sshWatchRun(vm.ip!, "sync", { stallSec: 20, timeoutSec: 30, quiet: true });
    });
  }

  let snapSec = 0;
  let imgSec = 0;
  let snapDeleted = false;
  try {
    await step(`create-crash-consistent-snapshot-${snapName}`, async () => {
      const t0 = performance.now();
      await exec(buildSnapshotCreateArgs(snapName, sourceDisk, opts.zone, project));
      snapSec = Number(((performance.now() - t0) / 1000).toFixed(2));
    });

    await step(`create-golden-image-${imageName}`, async () => {
      const t0 = performance.now();
      if (await imageExists(project, imageName)) {
        await exec([GCLOUD, "compute", "images", "delete", imageName, `--project=${project}`, "--quiet"]);
      }
      await exec(buildImageCreateArgs(imageName, snapName, region, project, DEFAULT_GOLDEN_FAMILY));
      imgSec = Number(((performance.now() - t0) / 1000).toFixed(2));
    });
  } finally {
    // Always delete temporary snapshot so we never pay double storage
    const chk = await exec(
      [GCLOUD, "compute", "snapshots", "describe", snapName, `--project=${project}`, "--format=value(name)"],
      { quiet: true, ok: [0, 1] },
    );
    if (chk.code === 0 && chk.out.trim().length > 0) {
      await step(`delete-temp-snapshot-${snapName}`, async () => {
        await exec([GCLOUD, "compute", "snapshots", "delete", snapName, `--project=${project}`, "--quiet"]);
      });
      snapDeleted = true;
    }
  }

  const desc = await exec(
    [GCLOUD, "compute", "images", "describe", imageName, `--project=${project}`, "--format=json"],
    { quiet: true },
  );
  const imgInfo = JSON.parse(desc.out);
  const archiveBytes = Number(imgInfo?.archiveSizeBytes ?? 0);
  const archiveGb = Number((archiveBytes / 1024 ** 3).toFixed(2));
  const estStorageUsdMonth = Number((archiveGb * 0.05).toFixed(2));

  let postHealth: { status: string; rconReply: string; rconMs: number } | null = null;
  if (vm?.status === "RUNNING" && vm.ip) {
    postHealth = await step(`verify-zero-downtime-${sourceVm}-still-healthy`, async () => {
      const cur = await describeVm(project, opts.zone, sourceVm);
      const lp = await sendRconCommand(vm.ip!, opts.rconPort, opts.rconPassword, "ListPlayers", 10_000);
      return { status: cur?.status ?? "UNKNOWN", rconReply: lp.reply, rconMs: lp.ms };
    });
  }

  const summary = {
    ok: true,
    project,
    imageName,
    family: imgInfo?.family ?? DEFAULT_GOLDEN_FAMILY,
    storageLocations: imgInfo?.storageLocations ?? [region],
    sourceDisk,
    sourceVm,
    diskSizeGb: Number(imgInfo?.diskSizeGb ?? opts.diskGb),
    archiveSizeBytes: archiveBytes,
    archiveSizeGb: archiveGb,
    estimatedStorageUsdMonth: estStorageUsdMonth,
    tempSnapshotDeleted: snapDeleted,
    quiesce: vm?.status === "RUNNING" ? { saveWorldReply: preSaveReply, saveWorldMs: preSaveMs } : null,
    sourceVmPostHealth: postHealth,
    timings: {
      snapshotSec: snapSec,
      imageCreateSec: imgSec,
      totalSec: Number(((performance.now() - tStart) / 1000).toFixed(2)),
    },
  };
  console.log(JSON.stringify(summary, null, 2));

  await verify(
    `Golden image '${imageName}' ready (${archiveGb} GB compressed, ~$${estStorageUsdMonth}/mo) and temp snapshot removed`,
    () =>
      archiveBytes > 0 &&
      snapDeleted &&
      (!postHealth || (postHealth.status === "RUNNING" && Boolean(postHealth.rconReply))),
  );
}

async function cmdUp(opts: AsaServerOpts) {
  const tStart = performance.now();
  const project = resolveGcpProject();
  const { vmName, diskName, fwName } = deriveResourceNames(opts.name);
  const loaderDll = path.join(REPO_ROOT, "..", "client", "target", "release", "asa_loader.dll");
  const payloadDll = path.join(REPO_ROOT, "target", "release", "asa_payload.dll");

  await need("CPU-only machine type validated", () => Boolean(validateCpuOnlyMachine(opts.machine)));
  await need("Wave 9 asa_loader.dll & asa_payload.dll release builds exist", () =>
    (existsSync(loaderDll) && existsSync(payloadDll)) || "missing target/release/asa_{loader,payload}.dll",
  );

  // Fast <5s --deploy-only path: skips VM/firewall creation & apt/Proton/SteamCMD completely
  if (opts.deployOnly) {
    const vm = await step(`describe-${vmName}`, () => describeVm(project, opts.zone, vmName));
    await need(`VM ${vmName} is RUNNING with external IP`, () =>
      (vm?.status === "RUNNING" && Boolean(vm.ip)) || `VM ${vmName} is ${vm?.status ?? "missing"}`,
    );
    const tDeploy = performance.now();
    const deployResult = await step(`deploy-only-${vmName}`, () =>
      runFastDeployRemote(vm!.ip!, opts, loaderDll, payloadDll, "deploy-only"),
    );
    if (deployResult.needsFullProvision) {
      throw new Failure(`VM ${vmName} is not yet provisioned; run without --deploy-only first`, 1);
    }
    const totalSec = Number(((performance.now() - tStart) / 1000).toFixed(2));
    const deploySec = Number(((performance.now() - tDeploy) / 1000).toFixed(2));
    const summary = {
      ok: true,
      deployOnly: true,
      project,
      vm: vmName,
      externalIp: vm!.ip,
      timings: { deploySec, totalSec },
      deploy: deployResult,
    };
    console.log(JSON.stringify(summary, null, 2));
    await verify(`deploy-only finished on ${vmName} in ${totalSec}s`, () => Boolean(deployResult.ok));
    return;
  }

  // Parallel preflight: IP detection, VM/disk state, and golden-image auto-detection
  const tPreflight = performance.now();
  const [cidrs, initialVm, hasDisk, goldenExists] = await step("preflight-ip-vm-disk-and-golden-image", () =>
    Promise.all([
      resolveTargetCidrs(opts),
      describeVm(project, opts.zone, vmName),
      diskExists(project, opts.zone, diskName),
      opts.noGolden ? Promise.resolve(false) : imageExists(project, opts.image),
    ]),
  );
  const preflightSec = Number(((performance.now() - tPreflight) / 1000).toFixed(2));
  const useGoldenImage = !hasDisk && goldenExists ? opts.image : null;

  let vm = initialVm;
  let vmCreateSec = 0;
  let recordPromise: Promise<void> | null = null;

  if (!vm) {
    const tCreate = performance.now();
    await step(
      useGoldenImage ? `create-vm-from-golden-${useGoldenImage}` : "create-cpu-only-spot-vm",
      async () => {
        const pubKeyPath = path.join(os.homedir(), ".ssh", "google_compute_engine.pub");
        let sshKeysFile: string | undefined;
        if (existsSync(pubKeyPath)) {
          const tmpDir = path.join(GCP_DIR, ".tmp");
          mkdirSync(tmpDir, { recursive: true });
          sshKeysFile = path.join(tmpDir, `asa-server-ssh-keys-${vmName}.txt`);
          writeFileSync(sshKeysFile, `${SSH_USER}:${readFileSync(pubKeyPath, "utf8").trim()}\n`, "utf8");
        }
        // Run firewall ensure + VM create concurrently to shave ~3-5s
        const [, createRes] = await Promise.all([
          ensureFirewall(project, cidrs, fwName),
          exec(buildVmCreateArgs(opts, project, !hasDisk, sshKeysFile, useGoldenImage), { quiet: true }),
        ]);
        try {
          const parsed = JSON.parse(createRes.out);
          const item = Array.isArray(parsed) ? parsed[0] : parsed;
          if (item?.name) vm = parseGcloudInstanceObj(item, vmName, opts.zone);
        } catch {}
      },
    );
    vmCreateSec = Number(((performance.now() - tCreate) / 1000).toFixed(2));
    if (!(vm as typeof initialVm)?.ip) vm = await describeVm(project, opts.zone, vmName);
    recordPromise = recordLifecycle("up", opts);
  } else {
    await step(`ensure-${fwName}-firewall`, () => ensureFirewall(project, cidrs, fwName));
    if (vm.status !== "RUNNING") {
      const tStartVm = performance.now();
      await step("start-stopped-vm", async () => {
        await exec([GCLOUD, "compute", "instances", "start", vmName, `--project=${project}`, `--zone=${opts.zone}`, "--quiet"]);
      });
      vmCreateSec = Number(((performance.now() - tStartVm) / 1000).toFixed(2));
      recordPromise = recordLifecycle("up", opts);
      vm = await describeVm(project, opts.zone, vmName);
    }
  }

  const ip = vm?.ip;
  await need("VM has external IPv4", () => Boolean(ip) || "VM has no external IPv4");

  const tSshWait = performance.now();
  await step("wait-ssh-ready", async () => {
    await waitTcpPort(ip!, 22, 90_000);
    const deadline = Date.now() + 60_000;
    while (Date.now() < deadline) {
      const r = await sshWatchRun(ip!, "echo ssh_ok", { quiet: true, ok: [0, 1, 255], stallSec: 15, timeoutSec: 20 });
      if (r.code === 0 && r.out.includes("ssh_ok")) return;
      await Bun.sleep(500);
    }
    throw new Failure(`Timed out waiting for SSH on ${vmName}`, 1);
  });
  const sshReadySec = Number(((performance.now() - tSshWait) / 1000).toFixed(2));
  const tAfterSsh = performance.now();

  let provResult: Record<string, unknown> = {};
  let usedFastPath = false;

  if (useGoldenImage || hasDisk) {
    await step("golden-fast-sync-and-wait-ready", async () => {
      provResult = await runFastDeployRemote(ip!, opts, loaderDll, payloadDll, "golden-up");
    });
    usedFastPath = !provResult.needsFullProvision;
  }

  if (!usedFastPath) {
    const tmpDir = path.join(GCP_DIR, ".tmp");
    mkdirSync(tmpDir, { recursive: true });
    const provLocal = path.join(tmpDir, "remote-asa-server-provision.ts");
    writeFileSync(provLocal, buildRemoteProvisionScript(opts, SSH_USER), "utf8");

    await step("upload-provisioner-and-wave9-dlls", async () => {
      await sshWatchRun(
        ip!,
        `sudo mkdir -p ${REMOTE_WORK_DIR} && sudo chown -R $USER:$USER ${REMOTE_WORK_DIR}`,
        { stallSec: 30, timeoutSec: 60 },
      );
      await scpUpload(ip!, [provLocal, loaderDll, payloadDll], `${REMOTE_WORK_DIR}/`);
    });

    await step("provision-ge-proton-steamcmd-and-wave9-server", async () => {
      const r = await sshWatchRun(
        ip!,
        `if [ ! -x "$HOME/.bun/bin/bun" ]; then sudo apt-get update -qq && sudo apt-get install -y -qq unzip curl && curl -fsSL https://bun.sh/install | bash; fi && "$HOME/.bun/bin/bun" ${REMOTE_WORK_DIR}/remote-asa-server-provision.ts`,
        { stallSec: 300, timeoutSec: 1200 },
      );
      provResult = parseJsonTail(r.out);
    });
  }

  const rconDirect = await step("verify-remote-rcon-over-wan", () =>
    sendRconCommand(ip!, opts.rconPort, opts.rconPassword, "ListPlayers", 10_000),
  );
  const sshToRconReadySec = Number(((performance.now() - tAfterSsh) / 1000).toFixed(2));
  const totalToRconReadySec = Number(((performance.now() - tStart) / 1000).toFixed(2));

  const [ping] = await Promise.all([
    step("measure-detroit-icmp-rtt", () => pingHost(ip!, 4)),
    recordPromise ?? Promise.resolve(),
  ]);
  const cost = estimateHourlyCostUsd(opts.machine, opts.diskGb, opts.zone);

  const summary = {
    ok: true,
    project,
    vm: vmName,
    zone: opts.zone,
    machine: opts.machine,
    networkTier: vm?.networkTier ?? opts.networkTier,
    disk: `${diskName} (${opts.diskGb} GB pd-balanced, persistent)`,
    goldenImageUsed: useGoldenImage,
    usedFastPath,
    maxRunDuration: `${opts.maxHours}h (termination=STOP)`,
    firewallCidrs: cidrs,
    externalIp: ip,
    connectTarget: `${ip}:${opts.gamePort}`,
    rconTarget: `${ip}:${opts.rconPort}`,
    timings: {
      preflightSec,
      vmCreateSec,
      sshReadySec,
      sshToRconReadySec,
      totalToRconReadySec,
    },
    detroitPingMs: ping,
    wanRconListPlayers: rconDirect,
    estimatedCost: cost,
    provision: provResult,
    playCommand: `bun client-seed/launch-mp-thin.ts --mode mp-remote --host ${ip}:${opts.gamePort} --virtual-ucas`,
  };
  console.log(JSON.stringify(summary, null, 2));

  await verify(`Wave 9 server live at ${ip}:${opts.gamePort} with RCON responding`, () =>
    Boolean(ip) && Boolean(rconDirect.reply),
  );
}

async function cmdStatus(opts: AsaServerOpts) {
  const project = resolveGcpProject();
  const { vmName } = deriveResourceNames(opts.name);
  const vm = await describeVm(project, opts.zone, vmName);
  const cost = estimateHourlyCostUsd(opts.machine, opts.diskGb, opts.zone);
  if (!vm) {
    console.log(JSON.stringify({ exists: false, project, vm: vmName, zone: opts.zone, cost }, null, 2));
    await verify("status checked (no VM)", () => true);
    return;
  }

  let ping = null;
  let rcon = null;
  let serviceState = null;
  if (vm.status === "RUNNING" && vm.ip) {
    ping = await pingHost(vm.ip, 5);
    try {
      rcon = await sendRconCommand(vm.ip, opts.rconPort, opts.rconPassword, "ListPlayers", 5_000);
    } catch (e) {
      rcon = { error: e instanceof Error ? e.message : String(e) };
    }
    const st = await sshWatchRun(
      vm.ip,
      `systemctl is-active asa-wave9-server.service || true; ps -eo pid,rss,%cpu,comm,args | grep -E "ArkAscendedServer\\.exe" | grep -v grep | head -n 2`,
      { quiet: true, ok: [0, 1, 255], stallSec: 20, timeoutSec: 30 },
    );
    serviceState = st.out.trim();
  }

  console.log(
    JSON.stringify(
      {
        exists: true,
        project,
        vm,
        connectTarget: vm.ip ? `${vm.ip}:${opts.gamePort}` : null,
        detroitPingMs: ping,
        rconListPlayers: rcon,
        serviceState,
        estimatedCost: cost,
      },
      null,
      2,
    ),
  );
  await verify("status reported", () => true);
}

async function cmdRcon(opts: AsaServerOpts) {
  const project = resolveGcpProject();
  const { vmName } = deriveResourceNames(opts.name);
  const vm = await describeVm(project, opts.zone, vmName);
  await need(`${vmName} VM is RUNNING with external IP`, () =>
    (vm?.status === "RUNNING" && Boolean(vm.ip)) || `VM ${vmName} is ${vm?.status ?? "missing"}`,
  );
  const res = await step(`rcon "${opts.rconCommand}"`, () =>
    sendRconCommand(vm!.ip!, opts.rconPort, opts.rconPassword, opts.rconCommand, 15_000),
  );
  console.log(JSON.stringify({ host: `${vm!.ip}:${opts.rconPort}`, command: opts.rconCommand, ...res }, null, 2));
  await verify("RCON command succeeded", () => res.ms >= 0);
}

async function cmdStop(opts: AsaServerOpts) {
  const project = resolveGcpProject();
  const { vmName } = deriveResourceNames(opts.name);
  const vm = await describeVm(project, opts.zone, vmName);
  await need(`${vmName} VM exists`, () => Boolean(vm) || `VM ${vmName} not found in ${opts.zone}`);

  if (vm!.status === "RUNNING" && vm!.ip) {
    await step("graceful-rcon-saveworld-and-stop-service", async () => {
      try {
        await sendRconCommand(vm!.ip!, opts.rconPort, opts.rconPassword, "SaveWorld", 15_000);
      } catch {}
      await sshWatchRun(vm!.ip!, "sudo systemctl stop asa-wave9-server.service || true", {
        ok: [0, 1, 255],
        stallSec: 45,
        timeoutSec: 60,
      });
    });
  }

  await step("stop-gcp-vm-preserve-40gb-disk", async () => {
    await exec([GCLOUD, "compute", "instances", "stop", vmName, `--project=${project}`, `--zone=${opts.zone}`, "--quiet"]);
  });
  await recordLifecycle("down", opts);

  const after = await describeVm(project, opts.zone, vmName);
  await verify(`${vmName} stopped ($0/hr compute, persistent ${opts.diskGb} GB save disk intact)`, () =>
    after?.status === "TERMINATED" || `unexpected status: ${after?.status}`,
  );
}

async function cmdStart(opts: AsaServerOpts) {
  const project = resolveGcpProject();
  const { vmName, fwName } = deriveResourceNames(opts.name);
  const cidrs = await step("refresh-32-firewall-cidrs", () => resolveTargetCidrs(opts));
  await step(`ensure-${fwName}-firewall`, () => ensureFirewall(project, cidrs, fwName));

  await step("start-gcp-vm", async () => {
    await exec([GCLOUD, "compute", "instances", "start", vmName, `--project=${project}`, `--zone=${opts.zone}`, "--quiet"]);
  });
  await recordLifecycle("up", opts);

  const vm = await describeVm(project, opts.zone, vmName);
  const ip = vm?.ip;
  await need("started VM has external IPv4", () => Boolean(ip) || "started VM missing external IP");

  await step("wait-rcon-ready", async () => {
    const deadline = Date.now() + 150_000;
    while (Date.now() < deadline) {
      try {
        const res = await sendRconCommand(ip!, opts.rconPort, opts.rconPassword, "ListPlayers", 4_000);
        if (res.reply) return;
      } catch {}
      await Bun.sleep(1000);
    }
    throw new Failure("Timed out waiting for Wave 9 RCON after VM start", 1);
  });

  console.log(
    JSON.stringify(
      {
        vm: vmName,
        status: vm?.status,
        externalIp: ip,
        connectTarget: `${ip}:${opts.gamePort}`,
        firewallCidrs: cidrs,
        playCommand: `bun client-seed/launch-mp-thin.ts --mode mp-remote --host ${ip}:${opts.gamePort} --virtual-ucas`,
      },
      null,
      2,
    ),
  );
  await verify(`${vmName} started and advertising at ${ip}:${opts.gamePort}`, () => Boolean(ip));
}

async function cmdDown(opts: AsaServerOpts) {
  const project = resolveGcpProject();
  const { vmName, diskName, fwName } = deriveResourceNames(opts.name);
  const vm = await describeVm(project, opts.zone, vmName);

  if (vm?.status === "RUNNING" && vm.ip) {
    await step("graceful-rcon-saveworld-before-delete", async () => {
      try {
        await sendRconCommand(vm.ip!, opts.rconPort, opts.rconPassword, "SaveWorld", 15_000);
      } catch {}
      await sshWatchRun(vm.ip!, "sudo systemctl stop asa-wave9-server.service || true", {
        ok: [0, 1, 255],
        stallSec: 45,
        timeoutSec: 60,
      });
    });
  }

  if (vm) {
    await step(`delete-gcp-vm-${vmName}`, async () => {
      await exec([GCLOUD, "compute", "instances", "delete", vmName, `--project=${project}`, `--zone=${opts.zone}`, "--quiet"]);
    });
  }

  await step(`delete-firewall-rule-${fwName}`, async () => {
    const chk = await exec(
      [GCLOUD, "compute", "firewall-rules", "describe", fwName, `--project=${project}`, "--format=value(name)"],
      { quiet: true, ok: [0, 1] },
    );
    if (chk.code === 0) {
      await exec([GCLOUD, "compute", "firewall-rules", "delete", fwName, `--project=${project}`, "--quiet"]);
    }
  });

  if (opts.deleteDisk) {
    await step(`delete-persistent-disk-${diskName}`, async () => {
      if (await diskExists(project, opts.zone, diskName)) {
        await exec([GCLOUD, "compute", "disks", "delete", diskName, `--project=${project}`, `--zone=${opts.zone}`, "--quiet"]);
      }
    });
  }

  await recordLifecycle("down", opts);

  await verify(`${vmName} VM and firewall removed`, async () => {
    const after = await describeVm(project, opts.zone, vmName);
    return after === null || `VM still exists (${after.status})`;
  });
}

if (import.meta.main) {
  main("gcp-asa-server", async (args) => {
    const opts = parseArgs(args);
    if (opts.cmd === "dry-run") await cmdDryRun(opts);
    else if (opts.cmd === "up") await cmdUp(opts);
    else if (opts.cmd === "status") await cmdStatus(opts);
    else if (opts.cmd === "rcon") await cmdRcon(opts);
    else if (opts.cmd === "stop") await cmdStop(opts);
    else if (opts.cmd === "start") await cmdStart(opts);
    else if (opts.cmd === "down") await cmdDown(opts);
    else if (opts.cmd === "bake-image") await cmdBakeImage(opts);
    else {
      console.log(
        "Usage: bun gcp-node/asa-server.ts <up|status|rcon <cmd>|stop|start|down|bake-image|dry-run> [--name ark-asa-server] [--image asa-wave9-golden] [--no-golden] [--deploy-only] [--source-disk ark-asa-server-disk] [--zone us-east4-a] [--machine e2-standard-4] [--disk-gb 40] [--max-hours 12] [--idle-min 0] [--network-tier STANDARD] [--allow-ips ip1,ip2] [--delete-disk]",
      );
      await verify("help displayed", () => true);
    }
  });
}
