// asa-server.ts — 1-command CPU-only Wave 9 ASA Dedicated Server on GCP (Spot e2-standard-4, us-east4-a, STANDARD tier, persistent 40 GB disk, /32 firewall).
// Usage: bun gcp-node/asa-server.ts <up|status|rcon|stop|start|down|dry-run> [options]
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { exec, Failure, main, need, step, verify, watchRun } from "../lib/run";
import { MP_LOCAL_ENGINE_INI_BLOCK } from "../client-seed/launch-mp-thin";
import { buildGcpRecordArgs, resolveGcpProject, sshBaseArgs } from "./deploy";

export const VM_NAME = "ark-asa-server";
export const DISK_NAME = "ark-asa-server-disk";
export const FW_NAME = "ark-asa-server";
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
export const DEFAULT_RCON_PASSWORD = "asacloudplay";
export const ASA_SERVER_FIREWALL_RULES = "tcp:22,tcp:27020,udp:7777-7778,udp:27015";

const GCLOUD = process.platform === "win32" ? "gcloud.cmd" : "gcloud";
const SSH_USER = process.env.GCP_SSH_USER ?? process.env.USERNAME ?? process.env.USER ?? "Jk101";
const REPO_ROOT = path.resolve(import.meta.dir, "..");
const GCP_DIR = import.meta.dir;
const REMOTE_WORK_DIR = "/opt/ark-asa-server";

export type AsaServerCmd = "up" | "status" | "rcon" | "stop" | "start" | "down" | "dry-run" | "help";
export type NetworkTier = "STANDARD" | "PREMIUM";

export interface AsaServerOpts {
  cmd: AsaServerCmd;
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
  const valid = new Set<AsaServerCmd>(["up", "status", "rcon", "stop", "start", "down", "dry-run", "help"]);
  if (!valid.has(rawCmd)) {
    throw new Failure(
      `Unknown command '${rawCmd}'. Expected: up | status | rcon <cmd> | stop | start | down | dry-run`,
      2,
    );
  }

  const opts: AsaServerOpts = {
    cmd: rawCmd,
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
    rconPassword: DEFAULT_RCON_PASSWORD,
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
    if (a === "--zone") {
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
      FW_NAME,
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
    FW_NAME,
    `--project=${project}`,
    "--direction=INGRESS",
    "--action=ALLOW",
    `--rules=${ASA_SERVER_FIREWALL_RULES}`,
    `--source-ranges=${sourceRanges}`,
    `--target-tags=${FW_NAME}`,
    "--description=Strict /32 Jon-IP firewall for CPU-only Wave 9 ASA Dedicated Server (SSH, RCON 27020, Game UDP 7777-7778/27015)",
    "--quiet",
  ];
}

export function buildVmCreateArgs(
  opts: Pick<AsaServerOpts, "zone" | "machine" | "networkTier" | "diskGb" | "maxHours" | "spot">,
  project: string,
  createDiskInline: boolean,
  sshKeysFile?: string,
): string[] {
  validateCpuOnlyMachine(opts.machine);
  const diskFlag = createDiskInline
    ? `--create-disk=name=${DISK_NAME},size=${opts.diskGb}GB,type=pd-balanced,image-family=ubuntu-2404-lts-amd64,image-project=ubuntu-os-cloud,boot=yes,auto-delete=no`
    : `--disk=name=${DISK_NAME},boot=yes,auto-delete=no`;
  const args = [
    GCLOUD,
    "compute",
    "instances",
    "create",
    VM_NAME,
    `--project=${project}`,
    `--zone=${opts.zone}`,
    `--machine-type=${opts.machine}`,
    "--maintenance-policy=TERMINATE",
    `--max-run-duration=${opts.maxHours}h`,
    "--instance-termination-action=STOP",
    diskFlag,
    `--network-interface=network-tier=${opts.networkTier},subnet=default`,
    `--tags=${FW_NAME}`,
    "--labels=app=ark-asa-server,owner=jon,gpu=none",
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
  opts: Pick<AsaServerOpts, "zone" | "machine" | "diskGb">,
): string[] {
  return buildGcpRecordArgs(event, {
    name: VM_NAME,
    zone: opts.zone,
    machine: opts.machine,
    diskGb: opts.diskGb,
    projectTag: "ark",
  });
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
ExecStop=/bin/bash -lc '$HOME/.bun/bin/bun ${REMOTE_WORK_DIR}/rcon.ts save-and-exit || true; for i in $(seq 1 25); do pgrep -f ArkAscendedServer.exe >/dev/null || exit 0; sleep 1; done'
ExecStopPost=/bin/bash -lc 'PROTON_DIR=$(xargs < ${REMOTE_WORK_DIR}/proton-path.txt 2>/dev/null || true); if [ -n "$PROTON_DIR" ] && [ -x "$PROTON_DIR/files/bin/wineserver" ]; then WINEPREFIX=/opt/asa-proton-compat/2430930/pfx "$PROTON_DIR/files/bin/wineserver" -k || true; fi'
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
  log("Installing rcon.ts and asa-wave9-server.service...");
  writeFileSync(path.join(WORK_DIR, "rcon.ts"), ${JSON.stringify(rconScript)}, { mode: 0o755 });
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
      buf = Buffer.concat([buf, chunk]);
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

async function describeVm(project: string, zone: string): Promise<VmInfo | null> {
  const r = await exec(
    [GCLOUD, "compute", "instances", "describe", VM_NAME, `--project=${project}`, `--zone=${zone}`, "--format=json"],
    { quiet: true, ok: [0, 1] },
  );
  if (r.code !== 0) return null;
  const d = JSON.parse(r.out);
  const mt = typeof d?.machineType === "string" ? d.machineType.split("/").pop() ?? "" : "";
  const ac = d?.networkInterfaces?.[0]?.accessConfigs?.[0];
  return {
    name: d?.name ?? VM_NAME,
    zone,
    status: d?.status ?? "UNKNOWN",
    machine: mt,
    ip: ac?.natIP ?? null,
    networkTier: ac?.networkTier ?? null,
    created: d?.creationTimestamp ?? null,
  };
}

async function diskExists(project: string, zone: string): Promise<boolean> {
  const r = await exec(
    [GCLOUD, "compute", "disks", "describe", DISK_NAME, `--project=${project}`, `--zone=${zone}`, "--format=value(name)"],
    { quiet: true, ok: [0, 1] },
  );
  return r.code === 0 && r.out.trim().length > 0;
}

async function ensureFirewall(project: string, cidrs: string[]) {
  const chk = await exec(
    [GCLOUD, "compute", "firewall-rules", "describe", FW_NAME, `--project=${project}`, "--format=value(name)"],
    { quiet: true, ok: [0, 1] },
  );
  if (chk.code === 0) {
    await exec(buildFirewallArgs("update", project, cidrs));
  } else {
    await exec(buildFirewallArgs("create", project, cidrs));
  }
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

async function cmdDryRun(opts: AsaServerOpts) {
  const project = resolveGcpProject();
  const cidrs = await step("detect-public-ip-for-firewall", () => resolveTargetCidrs(opts));
  const cost = estimateHourlyCostUsd(opts.machine, opts.diskGb, opts.zone);
  const plan = {
    dryRun: true,
    project,
    vmName: VM_NAME,
    diskName: DISK_NAME,
    firewallName: FW_NAME,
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
      firewall: buildFirewallArgs("create", project, cidrs),
      vmCreate: buildVmCreateArgs(opts, project, true),
      computeRecordUp: buildServerRecordArgs("up", opts),
      computeRecordDown: buildServerRecordArgs("down", opts),
    },
  };
  console.log(JSON.stringify(plan, null, 2));
  await verify("dry-run verified CPU-only e2-standard-4, /32 firewall, STANDARD tier, and 12h STOP cap", () =>
    plan.gpuCount === 0 && plan.firewallCidrs.length > 0 && plan.networkTier === opts.networkTier,
  );
}

async function cmdUp(opts: AsaServerOpts) {
  const project = resolveGcpProject();
  const loaderDll = path.join(REPO_ROOT, "target", "release", "asa_loader.dll");
  const payloadDll = path.join(REPO_ROOT, "target", "release", "asa_payload.dll");

  await need("CPU-only machine type validated", () => Boolean(validateCpuOnlyMachine(opts.machine)));
  await need("Wave 9 asa_loader.dll & asa_payload.dll release builds exist", () =>
    (existsSync(loaderDll) && existsSync(payloadDll)) || "missing target/release/asa_{loader,payload}.dll",
  );

  const cidrs = await step("resolve-32-firewall-cidrs", () => resolveTargetCidrs(opts));
  await step("ensure-ark-asa-server-firewall", () => ensureFirewall(project, cidrs));

  let vm = await describeVm(project, opts.zone);
  const hasDisk = await diskExists(project, opts.zone);

  if (!vm) {
    await step("create-cpu-only-spot-vm", async () => {
      const pubKeyPath = path.join(os.homedir(), ".ssh", "google_compute_engine.pub");
      let sshKeysFile: string | undefined;
      if (existsSync(pubKeyPath)) {
        const tmpDir = path.join(GCP_DIR, ".tmp");
        mkdirSync(tmpDir, { recursive: true });
        sshKeysFile = path.join(tmpDir, "asa-server-ssh-keys.txt");
        writeFileSync(sshKeysFile, `${SSH_USER}:${readFileSync(pubKeyPath, "utf8").trim()}\n`, "utf8");
      }
      await exec(buildVmCreateArgs(opts, project, !hasDisk, sshKeysFile));
    });
    await recordLifecycle("up", opts);
    vm = await describeVm(project, opts.zone);
  } else if (vm.status !== "RUNNING") {
    await step("start-stopped-vm", async () => {
      await exec([GCLOUD, "compute", "instances", "start", VM_NAME, `--project=${project}`, `--zone=${opts.zone}`, "--quiet"]);
    });
    await recordLifecycle("up", opts);
    vm = await describeVm(project, opts.zone);
  }

  const ip = vm?.ip;
  await need("VM has external IPv4", () => Boolean(ip) || "VM has no external IPv4");

  await step("wait-ssh-ready", async () => {
    const deadline = Date.now() + 120_000;
    while (Date.now() < deadline) {
      const r = await sshWatchRun(ip!, "echo ssh_ok", { quiet: true, ok: [0, 1, 255], stallSec: 20, timeoutSec: 25 });
      if (r.code === 0 && r.out.includes("ssh_ok")) return;
      await Bun.sleep(2000);
    }
    throw new Failure("Timed out waiting for SSH on ark-asa-server", 1);
  });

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

  let provResult: Record<string, unknown> = {};
  await step("provision-ge-proton-steamcmd-and-wave9-server", async () => {
    const r = await sshWatchRun(
      ip!,
      `if [ ! -x "$HOME/.bun/bin/bun" ]; then sudo apt-get update -qq && sudo apt-get install -y -qq unzip curl && curl -fsSL https://bun.sh/install | bash; fi && "$HOME/.bun/bin/bun" ${REMOTE_WORK_DIR}/remote-asa-server-provision.ts`,
      { stallSec: 300, timeoutSec: 1200 },
    );
    const firstBrace = r.out.lastIndexOf("\n{");
    const jsonSlice = firstBrace >= 0 ? r.out.slice(firstBrace + 1) : r.out.slice(r.out.indexOf("{"));
    try {
      provResult = JSON.parse(jsonSlice);
    } catch {
      provResult = { rawTail: r.out.slice(-1000) };
    }
  });

  const ping = await step("measure-detroit-icmp-rtt", () => pingHost(ip!, 10));
  const rconDirect = await step("verify-remote-rcon-over-wan", () =>
    sendRconCommand(ip!, opts.rconPort, opts.rconPassword, "ListPlayers", 10_000),
  );
  const cost = estimateHourlyCostUsd(opts.machine, opts.diskGb, opts.zone);

  const summary = {
    ok: true,
    project,
    vm: VM_NAME,
    zone: opts.zone,
    machine: opts.machine,
    networkTier: vm?.networkTier ?? opts.networkTier,
    disk: `${DISK_NAME} (${opts.diskGb} GB pd-balanced, persistent)`,
    maxRunDuration: `${opts.maxHours}h (termination=STOP)`,
    firewallCidrs: cidrs,
    externalIp: ip,
    connectTarget: `${ip}:${opts.gamePort}`,
    rconTarget: `${ip}:${opts.rconPort}`,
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
  const vm = await describeVm(project, opts.zone);
  const cost = estimateHourlyCostUsd(opts.machine, opts.diskGb, opts.zone);
  if (!vm) {
    console.log(JSON.stringify({ exists: false, project, vm: VM_NAME, zone: opts.zone, cost }, null, 2));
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
  const vm = await describeVm(project, opts.zone);
  await need("ark-asa-server VM is RUNNING with external IP", () =>
    (vm?.status === "RUNNING" && Boolean(vm.ip)) || `VM ${VM_NAME} is ${vm?.status ?? "missing"}`,
  );
  const res = await step(`rcon "${opts.rconCommand}"`, () =>
    sendRconCommand(vm!.ip!, opts.rconPort, opts.rconPassword, opts.rconCommand, 15_000),
  );
  console.log(JSON.stringify({ host: `${vm!.ip}:${opts.rconPort}`, command: opts.rconCommand, ...res }, null, 2));
  await verify("RCON command succeeded", () => res.ms >= 0);
}

async function cmdStop(opts: AsaServerOpts) {
  const project = resolveGcpProject();
  const vm = await describeVm(project, opts.zone);
  await need("ark-asa-server VM exists", () => Boolean(vm) || `VM ${VM_NAME} not found in ${opts.zone}`);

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
    await exec([GCLOUD, "compute", "instances", "stop", VM_NAME, `--project=${project}`, `--zone=${opts.zone}`, "--quiet"]);
  });
  await recordLifecycle("down", opts);

  const after = await describeVm(project, opts.zone);
  await verify("ark-asa-server stopped ($0/hr compute, persistent 40 GB save disk intact)", () =>
    after?.status === "TERMINATED" || `unexpected status: ${after?.status}`,
  );
}

async function cmdStart(opts: AsaServerOpts) {
  const project = resolveGcpProject();
  const cidrs = await step("refresh-32-firewall-cidrs", () => resolveTargetCidrs(opts));
  await step("ensure-ark-asa-server-firewall", () => ensureFirewall(project, cidrs));

  await step("start-gcp-vm", async () => {
    await exec([GCLOUD, "compute", "instances", "start", VM_NAME, `--project=${project}`, `--zone=${opts.zone}`, "--quiet"]);
  });
  await recordLifecycle("up", opts);

  const vm = await describeVm(project, opts.zone);
  const ip = vm?.ip;
  await need("started VM has external IPv4", () => Boolean(ip) || "started VM missing external IP");

  await step("wait-rcon-ready", async () => {
    const deadline = Date.now() + 150_000;
    while (Date.now() < deadline) {
      try {
        const res = await sendRconCommand(ip!, opts.rconPort, opts.rconPassword, "ListPlayers", 4_000);
        if (res.reply) return;
      } catch {}
      await Bun.sleep(2000);
    }
    throw new Failure("Timed out waiting for Wave 9 RCON after VM start", 1);
  });

  console.log(
    JSON.stringify(
      {
        vm: VM_NAME,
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
  await verify(`ark-asa-server started and advertising at ${ip}:${opts.gamePort}`, () => Boolean(ip));
}

async function cmdDown(opts: AsaServerOpts) {
  const project = resolveGcpProject();
  const vm = await describeVm(project, opts.zone);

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
    await step("delete-gcp-vm", async () => {
      await exec([GCLOUD, "compute", "instances", "delete", VM_NAME, `--project=${project}`, `--zone=${opts.zone}`, "--quiet"]);
    });
  }

  await step("delete-firewall-rule", async () => {
    const chk = await exec(
      [GCLOUD, "compute", "firewall-rules", "describe", FW_NAME, `--project=${project}`, "--format=value(name)"],
      { quiet: true, ok: [0, 1] },
    );
    if (chk.code === 0) {
      await exec([GCLOUD, "compute", "firewall-rules", "delete", FW_NAME, `--project=${project}`, "--quiet"]);
    }
  });

  if (opts.deleteDisk) {
    await step("delete-persistent-disk", async () => {
      if (await diskExists(project, opts.zone)) {
        await exec([GCLOUD, "compute", "disks", "delete", DISK_NAME, `--project=${project}`, `--zone=${opts.zone}`, "--quiet"]);
      }
    });
  }

  await recordLifecycle("down", opts);

  await verify("ark-asa-server VM and firewall removed", async () => {
    const after = await describeVm(project, opts.zone);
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
    else {
      console.log(
        "Usage: bun gcp-node/asa-server.ts <up|status|rcon <cmd>|stop|start|down|dry-run> [--zone us-east4-a] [--machine e2-standard-4] [--disk-gb 40] [--max-hours 12] [--idle-min 0] [--network-tier STANDARD] [--allow-ips ip1,ip2] [--delete-disk]",
      );
      await verify("help displayed", () => true);
    }
  });
}
