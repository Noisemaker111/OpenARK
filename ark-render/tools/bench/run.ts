#!/usr/bin/env bun
/**
 * The one way to launch ARK (or its server) for proof: builds the DLL, puts it and a
 * script next to the exe, starts the game, follows what the game is doing live, and
 * always takes the DLL back out, also on Ctrl+C or a crash.
 *
 *   bun tools/bench/run.ts spawn-point                          client, D3D11 then Vulkan
 *   bun tools/bench/run.ts base --renderer headless             client on the null renderer (no GPU, idle priority)
 *   bun tools/bench/run.ts base --renderer headless --join      joins a local dedicated server started first
 *   bun tools/bench/run.ts server-idle --server                 dedicated server, nobody connected
 *   bun tools/bench/run.ts join-only --renderer d3d11 --connect "host:7777?Password=x" --query-port 27015
 *                                                               joins a running server (the VPS) from the main menu
 *   bun tools/bench/run.ts attack-melee --renderer headless --while-gaming --connect "host:7827?Password=x" --query-port 27045 --admin-password y
 *                                                               joins a test map; the script's {admin-password} is that value
 *   bun tools/bench/run.ts --cleanup                            closes games a killed run left open, takes the DLL out
 *   options: --map TheIsland  --extra "<switches>"  --no-build  --force  --quiet-after <s>  --visible
 *            --visible: show game/server on the interactive desktop (default is hidden on ArkHiddenBench)
 *            --while-gaming: runs next to the owner's game, hidden (-arkhidden: no window, never takes focus)
 *            --dll <path>: run that build of the DLL instead of target/release/d3d11.dll (a before/after)
 *            --wait: queue behind another thread's run instead of refusing (the game folder holds a
 *                    lock, ark-bench.lock, while a run uses ARK; only one run at a time)
 *            --crash-rejoin: with --connect, kill the game the moment it is in a body (a crash: the server
 *                    is never told), then run the script again at once under the same lock;
 *                    summary.json's crash_to_body is how long the player was locked out of a body;
 *                    --crash-at <milestone>[+s] crashes there instead (join_sent+20: mid map load);
 *                    --rejoin-after <s> starts the rejoin that long after the crash (a player
 *                    restarting the game takes a minute or two)
 *            --udp-probe: once a second, a fresh UDP socket to 8.8.8.8 DNS and to the --connect/VPS
 *                         server's query port, plus one kept socket; lost replies go in summary.json
 *                         (the server list's query flood used to break new UDP routes on this PC)
 *            every agent/launched client run is capped at 30 fps (-arkfpscap=30, Stage 70);
 *             --perf lifts the cap (adds nothing) for performance measurement — a capped run
 *             refuses to report fps/frame-time numbers instead of silently measuring a capped game
 *
 * Watching: the DLL writes every step to ark-render-diag.jsonl (bench lines, mod
 * downloads, joins) plus, from its own thread every 5 s, `alive` while the game ticks or
 * `busy` with where the game thread is and how much has been read from disk while it
 * doesn't. Those lines print here as they happen. The run ends on the script's `done`, a `failed`
 * event, or the game exiting. The only "hung" verdict: no event at all for
 * --quiet-after seconds (default 60), which means the game or the DLL stopped.
 *
 * Results go to target/bench/<time>-<script>/<renderer>/ with events.jsonl, the
 * logs and summary.json (milestone times). Exit code 1 on any failure.
 */
import { spawn, spawnSync } from "node:child_process";
import { closeSync, copyFileSync, existsSync, mkdirSync, openSync, readFileSync, readSync, readdirSync, rmSync, statSync, watch, writeFileSync } from "node:fs";
import { basename, join, resolve } from "node:path";
import { homedir } from "node:os";
import { acquireFifoLock, BENCH_ARTIFACTS, BENCH_FILES, BENCH_REPORT_FILES } from "../lib/bench-ipc.ts";
import { arkWin64Dir, resolveArkDir, resolveVpsIp } from "../lib/env.ts";
import { TARGET_DIR } from "../lib/ssh.ts";
import { runBuild } from "../vps/build.ts";
import { countWindowsForPidOnDesktop, resolveLaunchVisibility, spawnHidden, type HiddenProcess } from "./hidden-launch.ts";
import { restoreExistingLoader, snapshotExistingLoader, type PreserveState } from "./preserve.ts";

const args = process.argv.slice(2);
const flag = (n: string) => args.includes(`--${n}`);
const opt = (n: string, d = "") => {
  const i = args.indexOf(`--${n}`);
  return i >= 0 && i + 1 < args.length ? args[i + 1] : d;
};
const VALUED = ["--rejoin-after", "--crash-at", "--renderer", "--connect", "--query-port", "--admin-password", "--map", "--extra", "--extra-args", "--quiet-after", "--dll", "--script", "--fps"];
const KNOWN = [...VALUED, "--server", "--join", "--menu", "--while-gaming", "--visible", "--hidden", "--udp-probe", "--crash-rejoin", "--wait", "--no-build", "--force", "--cleanup", "--remote-payload", "--keep-payload", "--perf"];
if (flag("help") || args.includes("-h")) {
  // The usage is this file's own header comment.
  const head = readFileSync(import.meta.path, "utf8").split("*/")[0];
  console.log(head.split("\n").filter((l) => l.startsWith(" *")).map((l) => l.slice(3)).join("\n"));
  process.exit(0);
}
const unknown = args.filter((a, i) => a.startsWith("-") && !KNOWN.includes(a) && !VALUED.includes(args[i - 1]));
if (unknown.length) {
  console.error(`unknown option ${unknown.join(" ")}; see --help`);
  process.exit(1);
}
const positional = args.filter((a, i) => !a.startsWith("--") && !VALUED.includes(args[i - 1]));
const scriptArg = opt("script") || positional[0] || "spawn-point";
const renderer = opt("renderer", "both") as "both" | "d3d11" | "vulkan" | "headless";
const asServer = flag("server");
const localJoin = flag("join");
const menuOnly = flag("menu");
const whileGaming = flag("while-gaming");
const visibility = resolveLaunchVisibility(args, process.env);
const connect = opt("connect");
const queryPort = opt("query-port", "27015");
const adminPassword = opt("admin-password");
const map = opt("map", "TheIsland");
const extra = [opt("extra"), opt("extra-args")].filter(Boolean).join(" ");
const quietAfter = Number(opt("quiet-after", "60"));

const repo = resolve(import.meta.dir, "..", "..");
const game = resolveArkDir();
const bin = arkWin64Dir(game);
const scriptPath = existsSync(scriptArg) ? resolve(scriptArg) : join(import.meta.dir, `${scriptArg}.txt`);
if (!existsSync(scriptPath)) die(`no script ${scriptArg} (looked for ${scriptPath})`);

const MADE = BENCH_ARTIFACTS;
// A Windows dedicated server saves here whatever -AltSaveDirectoryName says; a bench
// server may only create them fresh.
const SERVER_STATE = ["SavedArks", "Config\\WindowsServer"].map((d) => join(game, "ShooterGame", "Saved", d));

function die(msg: string): never {
  console.error(`\x1b[31m${msg}\x1b[0m`);
  process.exit(1);
}
/** Stage 70: agent-launched clients default to a 30 fps per-process cap; `--perf` (or `--fps max`) lifts it. */
const fpsOpt = opt("fps");
if (flag("perf") && fpsOpt) die("--perf and --fps conflict: pass one (or neither for the 30 fps default)");
const fpsCap: number | null = (() => {
  if (flag("perf") || fpsOpt.toLowerCase() === "max") return null;
  if (!fpsOpt) return 30;
  const n = Number(fpsOpt);
  if (!Number.isInteger(n) || (n !== 0 && (n < 30 || n > 360))) die(`bad --fps '${fpsOpt}' (0 for unlimited, 30..=360, or max)`);
  return n;
})();
const fpsCapArgs = fpsCap === null ? [] : [`-arkfpscap=${fpsCap}`];

const secret = () => Array.from({ length: 16 }, () => "0123456789abcdefghijklmnopqrstuvwxyz"[Math.floor(Math.random() * 36)]).join("");
const redact = (s: string) => s.replace(/(Password=)[^?\s&"']+/gi, "$1***");
const ps = (cmd: string) => spawnSync("powershell", ["-NoProfile", "-Command", cmd], { encoding: "utf8" });
const running = (name: string) => (ps(`(Get-Process ${name} -ErrorAction SilentlyContinue).Id`).stdout || "").trim();

// ---- a run that was killed before it could clean up ---------------------------------
// Each run lists the games it started here; a run killed outright (no signal handler
// runs) leaves the list behind, and the next run, or `--cleanup`, finishes its cleanup.
const RUNNING = join(TARGET_DIR, "bench", "running.json");
const PRESERVE_STATE = join(TARGET_DIR, "bench", "preserve.json");
function reap() {
  if (existsSync(RUNNING)) {
    for (const pid of JSON.parse(readFileSync(RUNNING, "utf8")) as number[]) {
      if (ps(`(Get-Process -Id ${pid} -ErrorAction SilentlyContinue).ProcessName`).stdout.trim().startsWith("ShooterGame")) spawnSync("taskkill", ["/F", "/T", "/PID", String(pid)]);
    }
    rmSync(RUNNING, { force: true });
    // Another worktree's game may be running from the same folder: its files stay.
    if (!running("ShooterGame") && !running("ShooterGameServer")) {
      for (const f of MADE) {
        if (f === "d3d11.dll") continue;
        try {
          rmSync(join(bin, f), { force: true });
        } catch {}
      }
      restoreExistingLoader(bin, PRESERVE_STATE, { keepPayload: flag("keep-payload") });
    }
    return true;
  }
  return false;
}
if (flag("cleanup")) {
  console.log(reap() ? "closed the games an earlier run started and took the DLL out" : "nothing left over from an earlier run");
  process.exit(0);
}
function trackPid(pid: number | undefined) {
  if (!pid) return;
  const list: number[] = existsSync(RUNNING) ? JSON.parse(readFileSync(RUNNING, "utf8")) : [];
  mkdirSync(join(TARGET_DIR, "bench"), { recursive: true });
  writeFileSync(RUNNING, JSON.stringify([...list, pid]));
}

// ---- one run at a time --------------------------------------------------------------
acquireFifoLock(bin, "ark-bench", {
  wait: flag("wait"),
  label: "bench",
  onRefuse: (holder) => die(`another run (pid ${holder}) is using ARK; --wait queues behind it`),
});
if (reap()) console.log("an earlier run was killed before cleaning up; closed its games and took the DLL out");

// ---- refusals ---------------------------------------------------------------------
if (!flag("force")) {
  // A run from a run.ts without the lock (or ARK started by hand) shows only as a process.
  for (let pid = running("ShooterGame") || running("ShooterGameServer"); pid; pid = running("ShooterGame") || running("ShooterGameServer")) {
    if (!flag("wait")) die("ARK or its server is already running");
    console.log(`waiting for ARK (pid ${pid}) to exit`);
    spawnSync("watch-run", ["wait", "--pid", pid.split(/\s+/)[0], "--stall", "0", "--no-crash-check", "--quiet"], { stdio: "ignore", shell: true });
  }
  if (renderer !== "headless" && !asServer && !whileGaming) {
    const other = ps(`Get-Process | Where-Object { $_.ProcessName -match '-Win64-Shipping$|^Subnautica|^ROB' } | ForEach-Object ProcessName`).stdout.trim();
    if (other) die(`another game is running: ${other} (--while-gaming or --force to run anyway)`);
    const picker = join(homedir(), "4thwall", "tools", "compute.mjs");
    if (existsSync(picker)) {
      const r = spawnSync("node", [picker, "pick", "local-gpu"], { encoding: "utf8" });
      if (r.status) die(`the GPU is not free (--while-gaming or --force to run anyway):\n${r.stdout}${r.stderr}`);
    }
  }
}
if ((localJoin || asServer) && SERVER_STATE.some(existsSync)) die(`a server's save or settings are already here (${SERVER_STATE.filter(existsSync).join(", ")}); a bench server would overwrite them`);

if (!flag("no-build")) {
  const rc = await runBuild(["dll"]);
  if (rc) die("VPS DLL cross-build failed");
}
const defaultDll = existsSync(join(TARGET_DIR, "vps", "d3d11.dll"))
  ? join(TARGET_DIR, "vps", "d3d11.dll")
  : join(TARGET_DIR, "release", "d3d11.dll");
const dll = opt("dll") ? resolve(opt("dll")) : defaultDll;
if (!existsSync(dll)) die(`no DLL at ${dll}`);
const stamp = new Date().toISOString().replace(/[:T]/g, "-").slice(0, 17).replace(/-(\d\d)-(\d\d)$/, "-$1$2");
const outRoot = join(TARGET_DIR, "bench", `${stamp}-${basename(scriptPath, ".txt")}`);
mkdirSync(outRoot, { recursive: true });

// ---- cleanup that always runs ------------------------------------------------------
const preserved: PreserveState = snapshotExistingLoader(bin, PRESERVE_STATE, {
  replaceDll: Boolean(opt("dll")),
  keepPayload: flag("keep-payload"),
});
if (preserved.keepExistingD3d11) {
  console.log("[bench] preserving existing d3d11.dll loader in-place (0 bytes modified)");
}
const children: HiddenProcess[] = [];
let cleaned = false;
function cleanup() {
  if (cleaned) return;
  cleaned = true;
  for (const c of children) {
    if (c.isAlive()) spawnSync("taskkill", ["/F", "/T", "/PID", String(c.pid)]);
    c.dispose();
  }
  for (const f of MADE) {
    if (f === "d3d11.dll") continue;
    rmSync(join(bin, f), { force: true });
  }
  restoreExistingLoader(bin, PRESERVE_STATE, { keepPayload: flag("keep-payload") });
  if (localJoin || asServer) for (const d of SERVER_STATE) rmSync(d, { recursive: true, force: true });
  rmSync(RUNNING, { force: true });
}
process.on("exit", cleanup);
for (const sig of ["SIGINT", "SIGTERM", "SIGBREAK"] as const) process.on(sig, () => (console.log(`\n${sig}: closing the game and taking the DLL out`), cleanup(), process.exit(130)));

// ---- live event follower -----------------------------------------------------------
interface Ev {
  t_ms: number;
  kind: string;
  msg: string;
  [k: string]: unknown;
}
/** Calls `on` with each new line of a JSONL file as the game appends it. */
function follow(path: string, on: (e: Ev) => void) {
  let pos = 0;
  let rest = "";
  const read = () => {
    if (!existsSync(path)) return;
    const size = statSync(path).size;
    if (size < pos) pos = 0;
    if (size === pos) return;
    const fd = openSync(path, "r");
    const buf = Buffer.alloc(size - pos);
    readSync(fd, buf, 0, buf.length, pos);
    closeSync(fd);
    pos = size;
    const lines = (rest + buf.toString("utf8")).split("\n");
    rest = lines.pop() || "";
    for (const l of lines) {
      try {
        on(JSON.parse(l));
      } catch {}
    }
  };
  const w = watch(bin, (_, f) => f === basename(path) && read());
  return { read, close: () => w.close() };
}

/** tools/bench/udp-probe.ts in its own process from game start; times are seconds since launch. */
function startProbe(say: (m: string, c?: string) => void) {
  const host = (connect.split(":")[0] || resolveVpsIp()).trim();
  const child = spawn(process.execPath, [join(import.meta.dir, "udp-probe.ts"), "0", host, queryPort], { stdio: ["pipe", "pipe", "inherit"] });
  let out = "";
  child.stdout!.on("data", (d: Buffer) => {
    out += d.toString();
    for (const l of d.toString().split("\n")) if (/lost a reply/.test(l)) say(l.trim(), "\x1b[33m");
  });
  return {
    stop: () =>
      new Promise<{ sent: number; lost: Record<string, number>; lostAt: { t: number; probe: string }[] } | undefined>((done) => {
        child.on("exit", () => {
          const last = out.trim().split("\n").pop() || "";
          try {
            done(JSON.parse(last));
          } catch {
            done(undefined);
          }
        });
        child.stdin!.end();
      }),
  };
}

interface Outcome {
  failed: string[];
  milestones: Record<string, number>;
}

async function runOne(r: string, label = r, crashInBody = false): Promise<Outcome> {
  const dir = join(outRoot, label);
  mkdirSync(dir, { recursive: true });
  for (const f of MADE) {
    if (f === "d3d11.dll" && preserved.keepExistingD3d11) continue;
    rmSync(join(bin, f), { force: true });
  }
  if (!preserved.keepExistingD3d11) {
    copyFileSync(dll, join(bin, "d3d11.dll"));
  }
  const activeLoaderDll = preserved.keepExistingD3d11 ? join(bin, "d3d11.dll") : dll;
  const payloadDir = join(bin, "ark-payload");
  if (flag("remote-payload")) {
    if (!flag("keep-payload")) rmSync(payloadDir, { recursive: true, force: true });
  } else if (!flag("keep-payload")) {
    rmSync(payloadDir, { recursive: true, force: true });
    const vpsPayload = join(TARGET_DIR, "vps", "ark_payload.dll");
    const localPayload = existsSync(vpsPayload) ? vpsPayload : join(TARGET_DIR, "release", "ark_payload.dll");
    const signingKey = join(homedir(), ".ark-render", "signing-key.pem");
    if (existsSync(localPayload) && existsSync(signingKey) && statSync(activeLoaderDll).size < 1_500_000) {
      // Signed as v1, the loader took the server's published payload instead (it runs the
      // highest version), and a run proved the live code, not this build's.
      // v999.0.0 = code 999,000,000: above any real release, so the loader runs this local build.
      const LOCAL_TAG = "v999.0.0";
      const s = spawnSync(process.execPath, [join(repo, "tools", "publish-client-dll.ts"), "--sign-local", payloadDir, "--dll", localPayload, "--tag", LOCAL_TAG], { cwd: repo, stdio: "inherit" });
      if (s.status) die("failed to sign local ark_payload.dll");
    }
  }
  let script = readFileSync(scriptPath, "utf8");
  let exe: string;
  let launch: string[];
  const failed: string[] = [];
  const milestones: Record<string, number> = {};
  let host: HiddenProcess | undefined;

  if (r === "server") {
    exe = "ShooterGameServer.exe";
    launch = [`${map}?listen?SessionName=arkbench-${secret()}?ServerPassword=${secret()}?ServerAdminPassword=${secret()}?RCONEnabled=True?RCONPort=32330?MaxPlayers=10`, "-server", "-log", "-NoBattlEye", "-AltSaveDirectoryName=ArkBench", "-arkbench"];
  } else {
    exe = "ShooterGame.exe";
    let target = [`${map}?listen`];
    if (localJoin) {
      // No join password: the client's `open` can't pass one to a local server, nor a
      // Steam ticket unless -UseOldAuthenticaionTiming (the exe's own spelling).
      const adminPw = secret();
      console.log(`[${r}] starting a local server for the client to join (visibility=${visibility.hidden ? "hidden" : "visible"})`);
      host = spawnHidden(
        [
          join(bin, "ShooterGameServer.exe"),
          `${map}?listen?SessionName=arkbench-${secret()}?ServerAdminPassword=${adminPw}?RCONEnabled=True?RCONPort=32330?MaxPlayers=10`,
          "-server",
          "-NoBattlEye",
          "-UseOldAuthenticaionTiming",
          `-AltSaveDirectoryName=ArkBench-${stamp}`,
          "-arkbench",
          "-arkbenchwatch",
        ],
        { cwd: bin, hidden: visibility.hidden, consoleApp: true },
      );
      trackPid(host.pid);
      children.push(host);
      ps(`(Get-Process -Id ${host.pid}).PriorityClass = 'Idle'`);
      await waitServer(host, dir);
      target = [];
      script = `join 127.0.0.1:7777\ncmd EnableCheats ${adminPw}\n${script}`;
    }
    if (menuOnly) {
      target = [`-arkqport=${queryPort}`];
    }
    if (connect) {
      // Main menu first; the join is the script's first step, so the password stays
      // out of the script file.
      target = [`-arkqport=${queryPort}`];
      script = `join ${connect}\n${script}`;
    }
    const mode = { vulkan: ["-vulkan", "-savevulkanpsocacheonexit"], headless: ["-arkheadless", "-unattended", "-nosound", "-ResX=320", "-ResY=180", "-windowed"], d3d11: [], both: [] }[r] || [];
    // While the owner plays, the test game stays hidden: no window, no focus, small and windowed.
    const quiet = whileGaming ? ["-arkhidden", ...(mode.includes("-windowed") ? [] : ["-windowed", "-ResX=640", "-ResY=360"])] : [];
    launch = [...target, "-arkbench", "-nosplash", "-NoBattlEye", ...mode, ...quiet, ...fpsCapArgs, ...extra.split(/\s+/).filter(Boolean)];
  }
  // `{admin-password}` in a script is the server's, given with --admin-password, so it
  // stays out of the script file.
  if (script.includes("{admin-password}") && !adminPassword) die("this script needs --admin-password");
  writeFileSync(join(bin, BENCH_FILES.script), script.replaceAll("{admin-password}", adminPassword));
  if (connect) {
    writeFileSync(
      join(bin, BENCH_FILES.target),
      JSON.stringify({ connect, host_port: connect.split("?")[0], query_port: queryPort, started_unix: Math.floor(Date.now() / 1000) }),
    );
  }

  const started = Date.now();
  const p = spawnHidden([join(bin, exe), ...launch], {
    cwd: bin,
    hidden: visibility.hidden,
    consoleApp: exe === "ShooterGameServer.exe",
  });
  console.log(`[${r}] ${exe} (pid=${p.pid}, mode=${p.mode}, desktop=${p.desktopName ?? "Default"}) ${redact(launch.join(" "))}${connect ? `  (joins ${redact(connect)} from the main menu)` : ""}`);
  trackPid(p.pid);
  children.push(p);
  if (r === "headless") {
    ps(`$p = Get-Process -Id ${p.pid}; $p.PriorityClass = 'Idle'; $n = [Environment]::ProcessorCount; if ($n -ge 8) { $m = 0L; for ($c = $n - 4; $c -lt $n; $c++) { $m = $m -bor (1L -shl $c) }; $p.ProcessorAffinity = [IntPtr]$m }`);
  }

  const events: Ev[] = [];
  let lastEvent = Date.now();
  let lastPrinted = Date.now();
  let lastBusyShown = 0;
  const since = () => (Date.now() - started) / 1000;
  const say = (msg: string, color = "") => {
    console.log(`${color}[${r} ${since().toFixed(1).padStart(6)}s] ${msg}\x1b[0m`);
    lastPrinted = Date.now();
  };
  const probe = flag("udp-probe") ? startProbe(say) : undefined;
  const diagFile = join(bin, r === "server" ? BENCH_FILES.serverDiag : BENCH_FILES.diag);
  const f = follow(diagFile, (e) => {
    events.push(e);
    lastEvent = Date.now();
    const t = since();
    if (e.kind === "boot") milestones.dll_loaded = t;
    if (e.kind === "bench") {
      say(e.msg);
      if (/shows MainMenu/.test(e.msg)) milestones.menu ??= t;
      if (/^joining /.test(e.msg)) milestones.join_sent ??= t;
      if (/shows .*(joined|host)/.test(e.msg) && !/loading/.test(e.msg)) milestones.in_game ??= t;
      if (/shows .*, in a body/.test(e.msg)) milestones.in_body ??= t;
    } else if (e.kind.startsWith("modsync")) {
      say(`mods: ${e.msg}`, e.kind === "modsync_failed" || e.kind === "modsync_stalled" ? "\x1b[33m" : "");
      if (e.kind === "modsync_start") milestones.mods_check ??= t;
      if (e.kind === "modsync_ready") milestones.mods_ready ??= t;
    } else if (e.kind === "busy") {
      // A long load prints a line every 15 s, not every 5 s.
      if (Date.now() - lastBusyShown >= 15000) {
        say(`${e.msg} (${e.read_mb} MB read from disk so far)`, "\x1b[2m");
        lastBusyShown = Date.now();
      }
    } else if (e.kind === "failed") {
      failed.push(e.msg);
      say(`FAILED: ${e.msg}`, "\x1b[31m");
      // The game can't run a script it couldn't read (a lockless run's cleanup deleted it
      // once, and the game sat in the menu for 30 min), so it is closed now.
      if (/^no script: /.test(e.msg)) spawnSync("taskkill", ["/F", "/T", "/PID", String(p.pid)]);
    } else if (e.kind === "done") {
      milestones.done = t;
      say("script finished");
    } else if (["payload_loaded", "payload_hotswapped", "payload_refused", "payload_offline", "payload_rollback", "payload_none", "payload_boot", "steam_ticket", "steam_ticket_failed", "arkjoin_ipc", "arkjoin_ipc_received", "browser_found", "browser_pinned", "browser_step", "browser_stream", "bench_at_menu", "net_failure", "travel_failure", "exit_requested", "exception", "ping", "ping_drawn", "ping_failed", "timeline_posted", "timeline_failed"].includes(e.kind)) {
      say(`${e.kind}: ${e.msg}`);
      if (e.kind === "browser_step" && /^find_sessions/.test(e.msg)) milestones.list_open ??= t;
      if (e.kind === "browser_pinned") milestones.ours_listed ??= t;
      if (e.kind === "browser_found") milestones.server_found ??= t;
    } else if (e.kind === "alive" && Date.now() - lastPrinted >= 30000) {
      say(`still running: ${e.msg}`, "\x1b[2m");
    }
    const at = milestones[crashAt];
    if (crashInBody && !crashedAt && at !== undefined && t >= at + crashDelay) {
      spawnSync("taskkill", ["/F", "/T", "/PID", String(p.pid)]);
      crashedAt = Date.now();
      say(`killed the game ${crashDelay} s after ${crashAt} (a crash: it never told the server)`, "\x1b[33m");
    }
  });

  let maxDefaultVisibleWindows = 0;
  const checkVisibleWindows = () => {
    if (!visibility.hidden || !p.isAlive()) return;
    try {
      const n = countWindowsForPidOnDesktop(p.pid, "Default", { visibleOnly: true });
      if (n > maxDefaultVisibleWindows) maxDefaultVisibleWindows = n;
    } catch {}
  };
  const exit = await new Promise<number>((done) => {
    let finished = false;
    const end = (why: number) => {
      if (finished) return;
      finished = true;
      clearInterval(guard);
      done(why);
    };
    p.exited.then((code) => end(code ?? -1));
    // Liveness only: the DLL reports every 5 s from its own thread, so silence means hung.
    const guard = setInterval(() => {
      f.read();
      checkVisibleWindows();
      const quiet = (Date.now() - lastEvent) / 1000;
      const limit = milestones.dll_loaded === undefined ? Math.max(quietAfter, 90) : quietAfter;
      if (quiet >= limit) {
        const why = milestones.dll_loaded === undefined ? `the DLL never reported in ${quiet.toFixed(0)} s (did the game start?)` : `no event from the game for ${quiet.toFixed(0)} s: the game or the DLL is hung`;
        failed.push(why);
        say(`FAILED: ${why}`, "\x1b[31m");
        spawnSync("taskkill", ["/F", "/T", "/PID", String(p.pid)]);
      }
    }, 2000);
  });
  f.read();
  f.close();
  if (host && host.isAlive()) await host.kill();

  writeFileSync(join(dir, "events.jsonl"), events.map((e) => JSON.stringify(e)).join("\n") + "\n");
  for (const n of BENCH_REPORT_FILES) {
    if (existsSync(join(bin, n))) copyFileSync(join(bin, n), join(dir, n));
  }
  const gameLog = join(game, "ShooterGame", "Saved", "Logs", "ShooterGame.log");
  if (existsSync(gameLog)) copyFileSync(gameLog, join(dir, "ShooterGame.log"));
  // A crash ends the game without `done` or `failed`: name it from the engine's crash stack.
  const logs = join(game, "ShooterGame", "Saved", "Logs");
  const crash = existsSync(logs) ? readdirSync(logs).filter((n) => n.endsWith(".crashstack") && statSync(join(logs, n)).mtimeMs >= started) : [];
  if (crash.length) {
    const frames = readFileSync(join(logs, crash[0]), "utf16le").split(/\r?\n/).filter((l) => /\.(exe|dll)!/.test(l)).map((l) => l.split("(")[0].trim()).slice(0, 4);
    failed.push(`the game crashed: ${frames.join(" < ")}`);
    copyFileSync(join(logs, crash[0]), join(dir, crash[0]));
  } else if (!failed.length && milestones.done === undefined && !crashInBody) {
    failed.push(`the game exited (code ${exit}) before the script finished`);
  }
  const udp = probe ? await probe.stop() : undefined;
  if (udp) console.log(`[${r}] udp probe: ${udp.sent} sent, lost ${JSON.stringify(udp.lost)}`);
  if (crashInBody && !crashedAt) failed.push(`never reached ${crashAt} to crash`);
  const crash_to_body = !crashInBody && crashedAt && milestones.in_body !== undefined ? (started + milestones.in_body * 1000 - crashedAt) / 1000 : undefined;
  if (crash_to_body !== undefined) say(`in a body ${crash_to_body.toFixed(1)} s after the crash`);
  writeFileSync(join(dir, "summary.json"), JSON.stringify({ renderer: r, exit, failed, milestones, crash_to_body, udp_probe: udp, desktop_mode: p.mode, desktop_name: p.desktopName ?? "Default", default_desktop_visible_windows: maxDefaultVisibleWindows }, null, 2));
  return { failed, milestones };
}

/** Up when its RCON port accepts; ends early if the server exits or goes silent (via watch-run). */
async function waitServer(host: HiddenProcess, dir: string) {
  const started = Date.now();
  const f = follow(join(bin, BENCH_FILES.serverDiag), (e) => {
    if (e.kind === "bench") console.log(`[server ${((Date.now() - started) / 1000).toFixed(1).padStart(6)}s] ${e.msg}`);
  });
  try {
    const waitArgs = [
      "wait",
      "--port",
      "127.0.0.1:32330",
      "--stall",
      String(Math.max(quietAfter, 90)),
      "--no-crash-check",
      "--quiet",
    ];
    if (host.pid) waitArgs.push("--pid", String(host.pid));
    const rc = await new Promise<number>((done) => {
      const w = spawn("watch-run", waitArgs, { stdio: "ignore", shell: true });
      w.on("exit", (c) => done(c ?? 1));
    });
    f.read();
    if (rc !== 0) {
      if (host.exitCode !== null) die(`the local server exited (code ${host.exitCode}); see ${dir}`);
      die(`the local server did not open RCON port 32330 (watch-run exit ${rc}); see ${dir}`);
    }
  } finally {
    f.close();
  }
  console.log(`[server] up after ${((Date.now() - started) / 1000).toFixed(0)} s`);
}

// ---- run --------------------------------------------------------------------------
let crashedAt = 0;
const [crashAt, crashDelay] = ((s) => [s.split("+")[0], Number(s.split("+")[1] || 0)] as const)(opt("crash-at", "in_body"));
const crashRejoin = flag("crash-rejoin");
if (crashRejoin && !connect) die("--crash-rejoin needs --connect");
const runs = asServer ? ["server"] : renderer === "both" ? ["d3d11", "vulkan"] : [renderer];
const allFailed: string[] = [];
try {
  for (const r of runs) {
    for (const [label, crash] of crashRejoin ? ([[`${r}-crash`, true], [`${r}-rejoin`, false]] as const) : ([[r, false]] as const)) {
      const gap = Number(opt("rejoin-after", "0")) * 1000 - (Date.now() - crashedAt);
      if (!crash && gap > 0) {
        console.log(`[${label}] rejoining ${(gap / 1000).toFixed(0)} s from now, ${opt("rejoin-after")} s after the crash`);
        await new Promise((ok) => setTimeout(ok, gap));
      }
      const o = await runOne(r, label, crash);
      allFailed.push(...o.failed.map((x) => `${label}: ${x}`));
      const ms = Object.entries(o.milestones).map(([k, v]) => `${k} ${v.toFixed(1)}s`).join(", ");
      if (ms) console.log(`[${label}] milestones: ${ms}`);
      if (o.failed.length) break;
    }
  }
} finally {
  cleanup();
}

// The result rows, one per recording.
const rows = runs
  .map((r) => join(outRoot, r, BENCH_FILES.resultsTxt))
  .filter(existsSync)
  .flatMap((f) => readFileSync(f, "utf8").split(/\r?\n/))
  .filter((l) => l.startsWith("result "))
  .map((l) => Object.fromEntries(l.slice(7).split(" ").map((kv) => kv.split(/=(.*)/s).slice(0, 2))));
// A capped run must not report fps/frame-time as if it measured the uncapped game (Stage 70).
const FPS_COLS = ["fps_median", "ms_p95", "ms_p99", "game_ms", "render_ms", "gpu_ms"];
if (fpsCap !== null && fpsCap !== 0) {
  for (const row of rows) for (const c of FPS_COLS) delete row[c];
  if (rows.some((r) => Object.keys(r).length)) {
    console.log(`[bench] fps/frame-time withheld: this run was capped at ${fpsCap} fps (-arkfpscap=${fpsCap}); rerun with --perf to measure performance`);
  }
}
const cols = asServer
  ? ["name", "tick_hz", "tick_ms_mean", "tick_ms_p99", "tick_ms_max", "cpu_cores", "ram_mb", "private_mb"]
  : renderer === "headless"
    ? ["name", "renderer", "gt_mcycles", "rt_mcycles", "gt_cpu_ms", "rt_cpu_ms", "cpu_fps", "draws", "queries", "rhi_calls", "ram_mb"]
    : ["name", "renderer", "fps_median", "ms_p95", "ms_p99", "game_ms", "render_ms", "gpu_ms", "draws", "inst_batches", "draws_saved", "cpu_cores"];
if (rows.length) console.table(rows.map((r) => Object.fromEntries(cols.map((c) => [c, r[c] ?? ""]))));
console.log(`results: ${outRoot}`);
for (const f of allFailed) console.log(`\x1b[31mFAILED: ${f}\x1b[0m`);
process.exit(allFailed.length ? 1 : 0);
