#!/usr/bin/env bun
// Fast warm-server mod test runner: live-mounts a mod into a running VPS testmap in seconds (no restart), runs reflection/spawn/census/log checks, and reports pass/fail with per-stage timings. `ModTestSession` keeps one SSH session open so `mod.ts watch` pays the SSH handshake once, not per save.
/**
 * One-command warm-server mod test loop (no server restart, no client launch by default):
 *
 *   bun tools/mod/test.ts 1404697612 --inspect /Game/Mods/AwesomeSpyglass/PrimalItem_AwesomeSpyGlass.PrimalItem_AwesomeSpyGlass_C DescriptiveNameBase,ItemWeight,MaxItemQuantity
 *   bun tools/mod/test.ts ./mods/my-mod --testmap modtest
 *   bun tools/mod/test.ts ./mods/my-mod --client-headless   (only for client-only checks; no GPU)
 *
 * Options:
 *   --testmap <name>               warm testmap name (default: modtest)
 *   --reload <pkg1,pkg2>           unload/rename existing UE4 packages before remounting
 *                                  (a mod dir's own packages are always reloaded, no list needed)
 *   --inspect <class> [prop,...]   load class via StaticLoadClass and inspect CDO properties
 *   --spawn <class> [prop,...]     spawn actor in live UWorld, read live + status stats, destroy
 *   --census [filter]              verify live wild/tamed dino census
 *   --exec <cmd>                   run UE4 StaticExec / GetAllState / GetAll / ListDinos
 *   --expect <substr>              assert combined test output contains <substr> (repeatable)
 *   --no-gamedata                  skip automatic UPrimalGameData reflection check
 *   --no-log-check                 skip server log error scan
 *   --client-headless              also run GPU-free headless client join check via tools/bench/run.ts
 *
 * Uploads mirror the built mod: files on the server under Mods/<id>/ that the build no longer
 * makes are removed, because UShooterEngine::LoadGameMods falls back to the first
 * `*PrimalGameData*` file in that folder, and a stale one from an old build would win.
 */
import { spawn, spawnSync, type ChildProcessWithoutNullStreams } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { deflateSync } from "node:zlib";
import { resolveVpsIp } from "../lib/env.ts";
import { shQuote, SSH_HOST, SSH_OPTS, sshCommandArgs, sshExec, TARGET_DIR } from "../lib/ssh.ts";

interface ModManifest {
  id: string;
  name: string;
  folder?: string;
  tests?: {
    reload_packages?: string[];
    inspect?: Array<{ class: string; props?: string[] }>;
    spawn?: Array<{ class: string; props?: string[] }>;
    census?: string[];
    exec?: string[];
    expect?: string[];
    client_items?: string[];
  };
}

export interface TestOptions {
  testmap: string;
  reloadPkgs: string[];
  inspects: Array<{ cls: string; props: string[] }>;
  spawns: Array<{ cls: string; props: string[] }>;
  censuses: string[];
  execs: string[];
  expects: string[];
  checkGameData: boolean;
  checkLog: boolean;
  clientHeadless: boolean;
}

/**
 * Git Bash rewrites an argument like `/Game/Mods/X.X_C` into `C:/Program Files/Git/Game/Mods/X.X_C`
 * before bun sees it; every UE asset path starts at `/Game/` or `/Script/`, so cut back to that.
 */
export function assetPath(arg: string): string {
  if (arg.startsWith("/")) return arg;
  const m = /\/(Game|Script)\//.exec(arg.replace(/\\/g, "/"));
  return m ? arg.replace(/\\/g, "/").slice(m.index) : arg;
}

export function parseTestArgs(args: string[]): TestOptions {
  const o: TestOptions = {
    testmap: "modtest",
    reloadPkgs: [],
    inspects: [],
    spawns: [],
    censuses: [],
    execs: [],
    expects: [],
    checkGameData: true,
    checkLog: true,
    clientHeadless: false,
  };
  const listAfter = (i: number) => (i + 1 < args.length && !args[i + 1].startsWith("--") ? args[i + 1].split(",").filter(Boolean) : null);
  for (let i = 0; i < args.length; i++) {
    const a = args[i];
    if (a === "--testmap" && i + 1 < args.length) o.testmap = args[++i];
    else if (a === "--reload" && i + 1 < args.length) o.reloadPkgs.push(...args[++i].split(",").filter(Boolean).map(assetPath));
    else if ((a === "--inspect" || a === "--spawn") && i + 1 < args.length) {
      const cls = assetPath(args[++i]);
      const props = listAfter(i) ?? [];
      if (props.length) i++;
      (a === "--inspect" ? o.inspects : o.spawns).push({ cls, props });
    } else if (a === "--census") {
      const filter = i + 1 < args.length && !args[i + 1].startsWith("--") ? args[++i] : "";
      o.censuses.push(filter);
    } else if (a === "--exec" && i + 1 < args.length) o.execs.push(args[++i]);
    else if (a === "--expect" && i + 1 < args.length) o.expects.push(args[++i]);
    else if (a === "--no-gamedata") o.checkGameData = false;
    else if (a === "--no-log-check") o.checkLog = false;
    else if (a === "--client-headless") o.clientHeadless = true;
    else throw new Error(`Unknown option: ${a}`);
  }
  return o;
}

function collectRel(baseDir: string, cur: string, out: string[]) {
  for (const e of readdirSync(cur, { withFileTypes: true })) {
    const p = join(cur, e.name);
    if (e.isDirectory()) collectRel(baseDir, p, out);
    else if (e.isFile()) out.push(p.slice(baseDir.length + 1).replace(/\\/g, "/"));
  }
}

export interface PreparedTest {
  modId: string;
  manifest: ModManifest | null;
  reqId: string;
  reqBody: string;
  payload: Buffer;
  uploadFiles: number;
  expects: string[];
}

/** Reads the target (Workshop id or mod dir with mod.json + dist/), packs its files and the harness request. */
export function prepareTest(target: string, base: TestOptions): PreparedTest {
  const reloadPkgs = [...base.reloadPkgs];
  const inspects = [...base.inspects];
  const spawns = [...base.spawns];
  const censuses = [...base.censuses];
  const execs = [...base.execs];
  const expects = [...base.expects];
  let modId = target;
  let manifest: ModManifest | null = null;
  let uploadDir: string | null = null;
  let folder = "";

  if (existsSync(target) && statSync(target).isDirectory()) {
    const dir = resolve(target);
    const manifestPath = join(dir, "mod.json");
    if (existsSync(manifestPath)) {
      manifest = JSON.parse(readFileSync(manifestPath, "utf8").replace(/^﻿/, "")) as ModManifest;
      modId = String(manifest.id);
      folder = (manifest.folder || manifest.name).replace(/[^A-Za-z0-9_]/g, "") || "CustomMod";
      reloadPkgs.push(...(manifest.tests?.reload_packages ?? []));
      for (const ins of manifest.tests?.inspect ?? []) inspects.push({ cls: ins.class, props: ins.props ?? [] });
      for (const sp of manifest.tests?.spawn ?? []) spawns.push({ cls: sp.class, props: sp.props ?? [] });
      censuses.push(...(manifest.tests?.census ?? []));
      execs.push(...(manifest.tests?.exec ?? []));
      expects.push(...(manifest.tests?.expect ?? []));
    }
    if (existsSync(join(dir, "dist"))) uploadDir = join(dir, "dist");
    else if (existsSync(join(dir, `${modId}.mod`))) uploadDir = dir;
  }
  if (!/^\d+$/.test(modId)) throw new Error(`Invalid mod ID '${modId}'. Pass a numeric mod ID or a mod directory with mod.json.`);

  // Frame: [u32 path len][path][sha256][u32 data len][data] ... [u32 0], deflated.
  let payload = Buffer.alloc(0);
  let uploadFiles = 0;
  if (uploadDir) {
    const rels: string[] = [];
    collectRel(uploadDir, uploadDir, rels);
    const chunks: Buffer[] = [];
    for (const rel of rels) {
      if (rel !== `${modId}.mod` && !rel.startsWith(`${modId}/`)) continue;
      const data = readFileSync(join(uploadDir, rel));
      const pbuf = Buffer.from(rel, "utf8");
      const h = Buffer.alloc(4);
      h.writeUInt32LE(pbuf.length, 0);
      const l = Buffer.alloc(4);
      l.writeUInt32LE(data.length, 0);
      chunks.push(h, pbuf, createHash("sha256").update(data).digest(), l, data);
      uploadFiles++;
      // Every package this build makes is reloaded, so an edit always shows without a list in mod.json.
      // A package can be loaded under both names: /Game/Mods/<id>/<file> (how LoadGameMods loads
      // the PrimalGameData) and /Game/Mods/<folder>/<file> (how the mod's own references name it).
      if (rel.endsWith(".uasset") && rel.startsWith(`${modId}/`)) {
        const file = rel.slice(modId.length + 1, -".uasset".length);
        reloadPkgs.push(`/Game/Mods/${modId}/${file}`);
        if (folder) reloadPkgs.push(`/Game/Mods/${folder}/${file}`);
      }
    }
    chunks.push(Buffer.alloc(4, 0));
    payload = deflateSync(Buffer.concat(chunks), { level: 1 });
  }

  const reqId = `modtest-${process.pid}-${Date.now()}`;
  const reqLines: string[] = [`id ${reqId}`];
  const uniqueReload = [...new Set(reloadPkgs)];
  if (uniqueReload.length > 0) reqLines.push(`unload ${uniqueReload.join(" ")}`);
  reqLines.push(`mount ${modId}`);
  if (base.checkGameData) reqLines.push("gamedata");
  for (const ins of inspects) reqLines.push(`inspect ${ins.cls} ${ins.props.join(" ")}`.trim());
  for (const sp of spawns) reqLines.push(`spawn ${sp.cls} ${sp.props.join(" ")}`.trim());
  for (const c of censuses) reqLines.push(`census ${c}`.trim());
  for (const ex of execs) reqLines.push(`exec ${ex}`);
  return { modId, manifest, reqId, reqBody: `${reqLines.join("\n")}\n`, payload, uploadFiles, expects };
}

// Remote side: one python process per SSH session, serving framed requests from stdin until EOF.
// Request frame: [u32 header len][header json][u32 payload len][payload]; [u32 0] ends the session.
// Reply: one JSON line per request.
const PY_RUNNER = `
import ctypes, hashlib, io, json, os, select, struct, subprocess, sys, time, zlib

mods_root = "/srv/ark/server/ShooterGame/Content/Mods"
reg_path = "/srv/ark/testmaps/registry.json"
stdin = sys.stdin.buffer
libc = ctypes.CDLL("libc.so.6", use_errno=True)

def rx(f, n):
    b = f.read(n)
    if len(b) != n: raise EOFError("eof")
    return b

def reply(obj):
    sys.stdout.write(json.dumps(obj) + "\\n")
    sys.stdout.flush()

def run(h, payload):
    t_start = time.monotonic()
    testmap, req_id, req_body, mod_id = h["testmap"], h["req_id"], h["req_body"], h["mod_id"]
    if not os.path.isfile(reg_path):
        return {"error": f"testmap registry missing; start one with: ark testmap up {testmap} --wait"}
    entry = json.load(open(reg_path)).get("maps", {}).get(testmap)
    if not entry:
        return {"error": f"testmap '{testmap}' not registered; start it with: ark testmap up {testmap} --wait"}
    state_dir = entry["state_dir"]
    log_path = os.path.join("/srv/ark/server/ShooterGame/Saved/Logs", entry["log_file"])
    ready_file = os.path.join(state_dir, "modharness.ready")
    if not os.path.isfile(ready_file):
        return {"error": f"testmap '{testmap}' is not running libmodharness.so (missing {ready_file})"}

    written = skipped = removed = nbytes = 0
    t_u0 = time.monotonic()
    if payload:
        inp = io.BytesIO(zlib.decompress(payload))
        keep = set()
        while True:
            plen = struct.unpack("<I", rx(inp, 4))[0]
            if plen == 0: break
            rel = rx(inp, plen).decode("utf-8")
            dig = rx(inp, 32)
            data = rx(inp, struct.unpack("<I", rx(inp, 4))[0])
            keep.add(rel)
            dst = os.path.join(mods_root, rel)
            if os.path.isfile(dst):
                with open(dst, "rb") as f:
                    if hashlib.sha256(f.read()).digest() == dig:
                        skipped += 1
                        continue
            os.makedirs(os.path.dirname(dst), exist_ok=True)
            with open(dst + ".tmp", "wb") as f: f.write(data)
            os.replace(dst + ".tmp", dst)
            written += 1
            nbytes += len(data)
        mod_dir = os.path.join(mods_root, mod_id)
        if any(r.startswith(mod_id + "/") for r in keep) and os.path.isdir(mod_dir):
            for root, _, files in os.walk(mod_dir):
                for fn in files:
                    full = os.path.join(root, fn)
                    if os.path.relpath(full, mods_root) not in keep:
                        os.remove(full)
                        removed += 1
    upload_ms = (time.monotonic() - t_u0) * 1000.0

    log_pos = os.path.getsize(log_path) if os.path.isfile(log_path) else 0
    # inotify on state_dir before writing the request: no sleeps, no race.
    ifd = libc.inotify_init1(0x800 | 0x80000)
    libc.inotify_add_watch(ifd, state_dir.encode(), 0x80 | 0x08)
    req_dst = os.path.join(state_dir, "modtest.req")
    res_dst = os.path.join(state_dir, "modtest.res")
    t_r0 = time.monotonic()
    with open(req_dst + ".tmp", "w") as f: f.write(req_body)
    os.replace(req_dst + ".tmp", req_dst)
    srv_pid = int(json.load(open(ready_file)).get("pid", 0))
    res_obj = None
    deadline = time.monotonic() + 30.0
    try:
        while time.monotonic() < deadline:
            if os.path.isfile(res_dst):
                try:
                    cand = json.load(open(res_dst))
                    if cand.get("id") == req_id:
                        res_obj = cand
                        break
                except Exception:
                    pass
            if srv_pid > 0:
                try:
                    os.kill(srv_pid, 0)
                except ProcessLookupError:
                    j = subprocess.run(["journalctl", "--user", "-u", entry["unit"], "-n", "12", "--no-pager", "-o", "cat"], capture_output=True, text=True).stdout.strip()
                    return {"error": f"testmap '{testmap}' (pid {srv_pid}) crashed while running test:\\n{j}"}
            # The 0.25 s cap only bounds how late a crash is noticed; the reply wakes us via inotify.
            r, _, _ = select.select([ifd], [], [], max(0.01, min(deadline - time.monotonic(), 0.25)))
            if r:
                try: os.read(ifd, 4096)
                except OSError: pass
    finally:
        os.close(ifd)
    wait_ms = (time.monotonic() - t_r0) * 1000.0
    if res_obj is None:
        return {"error": f"timed out waiting for modharness response on testmap '{testmap}'"}

    log_lines, log_errors = 0, []
    if os.path.isfile(log_path):
        with open(log_path, "r", errors="replace") as f:
            f.seek(log_pos)
            for line in f.read().splitlines():
                clean = line.strip()
                if not clean: continue
                log_lines += 1
                low = clean.lower()
                if any(k in low for k in ("error:", "fatal", "assertion failed", "can't find file", "failed to load", "loglinker:warning")):
                    log_errors.append(clean)
    return {
        "testmap": testmap,
        "upload": {"written": written, "skipped": skipped, "removed": removed, "bytes": nbytes, "ms": round(upload_ms, 1)},
        "wait_ms": round(wait_ms, 1),
        "harness": res_obj,
        "log_lines": log_lines,
        "log_errors": log_errors,
        "remote_total_ms": round((time.monotonic() - t_start) * 1000.0, 1),
    }

reply({"hello": True})
while True:
    try:
        hlen = struct.unpack("<I", rx(stdin, 4))[0]
    except EOFError:
        break
    if hlen == 0: break
    h = json.loads(rx(stdin, hlen))
    payload = rx(stdin, struct.unpack("<I", rx(stdin, 4))[0])
    try:
        reply(run(h, payload))
    except Exception as e:
        reply({"error": f"remote runner: {type(e).__name__}: {e}"})
`;

/** One SSH connection to the VPS that serves any number of mod tests. */
export class ModTestSession {
  private child: ChildProcessWithoutNullStreams;
  private buf = "";
  private waiters: Array<(line: string) => void> = [];
  private closed = false;
  private stderr = "";
  readonly ready: Promise<void>;

  constructor() {
    const cmd = ["python3", "-u", "-c", PY_RUNNER].map(shQuote).join(" ");
    this.child = spawn("ssh", [...SSH_OPTS, SSH_HOST, ...sshCommandArgs(cmd)], { stdio: ["pipe", "pipe", "pipe"] });
    this.child.stdout.setEncoding("utf8");
    this.child.stdout.on("data", (d: string) => {
      this.buf += d;
      let nl: number;
      while ((nl = this.buf.indexOf("\n")) >= 0) {
        const line = this.buf.slice(0, nl);
        this.buf = this.buf.slice(nl + 1);
        this.waiters.shift()?.(line);
      }
    });
    this.child.stderr.setEncoding("utf8");
    this.child.stderr.on("data", (d: string) => (this.stderr += d));
    this.child.on("exit", (code) => {
      this.closed = true;
      const err = JSON.stringify({ error: `SSH session ended (code ${code}): ${this.stderr.trim()}` });
      for (const w of this.waiters.splice(0)) w(err);
    });
    this.ready = this.next().then((line) => {
      const hello = JSON.parse(line);
      if (hello.error) throw new Error(hello.error);
    });
  }

  private next(): Promise<string> {
    return new Promise((res) => this.waiters.push(res));
  }

  get alive() {
    return !this.closed;
  }

  async run(testmap: string, p: PreparedTest): Promise<any> {
    await this.ready;
    const header = Buffer.from(JSON.stringify({ testmap, req_id: p.reqId, req_body: p.reqBody, mod_id: p.modId }), "utf8");
    const lens = Buffer.alloc(4);
    lens.writeUInt32LE(header.length, 0);
    const plen = Buffer.alloc(4);
    plen.writeUInt32LE(p.payload.length, 0);
    const reply = this.next();
    this.child.stdin.write(Buffer.concat([lens, header, plen, p.payload]));
    return JSON.parse(await reply);
  }

  close() {
    if (this.closed) return;
    this.child.stdin.end(Buffer.alloc(4, 0));
  }
}

const c = (code: number, s: string) => (process.stdout.isTTY ? `\x1b[${code}m${s}\x1b[0m` : s);
const PASS = c(32, "PASS");
const FAIL = c(31, "FAIL");

/** Prints the result; returns whether everything passed. */
export function report(p: PreparedTest, parsed: any, opts: TestOptions, totalMs: number): boolean {
  if (parsed.error) {
    console.error(`${FAIL} ${parsed.error}`);
    return false;
  }
  const steps: Array<{ op: string; ok: boolean; ms: number; detail: string }> = parsed.harness?.steps ?? [];
  let allOk = Boolean(parsed.harness?.ok);
  const combined = steps.map((s) => s.detail).join("\n").toLowerCase();
  const missing = p.expects.filter((e) => !combined.includes(e.toLowerCase()));
  if (missing.length) allOk = false;
  if (opts.checkLog && parsed.log_errors?.length > 0) allOk = false;

  console.log(`Mod test ${p.modId} on testmap:${opts.testmap} (total ${(totalMs / 1000).toFixed(2)}s, remote ${parsed.remote_total_ms} ms, roundtrip ${parsed.wait_ms} ms)`);
  if (p.uploadFiles > 0) {
    const u = parsed.upload;
    console.log(`  upload:  ${u.written} changed (${u.bytes} B), ${u.skipped} unchanged, ${u.removed} stale removed, wire ${(p.payload.length / 1024).toFixed(1)} KB (${u.ms} ms)`);
  }
  for (const s of steps) console.log(`  [${s.ok ? PASS : FAIL}] ${s.op.padEnd(9)} ${s.ms.toFixed(1).padStart(6)} ms  ${s.detail}`);
  if (missing.length) console.log(`  [${FAIL}] expect    missing: ${missing.join(", ")}`);
  if (opts.checkLog) {
    if (parsed.log_errors.length === 0) console.log(`  [${PASS}] log       0 errors (${parsed.log_lines} new log lines)`);
    else {
      console.log(`  [${FAIL}] log       ${parsed.log_errors.length} error(s):`);
      for (const l of parsed.log_errors.slice(0, 10)) console.log(`    ${l}`);
    }
  }
  console.log(`\n${allOk ? PASS : FAIL} mod ${p.modId} (${(totalMs / 1000).toFixed(2)}s wall, ${parsed.harness.total_ms} ms game-thread)`);
  return allOk;
}

// GPU-free client check through the DLL's headless mode; only for client-only checks.
function clientHeadlessCheck(p: PreparedTest, testmap: string): boolean {
  const repo = resolve(import.meta.dir, "..", "..");
  const st = sshExec(["/srv/ark/bin/ark", "testmap", "status", testmap, "--json"].map(shQuote).join(" "), { capture: true });
  const info = JSON.parse((st.stdout as string).trim());
  const script = join(TARGET_DIR, `mod-headless-${p.modId}.txt`);
  mkdirSync(TARGET_DIR, { recursive: true });
  const items = (p.manifest?.tests?.client_items ?? []).map((bp) => `cmd cheat GiveItem "${bp}" 1 0 0`);
  writeFileSync(script, ["spawn", `cmd EnableCheats ${info.admin_password}`, ...items, "wait 3", "quit", ""].join("\n"));
  console.log(`  running headless client check (0% GPU) against testmap:${testmap} port ${info.game_port}...`);
  const cr = spawnSync(
    "bun",
    [join(repo, "tools", "bench", "run.ts"), script, "--renderer", "headless", "--no-build", "--connect", `${resolveVpsIp()}:${info.game_port}?Password=${info.server_password}`, "--query-port", String(info.query_port)],
    { cwd: repo, stdio: "inherit" }
  );
  console.log(`  [${cr.status === 0 ? PASS : FAIL}] client    headless run exited ${cr.status}`);
  return cr.status === 0;
}

/** One test from start to printed result over an existing (or a fresh) session. */
export async function runOnce(target: string, opts: TestOptions, session?: ModTestSession, t0 = performance.now()): Promise<boolean> {
  const p = prepareTest(target, opts);
  const own = session ?? new ModTestSession();
  try {
    const parsed = await own.run(opts.testmap, p);
    let ok = report(p, parsed, opts, Math.round(performance.now() - t0));
    if (ok && opts.clientHeadless) ok = clientHeadlessCheck(p, opts.testmap);
    return ok;
  } finally {
    if (!session) own.close();
  }
}

if (import.meta.main) {
  const args = process.argv.slice(2);
  if (args.length === 0 || args[0] === "-h" || args[0] === "--help") {
    console.log(`Usage:
  bun tools/mod/test.ts <mod-id-or-dir> [--testmap modtest] [--reload <pkgs>]
    [--inspect <class> [props]] [--spawn <class> [props]] [--census [filter]]
    [--exec <cmd>] [--expect <substr>] [--client-headless]`);
    process.exit(1);
  }
  const ok = await runOnce(args[0], parseTestArgs(args.slice(1)));
  process.exit(ok ? 0 : 1);
}
