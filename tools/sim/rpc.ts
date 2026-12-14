// rpc.ts — Client for modharness `sim.sock` JSON-RPC 2.0 (local Unix socket or persistent SSH bridge)
// and `openark sim rpc|run <script.ts>` runner against a leased VPS testmap.
import { spawn, type ChildProcess } from "node:child_process";
import { existsSync } from "node:fs";
import net from "node:net";
import path from "node:path";
import { pathToFileURL } from "node:url";
import { SSH_HOST, SSH_OPTS, shQuote, sshCommandArgs, sshExec } from "../../ark-render/tools/lib/ssh.ts";

export type Vec3 = [number, number, number];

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
    const child: ChildProcess = spawn("ssh", [...SSH_OPTS, "-T", host, ...sshCommandArgs(remoteCmd)], {
      stdio: ["pipe", "pipe", "pipe"],
    });
    let settled = false;
    let outBuf = "";
    let errBuf = "";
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

export class SimClient {
  private readonly transport: SimTransport;
  private nextId = 1;
  private closed = false;
  private readonly pending = new Map<
    number,
    { method: string; resolve: (v: { result: unknown; ms: number }) => void; reject: (e: Error) => void; timer: ReturnType<typeof setTimeout> }
  >();

  constructor(transport: SimTransport) {
    this.transport = transport;
    transport.onLine((line) => this.handleLine(line));
    transport.onClose((err) => this.handleClose(err));
  }

  static async connect(opts: { testmap?: string; socket?: string; host?: string }): Promise<SimClient> {
    if (opts.socket) {
      if (process.platform !== "win32" && existsSync(opts.socket)) {
        return new SimClient(await createLocalUnixTransport(opts.socket));
      }
      if (opts.socket.startsWith("/srv/ark/") && process.platform === "win32") {
        return new SimClient(await createSshUnixTransport(opts.socket, opts.host));
      }
      return new SimClient(await createLocalUnixTransport(opts.socket));
    }
    if (!opts.testmap) {
      throw new SimRpcError("connect", "args", "pass --testmap <name> or --socket <path>");
    }
    const sockPath = testmapSocketPath(opts.testmap);
    if (process.platform !== "win32" && existsSync(sockPath)) {
      return new SimClient(await createLocalUnixTransport(sockPath));
    }
    return new SimClient(await createSshUnixTransport(sockPath, opts.host));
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

  private handleClose(err?: Error) {
    this.closed = true;
    for (const [, p] of this.pending) {
      clearTimeout(p.timer);
      p.reject(new SimRpcError(p.method, "transport_closed", err?.message ?? "sim.sock connection closed"));
    }
    this.pending.clear();
  }

  call<T = unknown>(method: string, params: Record<string, unknown> = {}, timeoutMs = 30_000): Promise<{ result: T; ms: number }> {
    if (this.closed) {
      return Promise.reject(new SimRpcError(method, "closed", "SimClient is closed"));
    }
    const id = this.nextId++;
    const payload = formatRpcRequest(id, method, params);
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        reject(new SimRpcError(method, "timeout", `timed out after ${timeoutMs} ms waiting for '${method}'`));
      }, timeoutMs);
      this.pending.set(id, {
        method,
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

  async spawn(
    cls: string,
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

  async findActors(filter?: { class?: string; name?: string; is_a?: string; limit?: number; include_pending_kill?: boolean }) {
    return (
      await this.call<{
        count: number;
        actors: Array<{ actor: string; ptr: string; name: string; class: string; location: Vec3 | null; yaw: number | null }>;
      }>("find_actors", filter ?? {})
    ).result;
  }

  async getProp<T = unknown>(target: string, propPath: string): Promise<T> {
    return (await this.call<{ target: string; path: string; value: T }>("get_prop", { target, path: propPath })).result.value;
  }

  async getProps<T extends Record<string, unknown> = Record<string, unknown>>(target: string, paths: string[]): Promise<T> {
    return (await this.call<{ target: string; values: T }>("get_props", { target, paths })).result.values;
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

  async giveItem(
    target: string,
    itemClass: string,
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

export interface SimScenarioStepLog {
  step: string;
  ok: boolean;
  ms: number;
  error?: string;
}

export interface SimScenarioResult {
  name: string;
  pass: boolean;
  metrics: Record<string, unknown>;
  notes?: string[];
}

export interface SimScenarioContext {
  client: SimClient;
  testmap: string | null;
  socketPath: string;
  contentDir: string | null;
  args: string[];
  step: <T>(name: string, fn: () => Promise<T>) => Promise<T>;
  steps: SimScenarioStepLog[];
  cleanup: (fn: () => Promise<void>) => void;
}

export type ScenarioFn = (ctx: SimScenarioContext) => Promise<SimScenarioResult>;

/** Resolves a scenario argument (builtin short name like `collision`, or any `.ts` file path). */
export function resolveScenarioPath(scriptArg: string, baseDir: string = import.meta.dir): string {
  const builtin = path.join(baseDir, "scenarios", scriptArg.endsWith(".ts") ? scriptArg : `${scriptArg}.ts`);
  if (existsSync(builtin)) return builtin;
  const direct = path.resolve(scriptArg);
  if (existsSync(direct)) return direct;
  const fromRepo = path.resolve(baseDir, "..", "..", scriptArg);
  if (existsSync(fromRepo)) return fromRepo;
  throw new SimRpcError("run", "resolve_script", `scenario script not found: '${scriptArg}' (tried ${builtin}, ${direct}, ${fromRepo})`);
}

function getFlag(args: string[], name: string): string | undefined {
  for (let i = 0; i < args.length; i++) {
    const a = args[i]!;
    if (a === name && i + 1 < args.length) return args[i + 1];
    if (a.startsWith(`${name}=`)) return a.slice(name.length + 1);
  }
  return undefined;
}

/** Ensures a remote testmap's `sim.sock` exists (using inotify wait up to `timeoutS` seconds, zero polling). */
export function waitForRemoteSimSock(testmap: string, timeoutS = 30): void {
  const sockPath = testmapSocketPath(testmap);
  const stateDir = path.posix.dirname(sockPath);
  const py = `
import ctypes, os, select, sys, time
sock = ${JSON.stringify(sockPath)}
d = ${JSON.stringify(stateDir)}
deadline = time.time() + ${Math.max(1, timeoutS)}
if os.path.exists(sock):
    sys.exit(0)
libc = ctypes.CDLL("libc.so.6", use_errno=True)
ifd = libc.inotify_init1(0x800 | 0x80000)
libc.inotify_add_watch(ifd, d.encode(), 0x100 | 0x80 | 0x08)
try:
    while time.time() < deadline:
        if os.path.exists(sock):
            sys.exit(0)
        rem = max(0.05, min(0.5, deadline - time.time()))
        r, _, _ = select.select([ifd], [], [], rem)
        if r:
            try: os.read(ifd, 4096)
            except OSError: pass
finally:
    os.close(ifd)
sys.stderr.write(f"timed out waiting for {sock}\\n")
sys.exit(1)
`.trim();
  const r = sshExec(`python3 -c ${shQuote(py)}`, { capture: true });
  if ((r.status ?? 1) !== 0) {
    throw new SimRpcError("connect", "wait_sim_sock", String(r.stderr || r.stdout || "sim.sock not ready").trim());
  }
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

/** CLI handler for `openark sim run <script.ts> (--testmap <name> | --socket <path>) [--content <dir>] [--json] [-- ...]`. */
export async function cmdSimRun(args: string[]): Promise<number> {
  const dashIdx = args.indexOf("--");
  const ownArgs = dashIdx >= 0 ? args.slice(0, dashIdx) : args;
  // `openark sim run x -- --flag v` arrives here without its `--` (openark takes the first one),
  // so with no `--` the scenario sees every flag; it looks its own up by name.
  const scenarioArgs = dashIdx >= 0 ? args.slice(dashIdx + 1) : ownArgs;

  const testmap = getFlag(ownArgs, "--testmap") ?? null;
  const socket = getFlag(ownArgs, "--socket") ?? null;
  const contentDir = getFlag(ownArgs, "--content") ?? null;
  const asJson = ownArgs.includes("--json");
  let scriptArg: string | undefined;
  for (let i = 0; i < ownArgs.length; i++) {
    const a = ownArgs[i]!;
    if (a === "--testmap" || a === "--socket" || a === "--content" || a === "--owner" || a === "--ttl" || a === "--map") {
      i++;
      continue;
    }
    if (!a.startsWith("-")) {
      scriptArg = a;
      break;
    }
  }
  if (!scriptArg) {
    console.error("usage: openark sim run <script.ts|collision|ammo|taming> (--testmap <name> | --socket <path>) [--json]");
    return 2;
  }

  const scriptPath = resolveScenarioPath(scriptArg);
  const mod = (await import(pathToFileURL(scriptPath).href)) as { default?: ScenarioFn; run?: ScenarioFn };
  const fn = mod.run ?? mod.default;
  if (typeof fn !== "function") {
    throw new SimRpcError("run", "load_script", `${scriptPath} must export 'run(ctx)' or default function`);
  }

  const socketPath = socket ?? (testmap ? testmapSocketPath(testmap) : "");
  if (!socketPath) {
    throw new SimRpcError("run", "args", "pass --testmap <name> or --socket <path>");
  }
  if (testmap && !socket && process.platform === "win32") {
    waitForRemoteSimSock(testmap, 20);
  }

  const client = await SimClient.connect({ testmap: testmap ?? undefined, socket: socket ?? undefined });
  const steps: SimScenarioStepLog[] = [];
  const cleanups: Array<() => Promise<void>> = [];
  const t0 = performance.now();

  const ctx: SimScenarioContext = {
    client,
    testmap,
    socketPath,
    contentDir,
    args: scenarioArgs,
    steps,
    cleanup(cb) {
      cleanups.push(cb);
    },
    async step<T>(name: string, body: () => Promise<T>): Promise<T> {
      const st0 = performance.now();
      try {
        const res = await body();
        steps.push({ step: name, ok: true, ms: Math.round((performance.now() - st0) * 10) / 10 });
        return res;
      } catch (err) {
        const msg = err instanceof Error ? err.message : String(err);
        steps.push({ step: name, ok: false, ms: Math.round((performance.now() - st0) * 10) / 10, error: msg });
        if (err instanceof SimRpcError) {
          throw new SimRpcError(err.method, `${name} -> ${err.step}`, err.message, err.code);
        }
        throw new SimRpcError("scenario", name, msg);
      }
    },
  };

  let result: SimScenarioResult | null = null;
  let failure: string | null = null;
  try {
    result = await fn(ctx);
  } catch (err) {
    failure = err instanceof Error ? err.message : String(err);
  } finally {
    for (const cb of cleanups.reverse()) {
      try {
        await cb();
      } catch (e) {
        console.error(`[sim cleanup warning] ${(e as Error).message}`);
      }
    }
    client.close();
  }

  const totalMs = Math.round((performance.now() - t0) * 10) / 10;
  const pass = Boolean(result?.pass) && failure === null;
  const payload = {
    script: path.basename(scriptPath),
    testmap,
    pass,
    totalMs,
    ...(result ? { name: result.name, metrics: result.metrics, notes: result.notes ?? [] } : {}),
    ...(failure ? { error: failure } : {}),
    steps,
  };

  if (asJson) {
    console.log(JSON.stringify(payload, null, 2));
  } else {
    const label = result?.name ?? path.basename(scriptPath);
    console.log(`[sim run] ${label}: ${pass ? "PASS" : "FAIL"} (${totalMs} ms, ${steps.length} steps)`);
    if (result?.metrics) {
      for (const [k, v] of Object.entries(result.metrics)) {
        console.log(`  ${k}: ${typeof v === "object" ? JSON.stringify(v) : String(v)}`);
      }
    }
    for (const n of result?.notes ?? []) console.log(`  note: ${n}`);
    if (failure) console.error(`  FAILED: ${failure}`);
  }
  return pass ? 0 : 1;
}
