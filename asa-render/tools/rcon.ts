// rcon.ts — Instant (<200 ms), lock-free direct Source RCON client for ASA dedicated servers.
// Defaults to Jon's bare-metal ASA Wave 9 server (147.135.6.166:27120); never holds .runs/ locks.
// Usage: bun tools/rcon.ts [--host <IP[:port]>] [--port 27120] [--pass <pw>] [--timeout-ms 5000] [--json] <cmd...>

import { existsSync, readFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";

export const DEFAULT_SERVER_HOST = "147.135.6.166";
export const DEFAULT_GAME_PORT = 7877;
export const DEFAULT_QUERY_PORT = 27115;
export const DEFAULT_RCON_PORT = 27120;
export const DEFAULT_MODSYNC_PORT = 8790;
export const DEFAULT_MODSYNC_URL = `http://${DEFAULT_SERVER_HOST}:${DEFAULT_MODSYNC_PORT}`;
/** Where an operator keeps the live ASA admin/RCON password ("" when no home is known). It never goes in Git. */
export function liveRconPasswordPath(env: Record<string, string | undefined> = process.env): string {
  const home = env.USERPROFILE?.trim() || env.HOME?.trim();
  const dir = env.OPENARK_SECRETS_DIR?.trim() || (home ? path.join(home, ".openark", "secrets") : "");
  return dir ? path.join(dir, "asa-rcon-password") : "";
}

/** Live ASA admin/RCON password: `ASA_RCON_PASSWORD`, else the operator's secret file, else "". */
export function liveRconPassword(env: Record<string, string | undefined> = process.env): string {
  const fromEnv = env.ASA_RCON_PASSWORD?.trim();
  if (fromEnv) return fromEnv;
  const file = liveRconPasswordPath(env);
  if (!file) return "";
  try {
    return readFileSync(file, "utf8").trim();
  } catch {
    return "";
  }
}
export const DEFAULT_VM_NAME = "ark-asa-server";
export const DEFAULT_GCP_STATUS_PATH = path.join(os.homedir(), ".compute-fleet", "gcp-status.json");

export const RCON_TYPE_AUTH = 3;
export const RCON_TYPE_AUTH_RESPONSE = 2;
export const RCON_TYPE_EXECCOMMAND = 2;
export const RCON_TYPE_RESPONSE_VALUE = 0;

export interface RconPacket {
  id: number;
  type: number;
  body: string;
}

export interface PlayerEntry {
  index: number;
  name: string;
  playerId: string;
}

export interface RconCliOptions {
  host: string;
  port: number;
  password: string;
  timeoutMs: number;
  json: boolean;
  command: string;
  hostSource: string;
}

export interface GcpVmResolution {
  ip: string | null;
  vmName: string;
  status: string | null;
  source: string;
}

/** Read the running VM external IP from ~/.compute-fleet/gcp-status.json without shelling out to gcloud. */
export function resolveGcpServerIp(
  cachePath = process.env.ASA_GCP_STATUS_PATH ?? DEFAULT_GCP_STATUS_PATH,
  vmName = DEFAULT_VM_NAME,
): GcpVmResolution {
  if (!existsSync(cachePath)) {
    return { ip: null, vmName, status: null, source: `missing:${cachePath}` };
  }
  try {
    const raw = JSON.parse(readFileSync(cachePath, "utf8")) as {
      vms?: Array<{ name?: string; ip?: string | null; status?: string; running?: boolean }>;
    };
    const vms = Array.isArray(raw.vms) ? raw.vms : [];
    const exact = vms.find((v) => v.name === vmName && v.ip);
    if (exact && exact.ip) {
      return {
        ip: exact.ip.trim(),
        vmName,
        status: exact.status ?? (exact.running ? "RUNNING" : null),
        source: `gcp-cache:${cachePath}`,
      };
    }
    return { ip: null, vmName, status: null, source: `not-found:${vmName}` };
  } catch (err) {
    return {
      ip: null,
      vmName,
      status: null,
      source: `parse-error:${err instanceof Error ? err.message : String(err)}`,
    };
  }
}

export function parseHostPort(raw: string, defaultPort = DEFAULT_RCON_PORT): { host: string; port: number } {
  const trimmed = raw.trim();
  if (!trimmed) {
    throw new Error("RCON host cannot be empty");
  }
  const m = /^([^:\s]+)(?::(\d+))?$/.exec(trimmed);
  if (!m) {
    throw new Error(`Invalid RCON host '${raw}' (expected <IP_OR_HOST>[:port])`);
  }
  const host = m[1];
  const port = m[2] !== undefined ? Number(m[2]) : defaultPort;
  if (!Number.isInteger(port) || port < 1 || port > 65535) {
    throw new Error(`Invalid RCON port '${port}' in '${raw}'`);
  }
  return { host, port };
}

export function encodeRconPacket(id: number, type: number, body: string): Buffer {
  const bodyBuf = Buffer.from(body, "utf8");
  const pkt = Buffer.alloc(14 + bodyBuf.length);
  pkt.writeInt32LE(10 + bodyBuf.length, 0);
  pkt.writeInt32LE(id, 4);
  pkt.writeInt32LE(type, 8);
  bodyBuf.copy(pkt, 12);
  // trailing two NUL bytes are zero-initialized by Buffer.alloc
  return pkt;
}

export function decodeRconPackets(buf: Buffer): { packets: RconPacket[]; rest: Buffer } {
  const packets: RconPacket[] = [];
  let offset = 0;
  while (buf.length - offset >= 4) {
    const len = buf.readInt32LE(offset);
    if (len < 10 || len > 1024 * 1024) {
      throw new Error(`Invalid Source RCON packet length: ${len}`);
    }
    if (buf.length - offset < 4 + len) {
      break;
    }
    const id = buf.readInt32LE(offset + 4);
    const type = buf.readInt32LE(offset + 8);
    const body = buf.subarray(offset + 12, offset + 4 + len - 2).toString("utf8");
    packets.push({ id, type, body });
    offset += 4 + len;
  }
  return { packets, rest: offset === 0 ? buf : buf.subarray(offset) };
}

/** Parse ARK `ListPlayers` text output (`0. Jon, 0002f4b5802f4f83a856cba1ac06ed5f`). */
export function parseListPlayersOutput(raw: string): PlayerEntry[] {
  const players: PlayerEntry[] = [];
  for (const line of raw.split(/\r?\n/)) {
    const trimmed = line.trim();
    if (!trimmed || /^no players connected/i.test(trimmed)) continue;
    const m = /^(\d+)\.\s*(.+?),\s*([0-9a-fA-F]{16,64}|[0-9]{10,24})\s*$/.exec(trimmed);
    if (m) {
      players.push({
        index: Number(m[1]),
        name: m[2].trim(),
        playerId: m[3].trim(),
      });
    }
  }
  return players;
}

/** Direct TCP Source RCON round-trip via native Bun.connect (zero file locks, zero subprocesses). */
export function sendRconCommand(opts: {
  host: string;
  port: number;
  password: string;
  command: string;
  timeoutMs?: number;
}): Promise<{ reply: string; ms: number }> {
  if (!opts.password) {
    return Promise.reject(
      new Error(`no RCON password: set ASA_RCON_PASSWORD or write it to ${liveRconPasswordPath()}`),
    );
  }
  const t0 = performance.now();
  const timeoutMs = opts.timeoutMs ?? 5_000;
  return new Promise((resolve, reject) => {
    let buf: Buffer = Buffer.alloc(0);
    let authed = false;
    let settled = false;
    let activeSocket: { end: () => void } | null = null;

    const done = (err: Error | null, reply = "") => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      if (activeSocket) {
        try {
          activeSocket.end();
        } catch {}
        activeSocket = null;
      }
      if (err) reject(err);
      else resolve({ reply, ms: performance.now() - t0 });
    };

    const timer = setTimeout(() => {
      done(new Error(`RCON timeout after ${timeoutMs}ms (${opts.host}:${opts.port} -> ${opts.command})`));
    }, timeoutMs);

    Bun.connect({
      hostname: opts.host,
      port: opts.port,
      socket: {
        open(socket) {
          activeSocket = socket;
          socket.write(encodeRconPacket(1, RCON_TYPE_AUTH, opts.password));
        },
        data(socket, chunk) {
          const piece = Buffer.from(chunk);
          buf = buf.length === 0 ? piece : Buffer.concat([buf, piece]);
          try {
            const { packets, rest } = decodeRconPackets(buf);
            buf = rest;
            for (const pkt of packets) {
              if (!authed && pkt.type === RCON_TYPE_AUTH_RESPONSE) {
                if (pkt.id === -1) {
                  return done(new Error(`RCON authentication failed for ${opts.host}:${opts.port}`));
                }
                authed = true;
                socket.write(encodeRconPacket(2, RCON_TYPE_EXECCOMMAND, opts.command));
              } else if (authed && pkt.id === 2) {
                const cleaned = pkt.body.trim();
                if (cleaned === "Keep Alive") continue;
                return done(null, cleaned);
              }
            }
          } catch (err) {
            done(err instanceof Error ? err : new Error(String(err)));
          }
        },
        error(_socket, err) {
          done(err instanceof Error ? err : new Error(String(err)));
        },
        connectError(_socket, err) {
          done(err instanceof Error ? err : new Error(String(err)));
        },
        close() {
          if (!settled) {
            done(new Error(`RCON connection closed before response (${opts.host}:${opts.port})`));
          }
        },
      },
    }).catch((err) => {
      done(err instanceof Error ? err : new Error(String(err)));
    });
  });
}

export function parseRconArgs(
  argv: string[],
  deps?: { cachePath?: string; env?: Record<string, string | undefined> },
): RconCliOptions {
  const env = deps?.env ?? process.env;
  let hostRaw: string | null = null;
  let portOverride: number | null = null;
  let password = liveRconPassword(env);
  let timeoutMs = 5_000;
  let json = false;
  let vmName: string | null = null;
  const cmdParts: string[] = [];

  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    const next = () => {
      const v = argv[++i];
      if (v === undefined) throw new Error(`Missing value for ${a}`);
      return v;
    };
    if (a === "--host") {
      hostRaw = next();
    } else if (a === "--port") {
      portOverride = Number(next());
    } else if (a === "--pass" || a === "--password") {
      password = next();
    } else if (a === "--timeout-ms") {
      timeoutMs = Number(next());
    } else if (a === "--vm") {
      vmName = next();
    } else if (a === "--json") {
      json = true;
    } else if (a === "--help" || a === "-h") {
      throw new Error(
        "Usage: bun tools/rcon.ts [--host <IP[:port]>] [--port 27120] [--pass <pw>] [--timeout-ms 5000] [--json] <cmd...>",
      );
    } else {
      cmdParts.push(a);
    }
  }

  const command = cmdParts.join(" ").trim();
  if (!command) {
    throw new Error("Missing RCON command (e.g. `bun tools/rcon.ts ListPlayers`)");
  }
  if (!Number.isFinite(timeoutMs) || timeoutMs < 100) {
    throw new Error(`Invalid --timeout-ms '${timeoutMs}'`);
  }

  let host: string;
  let port = portOverride ?? DEFAULT_RCON_PORT;
  let hostSource: string;

  if (hostRaw) {
    const parsed = parseHostPort(hostRaw, port);
    host = parsed.host;
    port = portOverride ?? parsed.port;
    hostSource = "cli:--host";
  } else if (env.ASA_RCON_HOST?.trim()) {
    const parsed = parseHostPort(env.ASA_RCON_HOST, port);
    host = parsed.host;
    port = portOverride ?? parsed.port;
    hostSource = "env:ASA_RCON_HOST";
  } else if (vmName) {
    const res = resolveGcpServerIp(deps?.cachePath, vmName);
    if (!res.ip) {
      throw new Error(
        `Could not auto-resolve '${vmName}' IP from GCP cache (${res.source}); pass --host <IP:${DEFAULT_RCON_PORT}>`,
      );
    }
    host = res.ip;
    hostSource = res.source;
  } else {
    host = DEFAULT_SERVER_HOST;
    hostSource = "default:bare-metal";
  }

  return { host, port, password, timeoutMs, json, command, hostSource };
}

if (import.meta.main) {
  try {
    const opts = parseRconArgs(process.argv.slice(2));
    const res = await sendRconCommand({
      host: opts.host,
      port: opts.port,
      password: opts.password,
      command: opts.command,
      timeoutMs: opts.timeoutMs,
    });
    if (opts.json) {
      console.log(
        JSON.stringify({
          ok: true,
          host: `${opts.host}:${opts.port}`,
          hostSource: opts.hostSource,
          command: opts.command,
          ms: Number(res.ms.toFixed(1)),
          reply: res.reply,
        }),
      );
    } else {
      console.log(res.reply);
    }
  } catch (err) {
    const msg = err instanceof Error ? err.message : String(err);
    if (process.argv.includes("--json")) {
      console.log(JSON.stringify({ ok: false, error: msg }));
    } else {
      console.error(`ERROR: ${msg}`);
    }
    process.exit(1);
  }
}
