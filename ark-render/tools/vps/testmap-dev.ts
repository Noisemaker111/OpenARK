// The testmap dev loop as verbs: swap a library from this checkout and print the hot swap it
// triggered, status with password/ports/sha vs live/tick Hz, an on-demand cold reclaim, give,
// snapshot, renew, remask, restart and fleet. Dec 14: one worker ran 145 `vps sh` calls (cp/mv of
// .so files, journalctl greps by pid, registry reads by inline python) because none of these existed.
import { spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdirSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { DEFAULT_VPS_IP } from "../lib/env.ts";
import { ARK_BIN, REPO, shQuote, sshRun } from "../lib/ssh.ts";
import { formatDuration, readTestmapLease, recordTestmapLease, defaultRigHome, currentBranch } from "../../../tools/accept/lease.ts";
import { runBuild } from "./build.ts";
import { callerPath } from "./host-files.ts";
import { assertTestmapName, buildRemoteLeaseArmScript } from "./testmap.ts";

/** Python helpers every remote waiter shares: inotify on one directory, woken by writes and renames. */
const PY_INOTIFY = `import ctypes, json, os, select, sys, time, hashlib, subprocess
libc = ctypes.CDLL("libc.so.6", use_errno=True)
def wait_dir(path, pred, timeout_s):
    """Calls pred() now and after every IN_CLOSE_WRITE/IN_MOVED_TO/IN_CREATE in path until it returns non-None or timeout."""
    fd = libc.inotify_init1(0o0004000)
    libc.inotify_add_watch(fd, path.encode(), 0x08 | 0x80 | 0x100)
    end = time.time() + timeout_s
    try:
        while True:
            v = pred()
            if v is not None:
                return v
            rem = end - time.time()
            if rem <= 0:
                return None
            r, _, _ = select.select([fd], [], [], min(rem, 5.0))
            if r:
                try: os.read(fd, 65536)
                except BlockingIOError: pass
    finally:
        os.close(fd)
def lj(p):
    try:
        with open(p) as f: return json.load(f)
    except Exception: return None
def sha(p):
    try:
        h = hashlib.sha256()
        with open(p, "rb") as f:
            for b in iter(lambda: f.read(1 << 20), b""): h.update(b)
        return h.hexdigest()
    except Exception: return None
`;

function py(body: string, args: string[] = []): string {
  const b64 = Buffer.from(`${PY_INOTIFY}\n${body}`, "utf8").toString("base64");
  return `printf '%s' ${shQuote(b64)} | base64 -d > /tmp/vps-py.$$ && python3 /tmp/vps-py.$$ ${args.map(shQuote).join(" ")}; rc=$?; rm -f /tmp/vps-py.$$; exit $rc`;
}

function lastJson<T>(out: string): T | null {
  const line = out.trim().split(/\r?\n/).reverse().find((l) => l.trim().startsWith("{"));
  try {
    return line ? (JSON.parse(line) as T) : null;
  } catch {
    return null;
  }
}

export interface Receipt {
  sha256?: string;
  gen?: number;
  pid?: number;
  ok?: boolean;
  hot_swapped?: boolean;
  swap_ms?: number;
  load_ms?: number;
  at?: number;
  error?: string;
}

export interface TestmapInfo {
  name: string;
  state: string;
  pid: number | null;
  owner: string;
  map: string;
  dir: string;
  state_dir: string;
  game_port: number;
  query_port: number;
  rcon_port: number;
  server_password: string;
  admin_password: string;
  mods: string[];
  source_save_map: string | null;
  save_dir_name: string;
  log_file: string;
  mask: string | null;
  chained: boolean;
  libs: Record<string, { file: string | null; loaded: Receipt | null; live: string | null }>;
  tick: { hz: number | null; target_hz: number | null; age_s: number | null; source: string } | null;
  lease: { owner?: string; branch?: string; expires?: string; pid?: number | null } | null;
  stopped: string | null;
}

/** Remote python printing one testmap's facts as JSON (registry, unit, receipts, live shas, tick rate, lease). */
export function infoScript(name: string): string {
  return py(
    `name = sys.argv[1]
reg = (lj("/srv/ark/testmaps/registry.json") or {}).get("maps", {})
e = reg.get(name)
if not e:
    print(json.dumps({"error": f"no testmap called {name}", "names": sorted(reg)})); sys.exit(2)
unit = e.get("unit") or f"ark-test-{name}.service"
st = subprocess.run(["systemctl", "--user", "is-active", unit], capture_output=True, text=True).stdout.strip() or "inactive"
pid = subprocess.run(["systemctl", "--user", "show", "-p", "MainPID", "--value", unit], capture_output=True, text=True).stdout.strip()
d, sd, m = e["dir"], e["state_dir"], e.get("map") or "TheIsland"
mask = None
try:
    for l in open(os.path.join(d, "run-inner.sh")):
        if l.startswith("export ARKFIX_MASK="): mask = l.split("=", 1)[1].strip().strip("'\\"")
except Exception: pass
chained = os.path.isfile(os.path.join(d, "liblivemods.real.so"))
def live(f):
    p = f"/srv/ark/maps/{m}/{f}"
    return sha(p if os.path.isfile(p) else f"/srv/ark/bin/{f}")
libs = {
    "arkfix": {"file": sha(os.path.join(d, "libarkfix.so")), "loaded": lj(os.path.join(sd, "arkfix-loaded.json")), "live": live("libarkfix.so")},
    "livemods": {"file": sha(os.path.join(d, "liblivemods.real.so" if chained else "liblivemods.so")), "loaded": lj(os.path.join(sd, "livemods-loaded.json")), "live": live("liblivemods.so")},
}
tick = None
t = lj(os.path.join(sd, "telemetry-latest.json"))
if t and t.get("tick"):
    tick = {"hz": t["tick"].get("tick_hz"), "target_hz": t["tick"].get("target_hz"), "age_s": round(time.time() - t.get("timestamp_ms", 0) / 1000.0, 1), "source": "telemetry-latest.json"}
else:
    try:
        with open(os.path.join(sd, "server-diag.jsonl"), "rb") as f:
            f.seek(0, 2); f.seek(max(0, f.tell() - 65536))
            for l in reversed(f.read().decode("utf-8", "replace").splitlines()):
                if '"heartbeat"' in l:
                    h = json.loads(l); tick = {"hz": h.get("tick_hz"), "target_hz": None, "age_s": None, "source": "server-diag heartbeat"}; break
    except Exception: pass
stopped = None
try: stopped = open(os.path.join(d, "stopped.txt")).read().strip()
except Exception: pass
lease = lj(os.path.join(d, "lease.json"))
print(json.dumps({"name": name, "state": st, "pid": int(pid) if pid.isdigit() and int(pid) > 0 else None, "owner": (lease or {}).get("owner") or e.get("owner"),
  "map": m, "dir": d, "state_dir": sd, "game_port": e.get("game_port"), "query_port": e.get("query_port"), "rcon_port": e.get("rcon_port"),
  "server_password": e.get("server_password", ""), "admin_password": e.get("admin_password", ""), "mods": e.get("mods") or [],
  "source_save_map": e.get("source_save_map"), "save_dir_name": e.get("save_dir_name"), "log_file": e.get("log_file"), "mask": mask,
  "chained": chained, "libs": libs, "tick": tick, "lease": lease, "stopped": stopped}))
`,
    [name],
  );
}

export async function testmapInfo(name: string): Promise<TestmapInfo> {
  assertTestmapName(name);
  const r = await sshRun(infoScript(name), { capture: true });
  const j = lastJson<TestmapInfo & { error?: string; names?: string[] }>(String(r.stdout));
  if (!j) throw new Error(`testmap ${name}: no answer from the host (exit ${r.status}): ${String(r.stderr).trim().slice(-300)}`);
  if (j.error) throw new Error(`${j.error}; testmaps: ${(j.names ?? []).join(" ") || "none"}`);
  return j;
}

const short = (s: string | null | undefined) => (s ? s.slice(0, 12) : "missing");

/** The text `testmap status` prints: how to join, tick rate, and each library's loaded build against live's. */
export function formatTestmapInfo(t: TestmapInfo, nowMs = Date.now()): string {
  const exp = t.lease?.expires ? Math.floor((Date.parse(t.lease.expires) - nowMs) / 1000) : null;
  const expStr = exp === null ? "no lease" : exp > 0 ? `expires in ${formatDuration(exp)}` : `lease expired ${formatDuration(-exp)} ago`;
  const lines = [
    `testmap ${t.name}: ${t.state}${t.pid ? ` pid ${t.pid}` : ""}, owner ${t.owner}${t.lease?.branch ? ` (${t.lease.branch})` : ""}, ${t.map}, ${expStr}`,
    `  join:     game join ${DEFAULT_VPS_IP}:${t.query_port} --password ${t.server_password}   (ports game=${t.game_port} raw=${t.game_port + 1} query=${t.query_port} rcon=${t.rcon_port}, admin ${t.admin_password})`,
    `  tick:     ${t.tick?.hz != null ? `${t.tick.hz.toFixed(1)} Hz` : "unknown"}${t.tick?.target_hz ? ` (target ${t.tick.target_hz})` : ""}${t.tick?.age_s != null ? `, ${t.tick.age_s} s old` : ""}${t.tick?.hz != null && t.tick.hz < 20 ? "  << idle rate: sims step the world slowly" : ""}`,
  ];
  for (const kind of ["arkfix", "livemods"] as const) {
    const l = t.libs[kind]!;
    const loaded = l.loaded?.sha256 ?? null;
    const vsLive = !loaded ? "" : loaded === l.live ? " = live" : ` (live runs ${short(l.live)})`;
    const vsFile = l.file && loaded && l.file !== loaded ? `; file on disk is ${short(l.file)}, not loaded yet` : "";
    const err = l.loaded?.ok === false ? `; FAILED: ${l.loaded.error ?? "see logs"}` : "";
    lines.push(`  ${kind.padEnd(9)} ${loaded ? `${short(loaded)} gen ${l.loaded?.gen ?? "?"}` : `not loaded (file ${short(l.file)})`}${vsLive}${vsFile}${err}${kind === "livemods" && t.chained ? " [modharness chains liblivemods.real.so]" : ""}`);
  }
  lines.push(`  mask:     ${t.mask ?? "default (no ARKFIX_MASK)"}`);
  lines.push(`  save:     ${t.save_dir_name}${t.source_save_map ? ` (copied from ${t.source_save_map})` : " (fresh world)"}; mods ${t.mods.length ? t.mods.join(",") : "none"}`);
  lines.push(`  logs:     openark vps logs ${t.name} [--grep <re>] | --game-log (${t.log_file})`);
  if (t.stopped) lines.push(`  stopped:  ${t.stopped}`);
  return lines.join("\n");
}

/** Remote python: waits (inotify on the state dir) until `<file>` names sha `want`, or its gen passes `gen0` with an error. */
export function waitReceiptScript(stateDir: string, file: string, want: string, gen0: number, timeoutS: number): string {
  return py(
    `sd, f, want, gen0, tmo = sys.argv[1], sys.argv[2], sys.argv[3], int(sys.argv[4]), float(sys.argv[5])
t0 = time.time()
def done():
    r = lj(os.path.join(sd, f))
    if not r: return None
    if r.get("sha256") == want or (r.get("gen", 0) > gen0 and r.get("ok") is False): return r
    return None
r = wait_dir(sd, done, tmo)
print(json.dumps({"receipt": r, "waited_s": round(time.time() - t0, 2)}))
sys.exit(0 if r and r.get("ok") is not False else 1)
`,
    [stateDir, file, want, String(gen0), String(timeoutS)],
  );
}

export interface SwapOpts {
  so?: string;
  profile: "--fast" | "--release";
  handover: boolean;
  timeoutS: number;
}

export function parseSwapArgs(args: string[]): { name: string; kind: "arkfix" | "livemods"; opts: SwapOpts } | string {
  const pos: string[] = [];
  const opts: SwapOpts = { profile: "--fast", handover: false, timeoutS: 120 };
  for (let i = 0; i < args.length; i++) {
    const a = args[i]!;
    if (a === "--so" && args[i + 1]) opts.so = args[++i];
    else if (a === "--release") opts.profile = "--release";
    else if (a === "--fast") opts.profile = "--fast";
    else if (a === "--handover") opts.handover = true;
    else if (a === "--timeout" && args[i + 1]) opts.timeoutS = Number(args[++i]);
    else if (a.startsWith("-")) return `unknown option for testmap swap: ${a}`;
    else pos.push(a);
  }
  const [name, kind] = pos;
  if (!name || (kind !== "arkfix" && kind !== "livemods") || pos.length > 2) return "usage: openark vps testmap swap <name> arkfix|livemods [--so <host .so>] [--release] [--handover] [--timeout 120]";
  return { name, kind, opts };
}

/**
 * `testmap swap <name> arkfix|livemods`: builds this checkout's library (or takes `--so`), installs it
 * atomically where the testmap loads it (`liblivemods.real.so` when modharness chains it), and waits by
 * event for the testmap's own receipt to name the new sha: the line it prints is the hot swap it caused.
 */
export async function swapTestmap(name: string, kind: "arkfix" | "livemods", opts: SwapOpts): Promise<number> {
  const t0 = Date.now();
  const before = await testmapInfo(name);
  const file = kind === "arkfix" ? "libarkfix.so" : before.chained ? "liblivemods.real.so" : "liblivemods.so";
  const dst = `${before.dir}/${file}`;
  const receipt = kind === "arkfix" ? "arkfix-loaded.json" : "livemods-loaded.json";
  const old = before.libs[kind]!.loaded;
  if (before.state !== "active") console.error(`[testmap] ${name} is ${before.state}: the library is installed for its next boot`);
  if (opts.so) {
    const r = await sshRun(`set -e; cp ${shQuote(opts.so)} ${shQuote(`${dst}.new`)}; mv -f ${shQuote(`${dst}.new`)} ${shQuote(dst)}`);
    if (r.status !== 0) return r.status ?? 1;
  } else {
    console.log(`[testmap] building ${kind} (${opts.profile.slice(2)}) from this checkout into ${dst}`);
    const rc = await runBuild([kind, opts.profile, "--install-to", dst]);
    if (rc !== 0) return rc;
  }
  const want = String((await sshRun(`sha256sum ${shQuote(dst)} | cut -c1-64`, { capture: true })).stdout).trim();
  if (!/^[0-9a-f]{64}$/.test(want)) {
    console.error(`[testmap] could not read ${dst} after install`);
    return 1;
  }
  if (old?.sha256 === want) {
    console.log(`[testmap] ${name} already runs ${kind} ${short(want)} (gen ${old.gen}); nothing to swap`);
  } else if (before.state === "active" && !(kind === "livemods" && before.chained)) {
    console.log(`[testmap] installed ${file} ${short(want)}; this triggers a live hot swap of pid ${before.pid} (was ${short(old?.sha256)} gen ${old?.gen ?? "?"})`);
    const r = await sshRun(waitReceiptScript(before.state_dir, receipt, want, old?.gen ?? 0, opts.timeoutS), { capture: true });
    const res = lastJson<{ receipt: Receipt | null; waited_s: number }>(String(r.stdout));
    const got = res?.receipt;
    if (!got) {
      console.error(`[testmap] ${name} did not load ${kind} ${short(want)} within ${opts.timeoutS} s; read openark vps logs ${name} --grep '${kind}'`);
      return 1;
    }
    if (got.ok === false) {
      console.error(`[testmap] ${name} REFUSED ${kind} ${short(want)} (gen ${got.gen}): ${got.error ?? "see openark vps logs " + name}`);
      return 1;
    }
    const ms = kind === "arkfix" ? got.swap_ms : got.load_ms;
    console.log(`[testmap] hot swap of pid ${got.pid ?? before.pid}: ${kind} gen ${old?.gen ?? 0} -> ${got.gen}, ${short(old?.sha256)} -> ${short(want)}${ms != null ? `, ${Number(ms).toFixed(1)} ms in the game` : ""}; loaded ${res!.waited_s} s after install, ${((Date.now() - t0) / 1000).toFixed(1)} s total`);
  } else if (kind === "livemods" && before.chained) {
    console.log(`[testmap] installed liblivemods.real.so ${short(want)}; modharness reloads its chained livemods when the file changes (openark vps logs ${name} --grep chain)`);
  }
  if (opts.handover) {
    console.log(`[testmap] seamless handover of ${name} (ark gate handover)`);
    const r = await sshRun([ARK_BIN, "gate", "handover", name].map(shQuote).join(" "));
    if (r.status !== 0) return r.status ?? 1;
  }
  return 0;
}

/** Remote python: asks arkfix for one cold reclaim pass now (`ram-reclaim.req`) and waits for `ram-reclaim.res`. */
export function reclaimScript(stateDir: string, observeS: number, timeoutS: number): string {
  return py(
    `sd, obs, tmo = sys.argv[1], int(sys.argv[2]), float(sys.argv[3])
res = os.path.join(sd, "ram-reclaim.res")
m0 = os.path.getmtime(res) if os.path.exists(res) else 0
with open(os.path.join(sd, "ram-reclaim.req.tmp"), "w") as f: f.write(f"{obs}\\n")
os.rename(os.path.join(sd, "ram-reclaim.req.tmp"), os.path.join(sd, "ram-reclaim.req"))
r = wait_dir(sd, lambda: lj(res) if os.path.exists(res) and os.path.getmtime(res) > m0 else None, tmo)
print(json.dumps({"result": r, "req_left": os.path.exists(os.path.join(sd, "ram-reclaim.req"))}))
sys.exit(0 if r else 1)
`,
    [stateDir, String(observeS), String(timeoutS)],
  );
}

/** Parses `ListPlayers` RCON output ("0. Name, 76561198000000000") into players. */
export function parseListPlayers(out: string): { name: string; steamId: string }[] {
  return [...out.matchAll(/^\s*\d+\.\s*(.+?),\s*(\d{15,20})\s*$/gm)].map((m) => ({ name: m[1]!.trim(), steamId: m[2]! }));
}

/** The in-game player id in a `GetPlayerIDForSteamID` reply ("PlayerID: 123456789"). */
export function parsePlayerId(out: string, steamId: string): string | null {
  const m = out.match(/PlayerID[:\s]+(\d+)/i);
  if (m) return m[1]!;
  const nums = [...out.matchAll(/\b(\d{6,12})\b/g)].map((x) => x[1]!).filter((n) => n !== steamId);
  return nums[0] ?? null;
}

/** The admin command that gives `item` (a blueprint path or an item number) to in-game player `pid`. */
export function giveCommand(pid: string, item: string, qty: number, quality: number, blueprint: boolean): string {
  if (/^\d+$/.test(item)) return `GiveItemNumToPlayer ${pid} ${item} ${qty} ${quality} ${blueprint ? 1 : 0}`;
  const path = item.startsWith("Blueprint'") ? item : `Blueprint'${item}'`;
  return `GiveItemToPlayer ${pid} "${path}" ${qty} ${quality} ${blueprint ? 1 : 0}`;
}

async function arkRun(name: string, command: string): Promise<string> {
  const r = await sshRun([ARK_BIN, "run", name, command].map(shQuote).join(" "), { capture: true });
  return `${String(r.stdout)}${String(r.stderr)}`.trim();
}

/** `testmap give <name> <blueprint|item-num> [--qty N] [--quality Q] [--bp] [--player <name|steamid>]` */
export async function giveItem(args: string[]): Promise<number> {
  const pos: string[] = [];
  let qty = 1;
  let quality = 0;
  let bp = false;
  let player: string | undefined;
  for (let i = 0; i < args.length; i++) {
    const a = args[i]!;
    if (a === "--qty" && args[i + 1]) qty = Number(args[++i]);
    else if (a === "--quality" && args[i + 1]) quality = Number(args[++i]);
    else if (a === "--bp") bp = true;
    else if (a === "--player" && args[i + 1]) player = args[++i];
    else pos.push(a);
  }
  const [name, item] = pos;
  if (!name || !item) {
    console.error("usage: openark vps testmap give <name> <blueprint path|item number> [--qty 1] [--quality 0] [--bp] [--player <name|steamid>]");
    return 2;
  }
  assertTestmapName(name);
  const listed = await arkRun(name, "ListPlayers");
  const players = parseListPlayers(listed);
  const pick = player ? players.find((p) => p.steamId === player || p.name.toLowerCase() === player.toLowerCase()) : players.length === 1 ? players[0] : undefined;
  if (!pick) {
    console.error(`[testmap] give: ${players.length ? `pick a player with --player (${players.map((p) => `${p.name} ${p.steamId}`).join(", ")})` : "no player is on the testmap"}\n${listed}`);
    return 1;
  }
  const idOut = await arkRun(name, `GetPlayerIDForSteamID ${pick.steamId}`);
  const pid = parsePlayerId(idOut, pick.steamId);
  if (!pid) {
    console.error(`[testmap] give: no player id for ${pick.name} (${pick.steamId}): ${idOut}`);
    return 1;
  }
  const cmd = giveCommand(pid, item, qty, quality, bp);
  const out = await arkRun(name, cmd);
  console.log(`[testmap] ${cmd} -> ${pick.name}: ${out || "(no reply)"}`);
  return /fail|invalid|unknown/i.test(out) ? 1 : 0;
}

/** Remote python: SaveWorld, wait for the save's rename (inotify), copy it aside and print its sha. */
export function snapshotScript(name: string, saveDir: string, map: string, timeoutS: number): string {
  return py(
    `name, sdir, m, tmo, ark = sys.argv[1], sys.argv[2], sys.argv[3], float(sys.argv[4]), sys.argv[5]
p = os.path.join(sdir, m + ".ark")
m0 = os.path.getmtime(p) if os.path.exists(p) else 0
fd = libc.inotify_init1(0o0004000)
libc.inotify_add_watch(fd, sdir.encode(), 0x08 | 0x80)
out = subprocess.run([ark, "run", name, "SaveWorld"], capture_output=True, text=True)
end = time.time() + tmo
ok = False
while time.time() < end:
    if os.path.exists(p) and os.path.getmtime(p) > m0:
        ok = True; break
    r, _, _ = select.select([fd], [], [], min(5.0, max(0.1, end - time.time())))
    if r:
        try: os.read(fd, 65536)
        except BlockingIOError: pass
os.close(fd)
if not ok:
    print(json.dumps({"ok": False, "rcon": out.stdout.strip()[-300:] + out.stderr.strip()[-300:]})); sys.exit(1)
dst = f"/tmp/vps-snapshot-{name}.ark"
subprocess.run(["cp", p, dst], check=True)
print(json.dumps({"ok": True, "path": dst, "sha256": sha(dst), "bytes": os.path.getsize(dst), "save": p, "rcon": out.stdout.strip()[-200:]}))
`,
    [name, saveDir, map, String(timeoutS), ARK_BIN],
  );
}

export async function snapshotTestmap(args: string[]): Promise<number> {
  const name = args.find((a, i) => !a.startsWith("-") && args[i - 1] !== "--out" && args[i - 1] !== "--timeout");
  const oi = args.indexOf("--out");
  const ti = args.indexOf("--timeout");
  if (!name || oi < 0 || !args[oi + 1]) {
    console.error("usage: openark vps testmap snapshot <name> --out <local .ark> [--timeout 300]");
    return 2;
  }
  const info = await testmapInfo(name);
  const saveDir = `/srv/ark/server/ShooterGame/Saved/${info.save_dir_name}`;
  const t0 = Date.now();
  const r = await sshRun(snapshotScript(name, saveDir, info.map, ti >= 0 ? Number(args[ti + 1]) : 300), { capture: true });
  const j = lastJson<{ ok: boolean; path?: string; sha256?: string; bytes?: number; save?: string; rcon?: string }>(String(r.stdout));
  if (!j?.ok || !j.path) {
    console.error(`[testmap] snapshot of ${name} failed: no save landed (${j?.rcon ?? String(r.stderr).trim()})`);
    return 1;
  }
  const got = await sshRun(`cat ${shQuote(j.path)}; rm -f ${shQuote(j.path)}`, { capture: true, binary: true });
  const data = got.stdout as Buffer;
  const sha = createHash("sha256").update(data).digest("hex");
  if (sha !== j.sha256) {
    console.error(`[testmap] snapshot download sha ${short(sha)} != host ${short(j.sha256)}`);
    return 1;
  }
  const out = callerPath(args[oi + 1]!);
  mkdirSync(dirname(out), { recursive: true });
  writeFileSync(out, data);
  console.log(`[testmap] snapshot ${j.save} -> ${out} (${(data.length / 1048576).toFixed(1)} MB, sha256 ${short(sha)}) in ${((Date.now() - t0) / 1000).toFixed(1)} s`);
  return 0;
}

/** `testmap renew <name> [--owner <o>] [--ttl <s>]`: re-arms the host expiry timer and both leases; refuses another owner's testmap. */
export async function renewTestmap(args: string[]): Promise<number> {
  const name = args[0];
  const oi = args.indexOf("--owner");
  const ti = args.indexOf("--ttl");
  if (!name || name.startsWith("-")) {
    console.error("usage: openark vps testmap renew <name> [--owner <who>] [--ttl <sec, max 7200>]");
    return 2;
  }
  const info = await testmapInfo(name);
  const owner = info.lease?.owner ?? info.owner;
  const caller = oi >= 0 ? args[oi + 1] : undefined;
  if (caller && caller !== owner) {
    console.error(`[testmap] renew refused: ${name} is held by ${owner}; pass --owner ${owner}`);
    return 1;
  }
  const ttlS = ti >= 0 ? Number(args[ti + 1]) : 7200;
  const local = readTestmapLease(name, defaultRigHome());
  const lease = recordTestmapLease({ name, owner, branch: info.lease?.branch ?? local?.branch ?? currentBranch(), ttlS, map: info.map, holderPid: local?.pid ?? null });
  const r = await sshRun(buildRemoteLeaseArmScript(lease, ttlS));
  if (r.status !== 0) return r.status ?? 1;
  console.log(`[testmap] ${name} renewed for ${owner} until ${lease.expires} (host timer re-armed for ${ttlS} s)`);
  return 0;
}

/** Remote bash: set (or clear with `default`) ARKFIX_MASK in the testmap's launch scripts. */
export function remaskScript(dir: string, mask: string): string {
  const line = mask === "default" ? "" : `export ARKFIX_MASK='${mask}'`;
  return [
    "set -e",
    `for f in ${shQuote(`${dir}/run-inner.sh`)} ${shQuote(`${dir}/run.sh`)}; do`,
    '  grep -q "^exec " "$f" || continue',
    '  sed -i "/^export ARKFIX_MASK=/d" "$f"',
    line ? `  sed -i "/^exec /i ${line}" "$f"` : "",
    "done",
    `grep -h "^export ARKFIX_MASK=" ${shQuote(`${dir}/run-inner.sh`)} || echo "ARKFIX_MASK default"`,
  ].filter(Boolean).join("\n");
}

/**
 * Restarts a testmap in place: same unit, save, ports and libraries (no reprovision; Dec 14 each A/B
 * wave re-upped N testmaps from scratch, 85-250 s each). `mask` rewrites ARKFIX_MASK first.
 */
export async function restartTestmap(name: string, mask?: string): Promise<number> {
  const info = await testmapInfo(name);
  const t0 = Date.now();
  if (mask !== undefined) {
    if (mask !== "default" && !/^(0x)?[0-9a-fA-F]+$/.test(mask)) {
      console.error(`[testmap] remask: '${mask}' is not a hex mask (or 'default')`);
      return 2;
    }
    const r = await sshRun(remaskScript(info.dir, mask.replace(/^0x/, "")), { capture: true });
    if (r.status !== 0) {
      console.error(`[testmap] remask failed: ${String(r.stderr).trim()}`);
      return 1;
    }
    console.log(`[testmap] ${name}: mask ${info.mask ?? "default"} -> ${String(r.stdout).trim().replace(/^export ARKFIX_MASK=/, "")}`);
  }
  // `ark wait` echoes every arkfix boot line; show only its log milestones and verdict.
  let pending = "";
  const r = await sshRun(`systemctl --user restart ${shQuote(`ark-test-${name}.service`)} && ${[ARK_BIN, "wait", name, "ready"].map(shQuote).join(" ")} 2>&1`, {
    capture: true,
    onOutput: (chunk) => {
      pending += chunk.toString("utf8");
      const lines = pending.split("\n");
      pending = lines.pop() ?? "";
      for (const l of lines) if (!l.includes("] [journal] ")) console.log(l);
    },
  });
  if (r.status !== 0) {
    console.error(`[testmap] ${name} did not come back ready: ${String(r.stdout).trim().split("\n").slice(-5).join("\n")}`);
    return r.status ?? 1;
  }
  console.log(`[testmap] ${name} restarted in place (same save and ports) and ready in ${((Date.now() - t0) / 1000).toFixed(0)} s`);
  return 0;
}

/** `fleet <prefix> --owner <o> --masks a=hex,b=default [up args]`: brings up one testmap per mask, in parallel. */
export function parseFleetArgs(args: string[]): { prefix: string; owner: string; masks: [string, string][]; upArgs: string[] } | string {
  const prefix = args[0];
  const oi = args.indexOf("--owner");
  const mi = args.indexOf("--masks");
  if (!prefix || prefix.startsWith("-") || oi < 0 || mi < 0 || !args[oi + 1] || !args[mi + 1]) {
    return "usage: openark vps testmap fleet <prefix> --owner <who> --masks <tag>=<hex|default>,... [--ttl <s>] [other up args]";
  }
  const masks = args[mi + 1]!.split(",").map((kv) => kv.split("=") as [string, string]);
  if (masks.some(([k, v]) => !k || !v || (v !== "default" && !/^(0x)?[0-9a-fA-F]+$/.test(v)))) return `--masks takes tag=hex pairs (got ${args[mi + 1]})`;
  const upArgs = args.slice(1).filter((_, i) => ![oi - 1, oi, mi - 1, mi].includes(i));
  for (const [k] of masks) assertTestmapName(`${prefix}-${k}`);
  return { prefix, owner: args[oi + 1]!, masks, upArgs };
}

export async function fleetUp(args: string[]): Promise<number> {
  const f = parseFleetArgs(args);
  if (typeof f === "string") {
    console.error(f);
    return 2;
  }
  const vps = join(REPO, "tools", "vps.ts");
  const runs = f.masks.map(([tag, mask]) => {
    const name = `${f.prefix}-${tag}`;
    const argv = [vps, "testmap", "up", name, "--owner", f.owner, ...(mask === "default" ? [] : ["--arkfix-mask", mask.replace(/^0x/, "")]), ...f.upArgs];
    return new Promise<{ name: string; mask: string; code: number; tail: string }>((done) => {
      const p = spawn(process.execPath, argv, { cwd: REPO, stdio: ["ignore", "pipe", "pipe"] });
      let out = "";
      p.stdout.on("data", (d) => (out += String(d)));
      p.stderr.on("data", (d) => (out += String(d)));
      p.on("exit", (c) => done({ name, mask, code: c ?? 1, tail: out.trim().split(/\r?\n/).slice(-3).join(" | ") }));
    });
  });
  const res = await Promise.all(runs);
  for (const r of res) console.log(`${r.code === 0 ? "up  " : "FAIL"} ${r.name.padEnd(24)} mask ${r.mask.padEnd(10)} ${r.code === 0 ? "" : r.tail}`);
  return res.every((r) => r.code === 0) ? 0 : 1;
}

/** Dispatch for the dev verbs; returns null when `sub` is not one of them. */
export async function cmdTestmapDev(sub: string, args: string[]): Promise<number | null> {
  switch (sub) {
    case "status": {
      const name = args.find((a) => !a.startsWith("-"));
      if (!name) return (console.error("usage: openark vps testmap status <name> [--json]"), 2);
      const info = await testmapInfo(name);
      console.log(args.includes("--json") ? JSON.stringify(info, null, 2) : formatTestmapInfo(info));
      return 0;
    }
    case "swap": {
      const p = parseSwapArgs(args);
      if (typeof p === "string") return (console.error(p), 2);
      return swapTestmap(p.name, p.kind, p.opts);
    }
    case "reclaim": {
      const name = args.find((a, i) => !a.startsWith("-") && args[i - 1] !== "--observe");
      const oi = args.indexOf("--observe");
      if (!name) return (console.error("usage: openark vps testmap reclaim <name> [--observe 15]   (one cold-page pass now; measurement only)"), 2);
      const info = await testmapInfo(name);
      const observe = oi >= 0 ? Number(args[oi + 1]) : 15;
      const r = await sshRun(reclaimScript(info.state_dir, observe, observe + 120), { capture: true });
      const j = lastJson<{ result: Record<string, unknown> | null; req_left: boolean }>(String(r.stdout));
      if (!j?.result) {
        console.error(`[testmap] ${name}: no reclaim answer in ${observe + 120} s${j?.req_left ? " and the request is still there: its arkfix predates the trigger (openark vps testmap swap " + name + " arkfix)" : ""}`);
        return 1;
      }
      const x = j.result as { rss_before_mb: number; rss_after_mb: number; paged_out_mb: number; elapsed_ms: number; busy: boolean };
      console.log(`[testmap] ${name} cold reclaim: paged out ${x.paged_out_mb} MB, RSS ${x.rss_before_mb} -> ${x.rss_after_mb} MB in ${x.elapsed_ms} ms${x.busy ? " (a pass was already running)" : ""}`);
      return 0;
    }
    case "give":
      return giveItem(args);
    case "snapshot":
      return snapshotTestmap(args);
    case "renew":
      return renewTestmap(args);
    case "remask": {
      const [name, mask] = args;
      if (!name || !mask) return (console.error("usage: openark vps testmap remask <name> <hex|default>"), 2);
      return restartTestmap(name, mask);
    }
    case "restart": {
      if (!args[0]) return (console.error("usage: openark vps testmap restart <name>"), 2);
      return restartTestmap(args[0]);
    }
    case "fleet":
      return fleetUp(args);
    case "logs": {
      const { cmdLogs } = await import("./host-files.ts");
      return cmdLogs(args);
    }
  }
  return null;
}
