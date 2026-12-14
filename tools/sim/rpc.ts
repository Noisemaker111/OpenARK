// rpc.ts — Client for modharness `sim.sock` JSON-RPC 2.0 (local Unix socket or persistent SSH bridge)
// and `openark sim rpc <method>`; the scenario runner is runner.ts.
import { spawn, type ChildProcess } from "node:child_process";
import { existsSync } from "node:fs";
import net from "node:net";
import { SSH_HOST, SSH_OPTS, shQuote } from "../../ark-render/tools/lib/ssh.ts";

export type Vec3 = [number, number, number];

// Scenario types live in runner.ts; scenarios that import them from here keep working.
export type { ScenarioFn, SimScenarioContext, SimScenarioResult, SimScenarioStepLog } from "./runner.ts";

export interface ObjRef {
  ptr: string;
  name: string;
  class: string;
}

export interface RpcErrorBody {
  code: number;
  message: string;
  data?: { method?: string; step?: string };
}

export interface RpcResponse<T = unknown> {
  jsonrpc: "2.0";
  id: number | string | null;
  result?: T;
  error?: RpcErrorBody;
  ms?: number;
}

export class SimRpcError extends Error {
  readonly method: string;
  readonly step: string;
  readonly code: number;

  constructor(method: string, step: string, message: string, code = -32000) {
    super(`[${method}:${step}] ${message}`);
    this.name = "SimRpcError";
    this.method = method;
    this.step = step;
    this.code = code;
  }
}

export interface SimTransport {
  sendLine(line: string): void;
  onLine(cb: (line: string) => void): void;
  onClose(cb: (err?: Error) => void): void;
  close(): void;
}

/** Formats a newline-delimited JSON-RPC 2.0 request. */
export function formatRpcRequest(id: number | string, method: string, params: Record<string, unknown> = {}): string {
  return JSON.stringify({ jsonrpc: "2.0", id, method, params });
}

/** Parses one JSON-RPC 2.0 response line. */
export function parseRpcResponse<T = unknown>(line: string): RpcResponse<T> {
  let obj: unknown;
  try {
    obj = JSON.parse(line);
  } catch (e) {
    throw new SimRpcError("<parse>", "json", `malformed JSON-RPC reply: ${(e as Error).message} (${line.slice(0, 120)})`, -32700);
  }
  if (!obj || typeof obj !== "object") {
    throw new SimRpcError("<parse>", "envelope", `expected JSON object reply, got ${typeof obj}`, -32700);
  }
  return obj as RpcResponse<T>;
}

/** Resolves `/srv/ark/testmaps/<name>/state/sim.sock` for a testmap name (or returns an explicit path). */
export function testmapSocketPath(testmapOrPath: string): string {
  if (testmapOrPath.includes("/") || testmapOrPath.endsWith(".sock")) return testmapOrPath;
  return `/srv/ark/testmaps/${testmapOrPath}/state/sim.sock`;
}

/** Direct local Unix domain socket transport (Linux / local mock server tests). */
export function createLocalUnixTransport(socketPath: string): Promise<SimTransport> {
  return new Promise((resolve, reject) => {
    const sock = net.createConnection(socketPath);
    let settled = false;
    let buf = "";
    const lineCbs: Array<(line: string) => void> = [];
    const closeCbs: Array<(err?: Error) => void> = [];

    sock.once("connect", () => {
      settled = true;
      resolve({
        sendLine(line: string) {
          sock.write(`${line}\n`);
        },
        onLine(cb) {
          lineCbs.push(cb);
        },
        onClose(cb) {
          closeCbs.push(cb);
        },
        close() {
          sock.end();
          sock.destroy();
        },
      });
    });

    sock.on("data", (chunk: Buffer) => {
      buf += chunk.toString("utf8");
      let nl = buf.indexOf("\n");
      while (nl >= 0) {
        const line = buf.slice(0, nl).trim();
        buf = buf.slice(nl + 1);
        if (line) for (const cb of lineCbs) cb(line);
        nl = buf.indexOf("\n");
      }
    });

    sock.on("error", (err) => {
      if (!settled) {
        settled = true;
        reject(new SimRpcError("connect", "unix_socket", `failed to connect to ${socketPath}: ${err.message}`));
      } else {
        for (const cb of closeCbs) cb(err);
      }
    });

    sock.on("close", () => {
      if (settled) for (const cb of closeCbs) cb();
    });
  });
}

// Persistent bidirectional stdio <-> AF_UNIX bridge run over one SSH process on the VPS.
const REMOTE_UNIX_BRIDGE_PY = `
import os, select, socket, sys
sock_path = sys.argv[1]
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
try:
    s.connect(sock_path)
except Exception as e:
    sys.stderr.write(f"sim.sock connect failed ({sock_path}): {e}\\n")
    sys.stderr.flush()
    sys.exit(2)
sys.stderr.write("SIM_SOCK_READY\\n")
sys.stderr.flush()
in_fd = sys.stdin.fileno()
out_fd = sys.stdout.fileno()
s_fd = s.fileno()
try:
    while True:
        r, _, _ = select.select([in_fd, s_fd], [], [])
        if in_fd in r:
            data = os.read(in_fd, 65536)
            if not data:
                break
            s.sendall(data)
        if s_fd in r:
            data = s.recv(65536)
            if not data:
                break
            view = memoryview(data)
            written = 0
            while written < len(data):
                written += os.write(out_fd, view[written:])
finally:
    s.close()
`.trim();

/** Persistent SSH-to-Unix-socket bridge for driving a VPS testmap's `sim.sock` from Windows or Linux. */
export function createSshUnixTransport(remoteSocketPath: string, host: string = SSH_HOST): Promise<SimTransport> {
  return new Promise((resolve, reject) => {
    const remoteCmd = `python3 -u -c ${shQuote(REMOTE_UNIX_BRIDGE_PY)} ${shQuote(remoteSocketPath)}`;
    const child: ChildProcess = spawn("ssh", [...SSH_OPTS, "-T", host, remoteCmd], {
      stdio: ["pipe", "pipe", "pipe"],
    });
    let settled = false;
    let outBuf = "";
    let errBuf = "";
    // A write to a dropped ssh fails with EPIPE; its exit (below) is what reports the drop.
    child.stdin?.on("error", () => {});
    const lineCbs: Array<(line: string) => void> = [];
    const closeCbs: Array<(err?: Error) => void> = [];

    const timer = setTimeout(() => {
      if (!settled) {
        settled = true;
        child.kill();
        reject(new SimRpcError("connect", "ssh_timeout", `timed out opening SSH bridge to ${host}:${remoteSocketPath}`));
      }
    }, 15_000);

    child.stderr?.on("data", (chunk: Buffer) => {
      errBuf += chunk.toString("utf8");
      if (!settled && errBuf.includes("SIM_SOCK_READY")) {
        settled = true;
        clearTimeout(timer);
        resolve({
          sendLine(line: string) {
            child.stdin?.write(`${line}\n`);
          },
          onLine(cb) {
            lineCbs.push(cb);
          },
          onClose(cb) {
            closeCbs.push(cb);
          },
          close() {
            try {
              child.stdin?.end();
            } catch {}
            child.kill();
          },
        });
      }
    });

    child.stdout?.on("data", (chunk: Buffer) => {
      outBuf += chunk.toString("utf8");
      let nl = outBuf.indexOf("\n");
      while (nl >= 0) {
        const line = outBuf.slice(0, nl).trim();
        outBuf = outBuf.slice(nl + 1);
        if (line) for (const cb of lineCbs) cb(line);
        nl = outBuf.indexOf("\n");
      }
    });

    child.on("error", (err) => {
      clearTimeout(timer);
      if (!settled) {
        settled = true;
        reject(new SimRpcError("connect", "ssh_spawn", `ssh spawn failed: ${err.message}`));
      } else {
        for (const cb of closeCbs) cb(err);
      }
    });

    child.on("exit", (code) => {
      clearTimeout(timer);
      const detail = errBuf.replace("SIM_SOCK_READY", "").trim() || `exit code ${code}`;
      if (!settled) {
        settled = true;
        reject(new SimRpcError("connect", "ssh_bridge", `failed to connect to ${remoteSocketPath}: ${detail}`));
      } else {
        for (const cb of closeCbs) cb(code === 0 || code === null ? undefined : new Error(detail));
      }
    });
  });
}

/** Methods safe to send again after the transport dropped mid-call: reads, absolute writes, and
 *  `step_ticks` (a wait on the running server, not a driver). The rest may already have run. */
export const RETRYABLE_METHODS: ReadonlySet<string> = new Set([
  "ping", "info", "load_class", "describe", "find_actors", "get_prop", "get_props", "list_props", "list_funcs",
  "bone_world", "census", "step_ticks", "set_prop", "move_actor", "teleport",
]);

/** Waits between reconnect attempts after the ssh bridge drops (exit 255 killed two 30-min craft runs, Dec 14). */
export const RECONNECT_DELAYS_MS: readonly number[] = [250, 1000, 2000, 4000, 8000];

/** A `TArray` longer than one reply carries comes back marked; nothing may read it as the whole list. */
export interface TruncatedArray {
  $truncated: true;
  length: number;
  items: unknown[];
}

export function isTruncated(v: unknown): v is TruncatedArray {
  return typeof v === "object" && v !== null && (v as { $truncated?: unknown }).$truncated === true;
}

/** Throws when a read reply holds a truncated array anywhere inside it. */
export function assertWhole(method: string, propPath: string, value: unknown): void {
  const walk = (v: unknown, at: string) => {
    if (isTruncated(v)) {
      throw new SimRpcError(
        method,
        "truncated",
        `${at} has ${v.length} elements and one reply carries ${v.items.length}: read '${at}.length' and index '${at}[i]' instead`,
      );
    }
    if (Array.isArray(v)) v.forEach((x, i) => walk(x, `${at}[${i}]`));
    else if (v && typeof v === "object") for (const [k, x] of Object.entries(v)) if (k !== "$type") walk(x, `${at}.${k}`);
  };
  walk(value, propPath);
}

type Pending = {
  method: string;
  payload: string;
  resolve: (v: { result: unknown; ms: number }) => void;
  reject: (e: Error) => void;
  timer: ReturnType<typeof setTimeout>;
};

export class SimClient {
  private transport: SimTransport;
  private readonly reconnectFn: (() => Promise<SimTransport>) | null;
  private readonly delays: readonly number[];
  private generation = 0;
  private nextId = 1;
  private closed = false;
  private reconnecting: Promise<void> | null = null;
  /** Times the transport dropped and came back; `sim run` reports it. */
  reconnects = 0;
  /** The server process behind the socket (from the first ping). A reconnect that finds another one
   *  (a handover reuses the path) sends nothing again: pointers from the old process are void there. */
  serverPid: number | null = null;
  private readonly pending = new Map<number, Pending>();

  constructor(transport: SimTransport, opts: { reconnect?: () => Promise<SimTransport>; delaysMs?: readonly number[] } = {}) {
    this.transport = transport;
    this.reconnectFn = opts.reconnect ?? null;
    this.delays = opts.delaysMs ?? RECONNECT_DELAYS_MS;
    this.attach(transport);
  }

  private attach(transport: SimTransport) {
    const gen = ++this.generation;
    transport.onLine((line) => {
      if (gen === this.generation) this.handleLine(line);
    });
    transport.onClose((err) => {
      if (gen === this.generation) this.handleClose(err);
    });
  }

  static async connect(opts: { testmap?: string; socket?: string; host?: string }): Promise<SimClient> {
    const open = (): Promise<SimTransport> => {
      if (opts.socket) {
        if (process.platform !== "win32" && existsSync(opts.socket)) return createLocalUnixTransport(opts.socket);
        if (opts.socket.startsWith("/srv/ark/") && process.platform === "win32") return createSshUnixTransport(opts.socket, opts.host);
        return createLocalUnixTransport(opts.socket);
      }
      if (!opts.testmap) throw new SimRpcError("connect", "args", "pass --testmap <name> or --socket <path>");
      const sockPath = testmapSocketPath(opts.testmap);
      if (process.platform !== "win32" && existsSync(sockPath)) return createLocalUnixTransport(sockPath);
      return createSshUnixTransport(sockPath, opts.host);
    };
    const client = new SimClient(await open(), { reconnect: open });
    client.serverPid = (await client.call<{ pid: number }>("ping", {}, 15_000)).result.pid ?? null;
    return client;
  }

  private handleLine(line: string) {
    let resp: RpcResponse;
    try {
      resp = parseRpcResponse(line);
    } catch (e) {
      for (const [, p] of this.pending) {
        clearTimeout(p.timer);
        p.reject(e as Error);
      }
      this.pending.clear();
      return;
    }
    const id = typeof resp.id === "number" ? resp.id : Number(resp.id);
    const entry = this.pending.get(id);
    if (!entry) return;
    this.pending.delete(id);
    clearTimeout(entry.timer);
    if (resp.error) {
      const step = resp.error.data?.step ?? "rpc";
      entry.reject(new SimRpcError(entry.method, step, resp.error.message, resp.error.code));
    } else {
      entry.resolve({ result: resp.result, ms: resp.ms ?? 0 });
    }
  }

  private rejectAll(step: string, message: string) {
    for (const [, p] of this.pending) {
      clearTimeout(p.timer);
      p.reject(new SimRpcError(p.method, step, message));
    }
    this.pending.clear();
  }

  private handleClose(err?: Error) {
    const why = err?.message ?? "sim.sock connection closed";
    if (this.closed || !this.reconnectFn) {
      this.closed = true;
      this.rejectAll("transport_closed", why);
      return;
    }
    // Calls that may already have run are not sent twice; reads and waits are, once reconnected.
    for (const [id, p] of this.pending) {
      if (RETRYABLE_METHODS.has(p.method)) continue;
      this.pending.delete(id);
      clearTimeout(p.timer);
      p.reject(new SimRpcError(p.method, "transport_closed", `${why}; '${p.method}' was in flight and may have run, so it was not sent again`));
    }
    this.reconnecting ??= this.reconnect(why).finally(() => {
      this.reconnecting = null;
    });
  }

  private async reconnect(why: string): Promise<void> {
    const t0 = performance.now();
    let last = why;
    for (const delay of this.delays) {
      await new Promise((r) => setTimeout(r, delay));
      if (this.closed) return;
      try {
        const t = await this.reconnectFn!();
        if (this.closed) {
          t.close();
          return;
        }
        const resend = [...this.pending.values()];
        this.transport = t;
        this.attach(t);
        if (this.serverPid !== null) {
          const pid = (await this.send<{ pid: number }>("ping", {}, 10_000)).result.pid;
          if (pid !== this.serverPid) {
            this.closed = true;
            t.close();
            this.rejectAll("server_changed", `${why}; sim.sock now belongs to pid ${pid}, not ${this.serverPid} (a handover?): open a new client`);
            return;
          }
        }
        this.reconnects++;
        for (const p of resend) t.sendLine(p.payload);
        process.stderr.write(
          `[sim] transport dropped (${why}); reconnected in ${Math.round(performance.now() - t0)} ms, sent ${resend.length} read(s) again\n`,
        );
        return;
      } catch (e) {
        last = (e as Error).message;
      }
    }
    this.closed = true;
    this.rejectAll("transport_closed", `${why}; ${this.delays.length} reconnects failed (last: ${last})`);
  }

  async call<T = unknown>(method: string, params: Record<string, unknown> = {}, timeoutMs = 30_000): Promise<{ result: T; ms: number }> {
    if (this.reconnecting) await this.reconnecting;
    if (this.closed) {
      throw new SimRpcError(method, "closed", "SimClient is closed");
    }
    return this.send<T>(method, params, timeoutMs);
  }

  private send<T>(method: string, params: Record<string, unknown>, timeoutMs: number): Promise<{ result: T; ms: number }> {
    const id = this.nextId++;
    const payload = formatRpcRequest(id, method, params);
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        reject(new SimRpcError(method, "timeout", `timed out after ${timeoutMs} ms waiting for '${method}'`));
      }, timeoutMs);
      this.pending.set(id, {
        method,
        payload,
        resolve: resolve as (v: { result: unknown; ms: number }) => void,
        reject,
        timer,
      });
      try {
        this.transport.sendLine(payload);
      } catch (e) {
        this.pending.delete(id);
        clearTimeout(timer);
        reject(new SimRpcError(method, "send", (e as Error).message));
      }
    });
  }

  async ping() {
    return (
      await this.call<{
        pid: number;
        world: string;
        world_name: string;
        game_mode: string;
        game_mode_class: string;
        tick: number;
        gframe: number;
        world_time_s: number;
        active_mods: number[];
        livemods_chain: string | null;
        livemods_chain_error: string | null;
        methods: string[];
      }>("ping")
    ).result;
  }

  async loadClass(classPath: string) {
    return (await this.call<{ ptr: string; name: string; class: string; cdo: string | null; cdo_name: string | null }>("load_class", { path: classPath })).result;
  }

  /** `cls`: an asset path, or `load_class`'s result / its `0x..` ptr. */
  async spawn(
    cls: string | { ptr: string },
    opts?: { location?: Vec3; rotation?: Vec3; owner?: string; instigator?: string; no_fail?: boolean },
  ) {
    return (
      await this.call<{ actor: string; ptr: string; name: string; class: string; location: Vec3; yaw: number }>("spawn", {
        class: cls,
        ...opts,
      })
    ).result;
  }

  async destroy(actor: string) {
    return (await this.call<{ actor: string; name: string; destroyed: boolean }>("destroy", { actor })).result;
  }

  /** Name, class, location of a live object (`0x..` ptr, actor name, or keyword). */
  async describe(target: string) {
    return (
      await this.call<{ actor: string; ptr: string; name: string; class: string; valid: boolean; location: Vec3 | null; yaw: number | null }>("describe", { target })
    ).result;
  }

  async findActors(filter?: { class?: string; name?: string; is_a?: string; limit?: number; include_pending_kill?: boolean }) {
    return (
      await this.call<{
        count: number;
        actors: Array<{ actor: string; ptr: string; name: string; class: string; location: Vec3 | null; yaw: number | null }>;
      }>("find_actors", filter ?? {})
    ).result;
  }

  async getProp<T = unknown>(target: string, propPath: string): Promise<T> {
    const value = (await this.call<{ target: string; path: string; value: T }>("get_prop", { target, path: propPath })).result.value;
    assertWhole("get_prop", propPath, value);
    return value;
  }

  async getProps<T extends Record<string, unknown> = Record<string, unknown>>(target: string, paths: string[]): Promise<T> {
    const values = (await this.call<{ target: string; values: T }>("get_props", { target, paths })).result.values;
    for (const [p, v] of Object.entries(values)) assertWhole("get_props", p, v);
    return values;
  }

  async setProp(target: string, propPath: string, value: unknown) {
    return (await this.call<{ target: string; path: string; value: unknown }>("set_prop", { target, path: propPath, value })).result;
  }

  async listProps(target: string, filter?: string) {
    return (
      await this.call<{
        target: string;
        count: number;
        props: Array<{ name: string; type: string; detail: string; offset: number; array_dim: number; elem_size: number }>;
      }>("list_props", filter ? { target, filter } : { target })
    ).result;
  }

  async listFuncs(target: string, filter?: string) {
    return (
      await this.call<{
        target: string;
        count: number;
        funcs: Array<{
          name: string;
          owner: string;
          parms_size: number;
          flags: string;
          params: Array<{ name: string; type: string; detail: string; offset: number; out: boolean; return: boolean }>;
        }>;
      }>("list_funcs", filter ? { target, filter } : { target })
    ).result;
  }

  async callUFunc<T = unknown>(target: string, fn: string, args?: Record<string, unknown> | unknown[]) {
    return (
      await this.call<{ target: string; function: string; return: T; out: Record<string, unknown> }>("call_ufunc", {
        target,
        function: fn,
        ...(args !== undefined ? { args } : {}),
      })
    ).result;
  }

  /** Refuses (`give_item.blueprint`) a blueprint ARK would hand out as a plain item. */
  async giveItem(
    target: string,
    itemClass: string | { ptr: string },
    opts?: { quantity?: number; equip?: boolean; quality?: number; blueprint?: boolean },
  ) {
    return (
      await this.call<{
        item: string;
        ptr: string;
        inventory: string;
        name: string;
        class: string;
        item_id: [number, number];
        quantity: number;
        equip_requested: boolean;
      }>("give_item", { target, item_class: itemClass, ...opts })
    ).result;
  }

  async moveActor(actor: string, location: Vec3, opts?: { rotation?: Vec3; sweep?: boolean; no_check?: boolean }) {
    return (
      await this.call<{
        actor: string;
        moved: boolean;
        sweep: boolean;
        before: Vec3 | null;
        requested: Vec3;
        after: Vec3 | null;
        yaw: number | null;
      }>("move_actor", { actor, location, ...opts })
    ).result;
  }

  async teleport(actor: string, location: Vec3, rotation?: Vec3) {
    return this.moveActor(actor, location, { rotation, sweep: false, no_check: true });
  }

  async boneWorld(actor: string, bone: string): Promise<Vec3> {
    return (await this.call<{ actor: string; bone: string; location: Vec3 }>("bone_world", { actor, bone })).result.location;
  }

  async bonesWorld(actor: string, bones: string[]): Promise<Record<string, Vec3 | null>> {
    return (await this.call<{ actor: string; bones: Record<string, Vec3 | null> }>("bone_world", { actor, bones })).result.bones;
  }

  async stepTicks(opts: { ticks?: number; seconds?: number }, timeoutMs = 120_000) {
    return (
      await this.call<{
        ticks_elapsed: number;
        start_tick: number;
        end_tick: number;
        start_world_time_s: number;
        end_world_time_s: number;
        elapsed_world_s: number;
        elapsed_wall_ms: number;
      }>("step_ticks", opts, timeoutMs)
    ).result;
  }

  async census(filter?: string) {
    return (
      await this.call<{
        wild: number;
        tamed: number;
        structures: number;
        actors: number;
        dinos: Record<string, { wild: number; tamed: number }>;
      }>("census", filter ? { filter } : {})
    ).result;
  }

  async exec(cmd: string): Promise<string> {
    return (await this.call<{ cmd: string; output: string }>("exec", { cmd })).result.output;
  }

  close() {
    if (!this.closed) {
      this.closed = true;
      this.transport.close();
    }
  }
}

function getFlag(args: string[], name: string): string | undefined {
  for (let i = 0; i < args.length; i++) {
    const a = args[i]!;
    if (a === name && i + 1 < args.length) return args[i + 1];
    if (a.startsWith(`${name}=`)) return a.slice(name.length + 1);
  }
  return undefined;
}

/** CLI handler for `openark sim rpc --testmap <name> | --socket <path> <method> [json-params]`. */
export async function cmdSimRpc(args: string[]): Promise<number> {
  const testmap = getFlag(args, "--testmap");
  const socket = getFlag(args, "--socket");
  const positional: string[] = [];
  for (let i = 0; i < args.length; i++) {
    const a = args[i]!;
    if (a === "--testmap" || a === "--socket" || a === "--timeout") {
      i++;
      continue;
    }
    if (a.startsWith("--")) continue;
    positional.push(a);
  }
  const [method, rawParams] = positional;
  if (!method) {
    console.error("usage: openark sim rpc (--testmap <name> | --socket <path>) <method> ['{\"key\":\"val\"}']");
    return 2;
  }
  let params: Record<string, unknown> = {};
  if (rawParams) {
    try {
      params = JSON.parse(rawParams) as Record<string, unknown>;
    } catch (e) {
      throw new SimRpcError(method, "parse_params", `invalid JSON params: ${(e as Error).message}`);
    }
  }
  const timeoutMs = Number(getFlag(args, "--timeout") ?? "30000");
  const client = await SimClient.connect({ testmap, socket });
  try {
    const { result, ms } = await client.call(method, params, timeoutMs);
    console.log(JSON.stringify({ ok: true, method, ms, result }, null, 2));
    return 0;
  } finally {
    client.close();
  }
}
