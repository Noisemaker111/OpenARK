#!/usr/bin/env bun
// join-loop — repeatable pure-Rust join trials against a running rig client + rust-loop server.
//
// Each iteration joins `host:query_port` through `rig.ts play` (game join --wait, then spawn if the
// survivor is new), records time-to-world, then disconnects back to the main menu. A join that
// errors, ends outside in_world, or exceeds --timeout-s counts as a wedge. On a wedge the tool
// captures evidence BEFORE touching the client: game state, a screenshot attempt, client log tails,
// server log + net-trace tails, and a MiniDump of the client (dbghelp via PowerShell P/Invoke), so
// the hung main thread can be symbolized offline. --restart-each relaunches the client every
// iteration (fresh-process joins); the lease is the caller's and is never taken or released here
// (except `down --keep` + `up` inside --restart-each, which keep the session).
//
// Preconditions: `openark rust-loop serve` running (target read from its state.json when --target
// is omitted) and a rig session held with the client at the main menu (`rig.ts up`).
import { spawn } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";

export interface JoinLoopOpts {
  runs: number;
  owner: string;
  slot?: string;
  target?: string;
  timeoutS: number;
  restartEach: boolean;
  json: boolean;
  out: string;
  keepGoing: boolean;
}

export const USAGE = `usage: bun tools/join-loop.ts [--runs N] [--owner <who>] [--slot rig-1|rig-2]
  [--target <host:query_port>] [--timeout-s <sec>] [--restart-each] [--keep-going] [--json] [--out <dir>]

Repeatedly joins the pure-Rust scratch server from the rig client and reports the wedge rate
(space k/N joins that errored, ended outside the world, or exceeded --timeout-s; default 200 s so a
cold first load is not a wedge). Default target is the running rust-loop server's query port.
Evidence for wedged joins lands in --out (default target/join-loop/<timestamp>/).`;

export function parseJoinLoopArgs(argv: string[]): JoinLoopOpts {
  const o: JoinLoopOpts = {
    runs: 15, owner: process.env.OPENARK_OWNER ?? "", timeoutS: 200,
    restartEach: false, json: false, out: "", keepGoing: false,
  };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i]!;
    const flag = a.startsWith("--") ? a.split("=")[0]! : "";
    const val = (f: string): string => {
      const eq = a.includes("=") ? a.slice(a.indexOf("=") + 1) : undefined;
      const v = eq ?? argv[++i];
      if (v === undefined || v === "") throw new Error(`${f} needs a value\n${USAGE}`);
      return v;
    };
    if (flag === "--runs") { o.runs = Number(val(flag)); if (!Number.isInteger(o.runs) || o.runs < 1) throw new Error(`--runs needs a positive integer\n${USAGE}`); }
    else if (flag === "--owner") o.owner = val(flag);
    else if (flag === "--slot") { o.slot = val(flag); if (!["rig-1", "rig-2"].includes(o.slot)) throw new Error(`--slot must be rig-1|rig-2\n${USAGE}`); }
    else if (flag === "--target") o.target = val(flag);
    else if (flag === "--timeout-s") { o.timeoutS = Number(val(flag)); if (!Number.isFinite(o.timeoutS) || o.timeoutS <= 0) throw new Error(`--timeout-s needs seconds > 0\n${USAGE}`); }
    else if (a === "--restart-each") o.restartEach = true;
    else if (a === "--keep-going") o.keepGoing = true;
    else if (a === "--json") o.json = true;
    else if (flag === "--out") o.out = val(flag);
    else if (a === "--help" || a === "-h") { console.log(USAGE); process.exit(0); }
    else throw new Error(`unknown flag '${a}'\n${USAGE}`);
  }
  if (!o.owner) throw new Error(`--owner is required (the rig session owner)\n${USAGE}`);
  return o;
}

export interface JoinResult {
  run: number;
  ok: boolean;
  wedge: boolean;
  kind: "ok" | "error" | "slow" | "timeout" | "evidence";
  join_s: number | null;
  phase: string | null;
  detail: string;
  evidenceDir?: string;
}

export function summarize(results: JoinResult[]): { wedges: number; runs: number; rate: string } {
  const wedges = results.filter((r) => r.wedge).length;
  return { wedges, runs: results.length, rate: `${wedges}/${results.length}` };
}

/** Classify one `rig.ts play --json join:... state` report (or the error text) as a join result. */
export function classifyJoin(run: number, report: unknown, errText: string, _wallS: number, timeoutS: number): JoinResult {
  const rep = (report ?? {}) as { ok?: boolean; steps?: Array<{ kind?: string; ok?: boolean; data?: Record<string, unknown>; detail?: string }>; error?: string };
  const joinStep = rep.steps?.find((s) => s.kind === "join");
  const joinS = typeof joinStep?.data?.join_s === "number" ? joinStep.data.join_s : null;
  const phase = typeof joinStep?.data?.phase === "string" ? joinStep.data.phase : null;
  if (rep.ok && joinStep?.ok && phase === "in_world" && joinS !== null && joinS <= timeoutS) {
    return { run, ok: true, wedge: false, kind: "ok", join_s: joinS, phase, detail: joinStep.detail ?? "in_world" };
  }
  if (joinS !== null && joinS > timeoutS) {
    return { run, ok: false, wedge: true, kind: "slow", join_s: joinS, phase, detail: `join took ${joinS}s > ${timeoutS}s threshold` };
  }
  const why = (rep.error ?? errText ?? joinStep?.detail ?? "join failed").toString().trim().slice(-500);
  return { run, ok: false, wedge: true, kind: "error", join_s: joinS, phase, detail: why || `ended in ${phase ?? "unknown"}` };
}

// ---------- subprocess helpers ----------

interface RunOut { code: number; stdout: string; stderr: string; ms: number; timedOut: boolean }

function runCmd(argv: string[], timeoutMs: number, cwd: string): Promise<RunOut> {
  return new Promise((res) => {
    const t0 = performance.now();
    const p = spawn(argv[0]!, argv.slice(1), { cwd, windowsHide: true });
    let stdout = "", stderr = "", done = false;
    const finish = (code: number, timedOut: boolean) => {
      if (done) return; done = true;
      clearTimeout(timer);
      res({ code, stdout, stderr, ms: performance.now() - t0, timedOut });
    };
    const timer = setTimeout(() => {
      // Kill the whole tree: rig.ts -> staged exe -> (pipe request in the game, not a child).
      spawn("taskkill", ["/T", "/F", "/PID", String(p.pid)], { windowsHide: true });
      finish(-1, true);
    }, timeoutMs);
    p.stdout?.on("data", (d) => { stdout += d; });
    p.stderr?.on("data", (d) => { stderr += d; });
    p.on("error", (e) => { stderr += String(e); finish(-1, false); });
    p.on("exit", (c) => finish(c ?? -1, false));
  });
}

const tail = (path: string, lines: number): string => {
  try { return readFileSync(path, "utf8").split(/\r?\n/).filter((l) => l.trim()).slice(-lines).join("\n"); } catch { return ""; }
};

function rigPlay(root: string, o: JoinLoopOpts, steps: string[], timeoutMs: number): Promise<RunOut> {
  const args = ["bun", "tools/accept/rig.ts", "play", "--owner", o.owner, ...(o.slot ? ["--slot", o.slot] : []), "--json", ...steps];
  return runCmd(args, timeoutMs, root);
}

function parsePlayJson(out: RunOut): unknown {
  const text = out.stdout.trim();
  const start = text.indexOf("{");
  if (start < 0) return null;
  try { return JSON.parse(text.slice(start)); } catch { return null; }
}

async function playState(root: string, o: JoinLoopOpts, timeoutMs = 30_000): Promise<{ phase: string | null; raw: string }> {
  const out = await rigPlay(root, o, ["state"], timeoutMs);
  const rep = parsePlayJson(out) as { steps?: Array<{ data?: { phase?: string } }> } | null;
  return { phase: rep?.steps?.[0]?.data?.phase ?? null, raw: (out.stdout + out.stderr).slice(-2000) };
}

async function waitMenu(root: string, o: JoinLoopOpts, timeoutMs: number): Promise<boolean> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const s = await playState(root, o, 20_000);
    if (s.phase === "main_menu") return true;
    await Bun.sleep(2_000); // watch-run: ok -- bounded state poll for disconnect completion
  }
  return false;
}

/** MiniDump the client pid (dbghelp MiniDumpWriteDump via PowerShell P/Invoke). Returns the path or null. */
async function miniDump(root: string, pid: number, dir: string, timeoutMs = 90_000): Promise<string | null> {
  const file = join(dir, `ShooterGame-${pid}.dmp`);
  const ps = `
$ErrorActionPreference='Stop'
Add-Type -TypeDefinition @"
using System; using System.Runtime.InteropServices;
public static class D {
  [DllImport("dbghelp.dll", SetLastError=true)] public static extern bool MiniDumpWriteDump(IntPtr h, uint pid, IntPtr f, uint type, IntPtr e, IntPtr u, IntPtr c);
}
"@
$f = [System.IO.File]::Create('${file.replace(/'/g, "''")}')
$p = Get-Process -Id ${pid}
$ok = [D]::MiniDumpWriteDump($p.Handle, [uint32]${pid}, $f.SafeFileHandle.DangerousGetHandle(), 2, [IntPtr]::Zero, [IntPtr]::Zero, [IntPtr]::Zero)
$f.Close()
if (-not $ok) { exit 1 }
`;
  const out = await runCmd(["powershell.exe", "-NoProfile", "-Command", ps], timeoutMs, root);
  return out.code === 0 && existsSync(file) ? file : null;
}

/** The slot whose lease belongs to `owner` (lease.json per slot), or null. */
export function ownerSlot(owner: string): string | null {
  const rigHome = process.env.LOCALAPPDATA ? join(process.env.LOCALAPPDATA, "OpenARK-accept") : "";
  for (const slot of ["rig-1", "rig-2"]) {
    try {
      const v = JSON.parse(readFileSync(join(rigHome, slot, "lease.json"), "utf8")) as { owner?: string };
      if (v.owner === owner) return slot;
    } catch { /* no lease there */ }
  }
  return null;
}

function clientPid(root: string, slot: string): number | null {
  const rigHome = process.env.LOCALAPPDATA ? join(process.env.LOCALAPPDATA, "OpenARK-accept") : "";
  const state = join(rigHome, slot, "state.json");
  try {
    const v = JSON.parse(readFileSync(state, "utf8")) as { pid?: number };
    return typeof v.pid === "number" ? v.pid : null;
  } catch { return null; }
}

export function rustLoopState(root: string): { pid: number; query: number; game: number; logPath: string } | null {
  try {
    const v = JSON.parse(readFileSync(join(root, "target", "rust-loop-scratch", "state.json"), "utf8")) as {
      pid: number; ports: { game: number; query: number }; logPath: string;
    };
    return { pid: v.pid, query: v.ports.query, game: v.ports.game, logPath: v.logPath };
  } catch { return null; }
}

export async function main(argv: string[]): Promise<number> {
  let o: JoinLoopOpts;
  try { o = parseJoinLoopArgs(argv); } catch (e) { console.error((e as Error).message); return 2; }
  const root = resolve(import.meta.dir, "..");
  const loop = rustLoopState(root);
  const target = o.target ?? (loop ? `127.0.0.1:${loop.query}` : null);
  if (!target) { console.error(`join-loop: no --target and no running rust-loop server (run: openark rust-loop serve)`); return 2; }
  const slot = o.slot ?? ownerSlot(o.owner) ?? "rig-1";
  if (!o.slot) o.slot = slot; // rig.ts play/up/down all scope to this slot from here on
  const outDir = o.out ? resolve(root, o.out) : join(root, "target", "join-loop", new Date().toISOString().replace(/[:.]/g, "-"));
  mkdirSync(outDir, { recursive: true });
  const tracePath = join(root, "target", "join-wedge-trace.jsonl");
  const win64 = join(process.env.LOCALAPPDATA ?? "", "OpenARK-accept", slot, "ARK (Stream)", "ShooterGame", "Binaries", "Win64");
  console.log(`join-loop: ${o.runs} joins of ${target} (owner ${o.owner}, slot ${slot}, timeout ${o.timeoutS}s${o.restartEach ? ", restart-each" : ""}) -> ${outDir}`);
  const pre = await playState(root, o, 30_000);
  if (!pre.phase) {
    console.error(`join-loop: precondition failed — no answering rig client on ${slot} (run: bun tools/accept/rig.ts up --owner ${o.owner} --slot ${slot}); not counting infrastructure failures as wedges`);
    return 2;
  }

  const results: JoinResult[] = [];
  for (let run = 1; run <= o.runs; run++) {
    const t0 = performance.now();
    const serverLogBefore = loop ? tail(loop.logPath, 100000).length : 0;
    void serverLogBefore;
    const out = await rigPlay(root, o, [`join:${target}`, "state"], (o.timeoutS + 120) * 1000);
    const wallS = (performance.now() - t0) / 1000;
    let result: JoinResult;
    if (out.timedOut) {
      result = { run, ok: false, wedge: true, kind: "timeout", join_s: null, phase: null, detail: `rig play exceeded ${Math.round(wallS)}s wall (subprocess killed; client may still be wedged)` };
    } else {
      result = classifyJoin(run, parsePlayJson(out), out.stderr, wallS, o.timeoutS);
    }
    if (result.wedge) {
      const ev = join(outDir, `wedge-${run}`);
      mkdirSync(ev, { recursive: true });
      result.evidenceDir = ev;
      const st = await playState(root, o, 30_000).catch(() => ({ phase: null, raw: "" }));
      writeFileSync(join(ev, "state.json"), st.raw + `\nphase=${st.phase}\n`);
      const shot = join(ev, "wedge.png");
      await rigPlay(root, o, [`shot:${shot}`], 30_000).catch(() => null);
      writeFileSync(join(ev, "client-ark-render.log.tail"), tail(join(win64, "ark-render.log"), 200));
      writeFileSync(join(ev, "client-diag.jsonl.tail"), tail(join(win64, "ark-render-diag.jsonl"), 200));
      if (loop) writeFileSync(join(ev, "server.log.tail"), tail(loop.logPath, 200));
      if (existsSync(tracePath)) writeFileSync(join(ev, "net-trace.jsonl.tail"), tail(tracePath, 300));
      const pid = clientPid(root, slot);
      if (pid) {
        const dump = await miniDump(root, pid, ev);
        if (dump) result.detail += `; dump ${dump}`;
      }
      writeFileSync(join(ev, "result.json"), JSON.stringify(result, null, 1));
      console.log(`join-loop run ${run}: WEDGE (${result.kind}) ${result.detail} evidence=${ev}`);
    } else {
      console.log(`join-loop run ${run}: ok in ${result.join_s}s at ${result.phase}`);
    }
    results.push(result);

    const last = run >= o.runs;
    if (!last || o.restartEach) {
      if (o.restartEach || result.wedge) {
        // Fresh client process for the next iteration (lease kept).
        const dn = await runCmd(["bun", "tools/accept/rig.ts", "down", "--owner", o.owner, ...(o.slot ? ["--slot", o.slot] : []), "--keep"], 120_000, root);
        if (dn.code !== 0) console.error(`join-loop: rig down --keep failed (exit ${dn.code}): ${(dn.stdout + dn.stderr).slice(-400)}`);
        const up = await runCmd(["bun", "tools/accept/rig.ts", "up", "--owner", o.owner, ...(o.slot ? ["--slot", o.slot] : [])], 300_000, root);
        if (up.code !== 0) console.error(`join-loop: rig up failed (exit ${up.code}): ${(up.stdout + up.stderr).slice(-400)}`);
      } else {
        await rigPlay(root, o, ["console:disconnect"], 60_000);
        if (!(await waitMenu(root, o, 60_000))) {
          result.wedge = true; result.kind = "error";
          result.detail = `${result.detail}; never returned to main_menu after disconnect`;
          console.log(`join-loop run ${run}: WEDGE disconnect did not reach menu`);
        }
      }
    }
    if (result.wedge && !o.keepGoing && !o.restartEach) break;
    if (result.wedge && !o.keepGoing && o.restartEach) break;
  }

  const sum = summarize(results);
  writeFileSync(join(outDir, "results.json"), JSON.stringify({ target, timeoutS: o.timeoutS, restartEach: o.restartEach, results, wedgeRate: sum.rate }, null, 1) + "\n");
  console.log(`join-loop: wedge rate ${sum.rate} (timeout ${o.timeoutS}s, target ${target})`);
  if (sum.wedges === 0) console.log(`join-loop: 0/${sum.runs} wedges; results ${join(outDir, "results.json")}`);
  return sum.wedges === 0 ? 0 : 1;
}

if (import.meta.main) {
  process.exit(await main(process.argv.slice(2)));
}
