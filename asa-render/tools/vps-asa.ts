// vps-asa.ts — Durable bare-metal manager for Jon's ASA Wave 9 Dedicated Server + Product 5 ark-modsync on 147.135.6.166.
// Zero collisions with the 6 live ASE maps (`ark-map@*`), `ark-panel.service`, or `vigild.service`.
// Usage:
//   bun tools/vps-asa.ts status [--json]
//   bun tools/vps-asa.ts rcon <cmd...>
//   bun tools/vps-asa.ts restart [--service server|modsync|all]
//   bun tools/vps-asa.ts logs [--source ue|loader|journal|modsync] [--lines 80]
//   bun tools/vps-asa.ts deploy [--skip-steam] [--skip-modsync] [--dry-run] [--json]
//   bun tools/vps-asa.ts modsync [status|manifest|restart] [--json]

import { createHash } from "node:crypto";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { MP_LOCAL_ENGINE_INI_BLOCK } from "../client-seed/launch-mp-thin";
import { exec, Failure, main, step, verify, watchRun } from "../lib/run";
import {
  DEFAULT_GAME_PORT,
  DEFAULT_MODSYNC_PORT,
  DEFAULT_QUERY_PORT,
  liveRconPassword,
  liveRconPasswordPath,
  DEFAULT_RCON_PORT,
  DEFAULT_SERVER_HOST,
  sendRconCommand,
} from "./rcon";

export const REPO_ROOT = path.resolve(import.meta.dir, "..");
export const DEFAULT_VPS_HOST = process.env.ASA_VPS_HOST ?? DEFAULT_SERVER_HOST;
export const DEFAULT_SSH_USER = process.env.ASA_VPS_SSH_USER ?? "ubuntu";
export const DEFAULT_SSH_KEY =
  process.env.ASA_VPS_SSH_KEY ?? path.join(os.homedir(), ".ssh", "vps");
export const DEFAULT_SERVICE_USER = "asa";
export const DEFAULT_ASA_HOME = "/srv/asa";
export const DEFAULT_ASA_SERVER_DIR = `${DEFAULT_ASA_HOME}/server`;
export const DEFAULT_ASA_WIN64_DIR = `${DEFAULT_ASA_SERVER_DIR}/ShooterGame/Binaries/Win64`;
export const DEFAULT_ASA_MODS_DIR = `${DEFAULT_ASA_HOME}/mods`;
export const DEFAULT_ASA_SCRIPTS_DIR = `${DEFAULT_ASA_HOME}/scripts`;
export const DEFAULT_ASA_BIN_DIR = `${DEFAULT_ASA_HOME}/bin`;
export const DEFAULT_MAP = "TheIsland_WP";
export const DEFAULT_SAVE_DIR = "ArkBareMetalIsland";
export const DEFAULT_SESSION_NAME = "JonWave9BareMetal";
export const PREFERRED_GE_PROTON = "GE-Proton11-17";

export const ASA_SERVER_SERVICE = "asa-wave9-server.service";
export const ASA_MODSYNC_SERVICE = "asa-modsync.service";
export const ASE_LIVE_MAP_SERVICES = [
  "ark-map@Aberration_P.service",
  "ark-map@Extinction.service",
  "ark-map@Gen2.service",
  "ark-map@Genesis.service",
  "ark-map@Ragnarok.service",
  "ark-map@TheIsland.service",
] as const;

export const VPS_ASA_UFW_RULES = [
  { portSpec: `${DEFAULT_GAME_PORT}:${DEFAULT_GAME_PORT + 1}/udp`, comment: "asa wave9 game" },
  { portSpec: `${DEFAULT_QUERY_PORT}/udp`, comment: "asa wave9 query" },
  { portSpec: `${DEFAULT_RCON_PORT}/tcp`, comment: "asa wave9 rcon" },
  { portSpec: `${DEFAULT_MODSYNC_PORT}/tcp`, comment: "asa modsync" },
] as const;

export type VpsAsaCmd = "status" | "rcon" | "restart" | "logs" | "deploy" | "modsync" | "help";
export type RestartTarget = "server" | "modsync" | "all";
export type LogSource = "ue" | "loader" | "journal" | "modsync";
export type ModsyncAction = "status" | "manifest" | "restart";

export interface VpsAsaOptions {
  cmd: VpsAsaCmd;
  host: string;
  sshUser: string;
  sshKey: string;
  serviceUser: string;
  asaHome: string;
  map: string;
  saveDir: string;
  sessionName: string;
  gamePort: number;
  queryPort: number;
  rconPort: number;
  rconPassword: string;
  modsyncPort: number;
  restartTarget: RestartTarget;
  logSource: LogSource;
  logLines: number;
  modsyncAction: ModsyncAction;
  rconCommand: string;
  skipSteam: boolean;
  skipModsync: boolean;
  dryRun: boolean;
  json: boolean;
}

const USAGE = `vps-asa — Bare-metal ASA Wave 9 Dedicated Server + ark-modsync manager (${DEFAULT_VPS_HOST})

USAGE:
  bun tools/vps-asa.ts status [--json]
  bun tools/vps-asa.ts rcon <cmd...> [--json]
  bun tools/vps-asa.ts restart [--service server|modsync|all] [--json]
  bun tools/vps-asa.ts logs [--source ue|loader|journal|modsync] [--lines 80]
  bun tools/vps-asa.ts deploy [--skip-steam] [--skip-modsync] [--dry-run] [--json]
  bun tools/vps-asa.ts modsync [status|manifest|restart] [--json]

PORTS (zero collision with 6 live ASE maps):
  Game UDP:    ${DEFAULT_GAME_PORT} (+ ${DEFAULT_GAME_PORT + 1})
  Query UDP:   ${DEFAULT_QUERY_PORT}
  RCON TCP:    ${DEFAULT_RCON_PORT}
  ModSync TCP: ${DEFAULT_MODSYNC_PORT}
`;

export function parseVpsAsaArgs(
  argv: string[],
  env: Record<string, string | undefined> = process.env,
): VpsAsaOptions {
  const rawArg = argv[0] ?? "help";
  const rawCmd = (rawArg === "-h" || rawArg === "--help" ? "help" : rawArg) as VpsAsaCmd;
  const validCmds = new Set<VpsAsaCmd>([
    "status",
    "rcon",
    "restart",
    "logs",
    "deploy",
    "modsync",
    "help",
  ]);
  if (rawCmd === "help") {
    return {
      cmd: "help",
      host: env.ASA_VPS_HOST ?? DEFAULT_VPS_HOST,
      sshUser: env.ASA_VPS_SSH_USER ?? DEFAULT_SSH_USER,
      sshKey: env.ASA_VPS_SSH_KEY ?? DEFAULT_SSH_KEY,
      serviceUser: DEFAULT_SERVICE_USER,
      asaHome: DEFAULT_ASA_HOME,
      map: DEFAULT_MAP,
      saveDir: DEFAULT_SAVE_DIR,
      sessionName: DEFAULT_SESSION_NAME,
      gamePort: DEFAULT_GAME_PORT,
      queryPort: DEFAULT_QUERY_PORT,
      rconPort: DEFAULT_RCON_PORT,
      rconPassword: liveRconPassword(env),
      modsyncPort: DEFAULT_MODSYNC_PORT,
      restartTarget: "server",
      logSource: "ue",
      logLines: 80,
      modsyncAction: "status",
      rconCommand: "",
      skipSteam: false,
      skipModsync: false,
      dryRun: false,
      json: false,
    };
  }
  if (!validCmds.has(rawCmd)) {
    throw new Failure(
      `Unknown subcommand '${rawCmd}' (expected status | rcon | restart | logs | deploy | modsync)`,
      2,
    );
  }

  const opts: VpsAsaOptions = {
    cmd: rawCmd,
    host: env.ASA_VPS_HOST ?? DEFAULT_VPS_HOST,
    sshUser: env.ASA_VPS_SSH_USER ?? DEFAULT_SSH_USER,
    sshKey: env.ASA_VPS_SSH_KEY ?? DEFAULT_SSH_KEY,
    serviceUser: DEFAULT_SERVICE_USER,
    asaHome: DEFAULT_ASA_HOME,
    map: DEFAULT_MAP,
    saveDir: DEFAULT_SAVE_DIR,
    sessionName: DEFAULT_SESSION_NAME,
    gamePort: DEFAULT_GAME_PORT,
    queryPort: DEFAULT_QUERY_PORT,
    rconPort: DEFAULT_RCON_PORT,
    rconPassword: liveRconPassword(env),
    modsyncPort: DEFAULT_MODSYNC_PORT,
    restartTarget: "server",
    logSource: "ue",
    logLines: 80,
    modsyncAction: "status",
    rconCommand: "",
    skipSteam: false,
    skipModsync: false,
    dryRun: false,
    json: false,
  };

  const posArgs: string[] = [];
  for (let i = 1; i < argv.length; i++) {
    const a = argv[i];
    const next = () => {
      const v = argv[++i];
      if (v === undefined) throw new Failure(`Missing value for ${a}`, 2);
      return v;
    };
    if (a === "--host") opts.host = next();
    else if (a === "--ssh-user") opts.sshUser = next();
    else if (a === "--ssh-key") opts.sshKey = next();
    else if (a === "--map") opts.map = next();
    else if (a === "--save-dir") opts.saveDir = next();
    else if (a === "--session-name") opts.sessionName = next();
    else if (a === "--port") opts.gamePort = Number(next());
    else if (a === "--query-port") opts.queryPort = Number(next());
    else if (a === "--rcon-port") opts.rconPort = Number(next());
    else if (a === "--rcon-password" || a === "--pass") opts.rconPassword = next();
    else if (a === "--modsync-port") opts.modsyncPort = Number(next());
    else if (a === "--service") {
      const s = next();
      if (s !== "server" && s !== "modsync" && s !== "all") {
        throw new Failure(`Invalid --service '${s}' (expected server|modsync|all)`, 2);
      }
      opts.restartTarget = s;
    } else if (a === "--source") {
      const s = next();
      if (s !== "ue" && s !== "loader" && s !== "journal" && s !== "modsync") {
        throw new Failure(`Invalid --source '${s}' (expected ue|loader|journal|modsync)`, 2);
      }
      opts.logSource = s;
    } else if (a === "--lines" || a === "-n") {
      opts.logLines = Number(next());
      if (!Number.isInteger(opts.logLines) || opts.logLines < 1 || opts.logLines > 5000) {
        throw new Failure(`Invalid --lines '${opts.logLines}' (expected 1..5000)`, 2);
      }
    } else if (a === "--skip-steam") opts.skipSteam = true;
    else if (a === "--skip-modsync") opts.skipModsync = true;
    else if (a === "--dry-run") opts.dryRun = true;
    else if (a === "--json") opts.json = true;
    else if (a === "-h" || a === "--help") {
      opts.cmd = "help";
      return opts;
    } else if (!a.startsWith("--")) {
      posArgs.push(a);
    } else {
      throw new Failure(`Unknown argument: ${a}`, 2);
    }
  }

  for (const [label, port] of [
    ["--port", opts.gamePort],
    ["--query-port", opts.queryPort],
    ["--rcon-port", opts.rconPort],
    ["--modsync-port", opts.modsyncPort],
  ] as const) {
    if (!Number.isInteger(port) || port < 1 || port > 65535) {
      throw new Failure(`Invalid ${label}: ${port}`, 2);
    }
  }

  if (opts.cmd === "rcon") {
    opts.rconCommand = posArgs.join(" ").trim();
    if (!opts.rconCommand) {
      throw new Failure("rcon requires a command (e.g. `bun tools/vps-asa.ts rcon ListPlayers`)", 2);
    }
  } else if (opts.cmd === "modsync" && posArgs.length > 0) {
    const act = posArgs[0];
    if (act !== "status" && act !== "manifest" && act !== "restart") {
      throw new Failure(`Unknown modsync action '${act}' (expected status|manifest|restart)`, 2);
    }
    opts.modsyncAction = act;
  }

  return opts;
}

export function buildSshArgs(sshKey: string): string[] {
  const nullKnownHosts = process.platform === "win32" ? "NUL" : "/dev/null";
  const args: string[] = [];
  if (sshKey.trim()) {
    args.push("-i", sshKey);
  }
  args.push(
    "-o",
    "StrictHostKeyChecking=no",
    "-o",
    `UserKnownHostsFile=${nullKnownHosts}`,
    "-o",
    "BatchMode=yes",
    "-o",
    "ConnectTimeout=15",
    "-o",
    "ServerAliveInterval=10",
  );
  return args;
}

export function buildWatchRunSshArgv(
  opts: Pick<VpsAsaOptions, "host" | "sshUser" | "sshKey">,
  remoteCmd: string,
  timing: { stallSec?: number; timeoutSec?: number; watchRunBin?: string } = {},
): string[] {
  const target = opts.host.includes("@") ? opts.host : `${opts.sshUser}@${opts.host}`;
  return [
    timing.watchRunBin ?? watchRun(),
    "ssh",
    "--stall",
    `${timing.stallSec ?? 300}s`,
    "--timeout",
    `${timing.timeoutSec ?? 1200}s`,
    "--kill-after",
    "5s",
    ...buildSshArgs(opts.sshKey),
    target,
    "--",
    remoteCmd,
  ];
}

export function buildScpArgv(
  opts: Pick<VpsAsaOptions, "host" | "sshUser" | "sshKey">,
  localPaths: string[],
  remoteDest: string,
): string[] {
  const target = opts.host.includes("@") ? opts.host : `${opts.sshUser}@${opts.host}`;
  return ["scp", ...buildSshArgs(opts.sshKey), ...localPaths, `${target}:${remoteDest}`];
}

/** Generate systemd unit for bare-metal ASA Wave 9 Dedicated Server under /srv/asa (User=asa). */
export function buildAsaServerUnit(
  opts: Pick<
    VpsAsaOptions,
    | "serviceUser"
    | "asaHome"
    | "map"
    | "saveDir"
    | "sessionName"
    | "gamePort"
    | "queryPort"
    | "rconPort"
    | "rconPassword"
  >,
): string {
  const win64 = `${opts.asaHome}/server/ShooterGame/Binaries/Win64`;
  const scriptsDir = `${opts.asaHome}/scripts`;
  const compatDir = `${opts.asaHome}/compat/2430930`;
  const protonClientDir = `${opts.asaHome}/proton-client`;
  // ServerAdminPassword MUST remain LAST in the ASA launch URL (greedy parser).
  const mapUrl = `${opts.map}?listen?Port=${opts.gamePort}?QueryPort=${opts.queryPort}?RCONEnabled=True?RCONPort=${opts.rconPort}?AltSaveDirectoryName=${opts.saveDir}?SessionName=${opts.sessionName}?ServerAdminPassword=${opts.rconPassword}`;

  return `[Unit]
Description=ASA Wave 9 Dedicated Server (GE-Proton, ${opts.map}, UDP:${opts.gamePort}, RCON:${opts.rconPort})
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=${opts.serviceUser}
Group=${opts.serviceUser}
WorkingDirectory=${win64}
Environment=HOME=${opts.asaHome}
Environment=STEAM_COMPAT_DATA_PATH=${compatDir}
Environment=STEAM_COMPAT_CLIENT_INSTALL_PATH=${protonClientDir}
Environment=STEAM_COMPAT_APP_ID=2430930
Environment=PROTONFIXES_DISABLE=1
Environment=WINEDLLOVERRIDES=version=n,b
Environment=WINEDEBUG=-all
Environment=PROTON_LOG=0
Environment=ASA_ALLOW_LOCAL_MP=1
Environment=ASA_HOTSWAP_WATCH=1
Environment=ASA_HOTSWAP_POLL_MS=500
Environment=AWS_EC2_METADATA_DISABLED=true
ExecStart=/bin/bash -lc 'PROTON_DIR=$(xargs < ${scriptsDir}/proton-path.txt); exec python3 "$PROTON_DIR/proton" waitforexitandrun ./ArkAscendedServer.exe "${mapUrl}" -AltSaveDirectoryName=${opts.saveDir} -NoBattlEye -ServerGameLog -unattended -NoHangDetection -noundermeshchecking'
ExecStop=${scriptsDir}/stop-server.sh
ExecStopPost=${scriptsDir}/stop-post.sh
TimeoutStopSec=35
Restart=on-failure
RestartSec=4
LimitNOFILE=1048576

[Install]
WantedBy=multi-user.target
`;
}

/** Generate systemd unit for Product 5 standalone `ark-modsync serve` HTTP/SSE mod daemon. */
export function buildModsyncServiceUnit(
  opts: Pick<VpsAsaOptions, "serviceUser" | "asaHome" | "modsyncPort">,
): string {
  return `[Unit]
Description=ARK Live Mod Sync Daemon (ASA, HTTP/SSE :${opts.modsyncPort})
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=${opts.serviceUser}
Group=${opts.serviceUser}
WorkingDirectory=${opts.asaHome}
Environment=HOME=${opts.asaHome}
ExecStart=${opts.asaHome}/bin/ark-modsync serve --mods-dir ${opts.asaHome}/mods --bind 0.0.0.0:${opts.modsyncPort} --game asa
Restart=on-failure
RestartSec=2
LimitNOFILE=65536

[Install]
WantedBy=multi-user.target
`;
}

export function buildRemoteLocalRconScript(rconPort: number, rconPassword: string): string {
  return `#!/usr/local/bin/bun
// Auto-generated by tools/vps-asa.ts — Local Source RCON helper for graceful SaveWorld + DoExit.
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

export function buildStopServerScript(asaHome = DEFAULT_ASA_HOME): string {
  return `#!/usr/bin/env bash
# Auto-generated by tools/vps-asa.ts — Graceful RCON SaveWorld + DoExit stop wrapper for systemd ExecStop.
set -u
BUN_BIN="/usr/local/bin/bun"
if [ ! -x "$BUN_BIN" ]; then
  BUN_BIN="$(command -v bun || true)"
fi
if [ -n "$BUN_BIN" ] && [ -f "${asaHome}/scripts/rcon.ts" ]; then
  "$BUN_BIN" "${asaHome}/scripts/rcon.ts" save-and-exit || true
fi
# Wake on the server's kernel exit event (unit TimeoutStopSec caps the whole stop); no pgrep/sleep polling.
if [ -x /usr/local/bin/watch-run ]; then
  /usr/local/bin/watch-run wait --proc 'ArkAscendedServer.exe' --stall 30 --quiet || true
else
  for p in $(pgrep -f '[A]rkAscendedServer.exe'); do tail --pid="$p" -f /dev/null; done
fi
exit 0
`;
}

export function buildStopPostScript(asaHome = DEFAULT_ASA_HOME): string {
  return `#!/usr/bin/env bash
# Auto-generated by tools/vps-asa.ts — Clean wineserver teardown for systemd ExecStopPost.
set -u
PROTON_DIR="$(xargs < "${asaHome}/scripts/proton-path.txt" 2>/dev/null || true)"
if [ -n "$PROTON_DIR" ] && [ -x "$PROTON_DIR/files/bin/wineserver" ]; then
  WINEPREFIX="${asaHome}/compat/2430930/pfx" "$PROTON_DIR/files/bin/wineserver" -k || true
fi
exit 0
`;
}

/** Generate the idempotent remote bare-metal provisioner script (runs on 147.135.6.166 via `watch-run ssh`). */
export function buildRemoteBareMetalProvisionScript(
  opts: VpsAsaOptions,
  hashes: { loaderSha256: string; payloadSha256: string },
): string {
  const serverUnit = buildAsaServerUnit(opts);
  const modsyncUnit = buildModsyncServiceUnit(opts);
  const rconScript = buildRemoteLocalRconScript(opts.rconPort, opts.rconPassword);
  const stopScript = buildStopServerScript(opts.asaHome);
  const stopPostScript = buildStopPostScript(opts.asaHome);
  const ufwRules = [
    { portSpec: `${opts.gamePort}:${opts.gamePort + 1}/udp`, comment: "asa wave9 game" },
    { portSpec: `${opts.queryPort}/udp`, comment: "asa wave9 query" },
    { portSpec: `${opts.rconPort}/tcp`, comment: "asa wave9 rcon" },
    { portSpec: `${opts.modsyncPort}/tcp`, comment: "asa modsync" },
  ];

  return `#!/usr/local/bin/bun
// Auto-generated by tools/vps-asa.ts — Bare-metal ASA Wave 9 + ark-modsync provisioner (zero ASE interference).
import { createHash } from "node:crypto";
import { copyFileSync, existsSync, mkdirSync, readdirSync, readFileSync, rmSync, statSync, watch, writeFileSync } from "node:fs";
import path from "node:path";

const T0 = performance.now();
const log = (msg: string) => {
  const s = ((performance.now() - T0) / 1000).toFixed(1).padStart(5, " ");
  console.error(\`[vps-asa +\${s}s] \${msg}\`);
};

const SERVICE_USER = ${JSON.stringify(opts.serviceUser)};
const ASA_HOME = ${JSON.stringify(opts.asaHome)};
const STEAM_DIR = path.join(ASA_HOME, "steamcmd");
const SERVER_DIR = path.join(ASA_HOME, "server");
const WIN64_DIR = path.join(SERVER_DIR, "ShooterGame", "Binaries", "Win64");
const SAVE_DIR = path.join(SERVER_DIR, "ShooterGame", "Saved", ${JSON.stringify(opts.saveDir)}, ${JSON.stringify(opts.map)});
const ENGINE_INI = path.join(SERVER_DIR, "ShooterGame", "Saved", "Config", "WindowsServer", "Engine.ini");
const UE_LOG = path.join(SERVER_DIR, "ShooterGame", "Saved", "Logs", "ShooterGame.log");
const PROTON_ROOT = path.join(ASA_HOME, "proton");
const COMPAT_DIR = path.join(ASA_HOME, "compat", "2430930");
const PROTON_CLIENT = path.join(ASA_HOME, "proton-client");
const SCRIPTS_DIR = path.join(ASA_HOME, "scripts");
const BIN_DIR = path.join(ASA_HOME, "bin");
const MODS_DIR = path.join(ASA_HOME, "mods");
const SKIP_STEAM = ${JSON.stringify(opts.skipSteam)};
const SKIP_MODSYNC = ${JSON.stringify(opts.skipModsync)};
const PREFERRED_PROTON = ${JSON.stringify(PREFERRED_GE_PROTON)};
const MODSYNC_PORT = ${opts.modsyncPort};
const RCON_PORT = ${opts.rconPort};
const EXPECTED_LOADER_SHA = ${JSON.stringify(hashes.loaderSha256)};
const EXPECTED_PAYLOAD_SHA = ${JSON.stringify(hashes.payloadSha256)};
const UFW_RULES = ${JSON.stringify(ufwRules)};
const ASE_UNITS = ${JSON.stringify(ASE_LIVE_MAP_SERVICES)};

function sha256File(p: string): string {
  return createHash("sha256").update(readFileSync(p)).digest("hex");
}

async function run(
  cmd: string[],
  o: { cwd?: string; env?: Record<string, string>; ok?: number[]; quiet?: boolean; signal?: AbortSignal } = {},
): Promise<{ code: number; out: string }> {
  const p = Bun.spawn(cmd, {
    cwd: o.cwd,
    env: { ...process.env, DEBIAN_FRONTEND: "noninteractive", ...o.env },
    stdout: "pipe",
    stderr: "pipe",
  });
  const kill = () => p.kill();
  o.signal?.addEventListener("abort", kill, { once: true });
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
  o.signal?.removeEventListener("abort", kill);
  if (o.signal?.aborted) throw new Error(\`Deadline passed (\${o.signal.reason}): \${cmd.join(" ")}\`);
  if (!(o.ok ?? [0]).includes(code)) {
    throw new Error(\`Command failed (exit \${code}): \${cmd.join(" ")}\\n\${out.slice(-2000)}\`);
  }
  return { code, out };
}

/** Resolves with the first match of \`re\` in \`file\` past byte \`fromByte\`, woken by inotify writes (fs.watch on the folder,
 *  so the file may not exist yet); rejects when \`signal\` aborts. No polling. */
function waitForLogAfter(file: string, fromByte: number, re: RegExp, signal: AbortSignal): Promise<string> {
  return new Promise((resolve, reject) => {
    let watcher: ReturnType<typeof watch> | null = null;
    const done = () => {
      watcher?.close();
      signal.removeEventListener("abort", onAbort);
    };
    const onAbort = () => {
      done();
      reject(new Error(\`no \${re} in \${file} before the deadline\`));
    };
    const check = () => {
      if (!existsSync(file)) return;
      const m = re.exec(readFileSync(file).subarray(fromByte).toString("utf8"));
      if (m) {
        done();
        resolve(m[0]);
      }
    };
    signal.addEventListener("abort", onAbort, { once: true });
    watcher = watch(path.dirname(file), check);
    check();
  });
}

async function ensureUserAndDirs() {
  const chk = Bun.spawnSync(["id", SERVICE_USER]);
  if (chk.exitCode !== 0) {
    log(\`Creating system user '\${SERVICE_USER}' with home \${ASA_HOME} per /srv/README.md...\`);
    await run([
      "sudo", "useradd", "--system", "--create-home",
      "--home-dir", ASA_HOME, "--shell", "/bin/bash", SERVICE_USER,
    ]);
  }
  await run(["sudo", "install", "-d", "-o", SERVICE_USER, "-g", SERVICE_USER, "-m", "700", path.join(ASA_HOME, ".ssh")]);
  if (existsSync("/home/ubuntu/.ssh/authorized_keys")) {
    await run(["sudo", "cp", "/home/ubuntu/.ssh/authorized_keys", path.join(ASA_HOME, ".ssh", "authorized_keys")]);
    await run(["sudo", "chmod", "600", path.join(ASA_HOME, ".ssh", "authorized_keys")]);
    await run(["sudo", "chown", "-R", \`\${SERVICE_USER}:\${SERVICE_USER}\`, path.join(ASA_HOME, ".ssh")]);
  }
  for (const d of [STEAM_DIR, SERVER_DIR, PROTON_ROOT, COMPAT_DIR, PROTON_CLIENT, SCRIPTS_DIR, BIN_DIR, MODS_DIR, path.join(ASA_HOME, ".cargo")]) {
    await run(["sudo", "mkdir", "-p", d], { quiet: true });
  }
  await run(["sudo", "chmod", "0755", ASA_HOME], { quiet: true });
  await run(["sudo", "chown", "-R", \`\${SERVICE_USER}:\${SERVICE_USER}\`, ASA_HOME], { quiet: true });
  await run(["sudo", "chmod", "0700", path.join(ASA_HOME, ".ssh")], { quiet: true });
}

async function ensureUfwPorts() {
  const st = await run(["sudo", "ufw", "status"], { quiet: true, ok: [0, 1] });
  if (!st.out.includes("Status: active")) {
    log("UFW inactive; skipping firewall rule additions.");
    return;
  }
  for (const rule of UFW_RULES) {
    log(\`Ensuring UFW allow \${rule.portSpec} (\${rule.comment})...\`);
    await run(["sudo", "ufw", "allow", rule.portSpec, "comment", rule.comment], { quiet: true });
  }
}

async function ensureAptDeps() {
  const chk = Bun.spawnSync(["dpkg", "-s", "libvulkan1", "lib32gcc-s1", "lib32stdc++6", "sqlite3"]);
  if (chk.exitCode === 0) {
    log("Required apt packages already installed.");
    return;
  }
  log("Installing missing apt packages (lib32gcc-s1, lib32stdc++6, sqlite3)...");
  await run(["sudo", "dpkg", "--add-architecture", "i386"]);
  await run(["sudo", "apt-get", "update", "-qq"]);
  await run([
    "sudo", "apt-get", "install", "-y", "-qq",
    "lib32gcc-s1", "lib32stdc++6", "libc6:i386", "libvulkan1", "sqlite3",
    "curl", "ca-certificates", "tar", "zstd", "python3",
  ]);
}

async function installSteamCmdAndAsa() {
  const exePath = path.join(WIN64_DIR, "ArkAscendedServer.exe");
  if (SKIP_STEAM && existsSync(exePath)) {
    log("Skipping SteamCMD (--skip-steam and ArkAscendedServer.exe present).");
    return;
  }
  if (!existsSync(path.join(STEAM_DIR, "steamcmd.sh"))) {
    log("Downloading Valve SteamCMD into /srv/asa/steamcmd...");
    await run([
      "curl", "-fsSL",
      "https://steamcdn-a.akamaihd.net/client/installer/steamcmd_linux.tar.gz",
      "-o", "/tmp/asa-steamcmd.tar.gz",
    ]);
    await run(["sudo", "-H", "-u", SERVICE_USER, "tar", "-xzf", "/tmp/asa-steamcmd.tar.gz", "-C", STEAM_DIR]);
    rmSync("/tmp/asa-steamcmd.tar.gz", { force: true });
  }
  if (!existsSync(exePath)) {
    log("Downloading ASA Dedicated Server (AppID 2430930, win64, anonymous SteamCMD)...");
    const t0 = performance.now();
    await run([
      "sudo", "-H", "-u", SERVICE_USER,
      path.join(STEAM_DIR, "steamcmd.sh"),
      "+@sSteamCmdForcePlatformType", "windows",
      "+@sSteamCmdForcePlatformBitness", "64",
      "+force_install_dir", SERVER_DIR,
      "+login", "anonymous",
      "+app_update", "2430930", "validate",
      "+quit",
    ]);
    log(\`ASA Dedicated Server downloaded in \${((performance.now() - t0) / 1000).toFixed(1)}s.\`);
  } else {
    log("ArkAscendedServer.exe already present in /srv/asa/server.");
  }
  if (!existsSync(exePath)) throw new Error(\`Missing \${exePath} after SteamCMD!\`);
}

async function installGeProton(): Promise<string> {
  const findProton = () => {
    if (!existsSync(PROTON_ROOT)) return null;
    for (const ent of readdirSync(PROTON_ROOT)) {
      if (ent.includes("aarch64") || ent.includes("arm64")) continue;
      if (existsSync(path.join(PROTON_ROOT, ent, "proton"))) return path.join(PROTON_ROOT, ent);
    }
    return null;
  };
  let dir = findProton();
  if (!dir) {
    log(\`Fetching x86_64 GE-Proton (preferring \${PREFERRED_PROTON})...\`);
    const resp = await fetch("https://api.github.com/repos/GloriousEggroll/proton-ge-custom/releases?per_page=20", {
      headers: { "User-Agent": "vps-asa-deploy" },
    });
    if (!resp.ok) throw new Error(\`GitHub API error: \${resp.status}\`);
    const rels = (await resp.json()) as { tag_name: string; assets: { name: string; browser_download_url: string }[] }[];
    const ordered = [
      ...rels.filter((r) => r.tag_name === PREFERRED_PROTON),
      ...rels.filter((r) => r.tag_name !== PREFERRED_PROTON),
    ];
    let asset: { name: string; browser_download_url: string } | undefined;
    for (const rel of ordered) {
      asset = rel.assets.find(
        (a) =>
          a.name.endsWith(".tar.gz") &&
          !a.name.endsWith(".sha512sum") &&
          !a.name.includes("aarch64") &&
          !a.name.includes("arm64"),
      );
      if (asset) break;
    }
    if (!asset) throw new Error("No x86_64 GE-Proton release tarball found");
    log(\`Downloading \${asset.name}...\`);
    const t0 = performance.now();
    await run(["curl", "-fsSL", asset.browser_download_url, "-o", "/tmp/asa-ge-proton.tar.gz"]);
    await run(["sudo", "-u", SERVICE_USER, "tar", "-xzf", "/tmp/asa-ge-proton.tar.gz", "-C", PROTON_ROOT]);
    rmSync("/tmp/asa-ge-proton.tar.gz", { force: true });
    dir = findProton();
    log(\`GE-Proton ready in \${((performance.now() - t0) / 1000).toFixed(1)}s: \${dir}\`);
  } else {
    log(\`GE-Proton already installed: \${dir}\`);
  }
  if (!dir) throw new Error("GE-Proton missing after extract");
  writeFileSync("/tmp/asa-proton-path.txt", \`\${dir}\\n\`);
  await run(["sudo", "install", "-o", SERVICE_USER, "-g", SERVICE_USER, "-m", "0644", "/tmp/asa-proton-path.txt", path.join(SCRIPTS_DIR, "proton-path.txt")], { quiet: true });
  rmSync("/tmp/asa-proton-path.txt", { force: true });

  if (!existsSync(path.join(COMPAT_DIR, "pfx", "system.reg"))) {
    log("Pre-initializing GE-Proton Wine prefix as user 'asa'...");
    await run(
      [
        "sudo", "-u", SERVICE_USER,
        "env",
        \`HOME=\${ASA_HOME}\`,
        \`STEAM_COMPAT_DATA_PATH=\${COMPAT_DIR}\`,
        \`STEAM_COMPAT_CLIENT_INSTALL_PATH=\${PROTON_CLIENT}\`,
        "STEAM_COMPAT_APP_ID=2430930",
        "PROTONFIXES_DISABLE=1",
        "WINEDEBUG=-all",
        "PROTON_LOG=0",
        "python3", path.join(dir, "proton"), "waitforexitandrun", "cmd", "/c", "exit", "0",
      ],
    );
    const ws = path.join(dir, "files", "bin", "wineserver");
    if (existsSync(ws)) {
      await run(
        ["sudo", "-u", SERVICE_USER, "env", \`WINEPREFIX=\${path.join(COMPAT_DIR, "pfx")}\`, ws, "-k"],
        { ok: [0, 1], quiet: true },
      );
    }
  }
  return dir;
}

async function buildLinuxModsync() {
  if (SKIP_MODSYNC) {
    log("Skipping ark-modsync build (--skip-modsync).");
    return;
  }
  const destBin = path.join(BIN_DIR, "ark-modsync");
  if (existsSync(destBin)) {
    log(\`Linux ark-modsync already installed: \${destBin}\`);
    return;
  }
  const tarPath = "/tmp/asa-modsync-src.tar.gz";
  if (!existsSync(tarPath)) {
    throw new Error(\`Missing \${tarPath} for Linux ark-modsync build\`);
  }
  const buildDir = "/tmp/asa-modsync-build";
  await run(["sudo", "rm", "-rf", buildDir], { quiet: true });
  mkdirSync(buildDir, { recursive: true });
  await run(["tar", "-xzf", tarPath, "-C", buildDir], { quiet: true });
  await run(["sudo", "chown", "-R", \`\${SERVICE_USER}:\${SERVICE_USER}\`, buildDir], { quiet: true });

  log("Building Linux ark-modsync natively on 147.135.6.166...");
  const t0 = performance.now();
  await run(
    [
      "sudo", "-H", "-u", SERVICE_USER,
      "env",
      \`HOME=\${ASA_HOME}\`,
      "RUSTUP_HOME=/srv/ark/.rustup",
      \`CARGO_HOME=\${path.join(ASA_HOME, ".cargo")}\`,
      "PATH=/srv/ark/.cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
      "/srv/ark/.cargo/bin/cargo", "build", "--release", "-p", "ark-modsync",
    ],
    { cwd: buildDir },
  );
  const builtBin = path.join(buildDir, "target", "release", "ark-modsync");
  if (!existsSync(builtBin)) throw new Error(\`Missing built binary \${builtBin}\`);
  await run(["sudo", "systemctl", "stop", "asa-modsync.service"], { ok: [0, 1, 5], quiet: true });
  await run(["sudo", "install", "-o", SERVICE_USER, "-g", SERVICE_USER, "-m", "0755", builtBin, path.join(BIN_DIR, "ark-modsync")]);
  await run(["sudo", "rm", "-rf", buildDir], { quiet: true });
  rmSync(tarPath, { force: true });
  log(\`Linux ark-modsync installed in \${((performance.now() - t0) / 1000).toFixed(1)}s: \${path.join(BIN_DIR, "ark-modsync")}\`);
}

async function installWave9DllsAndConfig() {
  const loaderUpload = "/tmp/asa_loader.dll";
  const payloadUpload = "/tmp/asa_payload.dll";
  if (!existsSync(loaderUpload) || !existsSync(payloadUpload)) {
    throw new Error("Missing uploaded /tmp/asa_loader.dll or /tmp/asa_payload.dll");
  }
  const gotLoader = sha256File(loaderUpload);
  const gotPayload = sha256File(payloadUpload);
  if (gotLoader !== EXPECTED_LOADER_SHA) {
    throw new Error(\`asa_loader.dll sha256 mismatch: expected \${EXPECTED_LOADER_SHA}, got \${gotLoader}\`);
  }
  if (gotPayload !== EXPECTED_PAYLOAD_SHA) {
    throw new Error(\`asa_payload.dll sha256 mismatch: expected \${EXPECTED_PAYLOAD_SHA}, got \${gotPayload}\`);
  }

  await run(["sudo", "systemctl", "stop", "asa-wave9-server.service"], { ok: [0, 1, 5], quiet: true });

  log("Installing verified Wave 9 VERSION.dll + asa_payload.dll...");
  for (const ent of readdirSync(WIN64_DIR)) {
    if (ent.startsWith("asa_payload.live.") && ent.endsWith(".dll")) {
      await run(["sudo", "rm", "-f", path.join(WIN64_DIR, ent)], { quiet: true });
    }
  }
  await run(["sudo", "install", "-o", SERVICE_USER, "-g", SERVICE_USER, "-m", "0644", loaderUpload, path.join(WIN64_DIR, "VERSION.dll")]);
  await run(["sudo", "install", "-o", SERVICE_USER, "-g", SERVICE_USER, "-m", "0644", payloadUpload, path.join(WIN64_DIR, "asa_payload.dll")]);
  rmSync(loaderUpload, { force: true });
  rmSync(payloadUpload, { force: true });

  log("Writing Engine.ini (MP_LOCAL_ENGINE_INI_BLOCK, net.AllowEncryption=0)...");
  await run(["sudo", "mkdir", "-p", path.dirname(ENGINE_INI)], { quiet: true });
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
  const block = ${JSON.stringify(MP_LOCAL_ENGINE_INI_BLOCK)};
  const next = clean ? \`\${clean}\\r\\n\\r\\n\${block}\\r\\n\` : \`\${block}\\r\\n\`;
  writeFileSync("/tmp/asa-Engine.ini", next, "utf8");
  await run(["sudo", "install", "-o", SERVICE_USER, "-g", SERVICE_USER, "-m", "0644", "/tmp/asa-Engine.ini", ENGINE_INI], { quiet: true });
  rmSync("/tmp/asa-Engine.ini", { force: true });
}

async function installScriptsAndServices() {
  writeFileSync("/tmp/asa-rcon.ts", ${JSON.stringify(rconScript)}, "utf8");
  writeFileSync("/tmp/asa-stop-server.sh", ${JSON.stringify(stopScript)}, "utf8");
  writeFileSync("/tmp/asa-stop-post.sh", ${JSON.stringify(stopPostScript)}, "utf8");
  await run(["sudo", "install", "-o", SERVICE_USER, "-g", SERVICE_USER, "-m", "0755", "/tmp/asa-rcon.ts", path.join(SCRIPTS_DIR, "rcon.ts")], { quiet: true });
  await run(["sudo", "install", "-o", SERVICE_USER, "-g", SERVICE_USER, "-m", "0755", "/tmp/asa-stop-server.sh", path.join(SCRIPTS_DIR, "stop-server.sh")], { quiet: true });
  await run(["sudo", "install", "-o", SERVICE_USER, "-g", SERVICE_USER, "-m", "0755", "/tmp/asa-stop-post.sh", path.join(SCRIPTS_DIR, "stop-post.sh")], { quiet: true });
  rmSync("/tmp/asa-rcon.ts", { force: true });
  rmSync("/tmp/asa-stop-server.sh", { force: true });
  rmSync("/tmp/asa-stop-post.sh", { force: true });

  writeFileSync("/tmp/asa-wave9-server.service", ${JSON.stringify(serverUnit)}, "utf8");
  await run(["sudo", "install", "-o", "root", "-g", "root", "-m", "0644", "/tmp/asa-wave9-server.service", "/etc/systemd/system/asa-wave9-server.service"], { quiet: true });
  rmSync("/tmp/asa-wave9-server.service", { force: true });

  if (!SKIP_MODSYNC) {
    writeFileSync("/tmp/asa-modsync.service", ${JSON.stringify(modsyncUnit)}, "utf8");
    await run(["sudo", "install", "-o", "root", "-g", "root", "-m", "0644", "/tmp/asa-modsync.service", "/etc/systemd/system/asa-modsync.service"], { quiet: true });
    rmSync("/tmp/asa-modsync.service", { force: true });
  }

  await run(["sudo", "systemctl", "daemon-reload"]);

  if (!SKIP_MODSYNC) {
    await run(["sudo", "systemctl", "enable", "--now", "asa-modsync.service"]);
    await run(["sudo", "systemctl", "restart", "asa-modsync.service"]);
  }

  await run(["sudo", "mkdir", "-p", path.dirname(UE_LOG)], { quiet: true });
  await run(["sudo", "chown", "-R", \`\${SERVICE_USER}:\${SERVICE_USER}\`, path.join(SERVER_DIR, "ShooterGame", "Saved")], { quiet: true });
  await run(["sudo", "rm", "-f", UE_LOG, path.join(WIN64_DIR, "asa-loader.log"), path.join(WIN64_DIR, "asa-diag.jsonl")], { quiet: true });

  const tBoot = performance.now();
  await run(["sudo", "systemctl", "reset-failed", "asa-wave9-server.service"], { ok: [0, 1], quiet: true });
  await run(["sudo", "systemctl", "enable", "asa-wave9-server.service"]);
  await run(["sudo", "systemctl", "restart", "asa-wave9-server.service"]);

  // The unit's main process: watch-run wakes on its exit (systemd death or auto-restart) and on each UE log write (inotify).
  const mainPid = (await run(["systemctl", "show", "-p", "MainPID", "--value", "asa-wave9-server.service"], { quiet: true })).out.trim();
  const serviceDied = (why: string) => {
    const j = Bun.spawnSync(["sudo", "journalctl", "-u", "asa-wave9-server.service", "-n", "50", "--no-pager"]);
    return new Error(\`asa-wave9-server.service \${why} (MainPID \${mainPid}):\\n\${j.stdout.toString()}\`);
  };
  if (!/^[1-9]\\d*$/.test(mainPid)) throw serviceDied("has no running main process after restart");
  log(\`Waiting for ASA Wave 9 server (pid \${mainPid}) to reach 'advertising for join' (240 s cap)...\`);
  let boot: { code: number; out: string };
  try {
    boot = await run(
      ["watch-run", "wait", "--log", UE_LOG, "--until", "Server has completed startup and is now advertising for join", "--pid", mainPid, "--stall", "0"],
      { ok: [0, 126], quiet: true, signal: AbortSignal.timeout(240_000) },
    );
  } catch (e) {
    const tail = existsSync(UE_LOG) ? readFileSync(UE_LOG, "utf8").slice(-2000) : "(no ShooterGame.log)";
    throw new Error(\`Timed out waiting for advertising for join after \${((performance.now() - tBoot) / 1000).toFixed(2)}s (\${e}):\\n\${tail}\`);
  }
  if (boot.code === 126) throw serviceDied("exited before advertising for join");
  const bootSec = Number(((performance.now() - tBoot) / 1000).toFixed(2));
  log(\`ASA Wave 9 server advertising for join in \${bootSec}s! Verifying RCON + SaveWorld...\`);

  // RCON listener up (kernel accept on the port), then one ListPlayers.
  await run(["watch-run", "wait", "--port", \`127.0.0.1:\${RCON_PORT}\`, "--pid", mainPid, "--stall", "0"], {
    quiet: true,
    signal: AbortSignal.timeout(30_000),
  });
  const lp = Bun.spawnSync(["/usr/local/bin/bun", path.join(SCRIPTS_DIR, "rcon.ts"), "ListPlayers"]);
  const rconReply = lp.exitCode === 0 ? lp.stdout.toString().trim() : "";
  if (!rconReply) throw new Error(\`Local RCON ListPlayers failed after the port opened (exit \${lp.exitCode}): \${lp.stderr.toString().trim()}\`);

  // Trigger a clean SaveWorld, wait for its own 'World Save Complete' log line, then check SQLite PRAGMA integrity_check
  const saveLogFrom = existsSync(UE_LOG) ? statSync(UE_LOG).size : 0;
  const tSave = performance.now();
  const sw = Bun.spawnSync(["/usr/local/bin/bun", path.join(SCRIPTS_DIR, "rcon.ts"), "SaveWorld"]);
  const saveRconMs = Number((performance.now() - tSave).toFixed(1));
  try {
    await waitForLogAfter(UE_LOG, saveLogFrom, /World Save Complete/i, AbortSignal.timeout(60_000));
  } catch (e) {
    log(\`WARN: \${e}; reporting saveWorldLogMs=null\`);
  }

  // Sample PID, RSS, CPU%
  let asaPid = 0;
  let rssMb = 0;
  let cpuPct = 0;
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
  if (asaPid > 0) {
    const ps = Bun.spawnSync(["ps", "-p", String(asaPid), "-o", "%cpu="]);
    cpuPct = Number(ps.stdout.toString().trim()) || 0;
  }

  let sqliteIntegrity = "no-save-file";
  let saveFile = "";
  let saveBytes = 0;
  if (existsSync(SAVE_DIR)) {
    const arks = readdirSync(SAVE_DIR).filter((f) => f.endsWith(".ark"));
    const mainSave = arks.find((f) => !f.includes("_")) ?? arks[0];
    if (mainSave) {
      saveFile = path.join(SAVE_DIR, mainSave);
      saveBytes = statSync(saveFile).size;
      const sq = Bun.spawnSync(["sqlite3", saveFile, "PRAGMA integrity_check;"]);
      sqliteIntegrity = sq.stdout.toString().trim() || sq.stderr.toString().trim();
    }
  }

  // Verify modsync locally
  let modsyncManifest: unknown = null;
  let modsyncStatus = 0;
  if (!SKIP_MODSYNC) {
    try {
      const mr = await fetch(\`http://127.0.0.1:\${MODSYNC_PORT}/v1/manifest.json\`, { signal: AbortSignal.timeout(3000) });
      modsyncStatus = mr.status;
      if (mr.ok) modsyncManifest = await mr.json();
    } catch {}
  }

  // Verify all 6 live ASE maps are untouched & active
  const aseStates: Record<string, string> = {};
  for (const u of ASE_UNITS) {
    const r = Bun.spawnSync(["systemctl", "is-active", u]);
    aseStates[u] = r.stdout.toString().trim() || "unknown";
  }

  const logTxt = existsSync(UE_LOG) ? readFileSync(UE_LOG, "utf8") : "";
  const fullStartupM = /Full Startup:\\s*([0-9.]+)\\s*seconds/i.exec(logTxt);
  const saveLogMatches = [...logTxt.matchAll(/World Save Complete\\.\\s*Took:\\s*([0-9.]+)/gi)];
  const lastSaveLog = saveLogMatches.length > 0 ? saveLogMatches[saveLogMatches.length - 1][1] : null;
  const hiberM = /HibernationLoad:[^\\r\\n]+/i.exec(logTxt);
  const loaderLog = existsSync(path.join(WIN64_DIR, "asa-loader.log"))
    ? readFileSync(path.join(WIN64_DIR, "asa-loader.log"), "utf8")
    : "";

  console.log(JSON.stringify({
    ok: true,
    asaPid,
    bootSec,
    fullStartupSec: fullStartupM ? Number(fullStartupM[1]) : null,
    hibernationLoad: hiberM ? hiberM[0].trim() : null,
    rssMb,
    rssGb: Number((rssMb / 1024).toFixed(2)),
    cpuPct,
    rconListPlayers: rconReply,
    saveWorldRconReply: sw.stdout.toString().trim(),
    saveWorldRconMs: saveRconMs,
    saveWorldLogMs: lastSaveLog ? Number((Number(lastSaveLog) * 1000).toFixed(1)) : null,
    saveFile,
    saveBytes,
    sqliteIntegrity,
    wave9PayloadActive: loaderLog.includes("asa_payload gen"),
    loaderLogTail: loaderLog.trim().split(/\\r?\\n/).slice(-6),
    modsyncStatus,
    modsyncManifest,
    aseStates,
    elapsedTotalSec: Number(((performance.now() - T0) / 1000).toFixed(1)),
  }, null, 2));
}

await ensureUserAndDirs();
await ensureUfwPorts();
await ensureAptDeps();
await Promise.all([installSteamCmdAndAsa(), installGeProton(), buildLinuxModsync()]);
await installWave9DllsAndConfig();
await installScriptsAndServices();
`;
}

/** Generate compact remote status probe script (read-only). */
export function buildRemoteStatusProbeScript(
  opts: Pick<VpsAsaOptions, "asaHome" | "map" | "saveDir" | "modsyncPort">,
): string {
  return `#!/usr/local/bin/bun
import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import path from "node:path";

const ASA_HOME = ${JSON.stringify(opts.asaHome)};
const WIN64_DIR = path.join(ASA_HOME, "server", "ShooterGame", "Binaries", "Win64");
const UE_LOG = path.join(ASA_HOME, "server", "ShooterGame", "Saved", "Logs", "ShooterGame.log");
const SAVE_DIR = path.join(ASA_HOME, "server", "ShooterGame", "Saved", ${JSON.stringify(opts.saveDir)}, ${JSON.stringify(opts.map)});
const ASE_UNITS = ${JSON.stringify(ASE_LIVE_MAP_SERVICES)};

const svcState = (u: string) => {
  const r = Bun.spawnSync(["systemctl", "show", "-p", "ActiveState,SubState,MainPID,NRestarts", u]);
  const out = r.stdout.toString();
  return {
    activeState: /ActiveState=(\\S+)/.exec(out)?.[1] ?? "unknown",
    subState: /SubState=(\\S+)/.exec(out)?.[1] ?? "unknown",
    mainPid: Number(/MainPID=(\\d+)/.exec(out)?.[1] ?? "0"),
    restarts: Number(/NRestarts=(\\d+)/.exec(out)?.[1] ?? "0"),
  };
};

let asaPid = 0;
let rssMb = 0;
let cpuPct = 0;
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
if (asaPid > 0) {
  const ps = Bun.spawnSync(["ps", "-p", String(asaPid), "-o", "%cpu="]);
  cpuPct = Number(ps.stdout.toString().trim()) || 0;
}

const logTxt = existsSync(UE_LOG) ? readFileSync(UE_LOG, "utf8") : "";
const fullStartupM = /Full Startup:\\s*([0-9.]+)\\s*seconds/i.exec(logTxt);
const hiberM = /HibernationLoad:[^\\r\\n]+/i.exec(logTxt);
const saveMatches = [...logTxt.matchAll(/World Save Complete\\.\\s*Took:\\s*([0-9.]+)/gi)];
const lastSaveSec = saveMatches.length > 0 ? Number(saveMatches[saveMatches.length - 1][1]) : null;
const stallMatches = [...logTxt.matchAll(/Hitch|Long Frame|ServerFPS/gi)];

const loaderLogPath = path.join(WIN64_DIR, "asa-loader.log");
const loaderLog = existsSync(loaderLogPath) ? readFileSync(loaderLogPath, "utf8") : "";
const genMatches = [...loaderLog.matchAll(/asa_payload gen (\\d+) active/g)];
const currentGen = genMatches.length > 0 ? Number(genMatches[genMatches.length - 1][1]) : 0;
const npcMatches = [...loaderLog.matchAll(/NPC_CENSUS total=(\\d+)/g)];
const wildDinos = npcMatches.length > 0 ? Number(npcMatches[npcMatches.length - 1][1]) : null;
const fpsMatches = [...loaderLog.matchAll(/srv_fps=([0-9.]+)/g)];
const serverFps = fpsMatches.length > 0 ? Number(fpsMatches[fpsMatches.length - 1][1]) : null;

let sqliteIntegrity = "no-save-file";
let saveBytes = 0;
if (existsSync(SAVE_DIR)) {
  const arks = readdirSync(SAVE_DIR).filter((f) => f.endsWith(".ark"));
  const mainSave = arks.find((f) => !f.includes("_")) ?? arks[0];
  if (mainSave) {
    const full = path.join(SAVE_DIR, mainSave);
    saveBytes = statSync(full).size;
    const sq = Bun.spawnSync(["sqlite3", full, "PRAGMA integrity_check;"]);
    sqliteIntegrity = sq.stdout.toString().trim() || sq.stderr.toString().trim();
  }
}

const aseStates: Record<string, string> = {};
for (const u of ASE_UNITS) {
  aseStates[u] = Bun.spawnSync(["systemctl", "is-active", u]).stdout.toString().trim() || "unknown";
}

console.log(JSON.stringify({
  asaServerService: svcState(${JSON.stringify(ASA_SERVER_SERVICE)}),
  asaModsyncService: svcState(${JSON.stringify(ASA_MODSYNC_SERVICE)}),
  asaPid,
  rssMb,
  rssGb: Number((rssMb / 1024).toFixed(2)),
  cpuPct,
  fullStartupSec: fullStartupM ? Number(fullStartupM[1]) : null,
  hibernationLoad: hiberM ? hiberM[0].trim() : null,
  lastSaveWorldMs: lastSaveSec !== null ? Number((lastSaveSec * 1000).toFixed(1)) : null,
  stallMentions: stallMatches.length,
  payloadGen: currentGen,
  wildDinos,
  serverFps,
  loaderLogTail: loaderLog.trim().split(/\\r?\\n/).slice(-8),
  sqliteIntegrity,
  saveBytes,
  aseStates,
}, null, 2));
`;
}

export function buildLogCommand(opts: Pick<VpsAsaOptions, "asaHome" | "logSource" | "logLines">): string {
  const n = opts.logLines;
  switch (opts.logSource) {
    case "ue":
      return `tail -n ${n} '${opts.asaHome}/server/ShooterGame/Saved/Logs/ShooterGame.log'`;
    case "loader":
      return `tail -n ${n} '${opts.asaHome}/server/ShooterGame/Binaries/Win64/asa-loader.log'`;
    case "journal":
      return `sudo journalctl -u ${ASA_SERVER_SERVICE} -n ${n} --no-pager`;
    case "modsync":
      return `sudo journalctl -u ${ASA_MODSYNC_SERVICE} -n ${n} --no-pager`;
  }
}

export function buildRestartCommand(target: RestartTarget): string {
  if (target === "server") return `sudo systemctl restart ${ASA_SERVER_SERVICE} && systemctl is-active ${ASA_SERVER_SERVICE}`;
  if (target === "modsync") return `sudo systemctl restart ${ASA_MODSYNC_SERVICE} && systemctl is-active ${ASA_MODSYNC_SERVICE}`;
  return `sudo systemctl restart ${ASA_MODSYNC_SERVICE} ${ASA_SERVER_SERVICE} && systemctl is-active ${ASA_MODSYNC_SERVICE} ${ASA_SERVER_SERVICE}`;
}

export function parseJsonTail(raw: string): Record<string, unknown> {
  const firstBrace = raw.lastIndexOf("\n{");
  const idx = firstBrace >= 0 ? firstBrace + 1 : raw.indexOf("{");
  if (idx < 0) return { rawTail: raw.slice(-1000) };
  try {
    return JSON.parse(raw.slice(idx));
  } catch {
    return { rawTail: raw.slice(-1000) };
  }
}

function sha256FileLocal(p: string): string {
  return createHash("sha256").update(readFileSync(p)).digest("hex");
}

async function createModsyncSourceTarball(repoRoot: string): Promise<string> {
  const tmpDir = mkdtempSync(path.join(os.tmpdir(), "vps-asa-modsync-"));
  const stageDir = path.join(tmpDir, "stage");
  mkdirSync(path.join(stageDir, "crates"), { recursive: true });

  // Standalone Linux-only workspace containing only ark-hotreload + ark-modsync (no Windows DLL crates).
  const miniCargoToml = `[workspace]
resolver = "2"
members = ["crates/ark-hotreload", "crates/ark-modsync"]

[profile.release]
opt-level = 3
lto = "thin"
`;
  writeFileSync(path.join(stageDir, "Cargo.toml"), miniCargoToml, "utf8");
  const lockPath = path.join(repoRoot, "Cargo.lock");
  if (existsSync(lockPath)) writeFileSync(path.join(stageDir, "Cargo.lock"), readFileSync(lockPath));

  for (const crate of ["ark-hotreload", "ark-modsync"]) {
    // ark-hotreload moved to the repo-root client/ workspace (Slice 2d); ark-modsync stays in asa-render.
    const src = crate === "ark-hotreload" ? path.join(repoRoot, "..", "client", "crates", "ark-hotreload") : path.join(repoRoot, "crates", crate);
    const dst = path.join(stageDir, "crates", crate);
    if (!existsSync(src)) {
      throw new Failure(`Missing crate source directory: ${src}`, 2);
    }
    if (process.platform === "win32") {
      await exec(["robocopy", src, dst, "/E", "/NFL", "/NDL", "/NJH", "/NJS", "/NC", "/NS", "/NP"], { quiet: true, ok: [0, 1, 2, 3, 4, 5, 6, 7] });
    } else {
      await exec(["cp", "-r", src, dst], { quiet: true });
    }
  }

  // Staged ark-modsync/Cargo.toml points ark-hotreload at ../../../client/... (escapes the mini-workspace); rewrite ONLY that path dep to the staged sibling.
  const stagedToml = path.join(stageDir, "crates", "ark-modsync", "Cargo.toml");
  const stagedContent = readFileSync(stagedToml, "utf8");
  const rewrittenContent = stagedContent.replace(/(ark-hotreload\s*=\s*\{\s*path\s*=\s*")[^"]*(")/, "$1../ark-hotreload$2");
  if (rewrittenContent === stagedContent) throw new Failure(`ark-hotreload path dep not found in staged Cargo.toml: ${stagedToml}`, 2);
  writeFileSync(stagedToml, rewrittenContent, "utf8");

  const tarPath = path.join(tmpDir, "asa-modsync-src.tar.gz");
  await exec(["tar", "-czf", tarPath, "-C", stageDir, "."], { quiet: true });
  return tarPath;
}

export async function probeModsyncManifest(
  host: string,
  port: number,
  timeoutMs = 5_000,
): Promise<{ ok: boolean; status: number; ms: number; url: string; manifest: unknown; error?: string }> {
  const url = `http://${host}:${port}/v1/manifest.json`;
  const t0 = performance.now();
  try {
    const res = await fetch(url, { signal: AbortSignal.timeout(timeoutMs) });
    const ms = Number((performance.now() - t0).toFixed(1));
    const manifest = res.ok ? await res.json() : await res.text();
    return { ok: res.ok, status: res.status, ms, url, manifest };
  } catch (err) {
    return {
      ok: false,
      status: 0,
      ms: Number((performance.now() - t0).toFixed(1)),
      url,
      manifest: null,
      error: err instanceof Error ? err.message : String(err),
    };
  }
}

if (import.meta.main) {
  main("vps-asa", async () => {
    const opts = parseVpsAsaArgs(process.argv.slice(2));
    if (opts.cmd === "help") {
      console.log(USAGE);
      await verify("help printed", () => true);
      return;
    }

    if (opts.cmd === "rcon") {
      const res = await step(`WAN RCON ${opts.host}:${opts.rconPort} -> ${opts.rconCommand}`, async () => {
        return await sendRconCommand({
          host: opts.host,
          port: opts.rconPort,
          password: opts.rconPassword,
          command: opts.rconCommand,
          timeoutMs: 8_000,
        });
      });
      await verify("RCON response received", () => true);
      if (opts.json) {
        console.log(
          JSON.stringify(
            {
              ok: true,
              host: `${opts.host}:${opts.rconPort}`,
              command: opts.rconCommand,
              ms: Number(res.ms.toFixed(1)),
              reply: res.reply,
            },
            null,
            2,
          ),
        );
      } else {
        console.log(`${res.reply} (${res.ms.toFixed(1)} ms)`);
      }
      return;
    }

    if (opts.cmd === "logs") {
      const cmd = buildLogCommand(opts);
      const res = await step(`fetch ${opts.logSource} logs (${opts.logLines} lines)`, async () => {
        return await exec(buildWatchRunSshArgv(opts, cmd, { stallSec: 60, timeoutSec: 120 }), {
          quiet: true,
        });
      });
      await verify("logs fetched", () => true);
      console.log(res.out);
      return;
    }

    if (opts.cmd === "restart") {
      const cmd = buildRestartCommand(opts.restartTarget);
      const res = await step(`restart ${opts.restartTarget} on ${opts.host}`, async () => {
        return await exec(buildWatchRunSshArgv(opts, cmd, { stallSec: 90, timeoutSec: 180 }));
      });
      await verify("service restarted cleanly", () => res.out.includes("active"));
      if (opts.json) {
        console.log(JSON.stringify({ ok: true, target: opts.restartTarget, output: res.out.trim() }, null, 2));
      }
      return;
    }

    if (opts.cmd === "modsync") {
      if (opts.modsyncAction === "restart") {
        const cmd = buildRestartCommand("modsync");
        await step(`restart ${ASA_MODSYNC_SERVICE}`, async () => {
          await exec(buildWatchRunSshArgv(opts, cmd, { stallSec: 60, timeoutSec: 120 }));
        });
      }
      const probe = await step(`probe http://${opts.host}:${opts.modsyncPort}/v1/manifest.json`, async () => {
        return await probeModsyncManifest(opts.host, opts.modsyncPort);
      });
      await verify("ark-modsync HTTP manifest responded 200 OK", () =>
        probe.ok ? true : `HTTP ${probe.status}: ${probe.error ?? "failed"}`,
      );
      if (opts.json || opts.modsyncAction === "manifest") {
        console.log(JSON.stringify(probe, null, 2));
      } else {
        const m = probe.manifest as { game?: string; generation?: number; mods?: unknown[] } | null;
        console.log(
          `ark-modsync OK (${probe.status}, ${probe.ms} ms): url=${probe.url} game=${m?.game ?? "?"} gen=${m?.generation ?? "?"} mods=${Array.isArray(m?.mods) ? m.mods.length : 0}`,
        );
      }
      return;
    }

    if (opts.cmd === "status") {
      const tmpDir = mkdtempSync(path.join(os.tmpdir(), "vps-asa-status-"));
      try {
        const localProbe = path.join(tmpDir, "probe.ts");
        writeFileSync(localProbe, buildRemoteStatusProbeScript(opts), "utf8");
        const remote = await step(`probe bare-metal ${opts.host} systemd + telemetry`, async () => {
          await exec(buildScpArgv(opts, [localProbe], "/tmp/vps-asa-status-probe.ts"), { quiet: true });
          const r = await exec(
            buildWatchRunSshArgv(opts, "/usr/local/bin/bun /tmp/vps-asa-status-probe.ts && rm -f /tmp/vps-asa-status-probe.ts", {
              stallSec: 60,
              timeoutSec: 120,
            }),
            { quiet: true },
          );
          return parseJsonTail(r.out);
        });

        const [wanRcon, wanModsync] = await step("probe WAN RCON + WAN ark-modsync from PC", async () => {
          const rconP = sendRconCommand({
            host: opts.host,
            port: opts.rconPort,
            password: opts.rconPassword,
            command: "ListPlayers",
            timeoutMs: 5_000,
          })
            .then((r) => ({ ok: true, reply: r.reply, ms: Number(r.ms.toFixed(1)), error: null as string | null }))
            .catch((e) => ({ ok: false, reply: "", ms: 0, error: e instanceof Error ? e.message : String(e) }));
          const modP = probeModsyncManifest(opts.host, opts.modsyncPort, 5_000);
          return await Promise.all([rconP, modP]);
        });

        const aseStates = (remote.aseStates as Record<string, string> | undefined) ?? {};
        const allAseActive = Object.values(aseStates).every((s) => s === "active");
        const summary = {
          host: opts.host,
          ports: {
            gameUdp: opts.gamePort,
            queryUdp: opts.queryPort,
            rconTcp: opts.rconPort,
            modsyncTcp: opts.modsyncPort,
          },
          remote,
          wanRcon,
          wanModsync,
          allAseMapsUntouchedActive: allAseActive,
        };

        await verify("status collected", () => true);
        if (opts.json) {
          console.log(JSON.stringify(summary, null, 2));
        } else {
          const srv = remote.asaServerService as { activeState?: string; subState?: string } | undefined;
          const ms = remote.asaModsyncService as { activeState?: string; subState?: string } | undefined;
          console.log(`=== ASA Wave 9 Bare-Metal (${opts.host}) ===`);
          console.log(
            `  asa-wave9-server: ${srv?.activeState ?? "?"} (${srv?.subState ?? "?"})  PID=${remote.asaPid ?? 0}  RSS=${remote.rssMb ?? 0} MB (${remote.rssGb ?? 0} GB)  CPU=${remote.cpuPct ?? 0}%  FPS=${remote.serverFps ?? "?"}  dinos=${remote.wildDinos ?? "?"}  gen=${remote.payloadGen ?? 0}`,
          );
          console.log(
            `  startup/save:     FullStartup=${remote.fullStartupSec ?? "?"}s  SaveWorld=${remote.lastSaveWorldMs ?? "?"}ms  SQLite=${remote.sqliteIntegrity ?? "?"}`,
          );
          if (remote.hibernationLoad) {
            console.log(`  hibernation:      ${remote.hibernationLoad}`);
          }
          console.log(
            `  WAN RCON:         ${wanRcon.ok ? `OK (${wanRcon.ms} ms): ${wanRcon.reply}` : `FAIL: ${wanRcon.error}`}`,
          );
          console.log(
            `  asa-modsync:      ${ms?.activeState ?? "?"}  WAN=${wanModsync.ok ? `${wanModsync.status} OK (${wanModsync.ms} ms)` : `FAIL (${wanModsync.error ?? wanModsync.status})`}`,
          );
          console.log(
            `  ASE 6 maps:       ${allAseActive ? "ALL 6 active (untouched)" : JSON.stringify(aseStates)}`,
          );
        }
      } finally {
        rmSync(tmpDir, { recursive: true, force: true });
      }
      return;
    }

    if (opts.cmd === "deploy") {
      if (!opts.rconPassword && !opts.dryRun) {
        throw new Failure(
          `No live admin password: set ASA_RCON_PASSWORD or write it to ${liveRconPasswordPath()} before deploying.`,
          2,
        );
      }
      const loaderDll = path.join(REPO_ROOT, "..", "client", "target", "release", "asa_loader.dll");
      const payloadDll = path.join(REPO_ROOT, "target", "release", "asa_payload.dll");
      if (!opts.dryRun && (!existsSync(loaderDll) || !existsSync(payloadDll))) {
        throw new Failure(
          `Missing release DLLs (${loaderDll} / ${payloadDll}). Build with \`cargo build --release --manifest-path ../client/Cargo.toml -p asa-loader\` and \`cargo build --release -p asa-payload\`.`,
          2,
        );
      }
      const hashes = {
        loaderSha256: existsSync(loaderDll) ? sha256FileLocal(loaderDll) : "<unbuilt>",
        payloadSha256: existsSync(payloadDll) ? sha256FileLocal(payloadDll) : "<unbuilt>",
      };

      if (opts.dryRun) {
        const plan = {
          dryRun: true,
          host: opts.host,
          sshTarget: `${opts.sshUser}@${opts.host}`,
          serviceUser: opts.serviceUser,
          asaHome: opts.asaHome,
          ports: {
            gameUdp: opts.gamePort,
            queryUdp: opts.queryPort,
            rconTcp: opts.rconPort,
            modsyncTcp: opts.modsyncPort,
          },
          ufwRules: VPS_ASA_UFW_RULES,
          dllHashes: hashes,
          touchesAseServices: false,
          serverUnitPreview: buildAsaServerUnit(opts).split("\n").slice(0, 12),
          modsyncUnitPreview: buildModsyncServiceUnit(opts).split("\n").slice(0, 12),
        };
        await verify("dry-run deploy plan valid and zero ASE collision", () => {
          const unit = buildAsaServerUnit(opts);
          if (unit.includes("ark-map@") || unit.includes("ark-panel")) {
            return "unit must never reference ASE services";
          }
          return true;
        });
        console.log(JSON.stringify(plan, null, 2));
        return;
      }

      const tmpDir = mkdtempSync(path.join(os.tmpdir(), "vps-asa-deploy-"));
      let modsyncTar: string | null = null;
      try {
        const provisionScriptPath = path.join(tmpDir, "vps-asa-provision.ts");
        writeFileSync(provisionScriptPath, buildRemoteBareMetalProvisionScript(opts, hashes), "utf8");

        const filesToUpload = [loaderDll, payloadDll, provisionScriptPath];
        if (!opts.skipModsync) {
          modsyncTar = await step("package Linux ark-modsync source tarball", async () => {
            return await createModsyncSourceTarball(REPO_ROOT);
          });
          filesToUpload.push(modsyncTar);
        }

        await step(`upload Wave 9 DLLs + provisioner to ${opts.host}:/tmp`, async () => {
          await exec(buildScpArgv(opts, filesToUpload, "/tmp/"));
        });

        const remoteRes = await step(`provision & start ASA Wave 9 + ark-modsync on ${opts.host}`, async () => {
          const r = await exec(
            buildWatchRunSshArgv(
              opts,
              "/usr/local/bin/bun /tmp/vps-asa-provision.ts && rm -f /tmp/vps-asa-provision.ts",
              { stallSec: 600, timeoutSec: 1800 },
            ),
          );
          return parseJsonTail(r.out);
        });

        const [wanRcon, wanModsync] = await step("verify direct WAN RCON + WAN ark-modsync from PC", async () => {
          const rconP = sendRconCommand({
            host: opts.host,
            port: opts.rconPort,
            password: opts.rconPassword,
            command: "ListPlayers",
            timeoutMs: 8_000,
          });
          const modP = opts.skipModsync
            ? Promise.resolve({ ok: true, status: 200, ms: 0, url: "", manifest: null })
            : probeModsyncManifest(opts.host, opts.modsyncPort, 8_000);
          return await Promise.all([rconP, modP]);
        });

        const aseStates = (remoteRes.aseStates as Record<string, string> | undefined) ?? {};
        await verify("bare-metal ASA Wave 9 + ark-modsync live on WAN and all 6 ASE maps untouched", () => {
          if (!remoteRes.ok) return "remote provisioner did not return ok=true";
          if (!wanRcon.reply) return "WAN RCON returned empty reply";
          if (!opts.skipModsync && !wanModsync.ok) {
            return `WAN ark-modsync failed: HTTP ${wanModsync.status}`;
          }
          for (const [u, st] of Object.entries(aseStates)) {
            if (st !== "active") return `ASE map ${u} is ${st} (expected active)`;
          }
          return true;
        });

        const finalReport = {
          ok: true,
          host: opts.host,
          ports: {
            gameUdp: opts.gamePort,
            queryUdp: opts.queryPort,
            rconTcp: opts.rconPort,
            modsyncTcp: opts.modsyncPort,
          },
          remote: remoteRes,
          wanRcon: { reply: wanRcon.reply, ms: Number(wanRcon.ms.toFixed(1)) },
          wanModsync,
        };
        if (opts.json) {
          console.log(JSON.stringify(finalReport, null, 2));
        } else {
          console.log(JSON.stringify(finalReport, null, 2));
        }
      } finally {
        rmSync(tmpDir, { recursive: true, force: true });
        if (modsyncTar) {
          rmSync(path.dirname(modsyncTar), { recursive: true, force: true });
        }
      }
    }
  });
}
