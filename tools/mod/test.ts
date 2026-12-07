#!/usr/bin/env bun
// Fast warm-server mod test runner: live-mounts a mod into a running VPS testmap in seconds (no restart), runs reflection/spawn/census/log checks, and reports pass/fail with per-stage timings.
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
 *   --inspect <class> [prop,...]   load class via StaticLoadClass and inspect CDO properties
 *   --spawn <class> [prop,...]     spawn actor in live UWorld, read live + status stats, destroy
 *   --census [filter]              verify live wild/tamed dino census
 *   --exec <cmd>                   run UE4 StaticExec / GetAllState / GetAll / ListDinos
 *   --expect <substr>              assert combined test output contains <substr> (repeatable)
 *   --no-gamedata                  skip automatic UPrimalGameData reflection check
 *   --no-log-check                 skip server log error scan
 *   --client-headless              also run GPU-free headless client join check via tools/bench/run.ts
 */
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { basename, join, resolve } from "node:path";
import { deflateSync } from "node:zlib";
import { shQuote, sshExec } from "../vps";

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

function usage(): never {
  console.log(`Usage:
  bun tools/mod/test.ts <mod-id-or-dir> [--testmap modtest] [--reload <pkgs>]
    [--inspect <class> [props]] [--spawn <class> [props]] [--census [filter]]
    [--exec <cmd>] [--expect <substr>] [--client-headless]`);
  process.exit(1);
}

const args = process.argv.slice(2);
if (args.length === 0 || args[0] === "-h" || args[0] === "--help") usage();

const targetArg = args[0];
let testmap = "modtest";
const reloadPkgs: string[] = [];
const inspects: Array<{ cls: string; props: string[] }> = [];
const spawns: Array<{ cls: string; props: string[] }> = [];
const censuses: string[] = [];
const execs: string[] = [];
const expects: string[] = [];
let checkGameData = true;
let checkLog = true;
let clientHeadless = false;

for (let i = 1; i < args.length; i++) {
  const a = args[i];
  if (a === "--testmap" && i + 1 < args.length) testmap = args[++i];
  else if (a === "--reload" && i + 1 < args.length) reloadPkgs.push(...args[++i].split(",").filter(Boolean));
  else if (a === "--inspect" && i + 1 < args.length) {
    const cls = args[++i];
    const props = i + 1 < args.length && !args[i + 1].startsWith("--") ? args[++i].split(",").filter(Boolean) : [];
    inspects.push({ cls, props });
  } else if (a === "--spawn" && i + 1 < args.length) {
    const cls = args[++i];
    const props = i + 1 < args.length && !args[i + 1].startsWith("--") ? args[++i].split(",").filter(Boolean) : [];
    spawns.push({ cls, props });
  } else if (a === "--census") {
    const filter = i + 1 < args.length && !args[i + 1].startsWith("--") ? args[++i] : "";
    censuses.push(filter);
  } else if (a === "--exec" && i + 1 < args.length) execs.push(args[++i]);
  else if (a === "--expect" && i + 1 < args.length) expects.push(args[++i]);
  else if (a === "--no-gamedata") checkGameData = false;
  else if (a === "--no-log-check") checkLog = false;
  else if (a === "--client-headless") clientHeadless = true;
  else {
    console.error(`Unknown option: ${a}`);
    usage();
  }
}

const t0 = performance.now();
let modId = targetArg;
let manifest: ModManifest | null = null;
let uploadDir: string | null = null;

if (existsSync(targetArg) && statSync(targetArg).isDirectory()) {
  const dir = resolve(targetArg);
  const manifestPath = join(dir, "mod.json");
  if (existsSync(manifestPath)) {
    manifest = JSON.parse(readFileSync(manifestPath, "utf8").replace(/^\uFEFF/, "")) as ModManifest;
    modId = String(manifest.id);
    if (manifest.tests?.reload_packages) reloadPkgs.push(...manifest.tests.reload_packages);
    for (const ins of manifest.tests?.inspect ?? []) inspects.push({ cls: ins.class, props: ins.props ?? [] });
    for (const sp of manifest.tests?.spawn ?? []) spawns.push({ cls: sp.class, props: sp.props ?? [] });
    for (const c of manifest.tests?.census ?? []) censuses.push(c);
    for (const ex of manifest.tests?.exec ?? []) execs.push(ex);
    for (const exp of manifest.tests?.expect ?? []) expects.push(exp);
  }
  const distDir = join(dir, "dist");
  if (existsSync(distDir)) uploadDir = distDir;
  else if (existsSync(join(dir, `${modId}.mod`))) uploadDir = dir;
}

if (!/^\d+$/.test(modId)) {
  console.error(`Invalid mod ID '${modId}'. Pass a numeric mod ID or a mod directory with mod.json.`);
  process.exit(1);
}

// Pack any local cooked mod files (dist/<id>.mod + dist/<id>/**) into a deflated delta stream.
function collectRel(baseDir: string, cur: string, out: string[]) {
  for (const e of readdirSync(cur, { withFileTypes: true })) {
    const p = join(cur, e.name);
    if (e.isDirectory()) collectRel(baseDir, p, out);
    else if (e.isFile()) out.push(p.slice(baseDir.length + 1).replace(/\\/g, "/"));
  }
}

let payload = Buffer.alloc(0);
let uploadFiles = 0;
let rawUploadBytes = 0;
if (uploadDir) {
  const rels: string[] = [];
  collectRel(uploadDir, uploadDir, rels);
  const chunks: Buffer[] = [];
  for (const rel of rels) {
    if (rel !== `${modId}.mod` && !rel.startsWith(`${modId}/`)) continue;
    const data = readFileSync(join(uploadDir, rel));
    const pbuf = Buffer.from(rel, "utf8");
    const dig = createHash("sha256").update(data).digest();
    const h = Buffer.alloc(4);
    h.writeUInt32LE(pbuf.length, 0);
    const l = Buffer.alloc(4);
    l.writeUInt32LE(data.length, 0);
    chunks.push(h, pbuf, dig, l, data);
    uploadFiles++;
    rawUploadBytes += data.length;
  }
  chunks.push(Buffer.alloc(4, 0));
  payload = deflateSync(Buffer.concat(chunks), { level: 1 });
}

const reqId = `modtest-${process.pid}-${Date.now()}`;
const reqLines: string[] = [`id ${reqId}`];
if (reloadPkgs.length > 0) reqLines.push(`unload ${reloadPkgs.join(" ")}`);
reqLines.push(`mount ${modId}`);
if (checkGameData) reqLines.push("gamedata");
for (const ins of inspects) reqLines.push(`inspect ${ins.cls} ${ins.props.join(" ")}`.trim());
for (const sp of spawns) reqLines.push(`spawn ${sp.cls} ${sp.props.join(" ")}`.trim());
for (const c of censuses) reqLines.push(`census ${c}`.trim());
for (const ex of execs) reqLines.push(`exec ${ex}`);
const reqBody = `${reqLines.join("\n")}\n`;

// Single SSH session: unpack changed mod files -> snapshot log -> write modtest.req -> inotify wait for modtest.res -> read log delta.
const pyRunner = `
import ctypes, hashlib, io, json, os, select, struct, sys, time, zlib

testmap = sys.argv[1]
req_id = sys.argv[2]
req_body = sys.argv[3]
has_payload = sys.argv[4] == "1"

t_start = time.monotonic()
mods_root = "/srv/ark/server/ShooterGame/Content/Mods"
reg_path = "/srv/ark/testmaps/registry.json"
if not os.path.isfile(reg_path):
    print(json.dumps({"error": f"testmap registry missing; start one with: ark testmap up {testmap} --wait"}))
    sys.exit(2)
reg = json.load(open(reg_path))
entry = reg.get("maps", {}).get(testmap)
if not entry:
    print(json.dumps({"error": f"testmap '{testmap}' not registered; start it with: ark testmap up {testmap} --wait"}))
    sys.exit(2)

state_dir = entry["state_dir"]
log_path = os.path.join("/srv/ark/server/ShooterGame/Saved/Logs", entry["log_file"])
ready_file = os.path.join(state_dir, "modharness.ready")
if not os.path.isfile(ready_file):
    print(json.dumps({"error": f"testmap '{testmap}' is not running libmodharness.so (missing {ready_file})"}))
    sys.exit(2)

upload_written = 0
upload_skipped = 0
upload_bytes = 0
t_u0 = time.monotonic()
if has_payload:
    raw = zlib.decompress(sys.stdin.buffer.read())
    inp = io.BytesIO(raw)
    def rx(n):
        b = inp.read(n)
        if len(b) != n: raise EOFError("eof")
        return b
    while True:
        plen = struct.unpack("<I", rx(4))[0]
        if plen == 0: break
        rel = rx(plen).decode("utf-8")
        dig = rx(32)
        dlen = struct.unpack("<I", rx(4))[0]
        data = rx(dlen)
        dst = os.path.join(mods_root, rel)
        if os.path.isfile(dst):
            with open(dst, "rb") as f:
                if hashlib.sha256(f.read()).digest() == dig:
                    upload_skipped += 1
                    continue
        os.makedirs(os.path.dirname(dst), exist_ok=True)
        tmp = dst + ".tmp"
        with open(tmp, "wb") as f: f.write(data)
        os.replace(tmp, dst)
        upload_written += 1
        upload_bytes += dlen
upload_ms = (time.monotonic() - t_u0) * 1000.0

log_pos = os.path.getsize(log_path) if os.path.isfile(log_path) else 0

# Set up inotify on state_dir BEFORE writing modtest.req (zero sleeps, zero race).
libc = ctypes.CDLL("libc.so.6", use_errno=True)
IN_MOVED_TO = 0x80
IN_CLOSE_WRITE = 0x08
ifd = libc.inotify_init1(0x800 | 0x80000) # IN_NONBLOCK | IN_CLOEXEC
wd = libc.inotify_add_watch(ifd, state_dir.encode(), IN_MOVED_TO | IN_CLOSE_WRITE)

req_tmp = os.path.join(state_dir, "modtest.req.tmp")
req_dst = os.path.join(state_dir, "modtest.req")
res_dst = os.path.join(state_dir, "modtest.res")
t_r0 = time.monotonic()
with open(req_tmp, "w") as f:
    f.write(req_body)
os.replace(req_tmp, req_dst)

ready_info = json.load(open(ready_file))
srv_pid = int(ready_info.get("pid", 0))

res_obj = None
deadline = time.monotonic() + 30.0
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
            os.close(ifd)
            import subprocess
            j = subprocess.run(["journalctl", "--user", "-u", entry["unit"], "-n", "12", "--no-pager", "-o", "cat"], capture_output=True, text=True).stdout.strip()
            print(json.dumps({"error": f"testmap '{testmap}' (pid {srv_pid}) crashed while running test:\\n{j}"}))
            sys.exit(1)
    rem = max(0.01, deadline - time.monotonic())
    rlist, _, _ = select.select([ifd], [], [], min(rem, 0.25))
    if rlist:
        try: os.read(ifd, 4096)
        except OSError: pass

os.close(ifd)
wait_ms = (time.monotonic() - t_r0) * 1000.0

if res_obj is None:
    print(json.dumps({"error": f"timed out waiting for modharness response on testmap '{testmap}'"}))
    sys.exit(1)

log_lines = []
log_errors = []
if os.path.isfile(log_path):
    with open(log_path, "r", errors="replace") as f:
        f.seek(log_pos)
        for line in f.read().splitlines():
            clean = line.strip()
            if not clean: continue
            log_lines.append(clean)
            low = clean.lower()
            if any(k in low for k in ("error:", "fatal", "assertion failed", "can't find file", "failed to load", "loglinker:warning")):
                log_errors.append(clean)

out = {
    "testmap": testmap,
    "upload": {"written": upload_written, "skipped": upload_skipped, "bytes": upload_bytes, "ms": round(upload_ms, 1)},
    "wait_ms": round(wait_ms, 1),
    "harness": res_obj,
    "log_lines": len(log_lines),
    "log_errors": log_errors,
    "remote_total_ms": round((time.monotonic() - t_start) * 1000.0, 1),
}
print(json.dumps(out))
`;

const remoteCmd = ["python3", "-c", pyRunner, testmap, reqId, reqBody, payload.length > 0 ? "1" : "0"].map(shQuote).join(" ");
const r = sshExec(remoteCmd, { input: payload.length > 0 ? payload : undefined, capture: true });
const totalMs = Math.round(performance.now() - t0);

if (r.status !== 0 && !r.stdout?.trim()) {
  console.error(r.stderr || `SSH failed with code ${r.status}`);
  process.exit(r.status ?? 1);
}

let parsed: any;
try {
  parsed = JSON.parse((r.stdout as string).trim());
} catch {
  console.error("Unexpected VPS response:\n", r.stdout, r.stderr);
  process.exit(1);
}

if (parsed.error) {
  console.error(`\x1b[31mFAIL\x1b[0m ${parsed.error}`);
  process.exit(1);
}

const steps: Array<{ op: string; ok: boolean; ms: number; detail: string }> = parsed.harness?.steps ?? [];
let allOk = Boolean(parsed.harness?.ok);
const combined = steps.map((s) => s.detail).join("\n");

const missingExpects: string[] = [];
for (const exp of expects) {
  if (!combined.toLowerCase().includes(exp.toLowerCase())) {
    allOk = false;
    missingExpects.push(exp);
  }
}
if (checkLog && parsed.log_errors?.length > 0) {
  allOk = false;
}

console.log(`Mod test ${modId} on testmap:${testmap} (total ${(totalMs / 1000).toFixed(2)}s, remote ${parsed.remote_total_ms} ms, roundtrip ${parsed.wait_ms} ms)`);
if (uploadFiles > 0) {
  console.log(
    `  upload:  ${parsed.upload.written} changed (${parsed.upload.bytes} B), ${parsed.upload.skipped} unchanged, wire ${(payload.length / 1024).toFixed(1)} KB (${parsed.upload.ms} ms)`
  );
}
for (const s of steps) {
  const tag = s.ok ? "\x1b[32mPASS\x1b[0m" : "\x1b[31mFAIL\x1b[0m";
  console.log(`  [${tag}] ${s.op.padEnd(9)} ${s.ms.toFixed(1).padStart(6)} ms  ${s.detail}`);
}
if (missingExpects.length > 0) {
  console.log(`  [\x1b[31mFAIL\x1b[0m] expect    missing: ${missingExpects.join(", ")}`);
}
if (checkLog) {
  if (parsed.log_errors.length === 0) {
    console.log(`  [\x1b[32mPASS\x1b[0m] log       0 errors (${parsed.log_lines} new log lines)`);
  } else {
    console.log(`  [\x1b[31mFAIL\x1b[0m] log       ${parsed.log_errors.length} error(s):`);
    for (const l of parsed.log_errors.slice(0, 10)) console.log(`    ${l}`);
  }
}

// Optional GPU-free client check via DLL headless mode (only for client-only checks).
if (allOk && clientHeadless) {
  const repo = resolve(import.meta.dir, "..", "..");
  const stRes = sshExec(["/srv/ark/bin/ark", "testmap", "status", testmap, "--json"].map(shQuote).join(" "), { capture: true });
  const info = JSON.parse((stRes.stdout as string).trim());
  const script = join(repo, "target", `mod-headless-${modId}.txt`);
  mkdirSync(join(repo, "target"), { recursive: true });
  const items = (manifest?.tests?.client_items ?? []).map((bp) => `cmd cheat GiveItem "${bp}" 1 0 0`);
  writeFileSync(script, ["spawn", `cmd EnableCheats ${info.admin_password}`, ...items, "wait 3", "quit", ""].join("\n"));
  console.log(`  running headless client check (0% GPU) against testmap:${testmap} port ${info.game_port}...`);
  const cr = spawnSync(
    "bun",
    [
      join(repo, "tools", "bench", "run.ts"),
      script,
      "--renderer",
      "headless",
      "--no-build",
      "--connect",
      `77.216.152.253:${info.game_port}?Password=${info.server_password}`,
      "--query-port",
      String(info.query_port),
    ],
    { cwd: repo, stdio: "inherit" }
  );
  if (cr.status !== 0) {
    allOk = false;
    console.log(`  [\x1b[31mFAIL\x1b[0m] client    headless run exited ${cr.status}`);
  } else {
    console.log(`  [\x1b[32mPASS\x1b[0m] client    headless client verified`);
  }
}

console.log(`\n${allOk ? "\x1b[32mPASS\x1b[0m" : "\x1b[31mFAIL\x1b[0m"} mod ${modId} (${(totalMs / 1000).toFixed(2)}s wall, ${parsed.harness.total_ms} ms game-thread)`);
process.exit(allOk ? 0 : 1);
