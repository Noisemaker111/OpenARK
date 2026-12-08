#!/usr/bin/env bun
// Run saved scripts, one-call Linux crate tests (vps.ts test), fast incremental VPS builds, HEAD-only deploys, one-command ship (deploy, stage, promote all, client publish), and isolated testmaps without PowerShell/SSH quoting bugs.
/**
 * Zero-quoting VPS workflow tool for ark-render.
 *
 *   bun tools/vps.ts exec <script-file> [args...]        run a saved shell script on the VPS with safe args
 *   bun tools/vps.ts cmd <prog> [args...]                run one command on the VPS with every arg safely escaped (cargo on PATH)
 *   bun tools/vps.ts test [arkfix livemods panel ...]    sync + cargo test every Linux crate in ONE call; one summary line per crate
 *   bun tools/vps.ts build [target] [--fast|--release]   incremental sync + build on the VPS in ONE SSH session
 *       targets: livemods (default), arkfix, offpc, panel, modharness, all,
 *                dll (the client's d3d11.dll, cross-built for Windows; copied back to target/vps/)
 *       --workspace <dir>         remote build dir (default /srv/ark/dev-build for the main checkout,
 *                                 /srv/ark/dev-build-wt-<hash> for any other worktree, pruned after 24 h idle)
 *       --install-to <path>       atomically install the built .so / binary to <path>
 *       --testmap <name>          after building livemods, install into testmap <name>'s hot-reload .so
 *       --test                    also run cargo test for the target crate
 *   bun tools/vps.ts deploy [--dry-run]                  deploy ONLY committed HEAD from a clean tree (refuses dirty tree & checks "Users see:")
 *   bun tools/vps.ts ship [--dry-run [--offline]] [--skip-client] [--keep-warm] [--maps <list>|all] [--stage-map <Map>] [--note "..."]
 *                                                        HEAD to every live map and client: deploy + client build in parallel,
 *                                                        stage only unpassed libraries, ark promote all, publish the payload
 *   bun tools/vps.ts stage <kind> <artifact> [<kind> <artifact>...] --map <Map> [--testmap <name>] [--no-client] [--pc-client] [--client-extra "<switches>"]
 *                                                        verify a change on a staging copy of <Map>'s save with a real headless client connected
 *   bun tools/vps.ts client <script> [--testmap <name>] [--keep] [--no-build] [--extra "<switches>"]
 *                                                        a bench script on the Windows client under Wine on the VPS (nothing runs on the PC)
 *   bun tools/vps.ts client-sync                         one-time copy of the client exe/PDB/config files the VPS client needs
 *   bun tools/vps.ts promote <livemods|arkfix|mod|spawns> <artifact> [args...]
 *                                                        canary-rollout a staging-passed change (empty map first, save populated maps)
 *   bun tools/vps.ts rollback web|<map>                  one-command website or map rollback
 *   bun tools/vps.ts gate [status|log|unblock|reset-breaker]
 *   bun tools/vps.ts testmap <subcmd> [args...]          manage isolated VPS testmaps (up|down|list|status|wait|run|logs|dinos)
 *   bun tools/vps.ts wait <map> <ready|stopped|players>  event-driven wait on a cluster map or testmap
 *   bun tools/vps.ts run <map> <rcon command...>         run an admin command and print its actual output
 */
import { spawn, spawnSync } from "node:child_process";
import { createHash, randomBytes } from "node:crypto";
import { existsSync, mkdirSync, readdirSync, readFileSync, renameSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, relative, resolve } from "node:path";
import { deflateSync } from "node:zlib";

const REPO = resolve(import.meta.dir, "..");
const SSH_HOST = process.env.ARK_SSH_HOST || "ark";
const ARK_BIN = process.env.ARK_BIN || "/srv/ark/bin/ark";

/** POSIX single-quote escaping: immune to $, `, ", \, (, ), |, ;, spaces, newlines. */
export function shQuote(arg: string): string {
  return `'${arg.replace(/'/g, `'\\''`)}'`;
}

export interface SshResult {
  status: number | null;
  stdout: string | Buffer;
  stderr: string | Buffer;
}

/** Every remote command finds `cargo`, `rustc` and friends without an `export PATH` of its own. */
export function withCargoPath(remoteCmd: string): string {
  return `export PATH="$HOME/.cargo/bin:$PATH"; ${remoteCmd}`;
}

export function sshExec(remoteCmd: string, opts?: { input?: string | Buffer; capture?: boolean; binary?: boolean }): SshResult {
  const r = spawnSync("ssh", ["-o", "BatchMode=yes", SSH_HOST, withCargoPath(remoteCmd)], {
    input: opts?.input,
    encoding: opts?.capture && !opts.binary ? "utf8" : undefined,
    stdio: opts?.capture ? ["pipe", "pipe", "pipe"] : [opts?.input !== undefined ? "pipe" : "inherit", "inherit", "inherit"],
    maxBuffer: 64 * 1024 * 1024,
  });
  return { status: r.status, stdout: (r.stdout ?? "") as string | Buffer, stderr: (r.stderr ?? "") as string | Buffer };
}

// ---------------------------------------------------------------------------
// Persistent SSH multiplexer (removes ~2.2-2.6 s cold Windows ssh.exe handshake
// per command by keeping one authenticated ssh + python3 runner alive locally).
// Zero ports opened on the VPS; local listener binds 127.0.0.1 with a random
// 256-bit bearer token and auto-exits after 30 min idle.
// ---------------------------------------------------------------------------

const MUX_VER = 1;
const MUX_IDLE_MS = 30 * 60 * 1000;
const MUX_STATE_PATH = join(tmpdir(), `ark-vps-mux-${SSH_HOST.replace(/[^a-zA-Z0-9_-]/g, "_")}.json`);
const MUX_LOCK_PATH = join(tmpdir(), `ark-vps-mux-${SSH_HOST.replace(/[^a-zA-Z0-9_-]/g, "_")}.lock`);

// Framed binary protocol over the single persistent SSH stdio pipe:
//   Header: <req_id:u32><kind:u8><len:u32> (9 bytes, little-endian)
//   Client -> Remote: kind=1 EXEC (<cmd_len:u32><cmd_utf8><stdin>), kind=9 PING
//   Remote -> Client: kind=2 STDOUT, kind=3 STDERR, kind=4 EXIT (<code:i32>), kind=9 PONG
const PY_MUX_SERVER = `
import os, struct, subprocess, sys, threading

inp = sys.stdin.buffer
out = sys.stdout.buffer
wlock = threading.Lock()

def send(rid, kind, data=b""):
    hdr = struct.pack("<IBI", rid, kind, len(data))
    with wlock:
        out.write(hdr)
        if data:
            out.write(data)
        out.flush()

def rx(n):
    buf = bytearray()
    while len(buf) < n:
        chunk = inp.read(n - len(buf))
        if not chunk:
            return None
        buf.extend(chunk)
    return bytes(buf)

def run_exec(rid, payload):
    clen = struct.unpack("<I", payload[:4])[0]
    cmd = payload[4:4 + clen].decode("utf-8", "replace")
    stdin_data = payload[4 + clen:]
    try:
        p = subprocess.Popen(["bash", "-c", cmd], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    except Exception as e:
        send(rid, 3, (str(e) + "\\n").encode("utf-8"))
        send(rid, 4, struct.pack("<i", 127))
        return
    def feed():
        try:
            if stdin_data:
                p.stdin.write(stdin_data)
            p.stdin.close()
        except Exception:
            pass
    def pump(fd, kind):
        try:
            while True:
                data = os.read(fd, 32768)
                if not data:
                    break
                send(rid, kind, data)
        except Exception:
            pass
    tf = threading.Thread(target=feed, daemon=True)
    to = threading.Thread(target=pump, args=(p.stdout.fileno(), 2), daemon=True)
    te = threading.Thread(target=pump, args=(p.stderr.fileno(), 3), daemon=True)
    tf.start(); to.start(); te.start()
    to.join(); te.join()
    rc = p.wait()
    try:
        p.stdout.close(); p.stderr.close()
    except Exception:
        pass
    send(rid, 4, struct.pack("<i", rc))

while True:
    hdr = rx(9)
    if hdr is None:
        break
    rid, kind, length = struct.unpack("<IBI", hdr)
    payload = rx(length) if length else b""
    if payload is None:
        break
    if kind == 9:
        send(rid, 9, b"")
    elif kind == 1:
        threading.Thread(target=run_exec, args=(rid, payload), daemon=True).start()
`.trim();

interface MuxState {
  ver: number;
  host: string;
  pid: number;
  port: number;
  token: string;
}

function readMuxState(): MuxState | null {
  if (!existsSync(MUX_STATE_PATH)) return null;
  try {
    const s = JSON.parse(readFileSync(MUX_STATE_PATH, "utf8")) as MuxState;
    if (s.ver === MUX_VER && s.host === SSH_HOST && s.port > 0 && s.token) return s;
  } catch {}
  return null;
}

async function muxHealthy(st: MuxState): Promise<boolean> {
  try {
    const res = await fetch(`http://127.0.0.1:${st.port}/health`, {
      headers: { Authorization: `Bearer ${st.token}` },
      signal: AbortSignal.timeout(800),
    });
    return res.ok;
  } catch {
    return false;
  }
}

/**
 * Starts a background helper process that survives Windows Job Object teardown (T3 Code,
 * agent shells, CI runners kill ordinary `detached: true` children when the parent turn
 * ends). On Windows, WMI `Win32_Process.Create` spawns the process under `WmiPrvSE.exe`
 * with `ShowWindow = 0` (no window, outside the caller's Job Object).
 */
function spawnPersistent(exe: string, args: string[], cwd: string, env?: Record<string, string>) {
  if (process.platform !== "win32") {
    const c = spawn(exe, args, { cwd, detached: true, stdio: "ignore", env: { ...process.env, ...env } });
    c.unref();
    return;
  }
  const winQuote = (a: string) => `"${a.replace(/(\\*)"/g, '$1$1\\"').replace(/(\\+)$/, "$1$1")}"`;
  const cmdLine = [exe, ...args].map(winQuote).join(" ");
  const psEscape = (s: string) => s.replace(/'/g, "''");
  const envSet = Object.entries(env ?? {})
    .map(([k, v]) => `$env:${k}='${psEscape(v)}'; `)
    .join("");
  const psScript = `${envSet}$si = ([wmiclass]'Win32_ProcessStartup').CreateInstance(); $si.ShowWindow = 0; $r = ([wmiclass]'Win32_Process').Create('${psEscape(cmdLine)}', '${psEscape(cwd)}', $si); if ($r.ReturnValue -ne 0) { exit $r.ReturnValue }`;
  const res = spawnSync("powershell", ["-NoProfile", "-Command", psScript], { stdio: "ignore", windowsHide: true });
  if (res.status !== 0) {
    // Fallback if WMI is disabled on a locked-down machine.
    const c = spawn(exe, args, { cwd, detached: true, stdio: "ignore", windowsHide: true, env: { ...process.env, ...env } });
    c.unref();
  }
}

async function ensureMux(): Promise<MuxState | null> {
  const existing = readMuxState();
  if (existing && (await muxHealthy(existing))) return existing;

  // Avoid racing multiple simultaneous daemon spawns.
  const lockFresh = existsSync(MUX_LOCK_PATH) && Date.now() - statSync(MUX_LOCK_PATH).mtimeMs < 8000;
  if (!lockFresh) {
    try {
      writeFileSync(MUX_LOCK_PATH, String(process.pid));
    } catch {}
    spawnPersistent(process.execPath, [import.meta.path, "_mux-daemon"], REPO, { ARK_SSH_HOST: SSH_HOST });
  }

  const deadline = Date.now() + 10_000;
  while (Date.now() < deadline) {
    const st = readMuxState();
    if (st && (await muxHealthy(st))) return st;
    await Bun.sleep(40);
  }
  return null;
}

async function runMuxDaemon(): Promise<never> {
  const token = randomBytes(32).toString("hex");
  const ssh = spawn(
    "ssh",
    [
      "-o", "BatchMode=yes",
      "-o", "ServerAliveInterval=15",
      "-o", "ServerAliveCountMax=3",
      SSH_HOST,
      `python3 -u -c ${shQuote(PY_MUX_SERVER)}`,
    ],
    { stdio: ["pipe", "pipe", "pipe"], windowsHide: true }
  );

  const pending = new Map<number, {
    onChunk: (kind: number, data: Uint8Array) => void;
    onDone: (code: number) => void;
  }>();
  let nextRid = 1;
  let lastActivity = Date.now();
  let pongResolve: (() => void) | null = null;

  const sendFrame = (rid: number, kind: number, payload?: Uint8Array) => {
    const len = payload ? payload.byteLength : 0;
    const hdr = Buffer.alloc(9);
    hdr.writeUInt32LE(rid, 0);
    hdr.writeUInt8(kind, 4);
    hdr.writeUInt32LE(len, 5);
    ssh.stdin!.write(hdr);
    if (payload && len > 0) ssh.stdin!.write(payload);
  };

  let rxBuf = Buffer.alloc(0);
  ssh.stdout!.on("data", (chunk: Buffer) => {
    rxBuf = rxBuf.length ? Buffer.concat([rxBuf, chunk]) : chunk;
    while (rxBuf.length >= 9) {
      const rid = rxBuf.readUInt32LE(0);
      const kind = rxBuf.readUInt8(4);
      const len = rxBuf.readUInt32LE(5);
      if (rxBuf.length < 9 + len) break;
      const payload = rxBuf.subarray(9, 9 + len);
      rxBuf = rxBuf.subarray(9 + len);
      lastActivity = Date.now();
      if (kind === 9 && pongResolve) {
        const fn = pongResolve;
        pongResolve = null;
        fn();
        continue;
      }
      const entry = pending.get(rid);
      if (!entry) continue;
      if (kind === 2 || kind === 3) {
        entry.onChunk(kind, new Uint8Array(payload));
      } else if (kind === 4) {
        const code = payload.length >= 4 ? payload.readInt32LE(0) : 1;
        pending.delete(rid);
        entry.onDone(code);
      }
    }
  });

  const cleanupAndExit = (code: number) => {
    try {
      const cur = readMuxState();
      if (cur && cur.pid === process.pid) rmSync(MUX_STATE_PATH, { force: true });
    } catch {}
    try { rmSync(MUX_LOCK_PATH, { force: true }); } catch {}
    for (const [, entry] of pending) entry.onDone(255);
    pending.clear();
    try { ssh.kill(); } catch {}
    process.exit(code);
  };

  ssh.on("exit", () => cleanupAndExit(0));
  ssh.on("error", () => cleanupAndExit(1));

  // Verify the SSH session and remote Python mux are alive before publishing the state file.
  const pongOk = await new Promise<boolean>((resolvePong) => {
    const t = setTimeout(() => resolvePong(false), 9000);
    pongResolve = () => {
      clearTimeout(t);
      resolvePong(true);
    };
    sendFrame(0, 9);
  });
  if (!pongOk) cleanupAndExit(1);

  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    idleTimeout: 255,
    async fetch(req) {
      if (req.headers.get("authorization") !== `Bearer ${token}`) {
        return new Response("unauthorized", { status: 401 });
      }
      lastActivity = Date.now();
      const url = new URL(req.url);
      if (url.pathname === "/health") {
        return ssh.exitCode === null ? new Response("ok") : new Response("dead", { status: 503 });
      }
      if (url.pathname === "/stop" && req.method === "POST") {
        setTimeout(() => cleanupAndExit(0), 20);
        return new Response("stopping");
      }
      if (url.pathname === "/exec" && req.method === "POST") {
        const cmdB64 = req.headers.get("x-cmd") || "";
        const cmdBytes = Buffer.from(cmdB64, "base64");
        const stdinBytes = new Uint8Array(await req.arrayBuffer());
        const payload = Buffer.alloc(4 + cmdBytes.length + stdinBytes.byteLength);
        payload.writeUInt32LE(cmdBytes.length, 0);
        cmdBytes.copy(payload, 4);
        if (stdinBytes.byteLength > 0) payload.set(stdinBytes, 4 + cmdBytes.length);
        const rid = nextRid++;
        const stream = new ReadableStream<Uint8Array>({
          start(controller) {
            const pushFrame = (kind: number, data: Uint8Array) => {
              const frame = new Uint8Array(5 + data.byteLength);
              frame[0] = kind;
              new DataView(frame.buffer).setUint32(1, data.byteLength, true);
              frame.set(data, 5);
              try { controller.enqueue(frame); } catch {}
            };
            pending.set(rid, {
              onChunk: (kind, data) => pushFrame(kind, data),
              onDone: (code) => {
                const rc = new Uint8Array(4);
                new DataView(rc.buffer).setInt32(0, code, true);
                pushFrame(4, rc);
                try { controller.close(); } catch {}
              },
            });
            sendFrame(rid, 1, payload);
          },
        });
        return new Response(stream, { headers: { "content-type": "application/octet-stream" } });
      }
      return new Response("not found", { status: 404 });
    },
  });

  const state: MuxState = { ver: MUX_VER, host: SSH_HOST, pid: process.pid, port: server.port!, token };
  const tmp = `${MUX_STATE_PATH}.${process.pid}.tmp`;
  writeFileSync(tmp, JSON.stringify(state));
  renameSync(tmp, MUX_STATE_PATH);
  try { rmSync(MUX_LOCK_PATH, { force: true }); } catch {}

  setInterval(() => {
    if (pending.size === 0 && Date.now() - lastActivity > MUX_IDLE_MS) {
      cleanupAndExit(0);
    }
  }, 30_000);

  await new Promise(() => {});
  process.exit(0);
}

/**
 * Runs a command on the VPS over the persistent local SSH mux (~110 ms RTT instead of
 * ~2.5 s cold Windows ssh.exe handshake). Falls back to plain `sshExec` if disabled or
 * unavailable.
 */
export async function sshRun(
  remoteCmd: string,
  opts?: { input?: string | Buffer; capture?: boolean; binary?: boolean; onOutput?: (chunk: Buffer) => void },
): Promise<SshResult> {
  if (process.env.VPS_NO_MUX === "1") return sshExec(remoteCmd, opts);
  const st = await ensureMux();
  if (!st) return sshExec(remoteCmd, opts);

  try {
    const body = opts?.input !== undefined ? (typeof opts.input === "string" ? Buffer.from(opts.input, "utf8") : opts.input) : undefined;
    const res = await fetch(`http://127.0.0.1:${st.port}/exec`, {
      method: "POST",
      headers: {
        Authorization: `Bearer ${st.token}`,
        "X-Cmd": Buffer.from(withCargoPath(remoteCmd), "utf8").toString("base64"),
      },
      body,
    });
    if (!res.ok || !res.body) return sshExec(remoteCmd, opts);

    const reader = res.body.getReader();
    let buf = Buffer.alloc(0);
    const outChunks: Buffer[] = [];
    const errChunks: Buffer[] = [];
    let exitCode: number | null = null;

    while (true) {
      const { value, done } = await reader.read();
      if (value && value.byteLength > 0) {
        const b = Buffer.from(value.buffer, value.byteOffset, value.byteLength);
        buf = buf.length ? Buffer.concat([buf, b]) : b;
        while (buf.length >= 5) {
          const kind = buf.readUInt8(0);
          const len = buf.readUInt32LE(1);
          if (buf.length < 5 + len) break;
          const data = buf.subarray(5, 5 + len);
          buf = buf.subarray(5 + len);
          if (kind === 2) {
            opts?.onOutput?.(Buffer.from(data));
            if (opts?.capture) outChunks.push(Buffer.from(data));
            else process.stdout.write(data);
          } else if (kind === 3) {
            if (opts?.capture) errChunks.push(Buffer.from(data));
            else process.stderr.write(data);
          } else if (kind === 4 && data.length >= 4) {
            exitCode = data.readInt32LE(0);
          }
        }
      }
      if (done) break;
    }
    const outBuf = Buffer.concat(outChunks);
    const errBuf = Buffer.concat(errChunks);
    return {
      status: exitCode ?? 1,
      stdout: opts?.binary ? outBuf : outBuf.toString("utf8"),
      stderr: opts?.binary ? errBuf : errBuf.toString("utf8"),
    };
  } catch {
    return sshExec(remoteCmd, opts);
  }
}

async function cmdMux(args: string[]) {
  const sub = args[0] || "status";
  if (sub === "start") {
    const t0 = performance.now();
    const st = await ensureMux();
    if (!st) {
      console.error("[mux] failed to start persistent SSH mux");
      process.exit(1);
    }
    console.log(`[mux] ready (host=${st.host}, pid=${st.pid}, port=${st.port}) in ${Math.round(performance.now() - t0)} ms`);
    process.exit(0);
  }
  if (sub === "stop") {
    const st = readMuxState();
    if (!st) {
      console.log("[mux] not running");
      process.exit(0);
    }
    try {
      await fetch(`http://127.0.0.1:${st.port}/stop`, {
        method: "POST",
        headers: { Authorization: `Bearer ${st.token}` },
        signal: AbortSignal.timeout(1000),
      });
    } catch {}
    try { rmSync(MUX_STATE_PATH, { force: true }); } catch {}
    console.log(`[mux] stopped (pid=${st.pid})`);
    process.exit(0);
  }
  const st = readMuxState();
  const ok = st ? await muxHealthy(st) : false;
  console.log(JSON.stringify({ running: ok, ...(st ?? { host: SSH_HOST }) }));
  process.exit(0);
}

/**
 * Keeps testmap `name` up for as long as this process runs (`ark testmap hold`): it stops
 * when release() is called or this process ends any other way, because the ssh input
 * closes. Resolves once the testmap is up.
 */
export function holdTestmap(name: string, upArgs: string[]): Promise<{ release: () => Promise<void> }> {
  const p = spawn("ssh", ["-o", "BatchMode=yes", SSH_HOST, ["/srv/ark/bin/ark", "testmap", "hold", name, ...upArgs].map(shQuote).join(" ")], {
    stdio: ["pipe", "pipe", "inherit"],
  });
  const exited = new Promise<void>((done) => p.on("exit", () => done()));
  return new Promise((ok, fail) => {
    let out = "";
    p.stdout!.on("data", (d) => {
      process.stdout.write(d);
      out += d;
      if (out.includes("holding testmap")) ok({ release: () => (p.stdin!.end(), exited) });
    });
    exited.then(() => fail(new Error(`ark testmap hold ${name} ended before the testmap was up`)));
  });
}

function usage(): never {
  console.log(`Usage:
  bun tools/vps.ts exec <script-file> [args...]
  bun tools/vps.ts cmd <program> [args...]
  bun tools/vps.ts build [livemods|arkfix|offpc|panel|modharness|dll|all] [--fast|--release] [--workspace <dir>] [--install-to <path>] [--testmap <name>] [--test]
  bun tools/vps.ts test [arkfix|livemods|panel|offpc|modharness ...] [--workspace <dir>]
  bun tools/vps.ts deploy [--dry-run]
  bun tools/vps.ts ship [--dry-run [--offline]] [--skip-client] [--keep-warm] [--maps <list>|all] [--stage-map <Map>] [--note "..."]
  bun tools/vps.ts stage <kind> <artifact> [<kind> <artifact>...] | all --map <Map> [--testmap <name>] [--no-client] [--pc-client] [--client-extra "<switches>"]
  bun tools/vps.ts warm <up|status|down> --map <Map> [--pc] [--testmap <name>] [--arkfix <so>] [--livemods <so>] [--extra "<switches>"]
  bun tools/vps.ts prove <livemods|arkfix|mod> [artifact-or-dir] --map <Map> [--testmap <name>] [--fast|--release] [--soak <secs>]
  bun tools/vps.ts mux <start|status|stop>
  bun tools/vps.ts client <script> [--testmap <name>] [--keep] [--no-build] [--extra "<switches>"]
  bun tools/vps.ts client-sync
  bun tools/vps.ts promote <livemods|arkfix|mod|spawns> <artifact> | all [args...]
  bun tools/vps.ts rollback <web|map>
  bun tools/vps.ts gate [status|log|unblock|reset-breaker]
  bun tools/vps.ts testmap <up|down|list|status> [args...]
  bun tools/vps.ts wait <map-or-testmap> <ready|stopped|players>
  bun tools/vps.ts run <map-or-testmap> <command...>`);
  process.exit(1);
}

/** Recursively collect relative paths under `relDir`, excluding build/node_modules junk. */
function collectFiles(relPath: string, out: string[]) {
  const full = join(REPO, relPath);
  if (!existsSync(full)) return;
  const st = statSync(full);
  if (st.isFile()) {
    out.push(relPath.replace(/\\/g, "/"));
    return;
  }
  if (!st.isDirectory()) return;
  for (const entry of readdirSync(full, { withFileTypes: true })) {
    if (entry.name === "target" || entry.name === "node_modules" || entry.name === ".git") continue;
    collectFiles(join(relPath, entry.name), out);
  }
}

interface TargetSpec {
  packages: string[];
  members: string[];
  paths: string[];
  artifacts: Array<{ pkg: string; file: string }>;
  framePointers: boolean;
  /** Cross-compile for this target (the client DLL: Windows, linked by rust-lld against xwin's MSVC libs). */
  triple?: string;
  env?: string;
}

/** MSVC import libraries on the VPS, from `xwin splat` (see docs/benchmark.md, "Off the PC"). */
const XWIN = "/srv/ark/xwin";
const WIN_ENV = [
  "ARK_DIR=/srv/ark/winclient/game",
  "CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER=rust-lld",
  `CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS='-Lnative=${XWIN}/crt/lib/x86_64 -Lnative=${XWIN}/sdk/lib/um/x86_64 -Lnative=${XWIN}/sdk/lib/ucrt/x86_64'`,
].join(" ");

function targetSpec(name: string): TargetSpec {
  const basePaths = ["Cargo.lock"];
  const arkhook = ["crates/arkhook/Cargo.toml", "crates/arkhook/src"];
  const arkfix = ["crates/arkfix/Cargo.toml", "crates/arkfix/src", ...arkhook];
  const offpc = ["crates/offpc/Cargo.toml", "crates/offpc/src", ...arkhook];
  const livemods = ["crates/livemods/Cargo.toml", "crates/livemods/src"];
  const modharness = ["crates/modharness/Cargo.toml", "crates/modharness/src"];
  const panel = [
    "crates/arkrcon/Cargo.toml",
    "crates/arkrcon/src",
    "crates/panel/Cargo.toml",
    "crates/panel/src",
    "crates/panel/static",
    "crates/panel/web/src/data/creatures.json",
  ];

  switch (name) {
    case "livemods":
      return {
        packages: ["livemods"],
        members: ["crates/livemods"],
        paths: [...basePaths, ...livemods],
        artifacts: [{ pkg: "livemods", file: "liblivemods.so" }],
        framePointers: true,
      };
    case "arkfix":
      return {
        packages: ["arkfix"],
        members: ["crates/arkfix", "crates/arkhook"],
        paths: [...basePaths, ...arkfix],
        artifacts: [{ pkg: "arkfix", file: "libarkfix.so" }],
        framePointers: true,
      };
    case "offpc":
      return {
        packages: ["offpc"],
        members: ["crates/offpc", "crates/arkhook"],
        paths: [...basePaths, ...offpc],
        artifacts: [{ pkg: "offpc", file: "liboffpc.so" }],
        framePointers: true,
      };
    case "modharness":
      return {
        packages: ["modharness"],
        members: ["crates/modharness"],
        paths: [...basePaths, ...modharness],
        artifacts: [{ pkg: "modharness", file: "libmodharness.so" }],
        framePointers: true,
      };
    case "dll":
    case "ark-render":
      return {
        packages: ["ark-loader", "ark-render"],
        members: ["crates/ark-loader-abi", "crates/ark-loader", "crates/ark-render", "crates/arkpdb", "crates/arkrcon", "crates/dxbc"],
        paths: [
          ...basePaths,
          "crates/ark-loader/signing-pubkey.txt",
          ...["ark-loader-abi", "ark-loader", "ark-render", "arkpdb", "arkrcon", "dxbc"].flatMap((c) => [`crates/${c}/Cargo.toml`, `crates/${c}/build.rs`, `crates/${c}/src`, `crates/${c}/examples`, `crates/${c}/tests`]),
        ],
        artifacts: [
          { pkg: "ark-loader", file: "d3d11.dll" },
          { pkg: "ark-render", file: "ark_payload.dll" },
        ],
        framePointers: false,
        triple: "x86_64-pc-windows-msvc",
        env: WIN_ENV,
      };
    case "panel":
    case "ark-panel":
      return {
        packages: ["ark-panel"],
        members: ["crates/arkrcon", "crates/panel"],
        paths: [...basePaths, ...panel],
        artifacts: [{ pkg: "ark-panel", file: "ark" }],
        framePointers: true,
      };
    case "all": {
      const members = ["crates/arkfix", "crates/arkhook", "crates/offpc", "crates/livemods", "crates/arkrcon", "crates/panel"];
      const paths = [...basePaths, ...arkfix, ...offpc, ...livemods, ...panel];
      const artifacts = [
        { pkg: "arkfix", file: "libarkfix.so" },
        { pkg: "offpc", file: "liboffpc.so" },
        { pkg: "livemods", file: "liblivemods.so" },
        { pkg: "ark-panel", file: "ark" },
      ];
      if (existsSync(join(REPO, "crates/modharness/Cargo.toml"))) {
        members.push("crates/modharness");
        paths.push(...modharness);
        artifacts.push({ pkg: "modharness", file: "libmodharness.so" });
      }
      return {
        packages: artifacts.map((a) => a.pkg),
        members,
        paths,
        artifacts,
        framePointers: true,
      };
    }
    default:
      console.error(`Unknown build target '${name}'. Expected: livemods, arkfix, panel, modharness, dll, all`);
      process.exit(1);
  }
}

/**
 * Packs files into a simple binary frame stream:
 *   4-byte u32 pathLen, path UTF-8, 32-byte sha256, 4-byte u32 dataLen, raw bytes
 *   terminated by 4-byte 0.
 * Remote Python unpacker compares sha256 against the existing file on disk and ONLY writes
 * files whose content changed, preserving mtimes on every untouched file so Cargo's
 * incremental compilation stays hot.
 */
function packDeltaPayload(files: string[]): { buf: Buffer; rawBytes: number; wireBytes: number } {
  const chunks: Buffer[] = [];
  let rawBytes = 0;
  for (const rel of files) {
    const data = readFileSync(join(REPO, rel));
    const pathBuf = Buffer.from(rel, "utf8");
    const hash = createHash("sha256").update(data).digest();
    const hdr = Buffer.alloc(4);
    hdr.writeUInt32LE(pathBuf.length, 0);
    const lenBuf = Buffer.alloc(4);
    lenBuf.writeUInt32LE(data.length, 0);
    chunks.push(hdr, pathBuf, hash, lenBuf, data);
    rawBytes += data.length;
  }
  const end = Buffer.alloc(4, 0);
  chunks.push(end);
  const raw = Buffer.concat(chunks);
  const wire = deflateSync(raw, { level: 1 });
  return { buf: wire, rawBytes, wireBytes: wire.length };
}

// ---------------------------------------------------------------------------
// Remote workspaces: one per checkout, synced by content hash, pruned when idle.
// ---------------------------------------------------------------------------

/** Linux crates every Linux workspace lists, so switching targets never rewrites the manifest. */
function linuxMembers(): string[] {
  const m = ["crates/arkfix", "crates/arkhook", "crates/offpc", "crates/livemods", "crates/arkrcon", "crates/panel"];
  if (existsSync(join(REPO, "crates/modharness/Cargo.toml"))) m.push("crates/modharness");
  return m;
}

const WORKSPACE_TOML = [
  "[workspace]",
  'resolver = "3"',
  "members = [@MEMBERS@]",
  "",
  "[profile.release]",
  'debug = "line-tables-only"',
  "",
  "[profile.fast]",
  'inherits = "dev"',
  "debug = 0",
  "opt-level = 0",
  "incremental = true",
  "",
].join("\n");

/** The main checkout keeps the shared workspace; every other worktree gets its own. */
export const MAIN_WORKSPACE = "/srv/ark/dev-build";
export const WORKTREE_PREFIX = "/srv/ark/dev-build-wt-";
/** A worktree workspace nobody built in for this long is deleted by the next run. */
export const WORKSPACE_IDLE_HOURS = 24;

function normPath(p: string): string {
  return p.replace(/\\/g, "/").replace(/\/+$/, "").toLowerCase();
}

/**
 * The VPS workspace for a checkout: the main checkout builds in `/srv/ark/dev-build`
 * (`-dll` for the client DLL), any other worktree in `/srv/ark/dev-build-wt-<hash>` keyed
 * by its path, so parallel threads never overwrite each other's sources or artifacts.
 */
export function devWorkspace(repo: string, mainRepo: string, flavor: "" | "dll" = ""): string {
  const suffix = flavor ? `-${flavor}` : "";
  if (normPath(repo) === normPath(mainRepo)) return `${MAIN_WORKSPACE}${suffix}`;
  const h = createHash("sha256").update(normPath(repo)).digest("hex").slice(0, 8);
  return `${WORKTREE_PREFIX}${h}${suffix}`;
}

function mainCheckout(): string {
  const r = spawnSync("git", ["-C", REPO, "rev-parse", "--path-format=absolute", "--git-common-dir"], { encoding: "utf8" });
  const common = r.status === 0 ? r.stdout.trim() : "";
  return common ? resolve(common, "..") : REPO;
}

function defaultWorkspace(flavor: "" | "dll" = ""): string {
  return devWorkspace(REPO, mainCheckout(), flavor);
}

function pyUnpack(label: string): string {
  return [
    "import hashlib, io, os, struct, sys, zlib",
    "ws = sys.argv[1]",
    "raw = zlib.decompress(sys.stdin.buffer.read())",
    "inp = io.BytesIO(raw)",
    "written = skipped = bytes_written = 0",
    "def rx(n):",
    "  b = inp.read(n)",
    "  if len(b) != n: raise EOFError('eof')",
    "  return b",
    "while True:",
    "  plen = struct.unpack('<I', rx(4))[0]",
    "  if plen == 0: break",
    "  rel = rx(plen).decode('utf-8')",
    "  dig = rx(32)",
    "  dlen = struct.unpack('<I', rx(4))[0]",
    "  data = rx(dlen)",
    "  dst = os.path.join(ws, rel)",
    "  if rel == 'Cargo.lock' and os.path.isfile(dst):",
    "    skipped += 1",
    "    continue",
    "  if os.path.isfile(dst):",
    "    with open(dst, 'rb') as f:",
    "      if hashlib.sha256(f.read()).digest() == dig:",
    "        skipped += 1",
    "        continue",
    "  os.makedirs(os.path.dirname(dst), exist_ok=True)",
    "  tmp = dst + '.tmp'",
    "  with open(tmp, 'wb') as f: f.write(data)",
    "  os.replace(tmp, dst)",
    "  written += 1",
    "  bytes_written += dlen",
    `print(f'[${label}] sync: {written} changed ({bytes_written} B), {skipped} unchanged', flush=True)`,
  ].join("\n");
}

/**
 * Bash that enters `workspace`, prunes idle worktree workspaces, seeds a new one's target/
 * from the main workspace (registry crates then don't rebuild), unpacks the delta payload
 * from stdin and writes the manifest only when it changed. Leaves `$t_sync` (ms) set.
 */
export function syncPrelude(workspace: string, members: string[], label: string): string {
  const seedFrom = workspace.endsWith("-dll") ? `${MAIN_WORKSPACE}-dll` : MAIN_WORKSPACE;
  return `set -euo pipefail
WS=${shQuote(workspace)}
t_sync0=$(date +%s%3N)
for d in ${WORKTREE_PREFIX}*; do
  [ -d "$d" ] && [ "$d" != "$WS" ] || continue
  stamp="$d/.last-used"; [ -e "$stamp" ] || stamp="$d"
  if [ -n "$(find "$stamp" -maxdepth 0 -mmin +${WORKSPACE_IDLE_HOURS * 60})" ]; then rm -rf "$d"; echo "[${label}] pruned idle workspace $d"; fi
done
if [ ! -d "$WS/target" ] && [ "$WS" != ${shQuote(seedFrom)} ] && [ -d ${shQuote(`${seedFrom}/target`)} ]; then
  mkdir -p "$WS"
  cp -a ${shQuote(`${seedFrom}/target`)} "$WS/target"
  echo "[${label}] new workspace $WS, target/ seeded from ${seedFrom} in $(( $(date +%s%3N) - t_sync0 )) ms"
fi
mkdir -p "$WS"
cd "$WS"
touch .last-used
python3 -c ${shQuote(pyUnpack(label))} "$WS"
# Only members whose sources are here: a fresh workspace holds just the crates synced into it.
MEMBERS=""
for m in ${members.join(" ")}; do
  if [ -f "$m/Cargo.toml" ]; then MEMBERS="$MEMBERS\${MEMBERS:+, }\\"$m\\""; fi
done
NEW_TOML=${shQuote(WORKSPACE_TOML)}
NEW_TOML="\${NEW_TOML/@MEMBERS@/$MEMBERS}"
if [ ! -f Cargo.toml ] || [ "$(cat Cargo.toml)" != "$NEW_TOML" ]; then
  printf '%s' "$NEW_TOML" > Cargo.toml
fi
t_sync=$(( $(date +%s%3N) - t_sync0 ))
`;
}

/** Compiler flags for a build: frame pointers, and lld for a fast Linux build. */
function cargoEnv(spec: TargetSpec, profile: "fast" | "release"): string {
  if (spec.env) return spec.env;
  const useLld = !spec.triple && profile === "fast";
  const lld = useLld ? " -C link-arg=-B$LLD_DIR -C link-arg=-fuse-ld=lld" : "";
  const lldDir = useLld ? 'LLD_DIR="$(rustc --print sysroot)/lib/rustlib/x86_64-unknown-linux-gnu/bin/gcc-ld"; ' : "";
  const flags = spec.framePointers ? `-C force-frame-pointers=yes${lld}` : lld.trim();
  return flags ? `${lldDir}RUSTFLAGS="${flags}"` : lldDir;
}

async function cmdExec(args: string[]) {
  const file = args[0];
  if (!file) usage();
  const scriptArgs = args.slice(1);
  const raw = file === "-" ? readFileSync(0, "utf8") : readFileSync(resolve(file), "utf8");
  const clean = raw.replace(/^\uFEFF/, "").replace(/\r\n/g, "\n");
  const quotedArgs = scriptArgs.map(shQuote).join(" ");
  const remote = quotedArgs ? `bash -s -- ${quotedArgs}` : "bash -s";
  const r = await sshRun(remote, { input: clean });
  process.exit(r.status ?? 1);
}

async function cmdRunOne(args: string[]) {
  if (args.length === 0) usage();
  const remote = args.map(shQuote).join(" ");
  const r = await sshRun(remote);
  process.exit(r.status ?? 1);
}

async function cmdBuild(args: string[]) {
  let target = "livemods";
  let profile: "fast" | "release" | "" = "";
  let workspace = "";
  let installTo = "";
  let testmap = "";
  let runTests = false;

  for (let i = 0; i < args.length; i++) {
    const a = args[i];
    if (a === "--fast") profile = "fast";
    else if (a === "--release") profile = "release";
    else if (a === "--test") runTests = true;
    else if (a === "--workspace" && i + 1 < args.length) workspace = args[++i];
    else if (a === "--install-to" && i + 1 < args.length) installTo = args[++i];
    else if (a === "--testmap" && i + 1 < args.length) testmap = args[++i];
    else if (!a.startsWith("-")) target = a;
    else {
      console.error(`Unknown option: ${a}`);
      usage();
    }
  }

  const tStart = performance.now();
  const spec = targetSpec(target);
  // The DLL goes into the game, so it is always a release build, in its own workspace so
  // the Linux targets' workspace manifest isn't rewritten (which would rebuild them).
  profile ||= spec.triple ? "release" : "fast";
  workspace ||= defaultWorkspace(spec.triple ? "dll" : "");
  const files: string[] = [];
  for (const p of spec.paths) collectFiles(p, files);
  const { buf, rawBytes, wireBytes } = packDeltaPayload(files);
  const tPack = performance.now();

  const wsMembers = spec.triple ? spec.members : linuxMembers();

  const pkgFlags = spec.packages.map((p) => `-p ${shQuote(p)}`).join(" ");
  const profileDir = (spec.triple ? `${spec.triple}/` : "") + (profile === "release" ? "release" : "fast");
  const profileFlag = (profile === "release" ? "--release" : "--profile fast") + (spec.triple ? ` --target ${spec.triple}` : "");
  const env = cargoEnv(spec, profile);

  if (!installTo && testmap) {
    const art = spec.artifacts[0]?.file ?? "liblivemods.so";
    installTo = `/srv/ark/testmaps/${testmap}/${art}`;
  }

  // Hard guard: never install a working-tree build straight into production bin/ or maps/ paths.
  if (installTo) {
    const normDst = installTo.replace(/\\/g, "/");
    if (
      normDst.startsWith("/srv/ark/bin/") ||
      normDst === "/srv/ark/bin" ||
      normDst.startsWith("/srv/ark/maps/") ||
      normDst.startsWith("/usr/local/bin/")
    ) {
      console.error(
        `REFUSED: cannot install a working-tree build to production path '${installTo}'.\n` +
          `Install into a testmap (--testmap <name>), or commit cleanly and run: bun tools/vps.ts deploy + ark stage + ark promote.`
      );
      process.exit(1);
    }
  }

  const installCmd = installTo
    ? `
t_inst0=$(date +%s%3N)
mkdir -p $(dirname ${shQuote(installTo)})
cp ${shQuote(`${workspace}/target/${profileDir}/${spec.artifacts[0].file}`)} ${shQuote(`${installTo}.new`)}
mv ${shQuote(`${installTo}.new`)} ${shQuote(installTo)}
t_inst1=$(date +%s%3N)
echo "[vps] installed ${spec.artifacts[0].file} -> ${installTo} ($((t_inst1 - t_inst0)) ms)"
`
    : "";

  const testCmd = runTests
    ? `
t_tst0=$(date +%s%3N)
${env} nice -n 5 cargo test ${profileFlag} ${pkgFlags}
t_tst1=$(date +%s%3N)
echo "[vps] cargo test: $((t_tst1 - t_tst0)) ms"
`
    : "";

  // Single SSH session: unpack changed files only, update Cargo.toml only if changed, build, optional test & atomic install.
  const remoteScript = `${syncPrelude(workspace, wsMembers, "vps")}echo "[vps] unpack: $t_sync ms"

t2=$(date +%s%3N)
${env} nice -n 5 cargo build ${profileFlag} ${pkgFlags}
t3=$(date +%s%3N)
echo "[vps] build (${profileFlag} ${spec.packages.join(",")}): $((t3 - t2)) ms"
${testCmd}${installCmd}
ls -lh ${spec.artifacts.map((a) => shQuote(`target/${profileDir}/${a.file}`)).join(" ")}
`;

  const remoteCmd = `bash -c ${shQuote(remoteScript)}`;
  const r = await sshRun(remoteCmd, { input: buf });
  // A Windows build comes back to the PC (target/vps/), for run.ts --no-build or publishing.
  if (r.status === 0 && spec.triple) {
    for (const a of spec.artifacts) {
      const got = await sshRun(`cat ${shQuote(`${workspace}/target/${profileDir}/${a.file}`)}`, { capture: true, binary: true });
      if (got.status !== 0) process.exit(got.status ?? 1);
      const local = join(REPO, "target", "vps", a.file);
      mkdirSync(join(REPO, "target", "vps"), { recursive: true });
      writeFileSync(local, got.stdout as Buffer);
      console.log(`[vps.ts] ${a.file} -> ${relative(REPO, local)} sha256 ${createHash("sha256").update(got.stdout as Buffer).digest("hex")}`);
    }
  }
  const tEnd = performance.now();
  const totalMs = Math.round(tEnd - tStart);
  const packMs = Math.round(tPack - tStart);
  console.log(
    `[vps.ts] target=${target} profile=${profile} files=${files.length} (raw ${(rawBytes / 1024).toFixed(1)} KB -> wire ${(wireBytes / 1024).toFixed(1)} KB) pack=${packMs}ms total=${totalMs}ms (${(totalMs / 1000).toFixed(2)}s)`
  );
  process.exit(r.status ?? 1);
}

/** Linux crates `bun tools/vps.ts test` runs when given none. */
export const DEFAULT_TEST_TARGETS = ["arkfix", "livemods", "panel"];

export interface CrateTests {
  crate: string;
  passed: number;
  failed: number;
  ignored: number;
}

export interface TestSummary {
  crates: CrateTests[];
  /** `path::to::test` of every failed test. */
  failures: string[];
}

/**
 * Per-package totals from `cargo test` output. Each test binary's results go to the package
 * its `Running` line names (`deps/livemods-<hash>`, or a binary in `bins`: `ark` is
 * `ark-panel`); an integration-test binary (named after its file) and `Doc-tests <crate>`
 * count for the package before it.
 */
export function summarizeCargoTest(output: string, packages: string[], bins: Record<string, string> = {}): TestSummary {
  const byBin = new Map([...packages.map((p): [string, string] => [p.replace(/-/g, "_"), p]), ...Object.entries(bins)]);
  const crates = new Map<string, CrateTests>();
  const failures: string[] = [];
  let current = "";
  for (const line of output.split(/\r?\n/)) {
    const run = line.match(/^\s*Running .*\((?:.*[\\/])?([A-Za-z0-9_]+)-[0-9a-f]+(?:\.exe)?\)\s*$/);
    const doc = line.match(/^\s*Doc-tests (\S+)\s*$/);
    if (run || doc) {
      const name = run ? run[1] : doc![1];
      current = byBin.get(name) ?? (current || name);
      continue;
    }
    const res = line.match(/^test result: \w+\. (\d+) passed; (\d+) failed; (\d+) ignored/);
    if (res && current) {
      const c = crates.get(current) ?? { crate: current, passed: 0, failed: 0, ignored: 0 };
      c.passed += Number(res[1]);
      c.failed += Number(res[2]);
      c.ignored += Number(res[3]);
      crates.set(current, c);
      continue;
    }
    const fail = line.match(/^test (\S+) \.\.\. FAILED$/);
    if (fail) failures.push(`${current}: ${fail[1]}`);
  }
  const order = (c: string) => (packages.indexOf(c) < 0 ? packages.length : packages.indexOf(c));
  return { crates: [...crates.values()].sort((a, b) => order(a.crate) - order(b.crate)), failures };
}

/** One line per crate (`arkfix: 41 passed`), then each failed test. */
export function formatTestSummary(s: TestSummary): string {
  const lines = s.crates.map((c) => {
    const parts = [`${c.passed} passed`];
    if (c.failed) parts.push(`${c.failed} FAILED`);
    if (c.ignored) parts.push(`${c.ignored} ignored`);
    return `${c.crate}: ${parts.join(", ")}`;
  });
  for (const f of s.failures) lines.push(`  FAILED ${f}`);
  return lines.join("\n");
}

/** Cargo's progress lines worth showing live while the tests build and run. */
export function isProgressLine(line: string): boolean {
  return /^\[vps\]/.test(line) || /^\s*Finished /.test(line) || /^error(\[E\d+\])?:/.test(line);
}

async function cmdTest(args: string[]) {
  const targets: string[] = [];
  let workspace = "";
  for (let i = 0; i < args.length; i++) {
    const a = args[i];
    if (a === "--workspace" && i + 1 < args.length) workspace = args[++i];
    else if (!a.startsWith("-")) targets.push(a);
    else {
      console.error(`Unknown option for test: ${a}`);
      usage();
    }
  }
  if (targets.length === 0) targets.push(...DEFAULT_TEST_TARGETS);
  const specs = targets.map((t) => targetSpec(t));
  if (specs.some((s) => s.triple)) {
    console.error("test runs the Linux crates; the client DLL's tests run on the PC (cargo test -p ark-render)");
    process.exit(1);
  }
  workspace ||= defaultWorkspace();
  const packages = [...new Set(specs.flatMap((s) => s.packages))];
  const tStart = performance.now();
  const files: string[] = [];
  for (const p of new Set(specs.flatMap((s) => s.paths))) collectFiles(p, files);
  const { buf, wireBytes } = packDeltaPayload(files);

  const env = cargoEnv({ ...specs[0], framePointers: true }, "fast");
  const remoteScript = `${syncPrelude(workspace, linuxMembers(), "vps")}echo "[vps] ${workspace}: sync ${(wireBytes / 1024).toFixed(0)} KB in $t_sync ms"
t0=$(date +%s%3N)
set +e
${env} nice -n 5 cargo test --profile fast --no-fail-fast ${packages.map((p) => `-p ${shQuote(p)}`).join(" ")} 2>&1
rc=$?
echo "[vps] cargo test (${packages.join(", ")}): $(( $(date +%s%3N) - t0 )) ms, exit $rc"
exit $rc
`;
  let pending = "";
  const r = await sshRun(`bash -c ${shQuote(remoteScript)}`, {
    input: buf,
    capture: true,
    onOutput: (chunk) => {
      pending += chunk.toString("utf8");
      const lines = pending.split("\n");
      pending = lines.pop() ?? "";
      for (const l of lines) if (isProgressLine(l)) console.log(l.trimEnd());
    },
  });
  const out = String(r.stdout) + String(r.stderr);
  const bins = Object.fromEntries(specs.flatMap((s) => s.artifacts).filter((a) => !a.file.startsWith("lib")).map((a) => [a.file, a.pkg]));
  const summary = summarizeCargoTest(out, packages, bins);
  const missing = packages.filter((p) => !summary.crates.some((c) => c.crate === p));
  if (r.status !== 0 || missing.length) {
    console.log(out);
    if (missing.length) console.log(`[vps.ts] no test results for: ${missing.join(", ")}`);
  }
  console.log(formatTestSummary(summary));
  console.log(`[vps.ts] test ${r.status === 0 ? "ok" : "FAILED"} in ${((performance.now() - tStart) / 1000).toFixed(1)} s`);
  process.exit(r.status === 0 && !missing.length ? 0 : 1);
}

function cmdDeploy(args: string[]) {
  const dryRun = args.includes("--dry-run");
  const t0 = performance.now();

  const git = (gargs: string[]) => spawnSync("git", gargs, { cwd: REPO, encoding: "utf8" });
  const branch = git(["rev-parse", "--abbrev-ref", "HEAD"]).stdout.trim();
  const sha = git(["rev-parse", "--short", "HEAD"]).stdout.trim();
  const subject = git(["log", "-1", "--pretty=%s", "HEAD"]).stdout.trim();
  const status = git(["status", "--porcelain"]).stdout.trim();

  console.log(`[deploy] branch=${branch} committed HEAD=${sha} ("${subject}")`);
  if (status) {
    const dirtyLines = status.split("\n").filter(Boolean);
    console.error(`[deploy] REFUSED: working tree has ${dirtyLines.length} uncommitted/untracked file(s):`);
    for (const l of dirtyLines.slice(0, 12)) console.error(`  ${l}`);
    if (dirtyLines.length > 12) console.error(`  ... and ${dirtyLines.length - 12} more`);
    console.error(
      "[deploy] Deploys must run from a clean committed checkout, never a dirty shared working tree.\n" +
        "         Commit/clean your tree or deploy from a clean worktree: git worktree add --detach ../ark-deploy HEAD"
    );
    process.exit(1);
  }

  // Enforce the "Users see:" rule on all commits being deployed (or HEAD).
  if (!usersSeeCheck()) {
    console.error("[deploy] REFUSED: user-visible change check failed.");
    process.exit(1);
  }

  console.log("[deploy] deploying committed HEAD only (git push ark HEAD:rust-renderer)");
  if (dryRun) {
    console.log("[deploy] --dry-run: clean tree + Users-see check passed; skipped push");
    return;
  }

  const push = spawnSync("git", ["push", "ark", "HEAD:rust-renderer"], { cwd: REPO, stdio: "inherit" });
  const ms = Math.round(performance.now() - t0);
  console.log(`[deploy] finished in ${(ms / 1000).toFixed(2)}s (exit ${push.status})`);
  process.exit(push.status ?? 1);
}

/**
 * Full staging gate from the PC: ensures a staging testmap cloned from `--map <Map>`'s save
 * is up, connects a real GPU-free headless client to it (unless `--no-client`), runs
 * `ark stage ... --wait-client` on the VPS, and tears down the headless client cleanly.
 */
async function cmdStage(args: string[]) {
  const noClient = args.includes("--no-client");
  const pcClient = args.includes("--pc-client");
  const ceIdx = args.indexOf("--client-extra");
  const clientExtra = ceIdx >= 0 ? (args[ceIdx + 1] || "").split(/\s+/).filter(Boolean) : [];
  const rest = args.filter((a, i) => a !== "--no-client" && a !== "--pc-client" && (ceIdx < 0 || (i !== ceIdx && i !== ceIdx + 1)));
  // <kind> <artifact> pairs, then the options for `ark stage`. Several changes are staged on
  // one copy and one client, in order, arkfix last (it restarts the server).
  const firstOpt = rest.findIndex((a) => a.startsWith("--"));
  const positional = firstOpt < 0 ? rest : rest.slice(0, firstOpt);
  const forwardArgs = firstOpt < 0 ? [] : rest.slice(firstOpt);
  // `all`: both libraries staged by the last deploy, in one `ark stage all` (passed builds skipped).
  const changes: [string, string | null][] = [];
  if (positional.length === 1 && positional[0] === "all") changes.push(["all", null]);
  else {
    if (positional.length < 2 || positional.length % 2) usage();
    for (let i = 0; i < positional.length; i += 2) changes.push([positional[i], positional[i + 1]]);
    changes.sort((a, b) => Number(a[0] === "arkfix") - Number(b[0] === "arkfix"));
  }

  const mapIdx = forwardArgs.indexOf("--map");
  if (mapIdx < 0 || !forwardArgs[mapIdx + 1]) {
    console.error("missing --map <Map> for 'bun tools/vps.ts stage'");
    process.exit(1);
  }
  const mapArg = forwardArgs[mapIdx + 1];
  const tmIdx = forwardArgs.indexOf("--testmap");
  const tmName = tmIdx >= 0 && forwardArgs[tmIdx + 1] ? forwardArgs[tmIdx + 1] : `stage-${mapArg.toLowerCase().replace(/[^a-z0-9]/g, "")}`;

  // Check if a warm pair (testmap + serving client in body) is already up so we reuse it without reload/teardown.
  let warmReused = false;
  if (!noClient && !pcClient) {
    const ws = await sshRun(`${WINCLIENT}/winclient.sh warm-status ${shQuote(tmName)} 2>/dev/null || true`, { capture: true });
    if (ws.status === 0 && ws.stdout) {
      try {
        const w = JSON.parse(String(ws.stdout).trim());
        if (w.active && w.status?.serving && w.status?.in_body) {
          warmReused = true;
          console.log(`[stage] reusing warm client on '${tmName}' (in_body=true on ${w.status.map}, tick ${w.status.ticks})`);
        }
      } catch {}
    }
  }

  let held: { release: () => Promise<void> } | null = null;
  let winclientSynced = false;
  if (!noClient && !pcClient && !warmReused) {
    await syncWinclient();
    winclientSynced = true;
    const pf = await sshRun(`${WINCLIENT}/winclient.sh preflight ${shQuote(mapArg)} ${shQuote(tmName)}`);
    if (pf.status !== 0) process.exit(pf.status ?? 2);
  }
  if (!warmReused) {
    // The staging copy of that map's save lives for this run only (an already running one is
    // used and left as it was).
    console.log(`[stage] holding staging copy '${tmName}' of ${mapArg}'s save...`);
    held = await holdTestmap(tmName, ["--from-save", mapArg, "--offpc-client"]).catch((e) => {
      console.error(String(e));
      process.exit(1);
    });
  }
  const st = await sshRun([ARK_BIN, "testmap", "status", tmName, "--json"].map(shQuote).join(" "), { capture: true });
  const info = JSON.parse(String(st.stdout || "{}").trim());

  // The client is the VPS's own (tools/bench/winclient.sh), so staging runs nothing on the
  // PC; `--pc-client` uses the PC's headless client through run.ts instead. It stays in
  // the world until staging ends and joins again whenever it is dropped: an arkfix stage
  // on an older testmap restarts the server, then waits for a player again.
  const clientScript = ["spawn", "wait 1800", "quit", ""].join("\n");
  let launch: () => ReturnType<typeof spawn> = () => spawn("true");
  let cleanup: () => void = () => {};
  const needClient = !noClient && !warmReused;
  if (!needClient) {
    // --no-client or warm client already in the world.
  } else if (pcClient) {
    const script = join(REPO, "target", `stage-client-${tmName}.txt`);
    mkdirSync(join(REPO, "target"), { recursive: true });
    writeFileSync(script, clientScript);
    const host = process.env.ARK_VPS_IP || "77.216.152.253";
    const connect = `${host}:${info.game_port}?Password=${info.server_password}`;
    console.log(`[stage] connecting the PC's headless client to testmap:${tmName} (${host}:${info.game_port})...`);
    launch = () => spawn("bun", [join(REPO, "tools", "bench", "run.ts"), script, "--renderer", "headless", "--no-build", "--connect", connect, "--query-port", String(info.query_port), "--wait"], { cwd: REPO, stdio: "inherit" });
    cleanup = () => spawnSync("bun", [join(REPO, "tools", "bench", "run.ts"), "--cleanup"], { cwd: REPO, stdio: "ignore" });
  } else {
    if (!winclientSynced) await syncWinclient();
    const script = `${WINCLIENT}/scripts/stage-client.txt`;
    await sshRun(`mkdir -p ${WINCLIENT}/scripts && cat > ${script}`, { input: clientScript });
    console.log(`[stage] connecting the VPS's headless client to testmap:${tmName}...`);
    // -tt: when this side goes, the remote run() is hung up and stops its own client.
    launch = () => spawn("ssh", ["-tt", "-o", "BatchMode=yes", SSH_HOST, [`${WINCLIENT}/winclient.sh`, "run", script, tmName, ...clientExtra].map(shQuote).join(" ")], { stdio: ["ignore", "pipe", "pipe"] });
  }

  let staging = true;
  let clientProc: ReturnType<typeof spawn> | null = null;
  const stopClient = () => {
    staging = false;
    if (clientProc && clientProc.exitCode === null) clientProc.kill();
    cleanup();
  };
  process.on("SIGINT", () => {
    stopClient();
    process.exit(130);
  });
  if (needClient) {
    (async () => {
      while (staging) {
        const started = Date.now();
        let tailOutput = "";
        clientProc = launch();
        const proc = clientProc;
        const tee = (src: NodeJS.ReadableStream | null, dst: NodeJS.WriteStream) => {
          src?.on("data", (d: Buffer) => {
            dst.write(d);
            tailOutput = (tailOutput + d.toString("utf8")).slice(-8192);
          });
        };
        tee(proc.stdout, process.stdout);
        tee(proc.stderr, process.stderr);
        const exitCode = await new Promise<number | null>((res) => proc.on("exit", (c) => res(c)));
        if (!staging) break;
        if (!shouldRetryClientLaunch({ exitCode, elapsedMs: Date.now() - started, output: tailOutput })) {
          const why = isNonRetryableClientFailure(exitCode, tailOutput)
            ? "non-retryable/deterministic failure"
            : "stopped within 30 s of starting";
          console.error(`[stage] client exited (${exitCode}, ${why}); not starting it again`);
          break;
        }
        console.log("[stage] the client was dropped (server restart or lost connection); joining again...");
      }
    })();
  }

  let code: number | null = 0;
  for (const [kind, artifact] of changes) {
    const stageCmd = [ARK_BIN, "stage", kind, ...(artifact === null ? [] : [artifact]), ...forwardArgs, "--testmap", tmName];
    if (needClient && !forwardArgs.includes("--wait-client")) stageCmd.push("--wait-client");
    console.log(`[stage] ${kind} ${artifact ?? "(staged libraries)"} on ${tmName}`);
    const stage = spawn("ssh", ["-o", "BatchMode=yes", SSH_HOST, stageCmd.map(shQuote).join(" ")], { stdio: "inherit" });
    code = await new Promise<number | null>((res) => stage.on("exit", res));
    if (code !== 0) break;
  }
  if (needClient) stopClient();
  if (held) await held.release();
  process.exit(code ?? 1);
}

/**
 * `warm <up|status|down> --map <Map> [--testmap <name>] [--arkfix <so>] [--livemods <so>] [--extra "<switches>"]`
 * Keeps a warm staging server (`--from-save <Map> --offpc-client`) AND a warm headless client
 * already spawned in a body (`Step::Serve`), so subsequent `prove` / `stage` calls run in ~3-5 s.
 */
async function cmdWarm(args: string[]) {
  const sub = args[0];
  if (!sub || !["up", "status", "down"].includes(sub)) usage();
  const rest = args.slice(1);
  const opt = (n: string) => {
    const i = rest.indexOf(n);
    return i >= 0 && i + 1 < rest.length ? rest[i + 1] : undefined;
  };
  const usePc = rest.includes("--pc") || rest.includes("--pc-client");
  const mapArg = opt("--map") ?? "TheIsland";
  const tmName = opt("--testmap") ?? `stage-${mapArg.toLowerCase().replace(/[^a-z0-9]/g, "")}`;
  const arkfixSo = opt("--arkfix");
  const livemodsSo = opt("--livemods");
  const dllPath = opt("--dll");
  const extra = (opt("--extra") ?? "").split(/\s+/).filter(Boolean);
  const pcBin = join(process.env.ARK_DIR || "C:\\Program Files (x86)\\Steam\\steamapps\\common\\ARK", "ShooterGame", "Binaries", "Win64");

  if (sub === "status") {
    const script = `set -euo pipefail
echo "=== testmap ==="
${shQuote(ARK_BIN)} testmap status ${shQuote(tmName)} --json || echo '{"state":"down"}'
echo "=== vps warm client ==="
${WINCLIENT}/winclient.sh warm-status ${shQuote(tmName)} 2>/dev/null || echo '{"active":false}'
`;
    const r = await sshRun(`bash -c ${shQuote(script)}`);
    const pcStatus = join(pcBin, "ark-bench-status.json");
    if (existsSync(pcStatus)) {
      console.log("=== pc warm client ===");
      console.log(readFileSync(pcStatus, "utf8").trim());
    }
    process.exit(r.status ?? 1);
  }

  if (sub === "down") {
    const pcStatus = join(pcBin, "ark-bench-status.json");
    if (usePc || existsSync(pcStatus)) {
      const reqTmp = join(pcBin, "ark-bench-req.txt.tmp");
      const req = join(pcBin, "ark-bench-req.txt");
      try {
        writeFileSync(reqTmp, "#id=shutdown\nquit\n");
        const { renameSync } = require("node:fs");
        renameSync(reqTmp, req);
        console.log("[warm] requested PC warm client quit (run.ts will clean up d3d11.dll)");
      } catch {}
    }
    await syncWinclient();
    const script = `set -euo pipefail
${WINCLIENT}/winclient.sh warm-down ${shQuote(tmName)} || true
${shQuote(ARK_BIN)} testmap down ${shQuote(tmName)} --force || true
`;
    const r = await sshRun(`bash -c ${shQuote(script)}`);
    process.exit(r.status ?? 1);
  }

  // warm up: ensure testmap is running with hot-swappable arkfix, then bring up warm client (PC or VPS).
  const t0 = performance.now();
  const upFlags = ["--from-save", mapArg, "--offpc-client", "--wait"];
  if (arkfixSo) upFlags.push("--arkfix", arkfixSo);
  if (livemodsSo) upFlags.push("--livemods", livemodsSo);

  if (usePc) {
    const tmScript = `set -euo pipefail
if ! ${shQuote(ARK_BIN)} testmap status ${shQuote(tmName)} --json 2>/dev/null | grep -q '"online"'; then
  ${shQuote(ARK_BIN)} testmap up ${shQuote(tmName)} ${upFlags.map(shQuote).join(" ")}
fi
echo "___TESTMAP_JSON___"
${shQuote(ARK_BIN)} testmap status ${shQuote(tmName)} --json
`;
    const tr = await sshRun(`bash -c ${shQuote(tmScript)}`, { capture: true });
    if (tr.status !== 0) {
      console.error(String(tr.stderr || tr.stdout || "failed to start testmap"));
      process.exit(tr.status ?? 1);
    }
    const marker = "___TESTMAP_JSON___";
    const outStr = String(tr.stdout);
    const idx = outStr.lastIndexOf(marker);
    if (idx < 0) {
      console.error("Could not find testmap status JSON:\n", outStr);
      process.exit(1);
    }
    const st = JSON.parse(outStr.slice(idx + marker.length).trim());
    const hostRes = spawnSync("ssh", ["-G", SSH_HOST], { encoding: "utf8" });
    const hostLine = (hostRes.stdout || "").split("\n").find((l) => l.startsWith("hostname "));
    const vpsHost = hostLine ? hostLine.slice("hostname ".length).trim() : "77.216.152.253";
    const connectStr = `${vpsHost}:${st.game_port}?Password=${st.server_password}`;
    const runArgs = [
      join(REPO, "tools", "bench", "run.ts"),
      join(REPO, "tools", "bench", "serve.txt"),
      "--renderer",
      "headless",
      "--while-gaming",
      "--wait",
      "--connect",
      connectStr,
      "--query-port",
      String(st.query_port),
      "--admin-password",
      String(st.admin_password),
    ];
    if (dllPath) runArgs.push("--dll", resolve(dllPath));
    else {
      // Only when it is the newest build: a VPS build left from hours ago (an old one-DLL
      // layout) once stood in for this checkout's loader and payload, and a warm client
      // came up on code that could not take requests.
      const vpsDll = join(REPO, "target", "vps", "d3d11.dll");
      const localDll = join(REPO, "target", "release", "d3d11.dll");
      if (existsSync(vpsDll) && (!existsSync(localDll) || statSync(vpsDll).mtimeMs > statSync(localDll).mtimeMs)) runArgs.push("--dll", vpsDll);
    }
    if (extra.length) runArgs.push("--extra", extra.join(" "));
    console.log(`[warm] launching PC headless warm client -> ${vpsHost}:${st.game_port} (testmap ${tmName})`);
    mkdirSync(join(REPO, "target", "bench"), { recursive: true });
    const logPath = join(REPO, "target", "bench", `warm-pc-${tmName}.log`);
    writeFileSync(logPath, "");
    if (process.platform === "win32") {
      // Write a tiny launcher .cmd and spawn it via WMI so nested quotes never break and the
      // warm PC client survives after `warm up` exits.
      const winQuote = (a: string) => `"${a.replace(/"/g, '\\"')}"`;
      const batPath = join(REPO, "target", "bench", `warm-pc-${tmName}.cmd`);
      const batBody = `@echo off\r\n${[process.execPath, ...runArgs].map(winQuote).join(" ")} > ${winQuote(logPath)} 2>&1\r\n`;
      writeFileSync(batPath, batBody);
      spawnPersistent("cmd.exe", ["/c", batPath], REPO);
    } else {
      const { openSync } = require("node:fs");
      const logFd = openSync(logPath, "w");
      const child = spawn(process.execPath, runArgs, { cwd: REPO, detached: true, stdio: ["ignore", logFd, logFd] });
      child.unref();
    }
    // Wait until ark-bench-status.json reports serving=true & in_body=true (or child dies).
    const statusPath = join(pcBin, "ark-bench-status.json");
    const deadline = Date.now() + 900_000;
    let ready = false;
    let lastLogSize = 0;
    while (Date.now() < deadline) {
      if (existsSync(logPath)) {
        try {
          const txt = readFileSync(logPath, "utf8");
          if (txt.length > lastLogSize) {
            process.stdout.write(txt.slice(lastLogSize));
            lastLogSize = txt.length;
          }
        } catch {}
      }
      if (existsSync(statusPath)) {
        try {
          const s = JSON.parse(readFileSync(statusPath, "utf8"));
          const age = Math.floor(Date.now() / 1000) - (s.unix_s || 0);
          if (s.serving && s.connected && s.in_body && age <= 20) {
            console.log(`[warm] PC warm client ready on ${s.map} (tick ${s.ticks}) in ${((performance.now() - t0) / 1000).toFixed(1)}s`);
            ready = true;
            break;
          }
        } catch {}
      }
      Bun.sleepSync(250);
    }
    process.exit(ready ? 0 : 1);
  }

  await syncWinclient();
  const dllEnv = dllPath || process.env.WINCLIENT_DLL ? `WINCLIENT_DLL=${shQuote(dllPath || process.env.WINCLIENT_DLL!)} ` : "";
  const script = `set -euo pipefail
t_pf0=$(date +%s%3N)
${dllEnv}${WINCLIENT}/winclient.sh preflight ${shQuote(mapArg)} ${shQuote(tmName)}
t_pf1=$(date +%s%3N)
echo "[warm] preflight passed ($((t_pf1 - t_pf0)) ms)"
t_tm0=$(date +%s%3N)
if ! ${shQuote(ARK_BIN)} testmap status ${shQuote(tmName)} --json 2>/dev/null | grep -q '"online"'; then
  ${shQuote(ARK_BIN)} testmap up ${shQuote(tmName)} ${upFlags.map(shQuote).join(" ")}
fi
t_tm1=$(date +%s%3N)
echo "[warm] testmap ${tmName} online ($((t_tm1 - t_tm0)) ms)"
t_cl0=$(date +%s%3N)
${dllEnv}${WINCLIENT}/winclient.sh warm-up ${shQuote(tmName)} ${extra.map(shQuote).join(" ")}
t_cl1=$(date +%s%3N)
echo "[warm] client ready ($((t_cl1 - t_cl0)) ms)"
`;
  const r = await sshRun(`bash -c ${shQuote(script)}`);
  const ms = Math.round(performance.now() - t0);
  console.log(`[vps.ts] warm up (${tmName}) finished in ${(ms / 1000).toFixed(2)}s (exit ${r.status})`);
  process.exit(r.status ?? 1);
}

/** If a local PC warm client (`Step::Serve`) is active, ping it right after server staging to verify in_body=true. */
function verifyLocalPcWarmClient(): { ok: boolean; ms: number; note: string } | null {
  const pcBin = join(process.env.ARK_DIR || "C:\\Program Files (x86)\\Steam\\steamapps\\common\\ARK", "ShooterGame", "Binaries", "Win64");
  const statusPath = join(pcBin, "ark-bench-status.json");
  if (!existsSync(statusPath)) return null;
  let st: any;
  try {
    st = JSON.parse(readFileSync(statusPath, "utf8"));
  } catch {
    return null;
  }
  const age = Math.floor(Date.now() / 1000) - (st.unix_s || 0);
  if (!st.serving || age > 20) return null;

  const t0 = performance.now();
  const id = `prove-${process.pid}-${Date.now()}`;
  const reqTmp = join(pcBin, "ark-bench-req.txt.tmp");
  const req = join(pcBin, "ark-bench-req.txt");
  const resPath = join(pcBin, "ark-bench-res.json");
  writeFileSync(reqTmp, `#id=${id}\n`);
  const { renameSync } = require("node:fs");
  renameSync(reqTmp, req);
  const deadline = Date.now() + 5000;
  while (Date.now() < deadline) {
    if (existsSync(resPath)) {
      try {
        const res = JSON.parse(readFileSync(resPath, "utf8"));
        if (res.id === id) {
          const ms = Math.round(performance.now() - t0);
          const ok = Boolean(res.ok && res.connected && res.in_body);
          return {
            ok,
            ms,
            note: `PC warm client map=${res.map} connected=${res.connected} in_body=${res.in_body} tick=${res.ticks} (${ms}ms)`,
          };
        }
      } catch {}
    }
    Bun.sleepSync(15);
  }
  return { ok: false, ms: Math.round(performance.now() - t0), note: "PC warm client did not answer ping within 5 s" };
}

/**
 * `prove <livemods|arkfix|mod> [artifact-or-dir] --map <Map> [--testmap <name>] [--fast|--release] [--soak <secs>]`
 * Single-SSH end-to-end proof against an already-running warm pair:
 *   1. Pack changed files locally (or build cooked data mod in ~10 ms).
 *   2. One SSH stream: unpack delta -> incremental build (if Rust) -> `ark stage` (hot-swap/mount,
 *      verify exact SHA-256 loaded, verify real server ticks, 0 fatals, same PID, warm client in_body ping).
 */
async function cmdProve(args: string[]) {
  const kind = args[0];
  if (!kind || !["livemods", "arkfix", "mod"].includes(kind)) usage();
  let artifactArg = "";
  let mapArg = "TheIsland";
  let testmapName = "";
  let profile: "fast" | "release" = "fast";
  let soakSecs = "1";
  let workspace = "";

  for (let i = 1; i < args.length; i++) {
    const a = args[i];
    if (a === "--map" && i + 1 < args.length) mapArg = args[++i];
    else if (a === "--testmap" && i + 1 < args.length) testmapName = args[++i];
    else if (a === "--fast") profile = "fast";
    else if (a === "--release") profile = "release";
    else if (a === "--soak" && i + 1 < args.length) soakSecs = args[++i];
    else if (a === "--workspace" && i + 1 < args.length) workspace = args[++i];
    else if (!a.startsWith("-") && !artifactArg) artifactArg = a;
    else {
      console.error(`Unknown option for prove: ${a}`);
      usage();
    }
  }
  const tmName = testmapName || `stage-${mapArg.toLowerCase().replace(/[^a-z0-9]/g, "")}`;
  workspace ||= defaultWorkspace();
  const tStart = performance.now();

  if (kind === "livemods" || kind === "arkfix") {
    const spec = targetSpec(kind);
    const files: string[] = [];
    // Cargo.lock goes too: a new worktree workspace has none (the unpacker keeps an existing one).
    for (const p of spec.paths) collectFiles(p, files);
    const { buf, rawBytes, wireBytes } = packDeltaPayload(files);
    const packMs = Math.round(performance.now() - tStart);

    const pkgFlags = spec.packages.map((p) => `-p ${shQuote(p)}`).join(" ");
    const profileDir = profile === "release" ? "release" : "fast";
    const profileFlag = profile === "release" ? "--release" : "--profile fast";
    const env = cargoEnv(spec, profile);
    const builtSo = `${workspace}/target/${profileDir}/${spec.artifacts[0].file}`;

    const remoteScript = `${syncPrelude(workspace, linuxMembers(), "prove")}t0=$(date +%s%3N)
t1=$(date +%s%3N)
${env} nice -n 0 cargo build ${profileFlag} ${pkgFlags}
t2=$(date +%s%3N)
${shQuote(ARK_BIN)} stage ${shQuote(kind)} ${shQuote(builtSo)} --map ${shQuote(mapArg)} --testmap ${shQuote(tmName)} --soak ${shQuote(soakSecs)}
t3=$(date +%s%3N)
echo "[prove] remote timing: unpack=\${t_sync}ms build=$((t2-t1))ms stage=$((t3-t2))ms remote_total=$((t3-t0+t_sync))ms"
`;
    const r = await sshRun(`bash -c ${shQuote(remoteScript)}`, { input: buf });
    let exitCode = r.status ?? 1;
    if (exitCode === 0) {
      const pc = verifyLocalPcWarmClient();
      if (pc) {
        console.log(`[prove] ${pc.note}`);
        if (!pc.ok) exitCode = 1;
      }
    }
    const totalMs = Math.round(performance.now() - tStart);
    console.log(
      `[prove] ${kind} (${profile}) pack=${packMs}ms wire=${(wireBytes / 1024).toFixed(1)}KB (raw ${(rawBytes / 1024).toFixed(1)}KB) wall=${totalMs}ms (${(totalMs / 1000).toFixed(2)}s)`
    );
    process.exit(exitCode);
  }

  // kind === "mod": local mod dir (compile .uasset/.mod in ~10 ms + delta upload + stage) OR Workshop ID.
  if (!artifactArg) {
    console.error("prove mod requires <mod-dir-or-workshop-id>");
    process.exit(1);
  }
  const maybeDir = resolve(artifactArg);
  if (existsSync(join(maybeDir, "mod.json"))) {
    const manifest = JSON.parse(readFileSync(join(maybeDir, "mod.json"), "utf8"));
    const modId = String(manifest.id || "");
    if (!/^\d+$/.test(modId)) {
      console.error(`invalid mod id '${modId}' in ${join(maybeDir, "mod.json")}`);
      process.exit(1);
    }
    const tBuild0 = performance.now();
    const b = spawnSync("bun", [join(REPO, "tools", "mod", "mod.ts"), "build", maybeDir], { cwd: REPO, stdio: "inherit" });
    if (b.status !== 0) process.exit(b.status ?? 1);
    const modBuildMs = Math.round(performance.now() - tBuild0);

    const distDir = join(maybeDir, "dist");
    const modFiles: string[] = [];
    const walkDist = (abs: string, rel: string) => {
      for (const e of readdirSync(abs, { withFileTypes: true })) {
        const p = join(abs, e.name);
        const r = rel ? `${rel}/${e.name}` : e.name;
        if (e.isDirectory()) walkDist(p, r);
        else if (e.isFile()) modFiles.push(r);
      }
    };
    const dotMod = `${modId}.mod`;
    if (existsSync(join(distDir, dotMod))) modFiles.push(dotMod);
    if (existsSync(join(distDir, modId))) walkDist(join(distDir, modId), modId);

    // If a local PC warm client is serving, mirror the dev mod into its Content/Mods too so
    // `livemods` finds it already on disk (0.0 s download) instead of hitting Steam Workshop.
    const pcGame = process.env.ARK_DIR || "C:\\Program Files (x86)\\Steam\\steamapps\\common\\ARK";
    const pcStatusPath = join(pcGame, "ShooterGame", "Binaries", "Win64", "ark-bench-status.json");
    if (existsSync(pcStatusPath)) {
      try {
        const st = JSON.parse(readFileSync(pcStatusPath, "utf8"));
        if (st.serving && Math.floor(Date.now() / 1000) - (st.unix_s || 0) <= 20) {
          const pcModsRoot = join(pcGame, "ShooterGame", "Content", "Mods");
          for (const rel of modFiles) {
            const dst = join(pcModsRoot, rel);
            mkdirSync(resolve(dst, ".."), { recursive: true });
            writeFileSync(dst, readFileSync(join(distDir, rel)));
          }
        }
      } catch {}
    }

    const chunks: Buffer[] = [];
    let rawBytes = 0;
    for (const rel of modFiles) {
      const data = readFileSync(join(distDir, rel));
      const pathBuf = Buffer.from(rel, "utf8");
      const hash = createHash("sha256").update(data).digest();
      const hdr = Buffer.alloc(4);
      hdr.writeUInt32LE(pathBuf.length, 0);
      const lenBuf = Buffer.alloc(4);
      lenBuf.writeUInt32LE(data.length, 0);
      chunks.push(hdr, pathBuf, hash, lenBuf, data);
      rawBytes += data.length;
    }
    chunks.push(Buffer.alloc(4, 0));
    const wire = deflateSync(Buffer.concat(chunks), { level: 1 });
    const packMs = Math.round(performance.now() - tBuild0);

    const pyModUnpack = [
      "import hashlib, io, json, os, shutil, struct, sys, zlib",
      "root, mod_id, tm_name = sys.argv[1], sys.argv[2], sys.argv[3]",
      "raw = zlib.decompress(sys.stdin.buffer.read())",
      "inp = io.BytesIO(raw)",
      "keep = set()",
      "written = skipped = 0",
      "def rx(n):",
      "  b = inp.read(n)",
      "  if len(b) != n: raise EOFError('eof')",
      "  return b",
      "files = []",
      "while True:",
      "  plen = struct.unpack('<I', rx(4))[0]",
      "  if plen == 0: break",
      "  rel = rx(plen).decode('utf-8')",
      "  dig = rx(32)",
      "  dlen = struct.unpack('<I', rx(4))[0]",
      "  data = rx(dlen)",
      "  keep.add(rel)",
      "  files.append((rel, dig, data))",
      "roots = [root]",
      "meta = f'/srv/ark/winclient/warm/{tm_name}.json'",
      "if os.path.isfile(meta):",
      "  try:",
      "    w64 = json.load(open(meta)).get('win64', '')",
      "    cmods = os.path.normpath(os.path.join(w64, '..', '..', 'Content', 'Mods'))",
      "    if os.path.isdir(cmods) and os.path.realpath(cmods) != os.path.realpath(root):",
      "      roots.append(cmods)",
      "  except Exception: pass",
      "for target_root in roots:",
      "  for rel, dig, data in files:",
      "    dst = os.path.join(target_root, rel)",
      "    if os.path.isfile(dst):",
      "      with open(dst, 'rb') as f:",
      "        if hashlib.sha256(f.read()).digest() == dig:",
      "          if target_root == root: skipped += 1",
      "          continue",
      "    os.makedirs(os.path.dirname(dst), exist_ok=True)",
      "    tmp = dst + '.tmp'",
      "    with open(tmp, 'wb') as f: f.write(data)",
      "    os.replace(tmp, dst)",
      "    if target_root == root: written += 1",
      "  mdir = os.path.join(target_root, mod_id)",
      "  if os.path.isdir(mdir):",
      "    for dp, _, fns in os.walk(mdir):",
      "      for fn in fns:",
      "        full = os.path.join(dp, fn)",
      "        rel = os.path.relpath(full, target_root).replace('\\\\', '/')",
      "        if rel not in keep: os.remove(full)",
      "print(f'[prove] mod {mod_id} sync: {written} changed, {skipped} unchanged (roots={len(roots)})', flush=True)",
    ].join("\n");

    const modsRoot = "/srv/ark/server/ShooterGame/Content/Mods";
    const remoteScript = `set -euo pipefail
t0=$(date +%s%3N)
python3 -c ${shQuote(pyModUnpack)} ${shQuote(modsRoot)} ${shQuote(modId)} ${shQuote(tmName)}
t1=$(date +%s%3N)
${shQuote(ARK_BIN)} stage mod ${shQuote(modId)} --map ${shQuote(mapArg)} --testmap ${shQuote(tmName)} --soak ${shQuote(soakSecs)}
t2=$(date +%s%3N)
echo "[prove] remote timing: unpack=$((t1-t0))ms stage=$((t2-t1))ms remote_total=$((t2-t0))ms"
`;
    const r = await sshRun(`bash -c ${shQuote(remoteScript)}`, { input: wire });
    let exitCode = r.status ?? 1;
    if (exitCode === 0) {
      const pc = verifyLocalPcWarmClient();
      if (pc) {
        console.log(`[prove] ${pc.note}`);
        if (!pc.ok) exitCode = 1;
      }
    }
    const totalMs = Math.round(performance.now() - tStart);
    console.log(
      `[prove] mod ${modId} build=${modBuildMs}ms pack=${packMs}ms wire=${(wire.length / 1024).toFixed(1)}KB (raw ${(rawBytes / 1024).toFixed(1)}KB) wall=${totalMs}ms (${(totalMs / 1000).toFixed(2)}s)`
    );
    process.exit(exitCode);
  }

  // Already-installed Workshop mod ID on VPS: single SSH stage call.
  const r = await sshRun(
    [ARK_BIN, "stage", "mod", artifactArg, "--map", mapArg, "--testmap", tmName, "--soak", soakSecs].map(shQuote).join(" ")
  );
  let exitCode = r.status ?? 1;
  if (exitCode === 0) {
    const pc = verifyLocalPcWarmClient();
    if (pc) {
      console.log(`[prove] ${pc.note}`);
      if (!pc.ok) exitCode = 1;
    }
  }
  const totalMs = Math.round(performance.now() - tStart);
  console.log(`[prove] mod ${artifactArg} wall=${totalMs}ms (${(totalMs / 1000).toFixed(2)}s)`);
  process.exit(exitCode);
}

const WINCLIENT = "/srv/ark/winclient";

// ---------------------------------------------------------------------------
// VPS Wine client preflight map resolver & phase-progress watchdog helpers
// (mirroring tools/bench/winclient.sh so every branch is unit-tested offline).
// ---------------------------------------------------------------------------

export interface MapPreflightResult {
  ok: boolean;
  map: string;
  matchedPath: string | null;
  installedMaps: string[];
  reason?: string;
}

const IGNORED_MAP_DIRS = /^(TestMaps|PGARK|.*_sharedassets)$/i;
const IGNORED_UMAP_STEMS = /^(Staging|Grid|Perimeter|Obelisks|MasterIBL|Landscape|Persistent|RiversAndLakes|BossArena|MainMenu|ShooterEntry)/i;

function umapFilesIn(dir: string, maxDepth: number): string[] {
  const found: string[] = [];
  const walk = (cur: string, depth: number) => {
    let entries;
    try {
      entries = readdirSync(cur, { withFileTypes: true });
    } catch {
      return;
    }
    for (const e of entries) {
      const full = join(cur, e.name);
      let isDir = e.isDirectory();
      let isFile = e.isFile();
      if (e.isSymbolicLink()) {
        try {
          const st = statSync(full);
          isDir = st.isDirectory();
          isFile = st.isFile();
        } catch {
          continue;
        }
      }
      if (isFile && e.name.toLowerCase().endsWith(".umap")) found.push(full);
      else if (isDir && depth < maxDepth) walk(full, depth + 1);
    }
  };
  walk(dir, 1);
  return found;
}

function mapSearchRoots(gameDir: string): Array<{ dir: string; isMods: boolean }> {
  return [
    { dir: join(gameDir, "ShooterGame", "Content", "Maps"), isMods: false },
    { dir: join(gameDir, "ShooterGame", "Content", "Mods"), isMods: true },
    { dir: join(gameDir, "ShooterGame", "SeekFreeContent", "Maps"), isMods: false },
  ];
}

/** Dynamically lists playable maps installed under a client game folder (no hardcoded map list). */
export function listInstalledMaps(gameDir: string): string[] {
  const maps = new Set<string>();
  for (const { dir: root, isMods } of mapSearchRoots(gameDir)) {
    if (!existsSync(root)) continue;
    let entries;
    try {
      entries = readdirSync(root, { withFileTypes: true });
    } catch {
      continue;
    }
    for (const e of entries) {
      const sub = join(root, e.name);
      let isDir = e.isDirectory();
      if (e.isSymbolicLink()) {
        try {
          isDir = statSync(sub).isDirectory();
        } catch {
          continue;
        }
      }
      if (!isDir || IGNORED_MAP_DIRS.test(e.name)) continue;
      const umaps = umapFilesIn(sub, 1).map((p) => p.replace(/\\/g, "/").split("/").pop()!);
      if (umaps.length === 0) continue;
      if (isMods && /^\d+$/.test(e.name) && umaps.length <= 1) continue;
      const base = e.name.replace(/(SubMaps|Official)$/i, "");
      const exactRe = new RegExp(`^(${e.name.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}|${base.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")})(_P)?\\.umap$`, "i");
      const exact = umaps.find((u) => exactRe.test(u));
      if (exact) {
        maps.add(exact.slice(0, -5));
        continue;
      }
      const cand = umaps
        .filter((u) => !u.includes("_") && !IGNORED_UMAP_STEMS.test(u))
        .sort()[0];
      maps.add(cand ? cand.slice(0, -5) : base);
    }
  }
  return [...maps].sort((a, b) => a.localeCompare(b));
}

/** Checks dynamically whether `mapName` has its map files installed under `gameDir`. */
export function checkInstalledMap(gameDir: string, mapName: string): MapPreflightResult {
  const req = mapName.trim().replace(/\.umap$/i, "");
  const installedMaps = listInstalledMaps(gameDir);
  if (!req || /^(mainmenu|shooterentry)$/i.test(req)) {
    return {
      ok: false,
      map: mapName,
      matchedPath: null,
      installedMaps,
      reason: `PREFLIGHT_FAIL: map '${mapName}' is not a playable map (installed: ${installedMaps.join(", ") || "none"})`,
    };
  }
  const low = req.toLowerCase();
  const stem = low.endsWith("_p") ? req.slice(0, -2) : req;
  const stemLow = stem.toLowerCase();
  const wantFiles = new Set([`${low}.umap`, `${stemLow}_p.umap`]);

  for (const { dir: root } of mapSearchRoots(gameDir)) {
    if (!existsSync(root)) continue;
    for (const file of umapFilesIn(root, 3)) {
      const fname = file.replace(/\\/g, "/").split("/").pop()!.toLowerCase();
      if (wantFiles.has(fname)) {
        return { ok: true, map: req, matchedPath: relative(gameDir, file).replace(/\\/g, "/"), installedMaps };
      }
    }
    let entries;
    try {
      entries = readdirSync(root, { withFileTypes: true });
    } catch {
      continue;
    }
    for (const e of entries) {
      const sub = join(root, e.name);
      let isDir = e.isDirectory();
      if (e.isSymbolicLink()) {
        try {
          isDir = statSync(sub).isDirectory();
        } catch {
          continue;
        }
      }
      if (!isDir || /^(TestMaps|.*_sharedassets)$/i.test(e.name)) continue;
      const nameLow = e.name.toLowerCase();
      const baseLow = e.name.replace(/(SubMaps|Official)$/i, "").toLowerCase();
      if (nameLow === low || nameLow === stemLow || baseLow === low || baseLow === stemLow) {
        const hit = umapFilesIn(sub, 2)[0];
        if (hit) {
          return { ok: true, map: req, matchedPath: relative(gameDir, hit).replace(/\\/g, "/"), installedMaps };
        }
      }
    }
  }

  const listText = installedMaps.length ? installedMaps.join(", ") : "(none found)";
  return {
    ok: false,
    map: req,
    matchedPath: null,
    installedMaps,
    reason: `PREFLIGHT_FAIL: map '${req}' is not installed on VPS client (installed: ${listText})`,
  };
}

export const DETERMINISTIC_FAILURE_RE =
  /TravelFailure|PendingConnectionFailure|Failed to load package|Missing map|Invalid authentication token|There is already a player|ConnectionTimeout|ModDLCNotInstalled|PackageMissing|LoadMapFailure|Bad password|Invalid password|Wrong password|Password mismatch/i;

const NET_FAILURE_DETERMINISTIC_RE =
  /TravelFailure|PendingConnectionFailure|Failed to load package|Missing map|Invalid authentication token|There is already a player|ConnectionTimeout|ModDLCNotInstalled|PackageMissing|LoadMapFailure|Bad password|Invalid password|Wrong password|Password mismatch|BuildIdMismatch|OutdatedClient|OutdatedServer|TotalConversionIDMismatch|ModMisMatch|PGTerrainMismatch|FailureReceived|NetDriver/i;

export type ClientPhase = "boot" | "menu" | "join_sent" | "map_loading" | "in_world" | "ready";

export interface WatchdogBudgets {
  bootS?: number;
  menuS?: number;
  joinS?: number;
  loadS?: number;
  silenceS?: number;
  runS?: number;
}

export interface WatchdogEvent {
  kind: string;
  msg?: string;
  type?: string;
}

export interface WatchdogDecision {
  state: "running" | "ok" | "failed";
  phase: ClientPhase;
  deterministic?: boolean;
  reason?: string;
}

export interface ClientWatchdog {
  step(event: WatchdogEvent, nowS: number): WatchdogDecision;
  tick(nowS: number): WatchdogDecision;
  phase(): ClientPhase;
  nextDeadlineS(): number;
}

/**
 * Phase-progress watchdog matching `tools/bench/winclient.sh`'s `watch_client`:
 * wall-clock phase deadlines that `alive|hitch|heartbeat|busy` events NEVER reset,
 * plus immediate (<1 s) detection of deterministic failures and bounce-back to MainMenu.
 */
export function createClientWatchdog(mode: "warm" | "run", startS = 0, budgets: WatchdogBudgets = {}): ClientWatchdog {
  const bootS = budgets.bootS ?? 60;
  const menuS = budgets.menuS ?? 60;
  const joinS = budgets.joinS ?? 60;
  const loadS = budgets.loadS ?? 600;
  const silenceS = budgets.silenceS ?? 90;
  const runS = budgets.runS ?? 0;

  let phase: ClientPhase = "boot";
  let phaseStartS = startS;
  let phaseBudgetS = bootS;
  let phaseDeadlineS = startS + bootS;
  let joinSentS: number | null = null;
  let lastEventS = startS;
  let terminal: WatchdogDecision | null = null;

  const fail = (reason: string, deterministic = false): WatchdogDecision => {
    terminal = { state: "failed", phase, deterministic, reason };
    return terminal;
  };

  const checkDeadlines = (nowS: number): WatchdogDecision | null => {
    if (terminal) return terminal;
    if (phase !== "in_world" && phase !== "ready" && nowS >= phaseDeadlineS) {
      if (phase === "map_loading" && joinSentS !== null) {
        return fail(`phase 'map_loading' timed out after ${nowS - joinSentS} s from join_sent (budget ${loadS} s)`, false);
      }
      return fail(`phase '${phase}' timed out after ${nowS - phaseStartS} s (budget ${phaseBudgetS} s)`, false);
    }
    if (phase === "in_world" && runS > 0 && nowS - startS >= runS) {
      return fail(`run exceeded WINCLIENT_RUN_BUDGET_S (${runS} s)`, false);
    }
    if (nowS - lastEventS >= silenceS) {
      return fail(`no event from the game for ${nowS - lastEventS} s (phase '${phase}'): hung`, false);
    }
    return null;
  };

  return {
    phase: () => phase,
    nextDeadlineS: () => {
      const sil = lastEventS + silenceS;
      if (phase === "in_world") return runS > 0 ? Math.min(sil, startS + runS) : sil;
      return Math.min(sil, phaseDeadlineS);
    },
    tick(nowS: number): WatchdogDecision {
      return checkDeadlines(nowS) ?? { state: "running", phase };
    },
    step(event: WatchdogEvent, nowS: number): WatchdogDecision {
      const timedOut = checkDeadlines(nowS);
      if (timedOut) return timedOut;

      lastEventS = nowS;
      const kind = event.kind || "";
      const msg = event.msg || "";
      const errText = event.type ? `${event.type}: ${msg}` : msg;

      if (kind === "travel_failure") return fail(`DETERMINISTIC_FAIL: travel_failure: ${msg}`, true);
      if (kind === "net_failure") {
        const det = NET_FAILURE_DETERMINISTIC_RE.test(errText);
        return fail(`${det ? "DETERMINISTIC_FAIL: " : ""}net_failure: ${msg}`, det);
      }
      if (kind === "failed") {
        const det = DETERMINISTIC_FAILURE_RE.test(errText) || /unknown step/i.test(msg);
        return fail(`${det ? "DETERMINISTIC_FAIL: " : ""}${msg}`, det);
      }
      if (kind === "exception") return fail(`exception: ${msg}`, false);
      if (DETERMINISTIC_FAILURE_RE.test(errText)) return fail(`DETERMINISTIC_FAIL: ${kind}: ${msg}`, true);
      if (kind === "bench" && msg.includes("unknown step")) return fail(`DETERMINISTIC_FAIL: ${msg}`, true);

      const isHeartbeat = kind === "alive" || kind === "hitch" || kind === "heartbeat" || kind === "busy";
      if (joinSentS !== null && !isHeartbeat && (kind === "bench_at_menu" || /MainMenu/i.test(msg))) {
        return fail(`DETERMINISTIC_FAIL: bounced back to MainMenu after join_sent (${msg})`, true);
      }

      if (mode === "warm" && kind === "serve_ready") {
        phase = "ready";
        terminal = { state: "ok", phase };
        return terminal;
      }
      if (mode === "run" && kind === "done") {
        phase = "ready";
        terminal = { state: "ok", phase };
        return terminal;
      }

      if (kind === "alive" || kind === "hitch" || kind === "heartbeat") {
        return { state: "running", phase };
      }
      if (kind === "busy") {
        if (phase === "join_sent" && /game thread busy/i.test(msg) && joinSentS !== null) {
          phase = "map_loading";
          phaseStartS = nowS;
          phaseBudgetS = loadS;
          phaseDeadlineS = joinSentS + loadS;
        }
        return { state: "running", phase };
      }

      if (phase === "boot") {
        if (kind === "join" || (kind === "bench" && /^joining /i.test(msg))) {
          phase = "join_sent";
          phaseStartS = nowS;
          joinSentS = nowS;
          phaseBudgetS = joinS;
          phaseDeadlineS = nowS + joinS;
        } else if (kind === "bench_at_menu" || (kind === "bench" && /the game shows |at MainMenu|waiting on step 1: Join/i.test(msg))) {
          phase = "menu";
          phaseStartS = nowS;
          phaseBudgetS = menuS;
          phaseDeadlineS = nowS + menuS;
        }
      } else if (phase === "menu") {
        if (kind === "join" || (kind === "bench" && /^joining /i.test(msg))) {
          phase = "join_sent";
          phaseStartS = nowS;
          joinSentS = nowS;
          phaseBudgetS = joinS;
          phaseDeadlineS = nowS + joinS;
        }
      } else if (phase === "join_sent") {
        if (kind === "bench") {
          if (/the game shows /i.test(msg) && !/the game shows (MainMenu|no map)/i.test(msg)) {
            if (mode === "run" && /joined to a server/i.test(msg)) {
              phase = "in_world";
              phaseStartS = nowS;
            } else if (joinSentS !== null) {
              phase = "map_loading";
              phaseStartS = nowS;
              phaseBudgetS = loadS;
              phaseDeadlineS = joinSentS + loadS;
            }
          } else if (/loading starts/i.test(msg) && joinSentS !== null) {
            phase = "map_loading";
            phaseStartS = nowS;
            phaseBudgetS = loadS;
            phaseDeadlineS = joinSentS + loadS;
          }
        }
      } else if (phase === "map_loading") {
        if (mode === "run" && kind === "bench" && /the game shows /i.test(msg) && !/the game shows (MainMenu|no map)/i.test(msg)) {
          phase = "in_world";
          phaseStartS = nowS;
        }
      }

      return { state: "running", phase };
    },
  };
}

/** True when a client exit code or output indicates a preflight or deterministic failure that must never be retried. */
export function isNonRetryableClientFailure(exitCode: number | null, output = ""): boolean {
  if (exitCode === 2) return true;
  return (
    /PREFLIGHT_FAIL:|DETERMINISTIC_FAIL:|bounced back to MainMenu/i.test(output) ||
    DETERMINISTIC_FAILURE_RE.test(output)
  );
}

/** Whether a dropped client in a staging loop should be relaunched (never on preflight/deterministic failure or fast crash). */
export function shouldRetryClientLaunch(params: { exitCode: number | null; elapsedMs: number; output?: string }): boolean {
  if (isNonRetryableClientFailure(params.exitCode, params.output ?? "")) return false;
  if (params.elapsedMs < 30_000) return false;
  return true;
}

/** Puts winclient.sh in place on the VPS (it is the repo's copy that runs). */
async function syncWinclient() {
  const clean = readFileSync(join(REPO, "tools", "bench", "winclient.sh"), "utf8").replace(/\r\n/g, "\n");
  const r = await sshRun(`cat > ${WINCLIENT}/winclient.sh.new && chmod +x ${WINCLIENT}/winclient.sh.new && mv ${WINCLIENT}/winclient.sh.new ${WINCLIENT}/winclient.sh`, {
    input: clean,
  });
  if (r.status) process.exit(r.status ?? 1);
}

/**
 * `client <script> [--testmap <name>] [--keep] [--no-build] [--extra "<switches>"]`: a bench
 * script on the Windows client under Wine on the VPS, joined to a testmap there. Nothing
 * runs on the PC. Without --testmap it brings up testmap `offpc` (The Island, no mods) and
 * takes it down after unless --keep. Results come back to target/bench/<time>-<script>/offpc/.
 */
async function cmdClient(args: string[]) {
  const valued = ["--testmap", "--extra"];
  const opt = (n: string) => (args.indexOf(n) >= 0 ? args[args.indexOf(n) + 1] : undefined);
  const scriptArg = args.find((a, i) => !a.startsWith("--") && !valued.includes(args[i - 1]));
  if (!scriptArg) usage();
  const scriptPath = existsSync(scriptArg) ? resolve(scriptArg) : join(REPO, "tools", "bench", `${scriptArg}.txt`);
  if (!existsSync(scriptPath)) {
    console.error(`no script ${scriptArg} (looked for ${scriptPath})`);
    process.exit(1);
  }
  const name = scriptPath.replace(/\\/g, "/").split("/").pop()!.replace(/\.txt$/, "");
  const tm = opt("--testmap") ?? "offpc";

  if (!args.includes("--no-build")) {
    const b = spawnSync("bun", [import.meta.path, "build", "dll"], { stdio: "inherit" });
    if (b.status) process.exit(b.status ?? 1);
  }
  await syncWinclient();
  const up = await sshRun(`mkdir -p ${WINCLIENT}/scripts && cat > ${WINCLIENT}/scripts/${shQuote(`${name}.txt`)}`, { input: readFileSync(scriptPath) });
  if (up.status) process.exit(up.status ?? 1);

  const ark = (...a: string[]) => ["/srv/ark/bin/ark", ...a].map(shQuote).join(" ");
  // Our own testmap lives for this run only (--keep: until `ark testmap down`).
  let held: { release: () => Promise<void> } | null = null;
  if (!opt("--testmap")) {
    const pf = await sshRun(`${WINCLIENT}/winclient.sh preflight TheIsland ${shQuote(tm)}`);
    if (pf.status !== 0) process.exit(pf.status ?? 2);
    const upArgs = ["--owner", "offpc-client", "--map", "TheIsland", "--mods", "", "--offpc-client"];
    if (args.includes("--keep")) {
      const r = await sshRun(ark("testmap", "status", tm, "--json"), { capture: true });
      const online = r.status === 0 && String(r.stdout).includes('"online"');
      if (!online && (await sshRun(ark("testmap", "up", tm, ...upArgs, "--wait"))).status) process.exit(1);
    } else {
      console.log(`[client] holding testmap ${tm} (The Island, no mods, lets the off-PC client in)`);
      held = await holdTestmap(tm, upArgs).catch((e) => {
        console.error(String(e));
        process.exit(1);
      });
    }
  }
  const extra = (opt("--extra") ?? "").split(/\s+/).filter(Boolean);
  const run = await sshRun([`${WINCLIENT}/winclient.sh`, "run", `${WINCLIENT}/scripts/${name}.txt`, tm, ...extra].map(shQuote).join(" "));
  await held?.release();

  // The run's folder is the last one made; copy it home.
  const stamp = new Date().toISOString().replace(/[:T]/g, "-").slice(0, 17).replace(/-(\d\d)-(\d\d)$/, "-$1$2");
  const local = join(REPO, "target", "bench", `${stamp}-${name}`, "offpc");
  mkdirSync(local, { recursive: true });
  const tar = await sshRun(`cd "$(ls -d ${WINCLIENT}/runs/*/ | tail -1)" && tar -c .`, { capture: true, binary: true });
  if (tar.status === 0) {
    spawnSync("tar", ["-x", "-C", local], { input: tar.stdout as Buffer });
    console.log(`[client] results copied to ${relative(REPO, local)}`);
  }
  process.exit(run.status ?? 1);
}

/**
 * `client-sync`: the one-time copy of what the VPS client needs from the owner's install
 * that the server install lacks: the client exe and PDB, and the small Engine/ShooterGame
 * config, plugin and shader-cache files (about 470 MB). Run again after a game update.
 */
function cmdClientSync() {
  const game = process.env.ARK_DIR || "C:\\Program Files (x86)\\Steam\\steamapps\\common\\ARK";
  const bin = join("ShooterGame", "Binaries", "Win64");
  const tree = [
    "Engine/Content",
    "Engine/Config",
    "Engine/Plugins",
    "Engine/GlobalShaderCache-PCD3D_SM4.bin",
    "Engine/GlobalShaderCache-PCD3D_SM5.bin",
    "ShooterGame/Config",
    "ShooterGame/AssetRegistry.bin",
    "ShooterGame/ShooterGame.uproject",
  ];
  const send = (dir: string, paths: string[], dest: string) => {
    const t = spawn("tar", ["-c", "-C", dir, ...paths], { stdio: ["ignore", "pipe", "inherit"] });
    const s = spawn("ssh", ["-o", "BatchMode=yes", SSH_HOST, `mkdir -p ${dest} && tar -x -C ${dest}`], { stdio: ["pipe", "inherit", "inherit"] });
    t.stdout.pipe(s.stdin);
    return new Promise<number>((done) => s.on("exit", (c) => done(c ?? 1)));
  };
  (async () => {
    if (await send(join(game, bin), ["ShooterGame.exe", "ShooterGame.pdb"], `${WINCLIENT}/upload`)) process.exit(1);
    if (await send(game, tree, `${WINCLIENT}/upload/tree`)) process.exit(1);
    await syncWinclient();
    const r = await sshRun(`${WINCLIENT}/winclient.sh setup`);
    process.exit(r.status ?? 1);
  })();
}

// ---------------------------------------------------------------------------
// ship: one command from a committed HEAD to every live map and every player's client.
// ---------------------------------------------------------------------------

/** Source whose change means a new client payload (ark_payload.dll). */
export const CLIENT_PATHS = ["crates/ark-render/", "crates/ark-loader/", "crates/ark-loader-abi/", "crates/arkpdb/", "crates/dxbc/"];

export interface ShipFacts {
  headSha: string;
  /** Commit the VPS deployed last (`ark/rust-renderer`), if known. */
  liveSha: string | null;
  /** Commit the live client payload was built from (`git=` in its note), if known. */
  clientSha: string | null;
  /** Files changed between `clientSha` and HEAD; null when that can't be told. */
  changedSinceClient: string[] | null;
  skipClient: boolean;
}

export interface ShipPlan {
  deploy: boolean;
  buildClient: boolean;
  why: string[];
}

/** What `ship` has to do before staging: a deploy when HEAD isn't live, a client build when client crates changed. */
export function planShip(f: ShipFacts): ShipPlan {
  const why: string[] = [];
  const deploy = f.liveSha !== f.headSha;
  why.push(deploy ? `deploy: VPS runs ${f.liveSha?.slice(0, 9) ?? "unknown"}, HEAD is ${f.headSha.slice(0, 9)}` : "deploy: HEAD already live");
  let clientChanged: boolean;
  if (f.changedSinceClient === null) {
    clientChanged = true;
    why.push("client: live payload's commit unknown; build and compare bytes");
  } else {
    const touched = f.changedSinceClient.filter((p) => CLIENT_PATHS.some((c) => p.replace(/\\/g, "/").startsWith(c)));
    clientChanged = touched.length > 0;
    why.push(clientChanged ? `client: ${touched.length} client file(s) changed since payload ${f.clientSha?.slice(0, 9)}` : `client: unchanged since payload ${f.clientSha?.slice(0, 9)}`);
  }
  const buildClient = clientChanged && !f.skipClient;
  if (clientChanged && f.skipClient) why.push("client: --skip-client");
  return { deploy, buildClient, why };
}

/** The commit a published payload was built from, as `ship` records it in the note. */
export function payloadGitSha(note: string | undefined): string | null {
  return /\bgit=([0-9a-f]{7,40})\b/.exec(note ?? "")?.[1] ?? null;
}

export interface PromotePlanJson {
  changes: { kind: string; hash: string; maps: string[]; blocked: boolean; passed: boolean }[];
  canaries: string[];
  in_place: string[];
  handover: string[];
  current: string[];
  refusals: string[];
}

/** The last JSON object line of `ark promote all --dry-run --json` output. */
export function parsePromotePlan(out: string): PromotePlanJson | null {
  const line = out.split("\n").reverse().find((l) => l.trim().startsWith("{"));
  if (!line) return null;
  try {
    return JSON.parse(line) as PromotePlanJson;
  } catch {
    return null;
  }
}

/** Libraries that change on some map but have no staging pass yet; blocked ones stop the ship. */
export function stagingNeeds(p: PromotePlanJson): { stage: string[]; blocked: string[] } {
  const changing = p.changes.filter((c) => c.maps.length > 0);
  return {
    stage: changing.filter((c) => !c.passed && !c.blocked).map((c) => c.kind),
    blocked: changing.filter((c) => c.blocked).map((c) => `${c.kind} ${c.hash.slice(0, 12)}`),
  };
}

export function formatTimings(rows: [string, number | null][]): string {
  const w = Math.max(...rows.map(([n]) => n.length));
  return rows.map(([n, ms]) => `  ${n.padEnd(w)}  ${ms === null ? "skipped" : `${(ms / 1000).toFixed(2)} s`}`).join("\n");
}

/** Runs a local command with every output line prefixed, so parallel steps stay readable. */
function runPrefixed(label: string, cmd: string, args: string[]): Promise<number> {
  const p = spawn(cmd, args, { cwd: REPO, stdio: ["ignore", "pipe", "pipe"] });
  const pipe = (src: NodeJS.ReadableStream, dst: NodeJS.WriteStream) => {
    let buf = "";
    src.on("data", (d) => {
      buf += String(d);
      const lines = buf.split(/\r?\n/);
      buf = lines.pop() ?? "";
      for (const l of lines) dst.write(`[${label}] ${l}\n`);
    });
    src.on("end", () => buf && dst.write(`[${label}] ${buf}\n`));
  };
  pipe(p.stdout!, process.stdout);
  pipe(p.stderr!, process.stderr);
  return new Promise((done) => p.on("exit", (c) => done(c ?? 1)));
}

/** Runs the "Users see:" check over what a deploy would push; true when it passes. */
function usersSeeCheck(): boolean {
  const arkTip = spawnSync("git", ["rev-parse", "--verify", "refs/remotes/ark/rust-renderer"], { cwd: REPO, encoding: "utf8" });
  const checkArgs = [join(REPO, "tools", "check-users-see.ts")];
  if (arkTip.status === 0 && arkTip.stdout.trim()) checkArgs.push("--range", `${arkTip.stdout.trim()}..HEAD`);
  else checkArgs.push("--commit", "HEAD");
  return spawnSync("bun", checkArgs, { cwd: REPO, stdio: "inherit" }).status === 0;
}

/**
 * `ship [--dry-run [--offline]] [--skip-client] [--keep-warm] [--maps <list>|all] [--stage-map <Map>] [--note "..."]`
 * Deploy and client build in parallel, stage only libraries without a pass (one warm
 * testmap, one `ark stage all`), `ark promote all` (one canary, then every map at once),
 * then publish the client payload, which every online player hot-reloads in game.
 */
async function cmdShip(args: string[]) {
  const has = (f: string) => args.includes(f);
  const opt = (n: string) => {
    const i = args.indexOf(n);
    return i >= 0 && i + 1 < args.length ? args[i + 1] : undefined;
  };
  const dryRun = has("--dry-run");
  const offline = has("--offline");
  if (offline && !dryRun) {
    console.error("--offline only goes with --dry-run");
    process.exit(1);
  }
  const skipClient = has("--skip-client");
  const keepWarm = has("--keep-warm");
  const maps = opt("--maps");
  const stageMap = opt("--stage-map") ?? "TheIsland";
  const note = opt("--note");
  const t0 = performance.now();
  const timings: [string, number | null][] = [];
  const timed = async <T>(name: string, f: () => Promise<T>): Promise<T> => {
    const s = performance.now();
    const r = await f();
    timings.push([name, performance.now() - s]);
    return r;
  };
  const git = (g: string[]) => spawnSync("git", g, { cwd: REPO, encoding: "utf8" });
  const fail = (msg: string): never => {
    console.error(`[ship] ${msg}`);
    process.exit(1);
  };

  // 1. Clean committed HEAD with its "Users see:" lines.
  const headSha = git(["rev-parse", "HEAD"]).stdout.trim();
  const dirty = git(["status", "--porcelain"]).stdout.trim();
  if (dirty) {
    const msg = `working tree has uncommitted files; ship deploys committed HEAD only:\n${dirty.split("\n").slice(0, 12).join("\n")}`;
    if (!dryRun) fail(`REFUSED: ${msg}`);
    console.log(`[ship] (dry run) would refuse: ${msg}`);
  }
  if (!usersSeeCheck()) {
    if (!dryRun) fail("REFUSED: user-visible change check failed");
    console.log("[ship] (dry run) would refuse: user-visible change check failed");
  }

  // 2. What changed against the live VPS and the live client payload.
  let liveSha: string | null = null;
  let payload: { version?: number; sha256?: string; note?: string } = {};
  if (offline) {
    liveSha = git(["rev-parse", "--verify", "refs/remotes/ark/rust-renderer"]).stdout.trim() || null;
  } else {
    const [remote, latest] = await Promise.all([
      Promise.resolve(git(["ls-remote", "ark", "refs/heads/rust-renderer"])),
      sshRun("cat /srv/ark/client/payload-latest.json 2>/dev/null || true", { capture: true }),
    ]);
    liveSha = remote.stdout.trim().split(/\s+/)[0] || null;
    try {
      payload = JSON.parse(String(latest.stdout).trim() || "{}");
    } catch {}
  }
  const clientSha = payloadGitSha(payload.note);
  let changedSinceClient: string[] | null = null;
  if (clientSha) {
    const d = git(["diff", "--name-only", clientSha, "HEAD"]);
    if (d.status === 0) changedSinceClient = d.stdout.split("\n").filter(Boolean);
  }
  const plan = planShip({ headSha, liveSha, clientSha, changedSinceClient, skipClient });
  for (const w of plan.why) console.log(`[ship] ${w}`);

  // 3. Deploy (VPS builds + stages both libraries + restarts the website) and the client
  //    cross-build at the same time.
  const payloadDll = join(REPO, "target", "vps", "ark_payload.dll");
  if (dryRun) {
    console.log(`[ship] would run in parallel: ${[plan.deploy && "git push ark HEAD:rust-renderer", plan.buildClient && "bun tools/vps.ts build dll"].filter(Boolean).join(" + ") || "nothing"}`);
  } else {
    await timed("build", async () => {
      const jobs: Promise<void>[] = [];
      if (plan.deploy)
        jobs.push(timed("  deploy", () => runPrefixed("deploy", "git", ["push", "ark", "HEAD:rust-renderer"])).then((c) => void (c && fail(`deploy failed (exit ${c})`))));
      if (plan.buildClient)
        jobs.push(timed("  client_build", () => runPrefixed("client", "bun", [join(REPO, "tools", "vps.ts"), "build", "dll"])).then((c) => void (c && fail(`client build failed (exit ${c})`))));
      await Promise.all(jobs);
    });
  }

  // 4. Which libraries differ from the live maps, and which of those still need a pass.
  const mapArgs = maps ? ["--maps", maps] : [];
  let promotePlan: PromotePlanJson | null = null;
  if (!offline) {
    const r = await sshRun([ARK_BIN, "promote", "all", ...mapArgs, "--dry-run", "--json"].map(shQuote).join(" "), { capture: true });
    promotePlan = parsePromotePlan(String(r.stdout));
    if (!promotePlan) {
      const why = String(r.stderr || r.stdout).trim().split("\n").pop();
      if (!dryRun) fail(`could not read the rollout plan from the VPS: ${why}`);
      console.log(`[ship] rollout plan unavailable (${why}); the VPS's ark predates 'promote all' until the first deploy`);
    }
  } else {
    console.log("[ship] --offline: rollout plan not read from the VPS");
  }
  const needs = promotePlan ? stagingNeeds(promotePlan) : { stage: [], blocked: [] };
  if (promotePlan) {
    for (const c of promotePlan.changes)
      console.log(`[ship] ${c.kind} ${c.hash.slice(0, 12)}: ${c.maps.length ? `changes on ${c.maps.join(", ")}` : "already on every map"}${c.blocked ? " (BLOCKED)" : c.maps.length && !c.passed ? " (needs staging)" : ""}`);
    console.log(`[ship] rollout: canary [${promotePlan.canaries.join(", ")}] -> in place [${promotePlan.in_place.join(", ")}], handover [${promotePlan.handover.join(", ")}]`);
    if (dryRun && plan.deploy) console.log("[ship] (dry run) the plan above is for the libraries staged now; the deploy would stage HEAD's");
  }
  if (needs.blocked.length) fail(`REFUSED: blocked build(s) ${needs.blocked.join(", ")}; fix and ship a new build`);

  // 5. Stage what has no pass yet, on a warm testmap + client (reused if already up).
  if (needs.stage.length) {
    const tm = `stage-${stageMap.toLowerCase().replace(/[^a-z0-9]/g, "")}`;
    if (dryRun) {
      console.log(`[ship] would stage ${needs.stage.join(" + ")} with 'ark stage all' on warm testmap ${tm}${keepWarm ? " (kept warm)" : ""}`);
    } else {
      await timed("stage", async () => {
        const ws = await sshRun(`${WINCLIENT}/winclient.sh warm-status ${shQuote(tm)} 2>/dev/null || true`, { capture: true });
        let warm = false;
        try {
          const w = JSON.parse(String(ws.stdout).trim());
          warm = !!(w.active && w.status?.serving && w.status?.in_body);
        } catch {}
        if (!warm) {
          const c = await timed("  warm_up", () => runPrefixed("warm", "bun", [join(REPO, "tools", "vps.ts"), "warm", "up", "--map", stageMap]));
          if (c) fail(`warm up failed (exit ${c})`);
        }
        const c = await runPrefixed("stage", "bun", [join(REPO, "tools", "vps.ts"), "stage", "all", "--map", stageMap, "--testmap", tm]);
        if (!warm && !keepWarm) await runPrefixed("warm", "bun", [join(REPO, "tools", "vps.ts"), "warm", "down", "--map", stageMap]);
        if (c) fail(`staging failed (exit ${c}); nothing was promoted`);
      });
    }
  } else timings.push(["stage", null]);

  // 6. One canary for both libraries, then every other map at once.
  const promoteNeeded = !promotePlan || promotePlan.changes.some((c) => c.maps.length > 0) || plan.deploy;
  if (dryRun) {
    console.log(promoteNeeded ? `[ship] would run: ark promote all${maps ? ` --maps ${maps}` : ""}` : "[ship] every map already runs both libraries; no promote");
  } else if (promoteNeeded) {
    const c = await timed("promote", async () => (await sshRun([ARK_BIN, "promote", "all", ...mapArgs].map(shQuote).join(" "))).status ?? 1);
    if (c) fail(`promote failed (exit ${c}); see the lines above for which map and why`);
  } else timings.push(["promote", null]);

  // 7. The client payload: every online player hot-reloads it in game.
  if (!plan.buildClient) timings.push(["client_publish", null]);
  else if (dryRun) console.log(`[ship] would publish ${relative(REPO, payloadDll)} (signed; live v${payload.version ?? "?"} -> next), note "git=${headSha.slice(0, 12)}"`);
  else {
    const bytes = readFileSync(payloadDll);
    const sha = createHash("sha256").update(bytes).digest("hex");
    if (sha === payload.sha256) {
      console.log(`[ship] client payload ${sha.slice(0, 12)} is already live (v${payload.version}); not publishing`);
      timings.push(["client_publish", null]);
    } else {
      const fullNote = `${note ?? `ship ${headSha.slice(0, 9)}`} git=${headSha.slice(0, 12)}`;
      const c = await timed("client_publish", () =>
        runPrefixed("publish", "bun", [join(REPO, "tools", "publish-client-dll.ts"), "--no-build", "--dll", payloadDll, "--note", fullNote]),
      );
      if (c) fail(`client publish failed (exit ${c})`);
    }
  }

  timings.push(["total", performance.now() - t0]);
  console.log(`[ship] ${dryRun ? "dry run (nothing changed)" : "shipped"} ${headSha.slice(0, 9)}\n${formatTimings(timings)}`);
}

async function cmdArkForward(sub: string, args: string[]) {
  const t0 = performance.now();
  const cmd = [ARK_BIN, sub, ...args].map(shQuote).join(" ");
  const r = await sshRun(cmd);
  const ms = Math.round(performance.now() - t0);
  if (process.env.VPS_TIMING === "1") {
    console.error(`[vps.ts] ark ${sub} finished in ${(ms / 1000).toFixed(2)}s`);
  }
  process.exit(r.status ?? 1);
}

if (import.meta.main) {
  // Git Bash rewrites an argument that starts with / into a Windows path under its own
  // install ("/srv/ark/x" arrives as "C:/Program Files/Git/srv/ark/x"); every path this
  // tool passes on is a VPS path, so the prefix is taken back off.
  const [sub, ...rest] = process.argv.slice(2).map((a) => a.replace(/^[A-Za-z]:[\\/]Program Files[\\/]Git(?=[\\/])/, ""));
  if (!sub || sub === "-h" || sub === "--help" || sub === "help") usage();

  switch (sub) {
    case "_mux-daemon":
      await runMuxDaemon();
      break;
    case "mux":
      await cmdMux(rest);
      break;
    case "exec":
    case "run-script":
      await cmdExec(rest);
      break;
    case "cmd":
      await cmdRunOne(rest);
      break;
    case "build":
      await cmdBuild(rest);
      break;
    case "test":
      await cmdTest(rest);
      break;
    case "deploy":
      cmdDeploy(rest);
      break;
    case "ship":
      await cmdShip(rest);
      break;
    case "stage":
      await cmdStage(rest);
      break;
    case "warm":
      await cmdWarm(rest);
      break;
    case "prove":
      await cmdProve(rest);
      break;
    case "client":
      await cmdClient(rest);
      break;
    case "client-sync":
      cmdClientSync();
      break;
    case "promote":
    case "rollback":
    case "gate":
    case "testmap":
    case "wait":
    case "run":
      await cmdArkForward(sub, rest);
      break;
    default:
      console.error(`Unknown subcommand: ${sub}`);
      usage();
  }
}
