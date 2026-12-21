// Persistent SSH mux daemon, shell/Windows quoting, MSYS path cleanup, delta packing, and remote command execution.
import { spawn, spawnSync } from "node:child_process";
import { createHash, randomBytes } from "node:crypto";
import { existsSync, readFileSync, renameSync, rmSync, statSync, watch, writeFileSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import { basename, join, resolve } from "node:path";
import { deflateSync } from "node:zlib";

export const REPO = resolve(import.meta.dir, "..", "..");
/** The one shared Cargo/data target dir: repo-root `target/` (see repo-root `.cargo/config.toml`). `REPO` is the `ark-render/` engine dir. */
export const TARGET_DIR = join(REPO, "..", "target");
/** Shared target dir for an engine-shaped dir (`.../ark-render` -> sibling `target/`); plain dirs keep their own `target/`. */
export function sharedTargetDir(dir: string): string {
  return basename(resolve(dir)) === "ark-render" ? join(dir, "..", "target") : join(dir, "target");
}
/**
 * `vps.ts _mux-daemon --host <h> --dir <d>`: the daemon is started through WMI (see
 * spawnPersistent), which drops the caller's environment, so its host and state folder come
 * in as arguments. Before Dec 14 an `ARK_SSH_HOST` override silently got a daemon for "ark".
 */
function muxDaemonArg(name: string): string | undefined {
  const a = process.argv;
  const at = a.indexOf("_mux-daemon");
  if (at < 0) return undefined;
  const i = a.indexOf(name, at);
  return i > 0 ? a[i + 1] : undefined;
}
export const SSH_HOST = muxDaemonArg("--host") || process.env.ARK_SSH_HOST || "ark";
/**
 * The dedicated off-box test host's ssh alias (parity, coverage), so test load never lands on the live
 * game host: `ARK_OFFBOX_HOST`, else `"offbox"` in the untracked `~/.openark/hosts.json`
 * (shape: `ark-render/tools/lib/hosts.example.json`), else the alias `ark-offbox`.
 */
export function offboxHost(env: Record<string, string | undefined> = process.env, file = join(homedir(), ".openark", "hosts.json")): string {
  if (env.ARK_OFFBOX_HOST?.trim()) return env.ARK_OFFBOX_HOST.trim();
  try {
    const host = JSON.parse(readFileSync(file, "utf8"))?.offbox;
    if (typeof host === "string" && host.trim()) return host.trim();
  } catch {}
  return "ark-offbox";
}
export const ARK_BIN = process.env.ARK_BIN || "/srv/ark/bin/ark";

/** POSIX single-quote escaping: immune to $, `, ", \, (, ), |, ;, spaces, newlines. */
export function shQuote(arg: string): string {
  return `'${arg.replace(/'/g, `'\\''`)}'`;
}

/** Windows CreateProcess / cmd-safe double-quote escaping. */
export function winQuote(arg: string): string {
  return `"${arg.replace(/(\\*)"/g, '$1$1\\"').replace(/(\\+)$/, "$1$1")}"`;
}

/**
 * Git Bash rewrites an argument that starts with `/` into a Windows path under its own
 * install ("/srv/ark/x" arrives as "C:/Program Files/Git/srv/ark/x"); strip that prefix.
 */
export function stripMsysPrefix(arg: string): string {
  return arg.replace(/^[A-Za-z]:[\\/]Program Files[\\/]Git(?=[\\/])/, "");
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

/** Seconds ssh waits for TCP connect and the server banner before it gives up. */
export const SSH_CONNECT_TIMEOUT_S = 6;

/**
 * Options for every ssh the tools start: never prompt, fail in seconds when the host is
 * down or unroutable (ConnectTimeout covers TCP connect and the banner), and drop a session
 * the host stops answering after 45 s. Without them a dead host hung calls 334 s and 394 s
 * (Dec 13); `ssh-opts.test.ts` fails on an ssh spawn in tools/ that leaves them out.
 */
export const SSH_OPTS: readonly string[] = [
  "-o", "BatchMode=yes",
  "-o", `ConnectTimeout=${SSH_CONNECT_TIMEOUT_S}`,
  "-o", "ServerAliveInterval=15",
  "-o", "ServerAliveCountMax=3",
];

/** Short text that crosses a Windows command line unchanged into any argv parser (MSVCRT, MSYS). */
const ARGV_PLAIN = /^[A-Za-z0-9_@%+=:,./ -]{0,1000}$/;
/**
 * Longest remote command, in chars, that goes on the ssh command line: CreateProcess takes
 * 32767 chars in all, and ssh, its options and the host need the rest.
 */
export const SSH_ARGV_MAX = 30_000;

/** `remoteCmd` as ssh arguments, or null when it does not fit a Windows command line. */
function argvCommand(remoteCmd: string): string[] | null {
  if (ARGV_PLAIN.test(remoteCmd)) return [remoteCmd];
  const b64 = Buffer.from(remoteCmd, "utf8").toString("base64");
  return b64.length + 40 <= SSH_ARGV_MAX ? ["bash", "-c", '"$(echo', b64, "|", "base64", '-d)"'] : null;
}

/**
 * The remote command as ssh arguments that reach the host byte for byte, whichever ssh.exe runs
 * (ssh joins them with spaces into `bash -c "$(echo <base64> | base64 -d)"`). Git's ssh.exe is an
 * MSYS program and its runtime re-parses the Windows command line by its own rules (measured Dec 14):
 * an argument holding a space, quote, paren, `*`, `?` or `[` is cut at 8186 chars, `{` and newlines
 * split it, and `\\` turns into `\`. The 11.7 KB live build script reached the host as 8186 bytes
 * ("bash: -c: line 115: unexpected EOF while looking for matching `''"). A bare base64 argument
 * passes at any length, so anything but short plain words travels that way.
 * Every ssh spawn in tools/ spreads its command from here (`ssh-argv.test.ts` fails one that doesn't).
 */
export function sshCommandArgs(remoteCmd: string): string[] {
  const args = argvCommand(remoteCmd);
  if (args === null) {
    throw new Error(`remote command is ${remoteCmd.length} chars, too long for a Windows command line (${SSH_ARGV_MAX}); send it on stdin`);
  }
  return args;
}

/**
 * Longest remote command `watch-run ssh` carries. watch-run (a .NET tool outside this repo) wraps the
 * command in its own supervisor and hands ssh.exe one argument, so the MSYS 8186-char cut applies to
 * the result: 5020 chars passed and 6520 died with "bash: -c: line 39: unexpected EOF" (Dec 14).
 */
export const WATCH_RUN_SSH_MAX_CMD_BYTES = 6000;

/**
 * The remote command for a `watch-run ssh ... -- <cmd>` argv: as is (watch-run quotes it itself, and
 * base64 here would only shrink the budget), refused when over WATCH_RUN_SSH_MAX_CMD_BYTES.
 */
export function watchRunCommandArg(remoteCmd: string): string {
  const n = Buffer.byteLength(remoteCmd);
  if (n > WATCH_RUN_SSH_MAX_CMD_BYTES) {
    throw new Error(`remote command is ${n} B, over the ${WATCH_RUN_SSH_MAX_CMD_BYTES} B watch-run ssh budget: upload the script over plain ssh stdin and run it by path`);
  }
  return remoteCmd;
}

export function sshExec(remoteCmd: string, opts?: { input?: string | Buffer; capture?: boolean; binary?: boolean }): SshResult {
  const cmd = withCargoPath(remoteCmd);
  let args = argvCommand(cmd);
  if (args === null) {
    // Too long for a command line: put the script in a host temp file first, then run that file.
    const up = spawnSync("ssh", [...SSH_OPTS, SSH_HOST, ...sshCommandArgs(`f=$(mktemp /tmp/vps-cmd.XXXXXX) && cat > "$f" && echo "$f"`)], {
      input: cmd,
      encoding: "utf8",
      stdio: ["pipe", "pipe", "pipe"],
    });
    const file = String(up.stdout ?? "").trim();
    if (up.status !== 0 || !file.startsWith("/tmp/vps-cmd.")) {
      return { status: up.status ?? 255, stdout: opts?.binary ? Buffer.alloc(0) : "", stderr: `could not upload the ${cmd.length}-char command: ${String(up.stderr ?? "").trim()}\n` };
    }
    args = sshCommandArgs(`bash ${shQuote(file)}; rc=$?; rm -f ${shQuote(file)}; exit $rc`);
  }
  const r = spawnSync("ssh", [...SSH_OPTS, SSH_HOST, ...args], {
    input: opts?.input,
    encoding: opts?.capture && !opts.binary ? "utf8" : undefined,
    stdio: opts?.capture ? ["pipe", "pipe", "pipe"] : [opts?.input !== undefined ? "pipe" : "inherit", "inherit", "inherit"],
    maxBuffer: 64 * 1024 * 1024,
  });
  return { status: r.status, stdout: (r.stdout ?? "") as string | Buffer, stderr: (r.stderr ?? "") as string | Buffer };
}

/**
 * Streams a host file into `local` (written to `<local>.part`, renamed when whole); any size, where
 * `sshExec` buffers at most 64 MB. Returns the bytes written.
 */
export async function sshPullFile(remote: string, local: string): Promise<number> {
  const part = `${local}.part`;
  const p = Bun.spawn(["ssh", ...SSH_OPTS, SSH_HOST, `cat ${shQuote(remote)}`], { stdout: Bun.file(part), stderr: "pipe", stdin: "ignore" });
  const code = await p.exited;
  if (code !== 0) {
    rmSync(part, { force: true });
    throw new Error(`could not read ${remote} on the host (ssh exit ${code}): ${(await new Response(p.stderr).text()).trim()}`);
  }
  renameSync(part, local);
  return statSync(local).size;
}

/**
 * Packs files relative to `baseDir` into a framed deflate stream:
 *   4-byte u32 pathLen, path UTF-8, 32-byte sha256, 4-byte u32 dataLen, raw bytes
 *   terminated by 4-byte 0.
 * Paired remote Bun unpacker (`BUN_DELTA_UNPACK`) compares sha256 against disk and writes
 * only changed files, preserving mtimes so Cargo incremental builds stay hot.
 */
export function packDeltaFiles(baseDir: string, relFiles: string[]): { buf: Buffer; rawBytes: number; wireBytes: number } {
  const chunks: Buffer[] = [];
  let rawBytes = 0;
  for (const rel of relFiles) {
    const data = readFileSync(join(baseDir, rel));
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
  const raw = Buffer.concat(chunks);
  const wire = deflateSync(raw, { level: 1 });
  return { buf: wire, rawBytes, wireBytes: wire.length };
}

/**
 * Shared Bun delta unpacker run on the VPS (`/usr/local/bin/bun`) for both:
 *   - `workspace <ws> <label>`: syncs crate sources, preserves Cargo.lock & mtimes, and prunes
 *     deleted files + empty dirs under synced `crates/<pkg>/{src,examples,tests}` roots.
 *   - `mod <modsRoot> <modId> <tmName>`: syncs dev mod files to server + warm Wine client
 *     roots and prunes stale files under `<root>/<modId>`.
 */
export const BUN_DELTA_UNPACK = `
const fs = require("node:fs");
const path = require("node:path");
const crypto = require("node:crypto");
const zlib = require("node:zlib");
const [mode, root, arg2, arg3] = process.argv.slice(1);
const raw = zlib.inflateSync(fs.readFileSync(0));
let off = 0;
const rx = (n) => {
  if (off + n > raw.length) throw new Error("eof");
  const s = raw.subarray(off, off + n);
  off += n;
  return s;
};
const files = [];
const seen = new Set();
const srcRoots = new Set();
while (true) {
  const plen = rx(4).readUInt32LE(0);
  if (plen === 0) break;
  const rel = rx(plen).toString("utf8");
  const dig = rx(32);
  const dlen = rx(4).readUInt32LE(0);
  const data = rx(dlen);
  seen.add(rel);
  files.push([rel, dig, data]);
  const parts = rel.split("/");
  if (parts.length >= 3 && parts[0] === "crates" && (parts[2] === "src" || parts[2] === "examples" || parts[2] === "tests")) {
    srcRoots.add(parts.slice(0, 3).join("/"));
  }
}
const shaEq = (dst, dig) => {
  if (!fs.existsSync(dst) || !fs.statSync(dst).isFile()) return false;
  return crypto.createHash("sha256").update(fs.readFileSync(dst)).digest().equals(dig);
};
const writeAtomic = (dst, data) => {
  fs.mkdirSync(path.dirname(dst), { recursive: true });
  const tmp = dst + ".tmp";
  fs.writeFileSync(tmp, data);
  fs.renameSync(tmp, dst);
};
const pruneTree = (baseRoot, dir, keepEmptyRoot) => {
  if (!fs.existsSync(dir) || !fs.statSync(dir).isDirectory()) return 0;
  let removed = 0;
  for (const ent of fs.readdirSync(dir, { withFileTypes: true })) {
    const fp = path.join(dir, ent.name);
    if (ent.isDirectory()) {
      removed += pruneTree(baseRoot, fp, false);
    } else {
      const rel = path.relative(baseRoot, fp).replace(/\\\\/g, "/");
      if (!seen.has(rel)) {
        fs.unlinkSync(fp);
        removed += 1;
      }
    }
  }
  if (!keepEmptyRoot && fs.readdirSync(dir).length === 0) {
    fs.rmdirSync(dir);
  }
  return removed;
};
if (mode === "workspace") {
  let written = 0, skipped = 0, removed = 0, bytesWritten = 0;
  for (const [rel, dig, data] of files) {
    const dst = path.join(root, rel);
    if (rel === "Cargo.lock" && fs.existsSync(dst) && fs.statSync(dst).isFile()) {
      skipped += 1;
      continue;
    }
    if (shaEq(dst, dig)) {
      skipped += 1;
      continue;
    }
    writeAtomic(dst, data);
    written += 1;
    bytesWritten += data.length;
  }
  for (const sr of srcRoots) {
    removed += pruneTree(root, path.join(root, sr), true);
  }
  console.log(\`[\${arg2}] sync: \${written} changed (\${bytesWritten} B), \${skipped} unchanged, \${removed} pruned\`);
} else if (mode === "mod") {
  const modId = arg2, tmName = arg3;
  const roots = [root];
  const meta = \`/srv/ark/winclient/warm/\${tmName}.json\`;
  if (fs.existsSync(meta)) {
    try {
      const w64 = JSON.parse(fs.readFileSync(meta, "utf8")).win64 || "";
      const cmods = path.resolve(w64, "..", "..", "Content", "Mods");
      if (w64 && fs.existsSync(cmods) && fs.realpathSync(cmods) !== fs.realpathSync(root)) {
        roots.push(cmods);
      }
    } catch {}
  }
  let written = 0, skipped = 0;
  for (const targetRoot of roots) {
    for (const [rel, dig, data] of files) {
      const dst = path.join(targetRoot, rel);
      if (shaEq(dst, dig)) {
        if (targetRoot === root) skipped += 1;
        continue;
      }
      writeAtomic(dst, data);
      if (targetRoot === root) written += 1;
    }
    pruneTree(targetRoot, path.join(targetRoot, modId), true);
  }
  console.log(\`[prove] mod \${modId} sync: \${written} changed, \${skipped} unchanged (roots=\${roots.length})\`);
} else {
  throw new Error("unknown delta unpack mode: " + mode);
}
`.trim();

// ---------------------------------------------------------------------------
// Persistent SSH multiplexer (removes ~2.2-2.6 s cold Windows ssh.exe handshake
// per command by keeping one authenticated ssh + python3 runner alive locally).
// Zero ports opened on the VPS; local listener binds 127.0.0.1 with a random
// 256-bit bearer token and auto-exits after 30 min idle.
// ---------------------------------------------------------------------------

/** 2: the command rides in the /exec body. v1 sent it base64 in an `X-Cmd` header, and Bun.serve's
 *  16 KiB header cap refused any command over ~12 KB, which then fell back to plain ssh (Dec 14). */
const MUX_VER = 2;
const MUX_IDLE_MS = 30 * 60 * 1000;
const MUX_DIR = muxDaemonArg("--dir") || tmpdir();
/** Files carry the version, so checkouts on either side of a protocol change each keep their own daemon
 *  instead of overwriting one state file and restarting each other's on every call. */
const MUX_FILE = join(MUX_DIR, `ark-vps-mux-v${MUX_VER}-${SSH_HOST.replace(/[^a-zA-Z0-9_-]/g, "_")}`);
const MUX_STATE_PATH = `${MUX_FILE}.json`;
const MUX_LOCK_PATH = `${MUX_FILE}.lock`;
/** Written by a mux daemon whose ssh never came up: the caller fails with ssh's own error instead of waiting and retrying. */
const MUX_ERR_PATH = `${MUX_FILE}.err`;
/** How long a fresh daemon gets to answer its first ping (ConnectTimeout plus the remote python start). */
const MUX_PONG_MS = (SSH_CONNECT_TIMEOUT_S + 3) * 1000;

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

export interface MuxState {
  ver: number;
  host: string;
  pid: number;
  port: number;
  token: string;
}

export function readMuxState(): MuxState | null {
  if (!existsSync(MUX_STATE_PATH)) return null;
  try {
    const s = JSON.parse(readFileSync(MUX_STATE_PATH, "utf8")) as MuxState;
    if (s.ver === MUX_VER && s.host === SSH_HOST && s.port > 0 && s.token) return s;
  } catch {}
  return null;
}

export async function muxHealthy(st: MuxState): Promise<boolean> {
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
 * with `ShowWindow = 0` (no window, outside the caller's Job Object). WMI does not pass this
 * process's environment on, so `env` reaches the child only off Windows or on the fallback.
 * `background` returns at once instead of waiting for PowerShell (1-4 s to start on a busy PC).
 */
export function spawnPersistent(exe: string, args: string[], cwd: string, env?: Record<string, string>, opts: { background?: boolean } = {}) {
  if (process.platform !== "win32") {
    const c = spawn(exe, args, { cwd, detached: true, stdio: "ignore", env: { ...process.env, ...env } });
    c.unref();
    return;
  }
  const cmdLine = [exe, ...args].map(winQuote).join(" ");
  const psEscape = (s: string) => s.replace(/'/g, "''");
  const envSet = Object.entries(env ?? {})
    .map(([k, v]) => `$env:${k}='${psEscape(v)}'; `)
    .join("");
  const psScript = `${envSet}$si = ([wmiclass]'Win32_ProcessStartup').CreateInstance(); $si.ShowWindow = 0; $r = ([wmiclass]'Win32_Process').Create('${psEscape(cmdLine)}', '${psEscape(cwd)}', $si); if ($r.ReturnValue -ne 0) { exit $r.ReturnValue }`;
  const fallback = () => {
    const c = spawn(exe, args, { cwd, detached: true, stdio: "ignore", windowsHide: true, env: { ...process.env, ...env } });
    c.unref();
  };
  if (opts.background) {
    const ps = spawn("powershell", ["-NoProfile", "-Command", psScript], { stdio: "ignore", windowsHide: true });
    ps.on("exit", (code) => code !== 0 && fallback());
    ps.unref();
    return;
  }
  const res = spawnSync("powershell", ["-NoProfile", "-Command", psScript], { stdio: "ignore", windowsHide: true });
  if (res.status !== 0) fallback();
}

/** A mux daemon start error written after `since` (ms epoch), if any. */
function freshMuxError(since: number): string | null {
  try {
    if (statSync(MUX_ERR_PATH).mtimeMs < since) return null;
    return readFileSync(MUX_ERR_PATH, "utf8").trim() || "ssh failed";
  } catch {
    return null;
  }
}

/**
 * The running mux, or `{ error }` when a daemon started in the last few seconds could not reach
 * the host. With no mux up it starts one in the background and returns null at once (the caller
 * runs this command over plain ssh, which is no slower cold); `wait` waits for the daemon instead.
 */
export async function ensureMux(opts: { wait?: boolean } = {}): Promise<MuxState | { error: string } | null> {
  const existing = readMuxState();
  if (existing && (await muxHealthy(existing))) return existing;

  const lockFresh = existsSync(MUX_LOCK_PATH) && Date.now() - statSync(MUX_LOCK_PATH).mtimeMs < MUX_PONG_MS * 2;
  // A daemon another caller started is waited on too: its error counts from when it started.
  const since = lockFresh ? statSync(MUX_LOCK_PATH).mtimeMs - 1000 : Date.now() - 1000;
  const recentErr = lockFresh ? freshMuxError(since) : null;
  if (recentErr) return { error: recentErr };
  if (!lockFresh) {
    try {
      writeFileSync(MUX_LOCK_PATH, String(process.pid));
    } catch {}
    spawnPersistent(process.execPath, [join(REPO, "tools", "vps.ts"), "_mux-daemon", "--host", SSH_HOST, "--dir", MUX_DIR], REPO, undefined, { background: true });
  }
  if (!opts.wait) return null;

  const targetName = basename(MUX_STATE_PATH);
  const errName = basename(MUX_ERR_PATH);
  return await new Promise<MuxState | { error: string } | null>((resolveWait) => {
    let settled = false;
    let checking = false;
    let recheck = false;
    const finish = (st: MuxState | { error: string } | null) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      try {
        watcher.close();
      } catch {}
      resolveWait(st);
    };
    const probe = async () => {
      if (settled) return;
      if (checking) {
        recheck = true;
        return;
      }
      checking = true;
      try {
        const err = freshMuxError(since);
        if (err) {
          finish({ error: err });
          return;
        }
        const st = readMuxState();
        if (st && (await muxHealthy(st))) {
          finish(st);
          return;
        }
      } finally {
        checking = false;
        if (recheck && !settled) {
          recheck = false;
          void probe();
        }
      }
    };
    const watcher = watch(MUX_DIR, (_, filename) => {
      if (!filename || filename === targetName || filename === errName) void probe();
    });
    const timer = setTimeout(() => finish(null), MUX_PONG_MS + 1000);
    void probe();
  });
}

export async function runMuxDaemon(): Promise<never> {
  const token = randomBytes(32).toString("hex");
  const ssh = spawn("ssh", [...SSH_OPTS, SSH_HOST, ...sshCommandArgs(`python3 -u -c ${shQuote(PY_MUX_SERVER)}`)], {
    stdio: ["pipe", "pipe", "pipe"],
    windowsHide: true,
  });
  let started = false;
  let sshErr = "";
  ssh.stderr!.on("data", (d: Buffer) => {
    sshErr = (sshErr + d.toString("utf8")).slice(-2000);
  });
  /** Tells waiting callers why the mux never came up (ssh's own words), then exits. */
  const failStart = (why: string) => {
    try {
      writeFileSync(MUX_ERR_PATH, `${sshErr.trim() || why}\n`);
    } catch {}
    cleanupAndExit(1);
  };

  const pending = new Map<
    number,
    {
      onChunk: (kind: number, data: Uint8Array) => void;
      onDone: (code: number) => void;
    }
  >();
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

  let rxBuf: Buffer = Buffer.alloc(0);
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
    try {
      rmSync(MUX_LOCK_PATH, { force: true });
    } catch {}
    for (const [, entry] of pending) entry.onDone(255);
    pending.clear();
    try {
      ssh.kill();
    } catch {}
    process.exit(code);
  };

  // "close" (not "exit") so ssh's stderr is complete when a failed start reports it.
  ssh.on("close", (code) => (started ? cleanupAndExit(0) : failStart(`ssh ${SSH_HOST} exited ${code} before the mux started`)));
  ssh.on("error", (e) => (started ? cleanupAndExit(1) : failStart(`ssh could not start: ${e.message}`)));

  const pongOk = await new Promise<boolean>((resolvePong) => {
    const t = setTimeout(() => resolvePong(false), MUX_PONG_MS);
    pongResolve = () => {
      clearTimeout(t);
      resolvePong(true);
    };
    sendFrame(0, 9);
  });
  if (!pongOk) failStart(`ssh ${SSH_HOST}: no answer in ${MUX_PONG_MS / 1000} s (host overloaded or down)`);
  started = true;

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
        // The body is already the EXEC payload: <cmd_len:u32><cmd_utf8><stdin> (muxExecBody).
        const payload = new Uint8Array(await req.arrayBuffer());
        if (payload.byteLength < 4) return new Response("no command", { status: 400 });
        const rid = nextRid++;
        const stream = new ReadableStream<Uint8Array>({
          start(controller) {
            const pushFrame = (kind: number, data: Uint8Array) => {
              const frame = new Uint8Array(5 + data.byteLength);
              frame[0] = kind;
              new DataView(frame.buffer).setUint32(1, data.byteLength, true);
              frame.set(data, 5);
              try {
                controller.enqueue(frame);
              } catch {}
            };
            pending.set(rid, {
              onChunk: (kind, data) => pushFrame(kind, data),
              onDone: (code) => {
                const rc = new Uint8Array(4);
                new DataView(rc.buffer).setInt32(0, code, true);
                pushFrame(4, rc);
                try {
                  controller.close();
                } catch {}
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
  try {
    rmSync(MUX_LOCK_PATH, { force: true });
  } catch {}

  setInterval(() => {
    if (pending.size === 0 && Date.now() - lastActivity > MUX_IDLE_MS) {
      cleanupAndExit(0);
    }
  }, 30_000);

  await new Promise(() => {});
  process.exit(0);
}

/** The mux `/exec` body, which the daemon forwards as the EXEC frame: <cmd_len:u32><cmd_utf8><stdin>. No size cap but memory. */
export function muxExecBody(cmd: string, input?: string | Buffer): Buffer {
  const c = Buffer.from(cmd, "utf8");
  const len = Buffer.alloc(4);
  len.writeUInt32LE(c.length, 0);
  const stdin = input === undefined ? Buffer.alloc(0) : typeof input === "string" ? Buffer.from(input, "utf8") : input;
  return Buffer.concat([len, c, stdin]);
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
  if ("error" in st) {
    // The daemon's ssh already failed to reach the host; a second ssh would only fail the same way.
    const msg = `[ssh] ${SSH_HOST} unreachable: ${st.error}\n`;
    if (!opts?.capture) process.stderr.write(msg);
    return { status: 255, stdout: opts?.binary ? Buffer.alloc(0) : "", stderr: opts?.binary ? Buffer.from(msg) : msg };
  }

  try {
    const res = await fetch(`http://127.0.0.1:${st.port}/exec`, {
      method: "POST",
      headers: { Authorization: `Bearer ${st.token}` },
      body: muxExecBody(withCargoPath(remoteCmd), opts?.input) as BodyInit, // Bun's fetch takes a Buffer body as-is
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

export async function cmdMux(args: string[]) {
  const sub = args[0] || "status";
  if (sub === "start") {
    const t0 = performance.now();
    const st = await ensureMux({ wait: true });
    if (!st || "error" in st) {
      console.error(`[mux] failed to start persistent SSH mux${st ? `: ${st.error}` : ""}`);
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
    try {
      rmSync(MUX_STATE_PATH, { force: true });
    } catch {}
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
  const p = spawn("ssh", [...SSH_OPTS, SSH_HOST, ...sshCommandArgs([ARK_BIN, "testmap", "hold", name, ...upArgs].map(shQuote).join(" "))], {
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
